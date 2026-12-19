//! Unified error types for `dopesheet-core`.

use core::fmt;

use crate::id::{DocId, HistoryHeadId, InstanceId, LeaseId, TrackId};

/// Result alias for `dopesheet-core` operations.
pub type Result<T> = core::result::Result<T, CoreError>;

/// Structured error codes returned by `dopesheet-core` validation, math, and transaction APIs.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum CoreError {
    /// A `TickRange` had a negative duration or its exclusive end overflowed `i64`.
    InvalidTickRange {
        start: i64,
        duration: i64,
    },
    /// A `FrameRate` had zero numerator or denominator, or is unsupported for drop-frame SMPTE.
    InvalidFrameRate {
        num: u32,
        den: u32,
    },
    /// Integer or fixed-point arithmetic overflowed its representable bounds.
    ArithmeticOverflow,
    /// A floating-point input was NaN, infinite, or outside its validated domain.
    NonFiniteOrOutOfDomain(&'static str),
    /// A `TempoMap` or `TimeSigMap` definition violated strict ordering or BPM/meter bounds.
    InvalidMusicalMap(&'static str),
    /// A quaternion was zero-length or contained non-finite components.
    InvalidQuaternion,
    /// Referenced generational handle is missing or stale.
    InvalidHandle(&'static str),
    /// A track was expected to have a specific variant (e.g., scalar `CurveTrack`).
    TrackKindMismatch {
        track: TrackId,
    },
    /// Canonical document invariants failed validation (e.g., unsorted times or mismatched `SoA` lengths).
    InvariantViolation(&'static str),
    /// A delta targeted a different logical document than the receiver.
    DocumentMismatch {
        expected: DocId,
        actual: DocId,
    },
    /// A runtime cache belongs to another instance of the logical document.
    InstanceMismatch {
        expected: InstanceId,
        actual: InstanceId,
    },
    /// A delta's `expected_head` did not match the document's current `HistoryHeadId`.
    HistoryHeadMismatch {
        expected: HistoryHeadId,
        actual: HistoryHeadId,
    },
    /// Operation rejected because an active or stale lease mismatch occurred.
    InvalidLease {
        lease: LeaseId,
    },
    /// Operation rejected because another edit lease is currently active on the document.
    LeaseAlreadyActive,
    LockedTrack(TrackId),
    CoincidentPreviewKeys,
    /// An edit operation violated track lock, collision, media handle, or overlap constraints.
    EditRejected(&'static str),
    /// Pre-allocated scratch capacity was exceeded and caller requested non-allocating execution.
    CapacityExceeded {
        required: usize,
        available: usize,
    },
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTickRange { start, duration } => {
                write!(f, "invalid tick range: start={start}, duration={duration}")
            }
            Self::InvalidFrameRate { num, den } => {
                write!(f, "invalid frame rate: {num}/{den}")
            }
            Self::ArithmeticOverflow => f.write_str("arithmetic overflow"),
            Self::NonFiniteOrOutOfDomain(msg) => {
                write!(f, "non-finite or out-of-domain value: {msg}")
            }
            Self::InvalidMusicalMap(msg) => write!(f, "invalid musical map: {msg}"),
            Self::InvalidQuaternion => f.write_str("quaternion must be finite and non-zero"),
            Self::InvalidHandle(kind) => write!(f, "invalid or stale handle: {kind}"),
            Self::TrackKindMismatch { track } => {
                write!(f, "track {track:?} has incompatible kind")
            }
            Self::InvariantViolation(msg) => write!(f, "document invariant violation: {msg}"),
            Self::DocumentMismatch { expected, actual } => {
                write!(
                    f,
                    "document id mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::InstanceMismatch { expected, actual } => {
                write!(
                    f,
                    "document instance mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::HistoryHeadMismatch { expected, actual } => {
                write!(
                    f,
                    "history head mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::InvalidLease { lease } => write!(f, "invalid or expired lease: {lease:?}"),
            Self::LeaseAlreadyActive => f.write_str("another edit lease is already active"),
            Self::LockedTrack(id) => write!(f, "track is locked: {id:?}"),
            Self::CoincidentPreviewKeys => f.write_str("preview contains coincident keys"),
            Self::EditRejected(reason) => write!(f, "edit rejected: {reason}"),
            Self::CapacityExceeded {
                required,
                available,
            } => write!(
                f,
                "capacity exceeded: required {required}, available {available}"
            ),
        }
    }
}

impl core::error::Error for CoreError {}
