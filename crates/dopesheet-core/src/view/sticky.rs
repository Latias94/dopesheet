//! Sticky top-row track pinning layout (`StickyRowLayout` SSOT).
//!
//! Partitions the filtered, expanded track tree into two non-overlapping vertical regions inside
//! the `DopeSheet` / Outliner pane `[pane_top, pane_bottom)`:
//!
//! 1. **Sticky pinned region** `[pane_top, pane_top + pinned_rows_height_px)`: tracks listed in
//!    `pinned_rows` (in caller order, deduplicated, skipping deleted/hidden/collapsed/filtered
//!    tracks), completely invariant to `scroll_y`.
//! 2. **Compact scrollable region** `[pane_top + pinned_rows_height_px, pane_bottom)`: all
//!    remaining unpinned tracks flowing contiguously without vertical holes, offset by `scroll_y`
//!    and clipped strictly below the sticky header so scrolled rows never overlap pinned rows.

use alloc::vec::Vec;
use core::ops::Range;

use crate::id::TrackId;

use super::snapshot::finite_pixel;
use super::{ExpandedRowIndex, RowAxis, RowMetrics};

/// Resolved layout geometry for one visible/valid sticky pinned row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinnedRowSlot {
    pub track_id: TrackId,
    /// Zero-based index in the filtered, expanded track tree.
    pub expanded_index: usize,
    /// Tree depth (used by uncached streaming projection).
    pub(super) depth: usize,
    /// Top offset relative to `pane_top` in logical pixels (invariant to `scroll_y`).
    pub top_offset_px: f64,
    pub height_px: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SortedPinnedRow {
    expanded_index: usize,
    /// Cumulative height of all valid pinned rows with `expanded_index <= self.expanded_index`.
    cum_removed_px: f64,
}

/// Reusable, zero-allocation (after warmup) sticky-row layout SSOT for a `DopeSheet` / Outliner pane.
#[derive(Clone, Debug, Default)]
pub struct StickyRowLayout {
    pane_top: f64,
    pane_bottom: f64,
    scroll_y: f64,
    raw_pinned_height: f64,
    pinned_height: f64,
    visible_pinned_count: usize,
    pinned_order: Vec<PinnedRowSlot>,
    pinned_sorted: Vec<SortedPinnedRow>,
}

impl StickyRowLayout {
    /// Clears cached layout state while retaining all `Vec` capacities for steady-state reuse.
    pub fn clear(&mut self) {
        self.pane_top = 0.0;
        self.pane_bottom = 0.0;
        self.scroll_y = 0.0;
        self.raw_pinned_height = 0.0;
        self.pinned_height = 0.0;
        self.visible_pinned_count = 0;
        self.pinned_order.clear();
        self.pinned_sorted.clear();
    }

    fn reset_frame(&mut self, pane_top: f64, pane_bottom: f64, scroll_y: f64) {
        self.pane_top = pane_top;
        self.pane_bottom = pane_bottom.max(pane_top);
        self.scroll_y = scroll_y;
        self.raw_pinned_height = 0.0;
        self.pinned_height = 0.0;
        self.visible_pinned_count = 0;
        self.pinned_order.clear();
        self.pinned_sorted.clear();
    }

    fn finalize_sorted(&mut self) {
        let pane_h = (self.pane_bottom - self.pane_top).max(0.0);
        let mut offset = 0.0_f64;
        self.visible_pinned_count = 0;
        self.pinned_sorted.clear();
        for slot in &mut self.pinned_order {
            slot.top_offset_px = offset;
            if pane_h > 0.0 && offset < pane_h {
                self.visible_pinned_count += 1;
            }
            self.pinned_sorted.push(SortedPinnedRow {
                expanded_index: slot.expanded_index,
                cum_removed_px: slot.height_px,
            });
            offset += slot.height_px;
        }
        self.raw_pinned_height = offset;
        self.pinned_height = offset.min(pane_h);
        self.pinned_sorted
            .sort_unstable_by_key(|p| p.expanded_index);
        let mut cum = 0.0_f64;
        for entry in &mut self.pinned_sorted {
            cum += entry.cum_removed_px;
            entry.cum_removed_px = cum;
        }
    }

    /// Computes sticky & compact-scrollable geometry from an indexed [`ExpandedRowIndex`] and its
    /// bound [`RowAxis`] with `0 B` allocation once capacity is warmed.
    pub fn prepare_indexed(
        &mut self,
        expanded: &ExpandedRowIndex,
        row_axis: RowAxis<'_>,
        pinned_rows: &[TrackId],
    ) {
        self.reset_frame(
            row_axis.pane_top_px(),
            row_axis.pane_bottom_px(),
            row_axis.scroll_y_px(),
        );
        if pinned_rows.is_empty() {
            return;
        }
        for &track_id in pinned_rows {
            let Some(expanded_index) = expanded.row_of_track(track_id) else {
                continue;
            };
            if self
                .pinned_order
                .iter()
                .any(|slot| slot.expanded_index == expanded_index)
            {
                continue;
            }
            let (orig_top, orig_bottom) = row_axis.content_bounds(expanded_index);
            let height_px = (orig_bottom - orig_top).max(0.0);
            self.pinned_order.push(PinnedRowSlot {
                track_id,
                expanded_index,
                depth: 0,
                top_offset_px: 0.0,
                height_px,
            });
        }
        if !self.pinned_order.is_empty() {
            self.finalize_sorted();
        }
    }

