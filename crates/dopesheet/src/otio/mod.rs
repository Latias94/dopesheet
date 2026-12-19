//! `OpenTimelineIO` JSON interchange for committed clips, gaps, transitions, and markers.
//!
//! Use [`import_otio_json`] for canonical timeline state and a fidelity report. Pass that
//! report's metadata to [`export_otio_json_with_metadata`] to retain media references,
//! clip metadata and effects, track kinds, and the cut positions of imported dissolves.
//! Use [`import_otio_bundle`] and [`export_otio_bundle`] for nested sequences.
//!
//! For retimed clips, OTIO stores the mapped media start in `source_range.start_time`.
//! The range duration and transition offsets are in presentation time.

use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::fmt;

use serde_json::Value;

use crate::nle::SplitRecord;
use crate::{ClipId, CoreError, DocId, SubSequenceRef, Tick, TrackId, model::TimelineDoc};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct DissolveEnvelope {
    phase: crate::FadeEnvelope,
    rising_left: bool,
}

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

/// Fidelity diagnostics from importing or exporting an [`OtioBundle`].
pub type OtioReport = ExportReport;

/// A timeline and its nested OTIO sequences, with interchange metadata for each document.
#[derive(Clone, Debug)]
pub struct OtioBundle {
    pub root: TimelineDoc,
    pub children: BTreeMap<SubSequenceRef, TimelineDoc>,
    pub metadata: OtioMetadata,
}

impl dopesheet_core::SubSequenceResolver for OtioBundle {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&TimelineDoc> {
        self.children.get(&reference)
    }
}

/// Auxiliary OTIO information keyed by the imported document's stable handles.
#[derive(Clone, Debug, Default)]
pub struct OtioMetadata {
    doc_id: Option<DocId>,
    pub timeline_name: String,
    pub global_start_time: Option<Value>,
    pub media: BTreeMap<ClipId, OtioClipMetadata>,
    /// Cumulative presentation-time offset from the original unsplit clip.
    pub original_local_offsets: BTreeMap<ClipId, Tick>,
    pub track_kinds: BTreeMap<TrackId, String>,
    clip_properties: BTreeMap<ClipId, ClipProperties>,
    child_documents: BTreeMap<DocId, OtioMetadata>,
    origin: Tick,
    track_ends: BTreeMap<TrackId, Tick>,
    crossfades: BTreeMap<ClipId, BTreeMap<ClipId, Offsets>>,
    fade_ins: BTreeMap<ClipId, Offsets>,
    fade_outs: BTreeMap<ClipId, Offsets>,
    marker_scopes: BTreeMap<TrackId, MarkerScope>,
}

impl OtioMetadata {
    /// Returns the metadata for a document in the imported bundle, including its root.
    pub fn for_document(&self, doc_id: DocId) -> Option<&Self> {
        if self.doc_id == Some(doc_id) {
            Some(self)
        } else {
            self.child_documents.get(&doc_id)
        }
    }

    /// Returns mutable metadata for a document in the imported bundle, including its root.
    pub fn for_document_mut(&mut self, doc_id: DocId) -> Option<&mut Self> {
        if self.doc_id == Some(doc_id) {
            Some(self)
        } else {
            self.child_documents.get_mut(&doc_id)
        }
    }

    /// Returns the original clip or nested stack metadata object.
    pub fn clip_metadata(&self, clip: ClipId) -> Option<&Value> {
        self.clip_properties.get(&clip)?.metadata.as_ref()
    }

    /// Returns the original OTIO effects in file order, including any imported time warp.
    pub fn clip_effects(&self, clip: ClipId) -> &[Value] {
        self.clip_properties
            .get(&clip)
            .map_or(&[], |properties| properties.effects.as_slice())
    }

    /// Copies interchange metadata to the fragments after applying an NLE split.
    /// Call this on the split's document metadata. The original and new handles remain
    /// available across undo and redo, and each fragment can carry its own metadata.
    pub fn propagate_split(&mut self, record: &SplitRecord) {
        for fragment in [record.left, record.right] {
            inherit(&mut self.media, record.original, fragment);
            inherit(&mut self.clip_properties, record.original, fragment);
        }
        let offset = self
            .original_local_offsets
            .get(&record.original)
            .copied()
            .unwrap_or(Tick::ZERO);
        self.original_local_offsets
            .entry(record.left)
            .or_insert(offset);
        if let Some(right) = offset.checked_add(record.original_local_offset) {
            self.original_local_offsets
                .entry(record.right)
                .or_insert(right);
        }
        inherit(&mut self.fade_ins, record.original, record.left);
        inherit(&mut self.fade_outs, record.original, record.right);
        inherit(&mut self.crossfades, record.original, record.right);
    }

    /// Copies interchange metadata for all splits from one applied NLE plan.
    pub fn propagate_splits(&mut self, records: &[SplitRecord]) {
        for record in records {
            self.propagate_split(record);
        }
    }
}

fn inherit<T: Clone>(entries: &mut BTreeMap<ClipId, T>, original: ClipId, fragment: ClipId) {
    if original != fragment
        && let Some(entry) = entries.get(&original).cloned()
    {
        entries.entry(fragment).or_insert(entry);
    }
}

/// Clip names and media references kept independently of host-owned payload IDs.
#[derive(Clone, Debug, Default)]
pub struct OtioClipMetadata {
    pub name: String,
    pub media_reference: Option<Value>,
    pub media_references: Option<Value>,
    pub active_media_reference_key: Option<String>,
}

#[derive(Clone, Debug)]
struct ClipProperties {
    metadata: Option<Value>,
    effects: Vec<Value>,
    warp_index: Option<usize>,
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
    export::timeline(doc, None, None)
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
    export::timeline(doc, Some(metadata), None)
}

/// Imports an OTIO timeline and its nested stacks, assigning fresh document identities.
/// The root is at depth zero and nesting is limited to 16 child edges.
pub fn import_otio_bundle(json: &str) -> Result<(OtioBundle, OtioReport)> {
    import::bundle(&serde_json::from_str(json).map_err(OtioError::Json)?)
}

/// Exports the root timeline and recursively embeds resolved child sequences as OTIO stacks.
/// A cycle or nesting deeper than 16 child edges is an error.
pub fn export_otio_bundle(bundle: &OtioBundle) -> Result<(String, OtioReport)> {
    if bundle
        .metadata
        .doc_id
        .is_some_and(|id| id != bundle.root.doc_id())
    {
        return Err(invalid(
            "$",
            "OTIO metadata belongs to a different document",
        ));
    }
    export::timeline(&bundle.root, Some(&bundle.metadata), Some(bundle))
}

const MAX_SUBSEQUENCE_DEPTH: usize = 16;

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
