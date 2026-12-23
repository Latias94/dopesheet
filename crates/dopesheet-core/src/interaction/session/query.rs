//! Borrowed queries share the exact row index used for projection and hit testing.
use super::{Caps, PaneRows, Result, TimelineDoc, TimelineSession, TrackId, editable};
use crate::view::{RowAxis, RowMetrics};
use core::cell::Ref;

/// A consistent view of the expanded rows and the underlying document hierarchy.
#[derive(Debug)]
pub struct PaneQuery<'a> {
    rows: Ref<'a, PaneRows>,
    doc: &'a TimelineDoc,
    axis: RowAxis<'static>,
}

impl PaneQuery<'_> {
    pub fn row_axis(&self) -> RowAxis<'_> {
        self.rows.expanded.bind(self.axis)
    }
    pub fn row_count(&self) -> usize {
        self.rows.expanded.rows().len()
    }

    pub fn row_metrics(&self) -> RowMetrics {
        self.row_axis().metrics(self.row_count())
    }

    pub fn track_at_row(&self, row_index: usize) -> Option<TrackId> {
        self.rows.expanded.rows().get(row_index).copied()
    }

    pub fn row_of_track(&self, track: TrackId) -> Option<usize> {
        self.rows.expanded.row_of_track(track)
    }

    pub fn row_at_canvas_y(&self, canvas_y_px: f32) -> Option<usize> {
        self.row_axis()
            .row_at_canvas_y(canvas_y_px, self.row_count())
    }

    pub fn visible_row_range(&self) -> core::ops::Range<usize> {
        self.row_axis().visible_range(self.row_count())
    }

    pub fn row_content_bounds(&self, row_index: usize) -> Option<(f64, f64)> {
        (row_index < self.row_count()).then(|| self.row_axis().content_bounds(row_index))
    }

    pub fn row_screen_bounds(&self, row_index: usize) -> Option<(f64, f64)> {
        (row_index < self.row_count()).then(|| self.row_axis().screen_bounds(row_index))
    }

    pub fn row_depth(&self, track: TrackId) -> Option<usize> {
        Some(self.rows.topology.get(track)?.depth)
    }

    pub fn parent_of(&self, track: TrackId) -> Option<TrackId> {
        self.doc.track(track)?.parent()
    }

    /// Includes the track itself and all descendants, even when collapsed.
    pub fn subtree_len(&self, track: TrackId) -> Option<usize> {
        let topology = &self.rows.topology;
        let index = topology.index_of(track)?;
        Some(topology.nodes()[index].subtree_end - index)
    }

    pub fn is_effectively_locked(&self, track: TrackId) -> bool {
        self.rows
            .topology
            .get(track)
            .is_some_and(|node| node.effective_locked)
    }

    /// Whether the track has an expanded, filtered row, including rows outside the scroll window.
    pub fn is_visible(&self, track: TrackId) -> bool {
        self.row_of_track(track).is_some()
    }
}

impl TimelineSession {
    pub fn pane_query<'a>(&'a self, doc: &'a TimelineDoc) -> Result<PaneQuery<'a>> {
        self.check_document(doc)?;
        let axis = self.viewport.row_axis()?;
        Ok(PaneQuery {
            rows: self.indexed_rows(doc)?,
            doc,
            axis,
        })
    }

    /// Selected keys take precedence over explicitly selected tracks, newest first.
    pub fn primary_editable_curve(&self, doc: &TimelineDoc) -> Option<TrackId> {
        if !self.capabilities.contains(Caps::KEY_EDIT) || self.check_document(doc).is_err() {
            return None;
        }
        self.selection
            .keys
            .iter()
            .rev()
            .find_map(|&(track, key)| {
                doc.curve_track(track).ok()?.dense_index(key)?;
                editable(doc, track).then_some(track)
            })
            .or_else(|| {
                self.selection
                    .tracks
                    .iter()
                    .rev()
                    .copied()
                    .find(|&track| doc.curve_track(track).is_ok() && editable(doc, track))
            })
    }
}