    /// Streaming counterpart for uncached [`super::project_track_rows`] calls, guaranteeing identical
    /// ordering, deduplication, height clamping, and metrics as [`Self::prepare_indexed`].
    pub(super) fn prepare_streamed(
        &mut self,
        row_axis: RowAxis<'_>,
        pinned_rows: &[TrackId],
        mut entries: impl Iterator<Item = (usize, TrackId, usize, f64)>,
    ) -> (usize, f64) {
        self.reset_frame(
            row_axis.pane_top_px(),
            row_axis.pane_bottom_px(),
            row_axis.scroll_y_px(),
        );
        let mut total_rows = 0_usize;
        let mut total_extent = 0.0_f64;
        if pinned_rows.is_empty() {
            for (_, _, _, h) in entries {
                total_rows += 1;
                total_extent += h;
            }
            return (total_rows, total_extent);
        }
        // Temporarily store caller pin position in `top_offset_px` as an integer f64 key so we
        // can sort back into exact `pinned_rows` order without an auxiliary allocation.
        for (expanded_index, track_id, depth, height_px) in &mut entries {
            total_rows += 1;
            total_extent += height_px;
            if let Some(pin_pos) = pinned_rows.iter().position(|&id| id == track_id)
                && !self
                    .pinned_order
                    .iter()
                    .any(|slot| slot.expanded_index == expanded_index)
            {
                self.pinned_order.push(PinnedRowSlot {
                    track_id,
                    expanded_index,
                    depth,
                    top_offset_px: pin_pos as f64,
                    height_px: height_px.max(0.0),
                });
            }
        }
        if !self.pinned_order.is_empty() {
            self.pinned_order
                .sort_unstable_by_key(|slot| slot.top_offset_px as usize);
            self.finalize_sorted();
        }
        (total_rows, total_extent)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pinned_order.is_empty()
    }

    #[inline]
    pub const fn pane_top_px(&self) -> f64 {
        self.pane_top
    }

    #[inline]
    pub const fn pane_bottom_px(&self) -> f64 {
        self.pane_bottom
    }

    /// Logical pixel height occupied by currently visible sticky pinned rows (`0.0` when none
    /// are visible), clamped to the pane height.
    #[inline]
    pub fn pinned_rows_height_px(&self) -> f32 {
        finite_pixel(self.pinned_height)
    }

    /// Top canvas-local Y boundary where the scrollable row body begins.
    #[inline]
    pub fn scrollable_pane_top_px(&self) -> f64 {
        (self.pane_top + self.pinned_height).min(self.pane_bottom)
    }

    /// Remaining vertical height available to the scrollable row body.
    #[inline]
    pub fn scrollable_pane_height_px(&self) -> f64 {
        (self.pane_bottom - self.scrollable_pane_top_px()).max(0.0)
    }

    /// Sticky pinned rows intersecting `[pane_top, pane_bottom)`, in `pinned_rows` order.
    #[inline]
    pub fn visible_pinned(&self) -> &[PinnedRowSlot] {
        &self.pinned_order[..self.visible_pinned_count]
    }

    /// Number of visible sticky pinned rows at the front of `TimelineViewSnapshot::visible_rows`.
    #[inline]
    pub const fn visible_pinned_count(&self) -> usize {
        self.visible_pinned_count
    }

    /// Returns `true` when `expanded_index` belongs to the sticky pinned set.
    #[inline]
    pub fn is_pinned_index(&self, expanded_index: usize) -> bool {
        self.pinned_sorted
            .binary_search_by_key(&expanded_index, |p| p.expanded_index)
            .is_ok()
    }

    /// Looks up the sticky slot for `expanded_index`, if pinned.
    #[inline]
    pub fn pinned_slot_for_index(&self, expanded_index: usize) -> Option<PinnedRowSlot> {
        if !self.is_pinned_index(expanded_index) {
            return None;
        }
        self.pinned_order
            .iter()
            .copied()
            .find(|slot| slot.expanded_index == expanded_index)
    }

    /// Canvas-local vertical bounds `(top, bottom)` of a pinned row slot (invariant to `scroll_y`).
    #[inline]
    pub fn pinned_screen_bounds(&self, slot: PinnedRowSlot) -> (f64, f64) {
        let top = self.pane_top + slot.top_offset_px;
        (top, top + slot.height_px)
    }

    /// Cumulative height of all valid pinned rows whose expanded index is strictly less than `expanded_index`.
    #[inline]
    pub fn removed_height_before(&self, expanded_index: usize) -> f64 {
        if self.pinned_sorted.is_empty() {
            return 0.0;
        }
        let before = self
            .pinned_sorted
            .partition_point(|p| p.expanded_index < expanded_index);
        if before == 0 {
            0.0
        } else {
            self.pinned_sorted[before - 1].cum_removed_px
        }
    }

    /// Monotonically non-decreasing compact scrollable content coordinate `S(expanded_index)`.
    #[inline]
    pub fn scrollable_content_y(&self, row_axis: RowAxis<'_>, expanded_index: usize) -> f64 {
        (row_axis.content_y(expanded_index) - self.removed_height_before(expanded_index)).max(0.0)
    }

    /// Compact scrollable content interval `(top, bottom)` for an unpinned row.
    #[inline]
    pub fn scrollable_content_bounds(
        &self,
        row_axis: RowAxis<'_>,
        expanded_index: usize,
    ) -> (f64, f64) {
        let (orig_top, orig_bottom) = row_axis.content_bounds(expanded_index);
        let removed = self.removed_height_before(expanded_index);
        let top = (orig_top - removed).max(0.0);
        let bottom = (orig_bottom - removed).max(top);
        (top, bottom)
    }

    /// Canvas-local vertical bounds `(top, bottom)` for an unpinned row in the scrollable body.
    #[inline]
    pub fn scrollable_screen_bounds(
        &self,
        row_axis: RowAxis<'_>,
        expanded_index: usize,
    ) -> (f64, f64) {
        let (top, bottom) = self.scrollable_content_bounds(row_axis, expanded_index);
        let origin = self.scrollable_pane_top_px();
        (
            origin + top - self.scroll_y,
            origin + bottom - self.scroll_y,
        )
    }

    /// Canvas-local vertical bounds `(top, bottom)` for any row (pinned or scrollable).
    #[inline]
    pub fn screen_bounds_for_row(
        &self,
        row_axis: RowAxis<'_>,
        expanded_index: usize,
    ) -> (f64, f64) {
        if let Some(slot) = self.pinned_slot_for_index(expanded_index) {
            self.pinned_screen_bounds(slot)
        } else {
            self.scrollable_screen_bounds(row_axis, expanded_index)
        }
    }

