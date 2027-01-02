use super::{
    GestureKind, HitTarget, MISSING_PANE, MultiViewHost, PaneQuery, PendingPaneChanges,
    PublicationLog, Result, RowLayoutConfig, RowMetrics, ScrollAlignment, SessionId,
    TimelineViewSnapshot, TrackFilter, TrackId, UpdatedLayers, Vec, Viewport2D, VisibleTrackRow,
    update_view_snapshot_with_changes,
};

use crate::{KeyMap, RowHeightPolicy, time::ruler::RulerMode, view::ViewMode};

use crate::{
    DenseCurveOutput, ProjectionDamage, RangeBarConfig, RangeBarGeometry, SnapshotIdentity,
    TickReal, TimeBounds, TimeRangeBar, TimeRangeDrag, ValueRangeBar, ValueRangeDrag,
};

/// Geometry, invalidation and identity from a single projection pass.
#[derive(Debug)]
pub struct SnapshotUpdate<'a> {
    pub snapshot: &'a TimelineViewSnapshot,
    pub layers: UpdatedLayers,
    pub damage: &'a [ProjectionDamage],
    pub identity: SnapshotIdentity,
    pub full_rebuild: bool,
}

impl MultiViewHost {
    pub fn header_rows(&self, id: SessionId) -> Result<&[VisibleTrackRow]> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.header_rows())
    }

    pub fn header_row_metrics(&self, id: SessionId) -> Result<RowMetrics> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.header_row_metrics())
    }

    pub fn header_rows_revision(&self, id: SessionId) -> Result<u64> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.header_rows_revision())
    }

    /// Validate the entire candidate before changing the pane or interrupting a gesture.
    pub fn mutate_viewport(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Viewport2D),
    ) -> Result<bool> {
        self.reconcile_external_doc_edit()?;
        let session = &mut self.panes.get_mut(&id).ok_or(MISSING_PANE)?.session;
        let before = session.viewport;
        let mut candidate = before;
        mutate(&mut candidate);
        candidate.validate_for_projection()?;
        candidate.ruler_mode = candidate
            .ruler_mode
            .resolve_for_timebase(self.doc.timebase());
        candidate.secondary_ruler_mode = candidate
            .secondary_ruler_mode
            .map(|mode| mode.resolve_for_timebase(self.doc.timebase()));
        session.viewport = candidate;
        if let Err(error) = session.reconcile_viewport(&self.doc) {
            session.viewport = before;
            return Err(error);
        }
        if session.viewport == before {
            return Ok(false);
        }
        if before.mode != candidate.mode {
            // Keep the capture release queued for adapters that only receive a bool.
            if let Err(error) = session.cancel_if_active(&mut self.doc) {
                session.viewport = before;
                return Err(error);
            }
            self.observe_preview();
            self.clear_stale_frozen_pending(id);
        }
        self.sync_links(id)?;
        Ok(true)
    }

    pub fn set_view_mode(&mut self, id: SessionId, mode: ViewMode) -> Result<bool> {
        self.mutate_viewport(id, |viewport| viewport.mode = mode)
    }

    /// Resolve unsupported drop-frame requests using the document's frame rate.
    pub fn set_ruler_mode(&mut self, id: SessionId, mode: RulerMode) -> Result<bool> {
        self.mutate_viewport(id, |viewport| viewport.ruler_mode = mode)
    }

    /// Sets or clears the optional secondary ruler band on pane `id`, resolving unsupported
    /// drop-frame requests against the document's frame rate.
    pub fn set_secondary_ruler_mode(
        &mut self,
        id: SessionId,
        mode: Option<RulerMode>,
    ) -> Result<bool> {
        self.mutate_viewport(id, |viewport| viewport.secondary_ruler_mode = mode)
    }

    pub fn set_retime_cage_enabled(&mut self, id: SessionId, enabled: bool) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let session = &mut pane.session;
        let cancel = !enabled && session.active_gesture() == Some(GestureKind::RetimeCage);
        if !cancel && session.retime_cage_enabled == enabled {
            return Ok(false);
        }
        if cancel {
            session.cancel_if_active(doc)?;
        }
        session.retime_cage_enabled = enabled;
        session.sync_document(doc)?;
        self.observe_preview();
        if cancel {
            self.clear_stale_frozen_pending(id);
        }
        self.sync_links(id)?;
        Ok(true)
    }

    pub fn set_row_height_policy(
        &mut self,
        id: SessionId,
        policy: RowHeightPolicy,
        anchor_y_px: Option<f32>,
    ) -> Result<bool> {
        if let Some(anchor) = anchor_y_px {
            let mut layout = self.pane(id).ok_or(MISSING_PANE)?.session.viewport.layout;
            layout.height_policy = policy;
            self.set_layout_anchored(id, layout, anchor)
        } else {
            self.mutate_viewport(id, |viewport| viewport.layout.height_policy = policy)
        }
    }

    pub fn set_track_row_height(
        &mut self,
        id: SessionId,
        track: TrackId,
        height_px: Option<f32>,
        anchor_y_px: Option<f32>,
    ) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane
            .session
            .set_track_row_height(doc, track, height_px, anchor_y_px)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn set_key_map(&mut self, id: SessionId, key_map: KeyMap) -> Result<()> {
        self.sync_pane(id)?.1.session.key_map = key_map;
        Ok(())
    }

    pub fn capture_ghost_curves(&mut self, id: SessionId, tracks: &[TrackId]) -> Result<usize> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.capture_ghost_curves(doc, tracks)
    }

    pub fn toggle_ghost_curves(&mut self, id: SessionId) -> Result<bool> {
        Ok(self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .toggle_ghost_curves())
    }

    pub fn clear_ghost_curves(&mut self, id: SessionId) -> Result<()> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .clear_ghost_curves();
        Ok(())
    }

    pub fn restore_ghost_curve(
        &mut self,
        id: SessionId,
        track: TrackId,
    ) -> Result<Option<crate::ApplyReceipt>> {
        self.ensure_available()?;
        self.reconcile_external_doc_edit()?;
        let pane = self.pane(id).ok_or(MISSING_PANE)?;
        let Some(delta) = pane.session.restore_ghost_curve_plan(&self.doc, track)? else {
            return Ok(None);
        };
        self.apply_outcome_from(
            Some(id),
            crate::EditOutcome::Changed(delta),
            "Restore ghost curve",
        )
    }

    pub fn toggle_pin_curve(&mut self, id: SessionId, track: TrackId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let pinned = pane.session.toggle_pin_curve(track);
        if pane.session.viewport.validate_for_projection().is_ok() {
            pane.session.reconcile_viewport(doc)?;
        }
        self.sync_links(id)?;
        Ok(pinned)
    }

    pub fn clear_pinned_curves(&mut self, id: SessionId) -> Result<()> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.clear_pinned_curves();
        if pane.session.viewport.validate_for_projection().is_ok() {
            pane.session.reconcile_viewport(doc)?;
        }
        self.sync_links(id)?;
        Ok(())
    }

    pub fn set_curve_isolation(
        &mut self,
        id: SessionId,
        mode: crate::CurveIsolationMode,
    ) -> Result<()> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.set_curve_isolation(mode);
        if pane.session.viewport.validate_for_projection().is_ok() {
            pane.session.reconcile_viewport(doc)?;
        }
        self.sync_links(id)?;
        Ok(())
    }

    /// Toggles sticky top-row pinning for `track` on pane `id`, safely skipping viewport
    /// reconciliation if the canvas is not yet initialized.
    pub fn toggle_pin_row(&mut self, id: SessionId, track: TrackId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let pinned = pane.session.toggle_pin_row(track);
        if pane.session.viewport.validate_for_projection().is_ok() {
            pane.session.reconcile_viewport(doc)?;
        }
        self.sync_links(id)?;
        Ok(pinned)
    }

    /// Replaces pane `id`'s sticky top-row pin list (deduplicating in order).
    pub fn set_pinned_rows(&mut self, id: SessionId, tracks: &[TrackId]) -> Result<()> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.set_pinned_rows(tracks);
        if pane.session.viewport.validate_for_projection().is_ok() {
            pane.session.reconcile_viewport(doc)?;
        }
        self.sync_links(id)?;
        Ok(())
    }

    /// Clears all sticky top-row pins on pane `id`.
    pub fn clear_pinned_rows(&mut self, id: SessionId) -> Result<()> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.clear_pinned_rows();
        if pane.session.viewport.validate_for_projection().is_ok() {
            pane.session.reconcile_viewport(doc)?;
        }
        self.sync_links(id)?;
        Ok(())
    }

    /// Returns `true` when `track` is pinned in pane `id`'s sticky top-row band.
    pub fn is_row_pinned(&self, id: SessionId, track: TrackId) -> Result<bool> {
        Ok(self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session
            .is_row_pinned(track))
    }

    /// Returns pane `id`'s current Auto-Key mode.
    pub fn auto_key_mode(&self, id: SessionId) -> Result<crate::AutoKeyMode> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.session.auto_key_mode)
    }

    /// Updates pane `id`'s Auto-Key mode.
    pub fn set_auto_key_mode(&mut self, id: SessionId, mode: crate::AutoKeyMode) -> Result<()> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .auto_key_mode = mode;
        Ok(())
    }

    /// Returns pane `id`'s current Retime Cage pivot mode.
    pub fn retime_pivot_mode(&self, id: SessionId) -> Result<crate::RetimePivotMode> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.session.retime_pivot_mode)
    }

    /// Updates pane `id`'s Retime Cage pivot mode.
    pub fn set_retime_pivot_mode(
        &mut self,
        id: SessionId,
        mode: crate::RetimePivotMode,
    ) -> Result<()> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .retime_pivot_mode = mode;
        Ok(())
    }

    pub fn tool_mode(&self, id: SessionId) -> Result<crate::EditToolMode> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.session.tool_mode)
    }

    pub fn set_tool_mode(&mut self, id: SessionId, mode: crate::EditToolMode) -> Result<()> {
        let session = &mut self.panes.get_mut(&id).ok_or(MISSING_PANE)?.session;
        session.tool_mode = mode;
        if mode != crate::EditToolMode::Razor {
            session.clear_razor_preview();
        }
        Ok(())
    }

    pub fn context_range(&self, id: SessionId) -> Result<Option<crate::TickRange>> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.session.context_range())
    }

    pub fn set_context_range(
        &mut self,
        id: SessionId,
        range: Option<crate::TickRange>,
    ) -> Result<()> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .set_context_range(range);
        Ok(())
    }

    pub fn frame_all(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane.session.frame_all(doc)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn frame_selection(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane.session.frame_selection(doc)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn frame_visible(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane.session.frame_visible(doc)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn toggle_collapsed(&mut self, id: SessionId, track: TrackId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane.session.toggle_collapsed(doc, track)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn set_track_filter(&mut self, id: SessionId, filter: TrackFilter) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane.session.set_track_filter(doc, filter)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn scroll_tracks(&mut self, id: SessionId, delta_px: f32) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.scroll_tracks(doc, delta_px)
    }

    pub fn pane_query(&self, id: SessionId) -> Result<PaneQuery<'_>> {
        self.pane(id)
            .ok_or(MISSING_PANE)?
            .session
            .pane_query(&self.doc)
    }

    pub fn primary_editable_curve(&self, id: SessionId) -> Option<TrackId> {
        self.pane(id)?.session.primary_editable_curve(&self.doc)
    }

    pub fn scroll_to_track(
        &mut self,
        id: SessionId,
        track: TrackId,
        alignment: ScrollAlignment,
    ) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.scroll_to_track(doc, track, alignment)
    }

    pub fn set_row_height_anchored(
        &mut self,
        id: SessionId,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session
            .set_row_height_anchored(doc, new_row_height_px, anchor_y_px)
    }

    pub fn set_layout_anchored(
        &mut self,
        id: SessionId,
        new_layout: RowLayoutConfig,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        let changed = pane
            .session
            .set_layout_anchored(doc, new_layout, anchor_y_px)?;
        if changed {
            self.sync_links(id)?;
        }
        Ok(changed)
    }

    pub fn reconcile_viewport(&mut self, id: SessionId) -> Result<bool> {
        let before = self.pane(id).ok_or(MISSING_PANE)?.session.viewport;
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.reconcile_viewport(doc)?;
        Ok(before != pane.session.viewport)
    }

    pub fn clamp_track_scroll(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.clamp_track_scroll(doc)
    }

    pub fn hit_test_point(&mut self, id: SessionId, px: (f32, f32)) -> Result<Option<HitTarget>> {
        let (doc, pane) = self.sync_pane(id)?;
        let hit = pane.session.hit_test_point(doc, px)?;
        Ok((hit != HitTarget::Empty).then_some(hit))
    }

    pub fn rebuild_snapshot(&mut self, id: SessionId) -> Result<&TimelineViewSnapshot> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .clear_projection();
        Ok(self.update_snapshot(id)?.1)
    }

    pub fn publication_log(&self) -> &PublicationLog {
        &self.publications
    }
    pub fn set_publication_log_capacity(&mut self, capacity: usize) {
        self.publications.set_capacity(capacity);
    }

    pub fn pending_changes(&self, id: SessionId) -> PendingPaneChanges<'_> {
        let Some(pane) = self.pane(id) else {
            return PendingPaneChanges::FullRebuild;
        };
        if pane.snapshot.identity.is_none() || self.expected_head != self.doc.stamp() {
            return PendingPaneChanges::FullRebuild;
        }
        self.publications
            .pending(pane.consumed_publish_rev, self.doc.publication_stamp())
    }

    pub fn update_snapshot(
        &mut self,
        id: SessionId,
    ) -> Result<(UpdatedLayers, &TimelineViewSnapshot)> {
        let update = self.update_snapshot_detailed(id)?;
        Ok((update.layers, update.snapshot))
    }
    pub fn update_snapshot_detailed(&mut self, id: SessionId) -> Result<SnapshotUpdate<'_>> {
        self.sync_pane(id)?;
        let (reset, count) = match self.pending_changes(id) {
            PendingPaneChanges::FullRebuild => (true, 0),
            PendingPaneChanges::Incremental(changes) => (false, changes.len()),
            PendingPaneChanges::UpToDate => (false, 0),
        };
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        if reset {
            pane.clear_projection();
        }

        let (layers, identity, full_rebuild) = match update_view_snapshot_with_changes(
            &mut self.doc,
            &pane.session,
            &mut pane.snapshot,
            self.publications.scopes(count),
        ) {
            Ok(update) => (update.layers, update.identity, update.full_rebuild),
            Err(err) => {
                pane.clear_projection();
                return Err(err);
            }
        };
        pane.consumed_publish_rev = self.doc.publish_rev();
        Ok(SnapshotUpdate {
            layers,
            identity,
            full_rebuild,
            snapshot: &pane.snapshot,
            damage: pane.snapshot.damage(),
        })
    }

    pub fn project_track_rows(
        &mut self,
        id: SessionId,
        out: &mut Vec<VisibleTrackRow>,
    ) -> Result<RowMetrics> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.project_track_rows(doc, out)
    }

    pub fn set_dense_curve_output(
        &mut self,
        id: SessionId,
        mode: DenseCurveOutput,
    ) -> Result<bool> {
        self.mutate_viewport(id, |vp| vp.dense_curve_output = mode)
    }
    pub fn set_time_window(&mut self, id: SessionId, bounds: TimeBounds) -> Result<bool> {
        self.write_time_window(id, bounds, TickReal(1), bounds.max)
    }
    fn write_time_window(
        &mut self,
        id: SessionId,
        bounds: TimeBounds,
        min_span: TickReal,
        limit: TickReal,
    ) -> Result<bool> {
        let mut candidate = self.pane(id).ok_or(MISSING_PANE)?.session.viewport;
        candidate.time_min = bounds.min;
        candidate.time_spanned = bounds.max.diff_f64(bounds.min);
        if !candidate.time_max().is_ok_and(|end| end <= limit) {
            candidate.time_spanned = candidate.time_spanned.next_down();
        }
        if candidate.time_max()?.0.abs_diff(bounds.min.0) < min_span.0 as u128 {
            candidate.time_spanned = candidate.time_spanned.next_up();
        }
        let end = candidate.time_max()?;
        if end > limit || end <= bounds.min || end.0.abs_diff(bounds.min.0) < min_span.0 as u128 {
            return Err(crate::CoreError::NonFiniteOrOutOfDomain("time window"));
        }
        self.mutate_viewport(id, |vp| {
            vp.time_min = bounds.min;
            vp.time_spanned = candidate.time_spanned;
        })
    }
    pub fn time_window(&self, id: SessionId) -> Result<TimeBounds> {
        let vp = &self.pane(id).ok_or(MISSING_PANE)?.session.viewport;
        Ok(TimeBounds::new(vp.time_min, vp.time_max()?))
    }
    pub fn value_window(&self, id: SessionId) -> Result<[f64; 2]> {
        let vp = &self.pane(id).ok_or(MISSING_PANE)?.session.viewport;
        Ok([vp.value_min, vp.value_max])
    }
    pub fn time_range_bar(
        &self,
        id: SessionId,
        domain: TimeBounds,
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        TimeRangeBar::project(domain, self.time_window(id)?, config)
    }
    pub fn begin_time_range_drag(
        &self,
        id: SessionId,
        domain: TimeBounds,
        config: RangeBarConfig,
        x_px: f32,
    ) -> Result<Option<TimeRangeDrag>> {
        TimeRangeBar::begin_drag(domain, self.time_window(id)?, config, x_px)
    }
    pub fn apply_time_range_drag(
        &mut self,
        id: SessionId,
        drag: &TimeRangeDrag,
        x_px: f32,
        min_span: TickReal,
    ) -> Result<bool> {
        self.write_time_window(
            id,
            TimeRangeBar::drag_to(drag, x_px, min_span)?,
            min_span,
            drag.domain().max,
        )
    }
    pub fn jump_time_range_bar(
        &mut self,
        id: SessionId,
        domain: TimeBounds,
        config: RangeBarConfig,
        x_px: f32,
    ) -> Result<bool> {
        let target = TimeRangeBar::jump_to(domain, self.time_window(id)?, config, x_px)?;
        self.write_time_window(id, target, TickReal(1), domain.max)
    }
    pub fn value_range_bar(
        &self,
        id: SessionId,
        domain: [f64; 2],
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        ValueRangeBar::project(domain, self.value_window(id)?, config)
    }
    pub fn begin_value_range_drag(
        &self,
        id: SessionId,
        domain: [f64; 2],
        config: RangeBarConfig,
        y_px: f32,
    ) -> Result<Option<ValueRangeDrag>> {
        ValueRangeBar::begin_drag(domain, self.value_window(id)?, config, y_px)
    }
    pub fn apply_value_range_drag(
        &mut self,
        id: SessionId,
        drag: &ValueRangeDrag,
        y_px: f32,
        min_span: f64,
    ) -> Result<bool> {
        let [lo, hi] = ValueRangeBar::drag_to(drag, y_px, min_span)?;
        self.mutate_viewport(id, |vp| {
            vp.value_min = lo;
            vp.value_max = hi;
        })
    }
    pub fn jump_value_range_bar(
        &mut self,
        id: SessionId,
        domain: [f64; 2],
        config: RangeBarConfig,
        y_px: f32,
    ) -> Result<bool> {
        let [lo, hi] = ValueRangeBar::jump_to(domain, self.value_window(id)?, config, y_px)?;
        self.mutate_viewport(id, |vp| {
            vp.value_min = lo;
            vp.value_max = hi;
        })
    }
}
