//! Compact, zero-dependency, `#![no_std]` little-endian binary runtime & editable archive
//! format (`.dsbin`, ADR-0007).
//!
//! # Security & Resource Bounds
//! Every decode path enforces [`DecodeLimits`] covering input bytes, object counts, conservative
//! peak heap memory (DTO buffers + sparse restore scratch + final arenas + derived indices +
//! optional `edit` M4 envelope trees), and validation work units with memoized warp-curve scans.
//! All container allocations use checked arithmetic and `Vec::try_reserve_exact` before reading
//! untrusted payloads.

mod crc32;
mod decode;
mod encode;

#[cfg(test)]
mod tests;

use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::model::TimelineDoc;

/// Magic header prefix (`"DSBT"` — Dopesheet Binary Timeline).
pub const DSBIN_MAGIC: [u8; 4] = *b"DSBT";

/// Current `.dsbin` wire format version.
pub const DSBIN_VERSION: u16 = 2;

// Core starts with a presence mask, then the v1 field order excluding
// legacy fade durations and transition curves. Each companion section
// has one generational owner + value per live entry, in Core order.
const CORE: u16 = 1;
const FADES: u16 = 2;
const TRANSITIONS: u16 = 3;
const COMPOSITION: u16 = 4;
const KEY_TYPES: u16 = 5;
const TANGENT_FLAGS: u16 = 6;
const DISCRETE_META: u16 = 7;
const REQUIRED: u16 = 1;
const HAS_FADES: u8 = 1;
const HAS_TRANSITIONS: u8 = 2;
const HAS_COMPOSITION: u8 = 4;
const HAS_KEY_TYPES: u8 = 8;
const HAS_TANGENT_FLAGS: u8 = 16;
const HAS_DISCRETE_META: u8 = 32;

/// Fixed byte length of the `.dsbin` envelope header.
pub const DSBIN_HEADER_LEN: usize = 16;

/// Validated metadata extracted from a `.dsbin` header without decoding its payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DsbinHeader {
    pub version: u16,
    pub flags: u16,
    pub payload_len: u32,
    pub crc32: u32,
}

/// Host-configurable resource budget guarding untrusted `.dsbin` decoding against memory
/// amplification and algorithmic complexity attacks (ADR-0007).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeLimits {
    /// Maximum allowed total `.dsbin` byte length (header + payload).
    pub max_input_bytes: usize,
    /// Maximum total track arena slots (live + vacant).
    pub max_tracks: usize,
    /// Maximum total keys across all Curve, Quat, and Discrete tracks (live + vacant).
    pub max_total_keys: usize,
    /// Maximum total clip arena slots (live + vacant).
    pub max_total_clips: usize,
    /// Maximum total marker arena slots (live + vacant).
    pub max_total_markers: usize,
    /// Maximum modifiers attached to any single curve track.
    pub max_modifiers_per_track: usize,
    /// Maximum UTF-8 byte length of any single track name or marker label.
    pub max_string_bytes: usize,
    /// Conservative peak heap memory budget in bytes across DTO buffers, sparse restore tables,
    /// final arenas, derived indices, and optional `edit`-profile M4 envelope trees.
    pub max_peak_memory_bytes: usize,
    /// Cumulative validation work budget covering key, clip, hierarchy, transition, and warp scans.
    pub max_validation_work_units: u64,
}

impl DecodeLimits {
    /// Empty sections also consume work. Keep the host limits layout
    /// compatible with the C and wasm adapters.
    pub fn max_sections(&self) -> usize {
        (self.max_input_bytes / 8)
            .min(1024)
            .min(usize::try_from(self.max_validation_work_units).unwrap_or(usize::MAX))
    }