    /// Exact index span in `0..total_rows` covering all unpinned rows intersecting
    /// `[scrollable_pane_top_px(), pane_bottom_px())`. Callers skip pinned indices inside the range.
    pub fn scrollable_visible_index_range(
        &self,
        row_axis: RowAxis<'_>,
        total_rows: usize,
    ) -> Range<usize> {
        if self.pinned_sorted.is_empty() {
            return row_axis.visible_range(total_rows);
        }
        let scroll_top = self.scrollable_pane_top_px();
        if total_rows == 0 || scroll_top >= self.pane_bottom {
            return 0..0;
        }
        let mut lo = 0_usize;
        let mut hi = total_rows;
        while lo < hi {
            let mid = lo.midpoint(hi);
            let end_y = scroll_top + self.scrollable_content_y(row_axis, mid + 1) - self.scroll_y;
            if end_y <= scroll_top {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let start = lo;
        let mut end_lo = start;
        let mut end_hi = total_rows;
        while end_lo < end_hi {
            let mid = end_lo.midpoint(end_hi);
            let top_y = scroll_top + self.scrollable_content_y(row_axis, mid) - self.scroll_y;
            if top_y < self.pane_bottom {
                end_lo = mid + 1;
            } else {
                end_hi = mid;
            }
        }
        start..end_lo
    }

    /// Resolves canvas-local `canvas_y_px` inside `[pane_top, pane_bottom)` to
    /// `(expanded_index, is_pinned)`.
    pub fn row_at_canvas_y(
        &self,
        row_axis: RowAxis<'_>,
        total_rows: usize,
        canvas_y_px: f32,
    ) -> Option<(usize, bool)> {
        if total_rows == 0 || !canvas_y_px.is_finite() {
            return None;
        }
        let y = f64::from(canvas_y_px);
        if y < self.pane_top || y >= self.pane_bottom {
            return None;
        }
        if self.pinned_sorted.is_empty() {
            return row_axis
                .row_at_canvas_y(canvas_y_px, total_rows)
                .map(|i| (i, false));
        }
        let scroll_top = self.scrollable_pane_top_px();
        if y < scroll_top {
            for &slot in self.visible_pinned() {
                let (top, bottom) = self.pinned_screen_bounds(slot);
                if y >= top && y < bottom {
                    return Some((slot.expanded_index, true));
                }
            }
            return None;
        }
        let mut lo = 0_usize;
        let mut hi = total_rows;
        while lo < hi {
            let mid = lo.midpoint(hi);
            let end_y = scroll_top + self.scrollable_content_y(row_axis, mid + 1) - self.scroll_y;
            if end_y <= y {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        while lo < total_rows && self.is_pinned_index(lo) {
            lo += 1;
        }
        if lo < total_rows {
            let (top, bottom) = self.scrollable_screen_bounds(row_axis, lo);
            if y >= top && y < bottom {
                return Some((lo, false));
            }
        }
        None
    }

    /// Computes [`RowMetrics`] accounting for the pinned header and compact scrollable body.
    pub fn metrics(&self, total_rows: usize, total_content_height: f64) -> RowMetrics {
        let content = total_content_height.min(f64::from(f32::MAX));
        let scrollable_content = (total_content_height - self.raw_pinned_height).max(0.0);
        let max_scroll = (scrollable_content - self.scrollable_pane_height_px())
            .max(0.0)
            .min(f64::from(f32::MAX));
        RowMetrics {
            total_rows,
            content_height_px: content as f32,
            max_scroll_y_px: max_scroll as f32,
        }
    }

    /// Advances a sorted pinned cursor to check whether `expanded_index` is pinned and return
    /// cumulative height removed strictly before `expanded_index` in amortized `O(1)` time.
    #[inline]
    pub(super) fn advance_pinned_cursor(
        &self,
        cursor: &mut usize,
        expanded_index: usize,
    ) -> (bool, f64) {
        while let Some(entry) = self.pinned_sorted.get(*cursor) {
            if entry.expanded_index < expanded_index {
                *cursor += 1;
            } else {
                break;
            }
        }
        let removed_before = if *cursor == 0 {
            0.0
        } else {
            self.pinned_sorted[*cursor - 1].cum_removed_px
        };
        let is_pinned = self
            .pinned_sorted
            .get(*cursor)
            .is_some_and(|entry| entry.expanded_index == expanded_index);
        if is_pinned {
            *cursor += 1;
        }
        (is_pinned, removed_before)
    }
}

#[cfg(test)]
mod tests {
    use alloc::{string::String, vec, vec::Vec};

    use crate::curve::{Interpolation, KeyTangent};
    use crate::id::{DocId, PayloadId, SessionId, TrackId};
    use crate::interaction::TimelineSession;
    use crate::model::{
        Clip, ClipTrack, CurveKey, CurveTrack, DiscreteKind, DiscreteTrack, KeyframeType, Marker,
        MarkerTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties, preview::ReadView,
    };
    use crate::time::{
        FLICKS_PER_SECOND, FrameRate, Tick, TickRange, TickReal,
        ruler::{RulerLabel, RulerMode},
    };
    use crate::transaction::{EditDelta, EditOp, EditOutcome, apply_delta};
    use crate::view::{
        HoverTarget, RazorPreview, RetimeCageBounds, RowAxis, RowHeightPolicy, RowLayoutConfig,
        TimelineViewSnapshot, TrackFilter, TrackKindHeights, ViewMode, ViewOverlayInput,
        Viewport2D, YAxisMode, build_view_snapshot, project_track_rows, update_view_snapshot,
        update_view_snapshot_detailed, update_view_snapshot_with_changes,
    };

    fn sec(n: i64) -> Tick {
        Tick(n * FLICKS_PER_SECOND)
    }

    fn linear_tangent() -> KeyTangent {
        KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        }
    }

    fn add_named_curve(
        doc: &mut TimelineDoc,
        parent: Option<TrackId>,
        name: &str,
        ticks: &[i64],
    ) -> (TrackId, Vec<crate::id::KeyId>) {
        let mut curve = CurveTrack::default();
        let mut keys = Vec::new();
        for (i, &s) in ticks.iter().enumerate() {
            let k = curve
                .insert_key(CurveKey::new(sec(s), i as f64, linear_tangent()))
                .unwrap();
            keys.push(k);
        }
        let track = doc.add_track(parent, TrackKind::Curve(curve)).unwrap();
        doc.set_track_properties(
            track,
            TrackProperties {
                name: String::from(name),
                ..TrackProperties::default()
            },
        )
        .unwrap();
        (track, keys)
    }

    #[test]
    fn dual_ruler_modes_effective_height_pane_ranges_and_zero_alloc_steady_state() {
        let mut doc = TimelineDoc::new(DocId(1001));
        let (curve_track, _) = add_named_curve(&mut doc, None, "Cam X", &[0, 1, 2]);
        let clip_track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let clip_id = doc
            .add_clip(
                clip_track,
                Clip::new(
                    TickRange::try_new(sec(0), sec(2)).unwrap(),
                    Tick::ZERO,
                    FrameRate::default(),
                    PayloadId(1),
                )
                .unwrap(),
            )
            .unwrap();
        let marker_track = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.add_marker(
            marker_track,
            Marker::new(
                TickRange::try_new(sec(1), sec(2)).unwrap(),
                PayloadId(2),
                String::from("Cue"),
            ),
        )
        .unwrap();

        let mut vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 4) as f64,
            canvas_px: (800.0, 400.0),
            ruler_mode: RulerMode::Frames,
            secondary_ruler_mode: None,
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        let base_ruler = vp.layout.ruler_height_px;
        assert_eq!(vp.secondary_ruler_height_px(), 0.0);
        assert_eq!(vp.effective_ruler_height_px(), base_ruler);
        assert_eq!(vp.pane_y_ranges().dopesheet, Some((base_ruler, 400.0)));
        assert_eq!(
            RowAxis::from_viewport(&vp).unwrap().pane_top_px(),
            f64::from(base_ruler)
        );

        // Enable secondary ruler (Frames + Seconds): effective height grows by SECONDARY_RULER_HEIGHT_PX.
        let mut session = TimelineSession::new(SessionId(1001), vp);
        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.secondary_ruler_ticks.len(), 0);
        assert!((snap.visible_rows[0].row_y_px - base_ruler).abs() < 1e-4);

        let dual_top = base_ruler + Viewport2D::SECONDARY_RULER_HEIGHT_PX;
        session.viewport.secondary_ruler_mode = Some(RulerMode::Seconds);
        assert_eq!(session.viewport.effective_ruler_height_px(), dual_top);
        assert_eq!(
            session.viewport.pane_y_ranges().dopesheet,
            Some((dual_top, 400.0))
        );
        assert_eq!(
            RowAxis::from_viewport(&session.viewport)
                .unwrap()
                .pane_top_px(),
            f64::from(dual_top)
        );
        let update = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert!(update.layers.ruler);
        assert!(update.layers.rows);
        assert!(update.layers.geometry);
        assert_ne!(snap.ruler_ticks.len(), 0);
        assert!(
            snap.ruler_ticks
                .iter()
                .all(|t| matches!(t.label, RulerLabel::Frames(_)))
        );
        assert_ne!(snap.secondary_ruler_ticks.len(), 0);
        assert!(
            snap.secondary_ruler_ticks
                .iter()
                .all(|t| matches!(t.label, RulerLabel::Seconds { .. }))
        );
        assert!((snap.visible_rows[0].row_y_px - dual_top).abs() < 1e-4);
        assert!(
            (snap.dopesheet_keys[0].row_y_px - (dual_top + vp.layout.row_height_px * 0.5)).abs()
                < 1e-4
        );
        assert!((snap.clips[0].row_y - (dual_top + vp.layout.row_height_px)).abs() < 1e-4);
        assert_eq!(snap.clips[0].clip_id, clip_id);
        assert!((snap.markers[0].row_y - (dual_top + vp.layout.row_height_px * 2.0)).abs() < 1e-4);

        // Razor guide y_top tracks effective_ruler_height_px() when dual ruler is active.
        let mut razor_snap = TimelineViewSnapshot::default();
        let razor_overlay = ViewOverlayInput {
            razor_preview: Some(RazorPreview {
                tick: sec(1),
                all_tracks: true,
                track_id: None,
                clip_id: None,
                allowed: true,
            }),
            ..ViewOverlayInput::default()
        };
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &session.viewport,
            &razor_overlay,
            &mut razor_snap,
        )
        .unwrap();
        assert!((razor_snap.interaction.razor_guide.unwrap().y_top - dual_top).abs() < 1e-4);

        // GraphEditor & Split modes also respect effective_ruler_height_px().
        let mut graph_vp = session.viewport;
        graph_vp.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        };
        assert_eq!(graph_vp.pane_y_ranges().graph, Some((dual_top, 400.0)));
        assert_eq!(
            RowAxis::from_viewport(&graph_vp).unwrap().pane_top_px(),
            f64::from(dual_top)
        );
        let mut split_vp = session.viewport;
        split_vp.mode = ViewMode::Split {
            split_ratio: 0.5,
            y_mode: YAxisMode::Raw,
        };
        let split_mid = dual_top + (400.0 - dual_top) * 0.5;
        assert_eq!(
            split_vp.pane_y_ranges().dopesheet,
            Some((dual_top, split_mid))
        );
        assert_eq!(split_vp.pane_y_ranges().graph, Some((split_mid, 400.0)));

