//! glTF 2.0 JSON interchange for node animation channels.
//!
//! [`import_gltf_json`] builds a Flicks document and returns the bindings needed by
//! [`export_gltf_json`]. The adapter carries animation values, names, and target indices.
//! Export creates standalone animation assets with placeholder meshes for morph targets.
//! Use a [`BufferResolver`] to supply bytes for external buffer URIs.

use alloc::{borrow::Cow, string::String, vec::Vec};
use core::fmt;

use serde::{Deserialize, Serialize};

use crate::{ChannelGroupId, CoreError, DocId, Tick, TrackId, model::TimelineDoc};

mod accessor;
mod base64;
mod export;
mod import;

#[cfg(test)]
mod tests;

/// Resolves an external buffer URI. A resolver may lend bytes it already owns.
///
/// Declared buffer sizes are checked before calling the resolver, and returned byte
/// lengths are checked against the remaining budget. The resolver controls any I/O or
/// allocation it performs to obtain those bytes. Embedded data URIs are handled internally.
pub trait BufferResolver {
    fn resolve(&self, uri: &str) -> Result<Cow<'_, [u8]>, GltfError>;
}

/// Resolves embedded buffers only, returning an error for external URIs.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoExternalBuffers;

impl BufferResolver for NoExternalBuffers {
    fn resolve(&self, _uri: &str) -> Result<Cow<'_, [u8]>, GltfError> {
        Err(GltfError::ExternalBufferUnsupported)
    }
}

/// Cumulative resource limits for one import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GltfImportLimits {
    /// Total bytes across embedded and resolved buffers, including any trailing bytes.
    /// The JSON text budget is eight times this value plus 1 MiB for the manifest.
    pub max_buffer_bytes: usize,
    /// Total canonical keys. Vector axes and morph targets count individually.
    pub max_keyframes: usize,
    /// Total animation bindings across all animations. Each morph target counts separately.
    pub max_channels: usize,
}

impl Default for GltfImportLimits {
    fn default() -> Self {
        Self {
            max_buffer_bytes: 64 * 1024 * 1024,
            max_keyframes: 500_000,
            max_channels: 4096,
        }
    }
}

impl GltfImportLimits {
    /// Monotonically combines two glTF import budgets.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        const fn min_usize(a: usize, b: usize) -> usize {
            if a < b { a } else { b }
        }
        let Self {
            max_buffer_bytes: a_buf,
            max_keyframes: a_keys,
            max_channels: a_ch,
        } = self;
        let Self {
            max_buffer_bytes: b_buf,
            max_keyframes: b_keys,
            max_channels: b_ch,
        } = other;
        Self {
            max_buffer_bytes: min_usize(a_buf, b_buf),
            max_keyframes: min_usize(a_keys, b_keys),
            max_channels: min_usize(a_ch, b_ch),
        }
    }

    /// Monotonically tightens this budget against `other`. Alias of [`Self::intersect`].
    #[must_use]
    pub const fn tighten(self, other: Self) -> Self {
        self.intersect(other)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum GltfTargetPath {
    Translation,
    Scale,
    Rotation,
    Weights,
}

/// A quaternion or morph track, or a three-axis scalar channel group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GltfTrackBinding {
    Track(TrackId),
    Group(ChannelGroupId),
}

/// One glTF target mapped to a stable document handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GltfBinding {
    /// Index into [`GltfMetadata::animation_names`].
    pub animation_index: usize,
    /// Index into [`GltfMetadata::node_names`].
    pub node_index: usize,
    pub path: GltfTargetPath,
    /// Present for a `Weights` binding. Indices are zero-based and contiguous per target.
    pub morph_index: Option<usize>,
    pub target: GltfTrackBinding,
}

/// Animation and node names indexed by their original glTF ordinals, with document bindings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GltfMetadata {
    doc_id: DocId,
    pub animation_names: Vec<Option<String>>,
    pub node_names: Vec<Option<String>>,
    pub bindings: Vec<GltfBinding>,
}

