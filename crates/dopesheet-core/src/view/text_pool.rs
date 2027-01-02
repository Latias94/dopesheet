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
    /// Appends a UTF-8 slice into the retained byte buffer and returns its `(start, end)` byte range.
    pub fn push_str(&mut self, s: &str) -> (u32, u32) {
        let start = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        self.bytes.extend_from_slice(s.as_bytes());
        let end = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        (start, end)
    }
    /// Formats a decimal `u64` directly into the retained byte buffer without heap allocation.
    pub fn push_u64(&mut self, mut value: u64) -> (u32, u32) {
        let mut buf = [0u8; 20];
        let mut pos = buf.len();
        loop {
            pos -= 1;
            buf[pos] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        let start = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        self.bytes.extend_from_slice(&buf[pos..]);
        let end = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        (start, end)
    }
    /// Resolves a `(start, end)` UTF-8 byte range previously returned by [`Self::push_str`] or [`Self::push_u64`].
    pub fn slice(&self, range: (u32, u32)) -> Option<&str> {
        let start = range.0 as usize;
        let end = range.1 as usize;
        core::str::from_utf8(self.bytes.get(start..end)?).ok()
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