    /// Applies both budgets monotonically. A zero limit never grants any capacity.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        const fn min_usize(a: usize, b: usize) -> usize {
            if a < b { a } else { b }
        }
        const fn min_u64(a: u64, b: u64) -> u64 {
            if a < b { a } else { b }
        }
        let Self {
            max_input_bytes: a_input,
            max_tracks: a_tracks,
            max_total_keys: a_keys,
            max_total_clips: a_clips,
            max_total_markers: a_markers,
            max_modifiers_per_track: a_mods,
            max_string_bytes: a_str,
            max_peak_memory_bytes: a_mem,
            max_validation_work_units: a_work,
        } = self;
        let Self {
            max_input_bytes: b_input,
            max_tracks: b_tracks,
            max_total_keys: b_keys,
            max_total_clips: b_clips,
            max_total_markers: b_markers,
            max_modifiers_per_track: b_mods,
            max_string_bytes: b_str,
            max_peak_memory_bytes: b_mem,
            max_validation_work_units: b_work,
        } = other;
        Self {
            max_input_bytes: min_usize(a_input, b_input),
            max_tracks: min_usize(a_tracks, b_tracks),
            max_total_keys: min_usize(a_keys, b_keys),
            max_total_clips: min_usize(a_clips, b_clips),
            max_total_markers: min_usize(a_markers, b_markers),
            max_modifiers_per_track: min_usize(a_mods, b_mods),
            max_string_bytes: min_usize(a_str, b_str),
            max_peak_memory_bytes: min_usize(a_mem, b_mem),
            max_validation_work_units: min_u64(a_work, b_work),
        }
    }

    /// Monotonically combines two decode budgets (`self` and `other`), returning the tighter
    /// limit for every field. Alias of [`Self::intersect`].
    #[must_use]
    pub const fn tighten(self, other: Self) -> Self {
        self.intersect(other)
    }
}
impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024 * 1024,
            max_tracks: 65_536,
            max_total_keys: 2_000_000,
            max_total_clips: 100_000,
            max_total_markers: 100_000,
            max_modifiers_per_track: 64,
            max_string_bytes: 4_096,
            max_peak_memory_bytes: 256 * 1024 * 1024,
            max_validation_work_units: 16_000_000,
        }
    }
}

/// Validates the 16-byte `.dsbin` header, exact length framing, and payload CRC-32 with `0 B`
/// heap allocation.
pub fn inspect_header(bytes: &[u8]) -> Result<DsbinHeader> {
    if bytes.len() < DSBIN_HEADER_LEN {
        return Err(CoreError::InvariantViolation("truncated dsbin header"));
    }
    if bytes[0..4] != DSBIN_MAGIC {
        return Err(CoreError::InvariantViolation("invalid dsbin magic"));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if !matches!(version, 1 | DSBIN_VERSION) {
        return Err(CoreError::InvariantViolation("unsupported dsbin version"));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if flags != 0 {
        return Err(CoreError::InvariantViolation("unsupported dsbin flags"));
    }
    let payload_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let expected_crc = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let expected_total = DSBIN_HEADER_LEN
        .checked_add(payload_len as usize)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if bytes.len() != expected_total {
        return Err(CoreError::InvariantViolation(
            "dsbin payload length mismatch",
        ));
    }
    let actual_crc = crc32::crc32(&bytes[DSBIN_HEADER_LEN..]);
    if actual_crc != expected_crc {
        return Err(CoreError::InvariantViolation("dsbin crc32 mismatch"));
    }
    Ok(DsbinHeader {
        version,
        flags,
        payload_len,
        crc32: expected_crc,
    })
}

/// Encodes a canonical [`TimelineDoc`] into a newly allocated `.dsbin` v2 byte buffer.
pub fn encode_doc(doc: &TimelineDoc) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_doc_into(doc, &mut out)?;
    Ok(out)
}

/// Encodes a canonical [`TimelineDoc`] into a caller-provided reusable buffer (cleared first).
pub fn encode_doc_into(doc: &TimelineDoc, out: &mut Vec<u8>) -> Result<()> {
    encode::encode_doc_into(doc, out, DSBIN_VERSION)
}

/// Emits a v1 archive only if migrating it back preserves the entire document.
pub fn encode_doc_v1_compatible(doc: &TimelineDoc) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_doc_v1_compatible_into(doc, &mut out)?;
    Ok(out)
}

/// Reuses the output buffer for a lossless v1 downgrade.
pub fn encode_doc_v1_compatible_into(doc: &TimelineDoc, out: &mut Vec<u8>) -> Result<()> {
    doc.validate_legacy_envelopes()?;
    encode::encode_doc_into(doc, out, 1)
}

/// Decodes and validates a `.dsbin` v1 or v2 byte slice using [`DecodeLimits::default()`].
pub fn decode_doc(bytes: &[u8]) -> Result<TimelineDoc> {
    decode_doc_with_limits(bytes, DecodeLimits::default())
}

/// Decodes and validates a `.dsbin` v1 or v2 byte slice under explicit host [`DecodeLimits`].
///
/// Fails atomically before returning any document when input framing, CRC-32, resource limits,
/// or canonical document invariants are violated.
pub fn decode_doc_with_limits(bytes: &[u8], limits: DecodeLimits) -> Result<TimelineDoc> {
    decode::decode_doc_with_limits(bytes, limits)
}