        // set_layout_anchored honors effective_ruler_height_px() when dual ruler is active.
        let mut anchored = session.viewport;
        anchored.scroll_y_px = 48.0;
        anchored
            .set_layout_anchored(
                RowLayoutConfig {
                    row_height_px: 48.0,
                    ..anchored.layout
                },
                dual_top,
            )
            .unwrap();
        assert!((anchored.scroll_y_px - 96.0).abs() < 1e-3);

        // Switching Beats + Timecode (Some -> Some) updates only ruler layer, not rows/geometry.
        session.viewport.ruler_mode = RulerMode::Musical;
        session.viewport.secondary_ruler_mode = Some(RulerMode::Smpte { drop_frame: false });
        let update_beats = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert!(update_beats.layers.ruler);
        assert!(!update_beats.layers.rows);
        assert!(!update_beats.layers.geometry);
        assert!(
            snap.ruler_ticks
                .iter()
                .all(|t| matches!(t.label, RulerLabel::Musical { .. }))
        );
        assert!(
            snap.secondary_ruler_ticks
                .iter()
                .all(|t| matches!(t.label, RulerLabel::Smpte(_)))
        );

        // Warm all modes and assert 0 B steady-state allocation for panning and toggling secondary ruler!
        session.viewport.secondary_ruler_mode = None;
        let update_off = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert!(update_off.layers.ruler && update_off.layers.rows && update_off.layers.geometry);
        assert_eq!(snap.secondary_ruler_ticks.len(), 0);
        assert!((snap.visible_rows[0].row_y_px - base_ruler).abs() < 1e-4);

