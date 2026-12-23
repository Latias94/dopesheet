//! Optional owned labels for renderers that release the document before drawing.
use super::{TimelineViewSnapshot, UpdatedLayers};
use crate::model::TimelineDoc;
use alloc::vec::Vec;
use core::ops::Range;

/// UTF-8 strings indexed in the same order as the visible primitive arrays.
#[derive(Clone, Debug, Default)]
pub struct SnapshotTextPool {
    bytes: Vec<u8>,
    row_names: Vec<Range<usize>>,
    clip_labels: Vec<Range<usize>>,
    marker_labels: Vec<Range<usize>>,
}
impl SnapshotTextPool {
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.row_names.clear();
        self.clip_labels.clear();
        self.marker_labels.clear();
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    /// Replace all labels. Missing document entries retain an empty label at their index.
    pub fn pack(&mut self, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        self.clear();
        let name = |id| {
            doc.track(id)
                .map_or("", |entry| entry.properties().name.as_str())
        };
        let mut append = |s: &str| {
            let start = self.bytes.len();
            self.bytes.extend_from_slice(s.as_bytes());
            start..self.bytes.len()
        };
        self.row_names.extend(
            snapshot
                .visible_rows
                .iter()
                .map(|row| append(name(row.track_id))),
        );
        self.clip_labels.extend(
            snapshot
                .clips
                .iter()
                .map(|clip| append(name(clip.track_id))),
        );
        self.marker_labels.extend(
            snapshot
                .markers
                .iter()
                .map(|m| append(doc.marker(m.marker_id).map_or("", |m| m.label.as_str()))),
        );
    }
    pub fn pack_layers(
        &mut self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        layers: UpdatedLayers,
    ) {
        if layers.rows || layers.geometry {
            self.pack(doc, snapshot);
        }
    }
    fn label(&self, range: &Range<usize>) -> Option<&str> {
        core::str::from_utf8(self.bytes.get(range.clone())?).ok()
    }
    pub fn row_name(&self, visible_row_index: usize) -> Option<&str> {
        self.label(self.row_names.get(visible_row_index)?)
    }
    pub fn clip_label(&self, visible_clip_index: usize) -> Option<&str> {
        self.label(self.clip_labels.get(visible_clip_index)?)
    }
    pub fn marker_label(&self, visible_marker_index: usize) -> Option<&str> {
        self.label(self.marker_labels.get(visible_marker_index)?)
    }
}