impl GltfMetadata {
    /// Creates an empty set of export bindings for an authored document.
    pub fn new(doc_id: DocId) -> Self {
        Self {
            doc_id,
            animation_names: Vec::new(),
            node_names: Vec::new(),
            bindings: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GltfDiagnosticKind {
    RoundedTimestamps,
    NormalizedQuaternion,
    SceneDataOmitted,
    PlaceholderMorphMesh,
    NonUniformSpans,
    NonThirdBezierHandles,
    Easing,
    CurveModifiers,
    Extrapolation,
    DiscontinuousKeys,
    SquadRotation,
    MixedInterpolation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GltfDiagnostic {
    pub kind: GltfDiagnosticKind,
    /// JSON path of the affected asset property or channel.
    pub path: String,
    pub message: &'static str,
}

impl GltfDiagnostic {
    fn new(kind: GltfDiagnosticKind, path: &str, message: &'static str) -> Self {
        Self {
            kind,
            path: path.into(),
            message,
        }
    }
}

#[derive(Debug)]
pub struct GltfImportReport {
    pub metadata: GltfMetadata,
    pub diagnostics: Vec<GltfDiagnostic>,
}

#[derive(Debug, Default)]
pub struct GltfExportReport {
    pub diagnostics: Vec<GltfDiagnostic>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum GltfError {
    Json(serde_json::Error),
    Invalid {
        path: String,
        reason: &'static str,
    },
    Core {
        path: String,
        error: CoreError,
    },
    LimitExceeded {
        resource: &'static str,
        limit: usize,
    },
    AllocationFailed,
    ExternalBufferUnsupported,
    TimestampQuantizationCollision {
        path: String,
        first: Tick,
        second: Tick,
    },
}

impl fmt::Display for GltfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => error.fmt(f),
            Self::Invalid { path, reason } => write!(f, "{path}: {reason}"),
            Self::Core { path, error } => write!(f, "{path}: {error}"),
            Self::LimitExceeded { resource, limit } => {
                write!(f, "glTF import exceeds the {resource} limit of {limit}")
            }
            Self::AllocationFailed => f.write_str("glTF allocation failed"),
            Self::ExternalBufferUnsupported => {
                f.write_str("glTF requires an external buffer resolver")
            }
            Self::TimestampQuantizationCollision {
                path,
                first,
                second,
            } => write!(
                f,
                "{path}: ticks {} and {} quantize to the same f32 timestamp",
                first.0, second.0
            ),
        }
    }
}

impl core::error::Error for GltfError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Core { error, .. } => Some(error),
            _ => None,
        }
    }
}

type Result<T, E = GltfError> = core::result::Result<T, E>;

/// Imports glTF 2.0 JSON using embedded buffers and default resource limits.
pub fn import_gltf_json(json: &str, doc_id: DocId) -> Result<(TimelineDoc, GltfImportReport)> {
    import_gltf_json_with_resolver(
        json,
        doc_id,
        &NoExternalBuffers,
        GltfImportLimits::default(),
    )
}

/// Imports glTF 2.0 JSON using the supplied resolver and resource limits.
pub fn import_gltf_json_with_resolver(
    json: &str,
    doc_id: DocId,
    resolver: &dyn BufferResolver,
    limits: GltfImportLimits,
) -> Result<(TimelineDoc, GltfImportReport)> {
    import::timeline(json, doc_id, resolver, limits)
}

/// Exports the bound, committed channels into glTF 2.0 JSON with an embedded buffer.
///
/// Each channel uses a single sampler interpolation. Approximations are reported, and
/// components of a vector or morph target must share the same key times. Values and
/// derivatives are written at glTF's `f32` precision.
pub fn export_gltf_json(
    doc: &TimelineDoc,
    metadata: &GltfMetadata,
) -> Result<(String, GltfExportReport)> {
    export::timeline(doc, metadata)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
enum SamplerInterpolation {
    Step,
    #[default]
    Linear,
    Cubicspline,
}

impl SamplerInterpolation {
    fn samples_per_key(self) -> usize {
        if self == Self::Cubicspline { 3 } else { 1 }
    }
}

// The unused boundary handles use the nearest span so their derivatives can round-trip too.
fn adjacent_spans(times: &[Tick], key: usize) -> [f64; 2] {
    let span = |left: usize| times[left + 1].diff_i128(times[left]) as f64;
    [span(key.saturating_sub(1)), span(key.min(times.len() - 2))]
}

fn invalid(path: &str, reason: &'static str) -> GltfError {
    GltfError::Invalid {
        path: path.into(),
        reason,
    }
}

fn core_error(path: &str, error: CoreError) -> GltfError {
    GltfError::Core {
        path: path.into(),
        error,
    }
}

fn within_limit(size: Option<usize>, limit: usize, resource: &'static str) -> Result<usize> {
    size.filter(|&size| size <= limit)
        .ok_or(GltfError::LimitExceeded { resource, limit })
}