        session.viewport.secondary_ruler_mode = Some(RulerMode::Seconds);
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        let allocs = allocation_counter::measure(|| {
            // Switch mode Some -> Some.
            session.viewport.secondary_ruler_mode = Some(RulerMode::Frames);
            let u1 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u1.layers.ruler && !u1.layers.rows && !u1.layers.geometry);
            assert_ne!(snap.secondary_ruler_ticks.len(), 0);

            // Pan horizontally with dual ruler active.
            session.viewport.time_min = TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2));
            let u2 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u2.layers.ruler && !u2.layers.rows);

            // Toggle off and back on at 0 B.
            session.viewport.secondary_ruler_mode = None;
            let u3 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u3.layers.ruler && u3.layers.rows && u3.layers.geometry);
            assert_eq!(snap.secondary_ruler_ticks.len(), 0);

            session.viewport.secondary_ruler_mode = Some(RulerMode::Seconds);
            let u4 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u4.layers.ruler && u4.layers.rows && u4.layers.geometry);
            assert_ne!(snap.secondary_ruler_ticks.len(), 0);
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));

        // Standalone build_view_snapshot also allocates 0 B in steady state with dual ruler.
        vp.secondary_ruler_mode = Some(RulerMode::Frames);
        let overlay = ViewOverlayInput::default();
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        let build_allocs = allocation_counter::measure(|| {
            build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        });
        assert_eq!((build_allocs.count_total, build_allocs.bytes_total), (0, 0));
        let _ = curve_track;
    }

    #[test]
    fn sticky_pinned_rows_ordering_scroll_invariance_clipping_and_uncached_parity() {
        let mut doc = TimelineDoc::new(DocId(1002));
        let mut tracks = Vec::new();
        for i in 0..8 {
            let (t, _) = add_named_curve(&mut doc, None, &alloc::format!("Track {i}"), &[0, 1]);
            tracks.push(t);
        }

        let mut vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 2) as f64,
            canvas_px: (800.0, 200.0), // pane_top = 46 (with secondary ruler), pane_h = 154
            secondary_ruler_mode: Some(RulerMode::Frames),
            layout: RowLayoutConfig {
                height_policy: RowHeightPolicy::ByKind(TrackKindHeights {
                    curve: 24.0,
                    ..TrackKindHeights::uniform(24.0)
                }),
                row_height_px: 24.0,
                ruler_height_px: 28.0,
                header_width_px: 200.0,
            },
            ..Viewport2D::default()
        };
        let overrides = [(tracks[5], 36.0), (tracks[2], 30.0)];
        // Pin tracks[5] then tracks[2] (with a duplicate tracks[5] that must be ignored).
        let pinned = [tracks[5], tracks[2], tracks[5]];
        let dual_top = vp.effective_ruler_height_px(); // 46.0
        let expected_pinned_h = 36.0 + 30.0; // 66.0

        let mut snap = TimelineViewSnapshot::default();
        for scroll_y in [0.0_f32, 12.0, 24.0, 48.0, 80.0] {
            vp.scroll_y_px = scroll_y;
            let overlay = ViewOverlayInput {
                row_height_overrides: &overrides,
                pinned_rows: &pinned,
                ..ViewOverlayInput::default()
            };
            build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();

            // Exact parity between cached snapshot projection and uncached project_track_rows.
            let mut uncached_rows = Vec::new();
            let uncached_metrics =
                project_track_rows(&doc, &vp, &overlay, &mut uncached_rows).unwrap();
            assert_eq!(uncached_metrics, snap.row_metrics);
            assert_eq!(uncached_rows, snap.visible_rows);

            assert!((snap.pinned_rows_height_px - expected_pinned_h).abs() < 1e-4);
            assert!(snap.visible_rows.len() >= 2);
            // Pinned prefix stays in caller order [tracks[5], tracks[2]] and NEVER moves on scroll!
            assert_eq!(snap.visible_rows[0].track_id, tracks[5]);
            assert!(snap.visible_rows[0].row_pinned);
            assert_eq!(snap.visible_rows[0].row_index, 5);
            assert!((snap.visible_rows[0].row_y_px - dual_top).abs() < 1e-4);
            assert!((snap.visible_rows[0].height_px - 36.0).abs() < 1e-4);

            assert_eq!(snap.visible_rows[1].track_id, tracks[2]);
            assert!(snap.visible_rows[1].row_pinned);
            assert_eq!(snap.visible_rows[1].row_index, 2);
            assert!((snap.visible_rows[1].row_y_px - (dual_top + 36.0)).abs() < 1e-4);
            assert!((snap.visible_rows[1].height_px - 30.0).abs() < 1e-4);

            // Scrollable suffix starts at dual_top + pinned_rows_height_px, skips 2 & 5,
            // has strictly ascending row_index, and is clipped below scroll_top!
            let scroll_top = dual_top + expected_pinned_h;
            let scrollable = &snap.visible_rows[2..];
            let mut prev_idx = None;
            let mut prev_bottom: Option<f32> = None;
            for row in scrollable {
                assert!(!row.row_pinned);
                assert_ne!(row.track_id, tracks[2]);
                assert_ne!(row.track_id, tracks[5]);
                if let Some(p) = prev_idx {
                    assert!(row.row_index > p);
                }
                if let Some(pb) = prev_bottom {
                    // Zero vertical holes where pinned rows were lifted out!
                    assert!((row.row_y_px - pb).abs() < 1e-4);
                }
                assert!(row.row_y_px + row.height_px > scroll_top);
                assert!(row.row_y_px < vp.canvas_px.1);
                prev_idx = Some(row.row_index);
                prev_bottom = Some(row.row_y_px + row.height_px);
            }

            // StickyRowLayout::row_at_canvas_y resolves both pinned & scrolled rows accurately.
            let mut session = TimelineSession::new(SessionId(1002), vp);
            for &(track, h) in &overrides {
                session
                    .set_track_row_height(&doc, track, Some(h), None)
                    .unwrap();
            }
            session.set_pinned_rows(&pinned);
            let pane_rows = session.indexed_rows(&doc).unwrap();
            let row_axis = pane_rows
                .expanded
                .for_pane(&vp, vp.pane_y_ranges().dopesheet.unwrap());
            assert_eq!(
                snap.sticky_layout()
                    .row_at_canvas_y(row_axis, 8, dual_top + 10.0),
                Some((5, true))
            );
            assert_eq!(
                snap.sticky_layout()
                    .row_at_canvas_y(row_axis, 8, dual_top + 40.0),
                Some((2, true))
            );
            if let Some(first_scroll) = scrollable.first() {
                let sample_y = f32::midpoint(
                    first_scroll.row_y_px.max(scroll_top),
                    (first_scroll.row_y_px + first_scroll.height_px).min(vp.canvas_px.1),
                );
                assert_eq!(
                    snap.sticky_layout().row_at_canvas_y(row_axis, 8, sample_y),
                    Some((first_scroll.row_index as usize, false))
                );
            }
        }

        // Clamping when pane height is smaller than combined pinned heights:
        let mut tiny_vp = vp;
        tiny_vp.canvas_px.1 = dual_top + 40.0; // pane_h = 40.0 < 36.0 + 30.0
        tiny_vp.scroll_y_px = 0.0;
        let overlay = ViewOverlayInput {
            row_height_overrides: &overrides,
            pinned_rows: &[tracks[5], tracks[2], tracks[7]],
            ..ViewOverlayInput::default()
        };
        build_view_snapshot(&mut doc, ReadView::Committed, &tiny_vp, &overlay, &mut snap).unwrap();
        assert!((snap.pinned_rows_height_px - 40.0).abs() < 1e-4);
        // tracks[5] (0..36) and tracks[2] (36..66, partially visible) are emitted; tracks[7] (66..90) is off-pane;
        // zero scrollable rows are emitted because scroll_top == pane_bottom!
        assert_eq!(snap.visible_rows.len(), 2);
        assert!(snap.visible_rows.iter().all(|r| r.row_pinned));
    }

    #[test]
    fn sticky_pinned_rows_non_contiguous_lookup_hover_selection_summaries_and_overlays() {
        let mut doc = TimelineDoc::new(DocId(1003));
        let group_a = doc.add_track(None, TrackKind::Group).unwrap();
        let (curve_a1, keys_a1) = add_named_curve(&mut doc, Some(group_a), "A1", &[1, 2]);
        let (curve_a2, keys_a2) = add_named_curve(&mut doc, Some(group_a), "A2", &[1]);
        let (curve_b, keys_b) = add_named_curve(&mut doc, None, "B", &[1]);
        let clip_c = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let clip_c_id = doc
            .add_clip(
                clip_c,
                Clip::new(
                    TickRange::try_new(sec(0), sec(2)).unwrap(),
                    Tick::ZERO,
                    FrameRate::default(),
                    PayloadId(10),
                )
                .unwrap(),
            )
            .unwrap();
        let marker_d = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        let marker_d_id = doc
            .add_marker(
                marker_d,
                Marker::new(
                    TickRange::try_new(sec(1), sec(2)).unwrap(),
                    PayloadId(20),
                    String::from("M1"),
                ),
            )
            .unwrap();
        let group_e = doc.add_track(None, TrackKind::Group).unwrap();
        let (curve_e1, keys_e1) = add_named_curve(&mut doc, Some(group_e), "E1", &[1, 3]);
        let mut disc = DiscreteTrack::default();
        disc.set_kind(DiscreteKind::Bool);
        disc.insert_key(sec(0), PayloadId(1)).unwrap();
        let disc_f = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 4) as f64,
            canvas_px: (800.0, 320.0),
            scroll_y_px: 10.0,
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        let mut session = TimelineSession::new(SessionId(1003), vp);
        // Pin in reverse tree order: [group_e (idx 6), clip_c (idx 4), curve_a1 (idx 1)]!
        session.set_pinned_rows(&[group_e, clip_c, curve_a1]);
        // Select one key under pinned group_e and one key under unpinned group_a.
        session.selection.keys.push((curve_e1, keys_e1[0]));
        session.selection.keys.push((curve_a2, keys_a2[0]));
        session.selection.keys.push((curve_b, keys_b[0]));

        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();

        assert_eq!(snap.visible_rows[0].track_id, group_e);
        assert_eq!(snap.visible_rows[1].track_id, clip_c);
        assert_eq!(snap.visible_rows[2].track_id, curve_a1);
        assert!(snap.visible_rows[..3].iter().all(|r| r.row_pinned));
        assert!(snap.visible_rows[3..].iter().all(|r| !r.row_pinned));
        assert!((snap.pinned_rows_height_px - 72.0).abs() < 1e-4);

        // Verify summary_selections resolved BOTH pinned group_e (row 0) AND unpinned group_a (row 3)!
        let group_e_summaries = snap.row_ranges(0).unwrap().summary_keys;
        let group_a_vis_idx = snap
            .visible_rows
            .iter()
            .position(|r| r.track_id == group_a)
            .unwrap();
        let group_a_summaries = snap.row_ranges(group_a_vis_idx).unwrap().summary_keys;
        assert!(!group_e_summaries.is_empty());
        assert!(!group_a_summaries.is_empty());
        assert!(
            snap.interaction
                .summary_selection(group_e_summaries.start)
                .is_some_and(|s| s.any_selected && s.all_selected)
        );
        assert!(
            snap.interaction
                .summary_selection(group_a_summaries.start)
                .is_some_and(|s| s.any_selected && !s.all_selected)
        );

        // Verify clips, markers, discrete spans landed on the right Y coordinates.
        assert_eq!(snap.clips.len(), 1);
        assert!((snap.clips[0].row_y - snap.visible_rows[1].row_y_px).abs() < 1e-4);
        assert_eq!(snap.markers.len(), 1);
        let marker_vis_idx = snap
            .visible_rows
            .iter()
            .position(|r| r.track_id == marker_d)
            .unwrap();
        assert!((snap.markers[0].row_y - snap.visible_rows[marker_vis_idx].row_y_px).abs() < 1e-4);
        assert!(snap.discrete_spans.iter().any(|s| s.track_id == disc_f));

        // Verify resolve_hovered_indices for BOTH pinned and unpinned rows/keys/clips/markers!
        let hover_cases: &[(HoverTarget, &str)] = &[
            (HoverTarget::Row { track_id: group_e }, "pinned_row"),
            (HoverTarget::Row { track_id: curve_b }, "unpinned_row"),
            (
                HoverTarget::Key {
                    track_id: curve_a1,
                    key_id: keys_a1[0],
                },
                "pinned_key",
            ),
            (
                HoverTarget::Key {
                    track_id: curve_b,
                    key_id: keys_b[0],
                },
                "unpinned_key",
            ),
            (
                HoverTarget::ClipBody {
                    track_id: clip_c,
                    clip_id: clip_c_id,
                },
                "pinned_clip",
            ),
            (
                HoverTarget::Marker {
                    track_id: marker_d,
                    marker_id: marker_d_id,
                },
                "unpinned_marker",
            ),
        ];
        let mut hover_snap = TimelineViewSnapshot::default();
        for &(target, label) in hover_cases {
            let hover_overlay = ViewOverlayInput {
                pinned_rows: &[group_e, clip_c, curve_a1],
                hovered: Some(target),
                ..ViewOverlayInput::default()
            };
            build_view_snapshot(
                &mut doc,
                ReadView::Committed,
                &vp,
                &hover_overlay,
                &mut hover_snap,
            )
            .unwrap();
            let hi = hover_snap.interaction.hovered_indices;
            match target {
                HoverTarget::Row { track_id } => {
                    let idx = hi.row.unwrap_or_else(|| panic!("{label}: missing row")) as usize;
                    assert_eq!(hover_snap.visible_rows[idx].track_id, track_id);
                }
                HoverTarget::Key { track_id, key_id } => {
                    let idx = hi
                        .dopesheet_key
                        .unwrap_or_else(|| panic!("{label}: missing key"))
                        as usize;
                    assert_eq!(hover_snap.dopesheet_keys[idx].track_id, track_id);
                    assert_eq!(hover_snap.dopesheet_keys[idx].key_id, key_id);
                }
                HoverTarget::ClipBody { clip_id, .. } => {
                    let idx = hi.clip.unwrap_or_else(|| panic!("{label}: missing clip")) as usize;
                    assert_eq!(hover_snap.clips[idx].clip_id, clip_id);
                }
                HoverTarget::Marker { marker_id, .. } => {
                    let idx = hi
                        .marker
                        .unwrap_or_else(|| panic!("{label}: missing marker"))
                        as usize;
                    assert_eq!(hover_snap.markers[idx].marker_id, marker_id);
                }
                _ => unreachable!(),
            }
        }

        // Razor preview on partially-scrolled unpinned group_a must clip at scroll_top (never bleed into pinned header)!
        let scroll_top = vp.effective_ruler_height_px() + snap.pinned_rows_height_px;
        let razor_overlay = ViewOverlayInput {
            pinned_rows: &[group_e, clip_c, curve_a1],
            razor_preview: Some(RazorPreview {
                tick: sec(1),
                all_tracks: false,
                track_id: Some(group_a),
                clip_id: None,
                allowed: true,
            }),
            ..ViewOverlayInput::default()
        };
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &vp,
            &razor_overlay,
            &mut hover_snap,
        )
        .unwrap();
        let guide = hover_snap
            .interaction
            .razor_guide
            .expect("unpinned razor guide");
        assert!((guide.y_top - scroll_top).abs() < 1e-4);

        // RetimeCageBounds with only unpinned selection must also clip its top to scroll_top!
        let cage_overlay = ViewOverlayInput {
            pinned_rows: &[group_e, clip_c, curve_a1],
            selected_keys: &[(curve_a2, keys_a2[0]), (curve_b, keys_b[0])],
            retime_cage: Some(RetimeCageBounds {
                min_tick: sec(1),
                max_tick: sec(2),
                min_val: None,
                max_val: None,
                pivot_tick: sec(1),
            }),
            ..ViewOverlayInput::default()
        };
        let mut cage_snap = TimelineViewSnapshot::default();
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &Viewport2D {
                scroll_y_px: 30.0,
                ..vp
            },
            &cage_overlay,
            &mut cage_snap,
        )
        .unwrap();
        let (cage_top, cage_bottom) = cage_snap.retime_cage_px.unwrap().sheet_y_range_px.unwrap();
        assert!(cage_top >= scroll_top - 1e-4);
        assert!(cage_bottom > cage_top);

        // In-place KEY_METADATA ChangeScope patches keys on BOTH pinned curve_a1 and unpinned curve_b!
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        let delta = EditDelta::new(
            &doc,
            vec![
                EditOp::SetKeyTypes {
                    track: curve_a1,
                    entries: vec![(keys_a1[0], KeyframeType::Extreme)],
                },
                EditOp::SetKeyTypes {
                    track: curve_b,
                    entries: vec![(keys_b[0], KeyframeType::Breakdown)],
                },
            ],
        );
        let EditOutcome::Changed(applied) = apply_delta(&mut doc, &delta).unwrap() else {
            panic!("expected metadata delta");
        };
        update_view_snapshot_with_changes(
            &mut doc,
            &session,
            &mut snap,
            [applied.receipt.change_scope()],
        )
        .unwrap();
        let a1_key = snap
            .dopesheet_keys
            .iter()
            .find(|k| k.track_id == curve_a1 && k.key_id == keys_a1[0])
            .unwrap();
        let b_key = snap
            .dopesheet_keys
            .iter()
            .find(|k| k.track_id == curve_b && k.key_id == keys_b[0])
            .unwrap();
        assert_eq!(a1_key.key_type(), KeyframeType::Extreme);
        assert_eq!(b_key.key_type(), KeyframeType::Breakdown);
    }

    #[test]
    fn sticky_pinned_rows_deleted_filtered_collapsed_resilience_and_zero_alloc_invalidation() {
        let mut doc = TimelineDoc::new(DocId(1004));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let (child, _) = add_named_curve(&mut doc, Some(group), "Arm Child", &[0, 1]);
        let (other, other_keys) = add_named_curve(&mut doc, None, "Leg Other", &[0, 1]);
        let (to_delete, _) = add_named_curve(&mut doc, None, "Temp Track", &[0, 1]);

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 2) as f64,
            canvas_px: (800.0, 400.0),
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            secondary_ruler_mode: Some(RulerMode::Frames),
            ..Viewport2D::default()
        };
        let mut session = TimelineSession::new(SessionId(1004), vp);
        session.selection.tracks.push(other);
        session.selection.keys.push((other, other_keys[0]));
        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.pinned_rows_height_px, 0.0);

        // Pin `other` via session: immediately refreshes rows + geometry + selection without re-solving ruler or curves!
        assert!(session.toggle_pin_row(other));
        let u_pin = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert!(u_pin.layers.rows);
        assert!(u_pin.layers.geometry);
        assert!(u_pin.layers.selection);
        assert!(!u_pin.layers.ruler);
        assert!(!u_pin.layers.curves);
        assert_eq!(snap.visible_rows[0].track_id, other);
        assert!(snap.visible_rows[0].row_pinned);
        assert_eq!(snap.interaction.selected_rows, vec![0]);
        assert!((snap.pinned_rows_height_px - 24.0).abs() < 1e-4);

        // Pin `child` and `to_delete`, then warm both pin/unpin and scroll states.
        assert!(session.toggle_pin_row(child));
        assert!(session.toggle_pin_row(to_delete));
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert!((snap.pinned_rows_height_px - 72.0).abs() < 1e-4);

        // Steady-state 0 B allocation for toggling pin/unpin and scrolling while pinned!
        let allocs = allocation_counter::measure(|| {
            assert!(!session.toggle_pin_row(child));
            let u1 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u1.layers.rows && u1.layers.geometry && !u1.layers.curves);
            assert!((snap.pinned_rows_height_px - 48.0).abs() < 1e-4);

            assert!(session.toggle_pin_row(child));
            let u2 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u2.layers.rows && u2.layers.geometry && !u2.layers.curves);
            assert!((snap.pinned_rows_height_px - 72.0).abs() < 1e-4);

            session.viewport.scroll_y_px = 16.0;
            let u3 = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(u3.layers.rows && u3.layers.geometry && !u3.layers.curves);
            assert_eq!(snap.visible_rows[0].track_id, other);
            assert!(
                (snap.visible_rows[0].row_y_px - session.viewport.effective_ruler_height_px())
                    .abs()
                    < 1e-4
            );
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));

        // Resilience: collapsing parent hides pinned `child`; deleting `to_delete` removes it;
        // filtering out `other` drops pinned_rows_height_px cleanly to 0.0!
        session.collapsed_tracks.push(group);
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert!((snap.pinned_rows_height_px - 48.0).abs() < 1e-4);
        assert!(!snap.visible_rows.iter().any(|r| r.track_id == child));

        doc.remove_track(to_delete).unwrap();
        session.sync_document(&mut doc).unwrap();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert!((snap.pinned_rows_height_px - 24.0).abs() < 1e-4);
        assert!(!snap.visible_rows.iter().any(|r| r.track_id == to_delete));

        doc.set_track_properties(
            other,
            TrackProperties {
                name: String::from("Leg Other"),
                flags: TrackFlags::HIDDEN,
                ..TrackProperties::default()
            },
        )
        .unwrap();
        session.sync_document(&mut doc).unwrap();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.pinned_rows_height_px, 0.0);
        assert!(snap.visible_rows.iter().all(|r| !r.row_pinned));

        // Restore visibility of `other`, then filter it out via TrackFilter.
        doc.set_track_properties(
            other,
            TrackProperties {
                name: String::from("Leg Other"),
                flags: TrackFlags::default(),
                ..TrackProperties::default()
            },
        )
        .unwrap();
        session.sync_document(&mut doc).unwrap();
        *session.track_filter = TrackFilter {
            name_query: String::from("NonExistent"),
            ..TrackFilter::default()
        };
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.pinned_rows_height_px, 0.0);
        assert_eq!(snap.visible_rows.len(), 0);
    }
}
