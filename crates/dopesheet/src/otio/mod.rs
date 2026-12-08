//! `OpenTimelineIO` JSON interchange for committed clips, gaps, transitions, and markers.
//!
//! Use [`import_otio_json`] for canonical timeline state and a fidelity report. Pass that
//! report's metadata to [`export_otio_json_with_metadata`] to retain media references,
//! track kinds, and the cut positions of imported dissolves. The core remains renderer
//! agnostic and its archive format is independent of OTIO.

use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::fmt;

use serde_json::Value;

use crate::{ClipId, CoreError, DocId, Tick, TrackId, TransitionId, model::TimelineDoc};

mod export;
mod import;
mod time;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagnosticKind {
    RoundedTime,
    UnsupportedEffect,
    UnsupportedItem,
    UnsupportedTransition,
    UnsupportedProperty,
    MediaHandlesUnavailable,
    TransitionCutReconstructed,
    MarkerScopeChanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    /// Location in the OTIO input or identifier of the exported timeline item.
    pub path: String,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub diagnostics: Vec<Diagnostic>,
    pub metadata: OtioMetadata,
}

#[derive(Debug, Default)]
pub struct ExportReport {
    pub diagnostics: Vec<Diagnostic>,
}

/// Auxiliary OTIO information keyed by the imported document's stable handles.
#[derive(Debug, Default)]
pub struct OtioMetadata {
    doc_id: Option<DocId>,
    pub timeline_name: String,
    pub global_start_time: Option<Value>,
    pub media: BTreeMap<ClipId, OtioClipMetadata>,
    pub track_kinds: BTreeMap<TrackId, String>,
    origin: Tick,
    track_ends: BTreeMap<TrackId, Tick>,
    crossfades: BTreeMap<TransitionId, Offsets>,
    fade_ins: BTreeMap<ClipId, Offsets>,
    fade_outs: BTreeMap<ClipId, Offsets>,
    marker_scopes: BTreeMap<TrackId, MarkerScope>,
}

/// Clip names and media references kept independently of host-owned payload IDs.
#[derive(Debug, Default)]
pub struct OtioClipMetadata {
    pub name: String,
    pub media_reference: Option<Value>,
    pub media_references: Option<Value>,
    pub active_media_reference_key: Option<String>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum OtioError {
    Json(serde_json::Error),
    Invalid { path: String, reason: &'static str },
    Core { path: String, error: CoreError },
}

impl fmt::Display for OtioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => error.fmt(f),
            Self::Invalid { path, reason } => write!(f, "{path}: {reason}"),
            Self::Core { path, error } => write!(f, "{path}: {error}"),
        }
    }
}

impl core::error::Error for OtioError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Core { error, .. } => Some(error),
            Self::Invalid { .. } => None,
        }
    }
}

type Result<T> = core::result::Result<T, OtioError>;

/// Imports an OTIO timeline into a new Flicks document with the host's identity.
/// Recoverable conversions and omitted features are listed in the report.
pub fn import_otio_json(json: &str, doc_id: DocId) -> Result<(TimelineDoc, ImportReport)> {
    import::timeline(
        &serde_json::from_str(json).map_err(OtioError::Json)?,
        doc_id,
    )
}

/// Exports canonical clip placements and markers as OTIO JSON.
pub fn export_otio_json(doc: &TimelineDoc) -> Result<(String, ExportReport)> {
    export::timeline(doc, None)
}

/// Exports an imported document with its auxiliary OTIO metadata. Metadata is
/// matched by document and stable item identity, so new items use canonical defaults.
pub fn export_otio_json_with_metadata(
    doc: &TimelineDoc,
    metadata: &OtioMetadata,
) -> Result<(String, ExportReport)> {
    if metadata.doc_id != Some(doc.doc_id()) {
        return Err(invalid(
            "$",
            "OTIO metadata belongs to a different document",
        ));
    }
    export::timeline(doc, Some(metadata))
}

#[derive(Clone, Copy, Debug, Default)]
struct Offsets {
    before: Tick,
    after: Tick,
}

impl Offsets {
    fn duration(self, path: &str) -> Result<Tick> {
        add(self.before, self.after, path)
    }
}

fn schema(value: &Value) -> &str {
    value["OTIO_SCHEMA"]
        .as_str()
        .and_then(|s| s.split_once('.'))
        .map_or("", |(name, _)| name)
}

fn name(value: &Value) -> &str {
    value["name"].as_str().unwrap_or_default()
}

fn extension(value: &Value) -> &Value {
    &value["metadata"]["dopesheet"]
}

fn diagnostic(
    out: &mut Vec<Diagnostic>,
    kind: DiagnosticKind,
    path: &str,
    message: impl Into<String>,
) {
    out.push(Diagnostic {
        kind,
        path: path.into(),
        message: message.into(),
    });
}

fn invalid(path: &str, reason: &'static str) -> OtioError {
    OtioError::Invalid {
        path: path.into(),
        reason,
    }
}

fn core_error(path: &str, error: CoreError) -> OtioError {
    OtioError::Core {
        path: path.into(),
        error,
    }
}

fn add(a: Tick, b: Tick, path: &str) -> Result<Tick> {
    a.checked_add(b)
        .ok_or_else(|| core_error(path, CoreError::ArithmeticOverflow))
}

fn sub(a: Tick, b: Tick, path: &str) -> Result<Tick> {
    a.checked_sub(b)
        .ok_or_else(|| core_error(path, CoreError::ArithmeticOverflow))
}

fn narrow(tick: i128, path: &str) -> Result<Tick> {
    i64::try_from(tick)
        .map(Tick)
        .map_err(|_| core_error(path, CoreError::ArithmeticOverflow))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkerScope {
    Timeline,
    Stack,
    Track(TrackId),
    Clip(ClipId),
}

const COLORS: [&str; 10] = [
    "RED", "PINK", "ORANGE", "YELLOW", "GREEN", "CYAN", "BLUE", "PURPLE", "MAGENTA", "BLACK",
];
