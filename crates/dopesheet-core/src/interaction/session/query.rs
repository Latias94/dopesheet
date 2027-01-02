//! Borrowed queries share the exact row index used for projection and hit testing.
use super::{Caps, PaneRows, Result, TimelineDoc, TimelineSession, TrackId, editable};
use crate::view::{RowAxis, RowMetrics, ScrollAlignment, StickyRowLayout};
use core::cell::Ref;

/// A consistent view of the expanded rows and the underlying document hierarchy.
#[derive(Debug)]
pub struct PaneQuery<'a> {
    rows: Ref<'a, PaneRows>,
    sticky: Ref<'a, StickyRowLayout>,
    doc: &'a TimelineDoc,
    axis: RowAxis<'static>,
}

impl PaneQuery<'_> {
    pub fn row_axis(&self) -> RowAxis<'_> {
        self.rows.expanded.bind(self.axis)
    }

    pub fn sticky_layout(&self) -> &StickyRowLayout {
        &self.sticky
    }

    pub fn row_count(&self) -> usize {
        self.rows.expanded.rows().len()
    }

    pub fn row_metrics(&self) -> RowMetrics {
        let axis = self.row_axis();
        let total = self.row_count();
        self.sticky.metrics(total, axis.content_y(total))
    }

    pub fn track_at_row(&self, row_index: usize) -> Option<TrackId> {
        self.rows.expanded.rows().get(row_index).copied()
    }

    pub fn row_of_track(&self, track: TrackId) -> Option<usize> {
        self.rows.expanded.row_of_track(track)
    }

    pub fn row_at_canvas_y(&self, canvas_y_px: f32) -> Option<usize> {
        self.sticky
            .row_at_canvas_y(self.row_axis(), self.row_count(), canvas_y_px)
            .map(|(i, _)| i)
    }

    pub fn visible_row_range(&self) -> core::ops::Range<usize> {
        self.sticky
            .scrollable_visible_index_range(self.row_axis(), self.row_count())
    }

    pub fn row_content_bounds(&self, row_index: usize) -> Option<(f64, f64)> {
        (row_index < self.row_count()).then(|| self.row_axis().content_bounds(row_index))
    }

    pub fn row_screen_bounds(&self, row_index: usize) -> Option<(f64, f64)> {
        (row_index < self.row_count()).then(|| {
            self.sticky
                .screen_bounds_for_row(self.row_axis(), row_index)
        })
    }

    pub(super) fn scroll_y_for_row(&self, row_index: usize, alignment: ScrollAlignment) -> f32 {
        self.sticky
            .scroll_y_for_row(self.row_axis(), row_index, self.row_count(), alignment)
    }

    pub(super) fn anchor(&self, y: f32) -> (usize, f64) {
        self.sticky.anchor(self.row_axis(), self.row_count(), y)
    }

    pub(super) fn scroll_for_anchor(&self, anchor: (usize, f64), y: f32) -> f32 {
        self.sticky.scroll_for_anchor(self.row_axis(), anchor, y)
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
        let rows = self.indexed_rows(doc)?;
        let key = (
            self.rows_gen.get(),
            axis.pane_top_px().to_bits(),
            axis.pane_bottom_px().to_bits(),
            axis.scroll_y_px().to_bits(),
            self.pinned_rows.version,
        );
        if self.sticky_rows.borrow().session_key != Some(key) {
            let mut sticky = self.sticky_rows.try_borrow_mut().map_err(|_| {
                crate::CoreError::EditRejected("sticky row layout in use by another query")
            })?;
            sticky.prepare_indexed(&rows.expanded, rows.expanded.bind(axis), &self.pinned_rows);
            sticky.session_key = Some(key);
        }
        Ok(PaneQuery {
            rows,
            sticky: self.sticky_rows.borrow(),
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
