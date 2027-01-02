//! Thin single-pane adapter over [`dopesheet::SequenceWorkspace`] so `WasmStudio` gains full
//! multi-host sub-sequence drill-in (`drill_into_clip`, `pop_subsequence`, `pop_to_depth`,
//! `breadcrumbs`, independent per-document Undo/Redo stacks, and `context_range` dimming)
//! while preserving concise single-pane ergonomics.

use dopesheet::id::{ClipId, DocId, DocumentStamp, SessionId, TrackId};
use dopesheet::interaction::{
    AutoKeyMode, CurveSculptMode, EditCapabilities, GestureCancellation, InputOutcome,
    KeyClipboard, PointerButton, RetimePivotMode, TimeExtendSide, TimelineCommand, TimelineInput,
    TimelineSession,
};
use dopesheet::model::TimelineDoc;
use dopesheet::nle::PlanResult;
use dopesheet::studio::CompoundInspectorSnapshot;
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{Tick, TickRange, TickReal};
use dopesheet::transaction::{ApplyReceipt, EditDelta, EditOutcome, HistoryStack};
use dopesheet::view::{
    RowLayoutConfig, RowMetrics, TimelineViewSnapshot, TrackFilter, ViewMode, Viewport2D,
    VisibleTrackRow,
};
use dopesheet::{
    BoundsScope, CaptureEffect, CommitSummary, DenseCurveOutput, FrameOutcome, HistoryJumpStamp,
    KeyMap, LayerRevisions, MultiViewHost, OutlinerCommand, RangeBarConfig, RangeBarGeometry,
    Result, RowHeightPolicy, ScrollAlignment, SequenceInputOutcome, SequenceWorkspace,
    SnapshotUpdate, TimeBounds, TimeRangeDrag, TransportRevisions, ValueRangeDrag,
};

#[derive(Debug)]
pub(super) struct ActiveWorkspace {
    sequences: SequenceWorkspace,
}

impl ActiveWorkspace {
    pub(super) fn from_sequence_workspace(sequences: SequenceWorkspace) -> Self {
        Self { sequences }
    }

    pub(super) fn sequences(&self) -> &SequenceWorkspace {
        &self.sequences
    }

    #[cfg(test)]
    pub(super) fn editor(&mut self) -> dopesheet::TimelineEditor<'_> {
        let (host, pane) = self.parts_mut();
        host.editor(pane).expect("active pane editor")
    }

    #[cfg(all(test, feature = "demo"))]
    pub(super) fn pane_query(&self) -> Result<dopesheet::PaneQuery<'_>> {
        let pane = self.active_pane();
        self.host().pane_query(pane)
    }

    pub(super) fn active_pane(&self) -> SessionId {
        self.sequences
            .active_primary_pane()
            .expect("active sequence slot always owns a primary pane")
    }

    pub(super) fn host(&self) -> &MultiViewHost {
        self.sequences.active_host()
    }

    pub(super) fn host_mut(&mut self) -> &mut MultiViewHost {
        self.sequences.active_host_mut()
    }

    pub(super) fn parts_mut(&mut self) -> (&mut MultiViewHost, SessionId) {
        let pane = self.active_pane();
        let host = self.sequences.active_host_mut();
        (host, pane)
    }

    pub(super) fn doc(&self) -> &TimelineDoc {
        self.host().doc()
    }

    #[cfg(test)]
    pub(super) fn doc_mut(&mut self) -> &mut TimelineDoc {
        self.host_mut().doc_mut()
    }

    pub(super) fn stamp(&self) -> DocumentStamp {
        self.host().stamp()
    }

    pub(super) fn last_commit(&self) -> Option<&CommitSummary> {
        self.host().last_commit()
    }

    pub(super) fn history(&self) -> &HistoryStack {
        self.host().history()
    }

    pub(super) fn can_undo(&self) -> bool {
        self.host().can_undo()
    }

    pub(super) fn can_redo(&self) -> bool {
        self.host().can_redo()
    }

    pub(super) fn undo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.host_mut().undo()
    }

    pub(super) fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.host_mut().redo()
    }

    pub(super) fn jump_history_stamped(
        &mut self,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        let (host, pane) = self.parts_mut();
        host.jump_history_stamped_from(pane, stamp, position)
    }

    pub(super) fn session(&self) -> &TimelineSession {
        let pane = self.active_pane();
        self.host()
            .pane(pane)
            .expect("active primary pane exists")
            .session()
    }

    pub(super) fn session_mut(&mut self) -> &mut TimelineSession {
        let pane = self.active_pane();
        self.host_mut()
            .pane_mut(pane)
            .expect("active primary pane exists")
            .session_mut()
    }

    pub(super) fn snapshot(&self) -> &TimelineViewSnapshot {
        let pane = self.active_pane();
        self.host()
            .pane(pane)
            .expect("active primary pane exists")
            .snapshot()
    }

    pub(super) fn header_rows(&self) -> &[VisibleTrackRow] {
        let pane = self.active_pane();
        self.host()
            .pane(pane)
            .expect("active primary pane exists")
            .header_rows()
    }

    pub(super) fn header_row_metrics(&self) -> RowMetrics {
        let pane = self.active_pane();
        self.host()
            .pane(pane)
            .expect("active primary pane exists")
            .header_row_metrics()
    }

    pub(super) fn header_rows_revision(&self) -> u64 {
        let pane = self.active_pane();
        self.host()
            .pane(pane)
            .expect("active primary pane exists")
            .header_rows_revision()
    }

    pub(super) fn layer_revisions(&self) -> LayerRevisions {
        let pane = self.active_pane();
        self.host()
            .pane(pane)
            .expect("active primary pane exists")
            .layer_revisions()
    }

    pub(super) fn edit_capabilities(&self) -> EditCapabilities {
        self.session().edit_capabilities()
    }

    pub(super) fn set_edit_capabilities(
        &mut self,
        capabilities: EditCapabilities,
    ) -> Result<GestureCancellation> {
        let (host, pane) = self.parts_mut();
        host.set_edit_capabilities(pane, capabilities)
    }

    pub(super) fn set_key_map(&mut self, key_map: KeyMap) -> Result<()> {
        let (host, pane) = self.parts_mut();
        host.set_key_map(pane, key_map)
    }

    pub(super) fn captured_button(&self) -> Option<PointerButton> {
        self.session().captured_button()
    }

    pub(super) fn take_pending_capture_release(&mut self) -> CaptureEffect {
        let pane = self.active_pane();
        self.host_mut()
            .pane_mut(pane)
            .expect("active primary pane exists")
            .take_pending_capture_release()
    }

    pub(super) fn clipboard(&self) -> Option<&KeyClipboard> {
        self.host().clipboard()
    }

    pub(super) fn set_clipboard(&mut self, clipboard: Option<KeyClipboard>) {
        self.host_mut().set_clipboard(clipboard);
    }

    pub(super) fn primary_editable_curve(&self) -> Option<TrackId> {
        self.session().primary_editable_curve(self.doc())
    }

    pub(super) fn apply_edit(
        &mut self,
        delta: &EditDelta,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        let (host, pane) = self.parts_mut();
        host.apply_edit_from(Some(pane), delta, label)
    }

    pub(super) fn apply_outcome(
        &mut self,
        outcome: EditOutcome,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        let (host, pane) = self.parts_mut();
        host.apply_outcome_from(Some(pane), outcome, label)
    }

    pub(super) fn active_compound_edit(&self) -> bool {
        self.host().active_compound_edit().is_some()
    }

    pub(super) fn begin_compound_edit(
        &mut self,
        snapshot: &CompoundInspectorSnapshot,
    ) -> Result<()> {
        let (host, pane) = self.parts_mut();
        host.begin_compound_edit(pane, snapshot)
    }

    pub(super) fn update_compound_edit(&mut self, values: &[f64], dirty_mask: u8) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.update_compound_edit(pane, values, dirty_mask)
    }

    pub(super) fn commit_compound_edit(&mut self, label: &str) -> Result<Option<ApplyReceipt>> {
        let (host, pane) = self.parts_mut();
        host.commit_compound_edit(pane, label)
    }

    pub(super) fn cancel_compound_edit(&mut self) -> Result<bool> {
        self.host_mut().cancel_compound_edit()
    }

    pub(super) fn with_session_and_doc<R>(
        &mut self,
        f: impl FnOnce(&mut TimelineSession, &TimelineDoc) -> R,
    ) -> R {
        struct Restore<'a> {
            ws: &'a mut ActiveWorkspace,
            session: Option<TimelineSession>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                if let Some(session) = self.session.take() {
                    *self.ws.session_mut() = session;
                }
            }
        }
        let dummy = TimelineSession::new(self.session().id(), self.session().viewport);
        let session = core::mem::replace(self.session_mut(), dummy);
        let mut guard = Restore {
            ws: self,
            session: Some(session),
        };
        let session_ref = guard.session.as_mut().expect("active session");
        f(session_ref, guard.ws.doc())
    }

    pub(super) fn dispatch_input(
        &mut self,
        input: TimelineInput,
    ) -> PlanResult<SequenceInputOutcome> {
        let pane = self.active_pane();
        self.sequences.dispatch_input(pane, input)
    }

    pub(super) fn execute_command(
        &mut self,
        command: TimelineCommand,
    ) -> PlanResult<SequenceInputOutcome> {
        let pane = self.active_pane();
        self.sequences.execute_command(pane, command)
    }

    pub(super) fn execute_outliner_command(
        &mut self,
        cmd: OutlinerCommand,
    ) -> Result<InputOutcome> {
        let (host, pane) = self.parts_mut();
        host.execute_outliner_command(pane, cmd)
    }

    pub(super) fn rebuild_snapshot(&mut self) -> Result<()> {
        let (host, pane) = self.parts_mut();
        host.rebuild_snapshot(pane).map(|_| ())
    }

    pub(super) fn update_snapshot_detailed(&mut self) -> Result<SnapshotUpdate<'_>> {
        let (host, pane) = self.parts_mut();
        host.update_snapshot_detailed(pane)
    }

    pub(super) fn advance_view(&mut self, dt_secs: f64) -> PlanResult<InputOutcome> {
        let (host, pane) = self.parts_mut();
        host.editor(pane)?.advance_view(dt_secs)
    }

    pub(super) fn advance_frame(&mut self, dt_secs: f64) -> PlanResult<FrameOutcome> {
        self.host_mut().advance_frame(dt_secs)
    }

    pub(super) fn toggle_playback(&mut self) {
        let (host, pane) = self.parts_mut();
        let _ = host.toggle_playback(pane);
    }

    pub(super) fn stop_playback(&mut self) -> PlanResult<()> {
        let (host, pane) = self.parts_mut();
        host.stop(pane).map(|_| ())
    }

    pub(super) fn seek(&mut self, target: TickReal) {
        let (host, pane) = self.parts_mut();
        let _ = host.seek(pane, target);
    }

    pub(super) fn set_loop_enabled(&mut self, enabled: bool) {
        let (host, pane) = self.parts_mut();
        let _ = host.set_loop_enabled(pane, enabled);
    }

    pub(super) fn set_loop_range(&mut self, range: Option<TickRange>) {
        let (host, pane) = self.parts_mut();
        let _ = host.set_loop_range(pane, range);
    }

    pub(super) fn playhead_seek_revision(&self) -> u64 {
        let pane = self.active_pane();
        self.host().playhead_seek_revision(pane).unwrap_or(0)
    }

    pub(super) fn transport_revisions(&self) -> TransportRevisions {
        let pane = self.active_pane();
        self.host().transport_revisions(pane).unwrap_or_default()
    }

    pub(super) fn set_work_range(&mut self, range: Option<TickRange>) {
        let (host, pane) = self.parts_mut();
        let _ = host.set_work_range(pane, range);
    }

    pub(super) fn time_bounds(&self, scope: BoundsScope) -> Result<Option<TimeBounds>> {
        let pane = self.active_pane();
        self.host().time_bounds(pane, scope)
    }

    pub(super) fn mutate_viewport(&mut self, f: impl FnOnce(&mut Viewport2D)) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.mutate_viewport(pane, f)
    }

    pub(super) fn set_view_mode(&mut self, mode: ViewMode) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_view_mode(pane, mode)
    }

    pub(super) fn set_ruler_mode(&mut self, mode: RulerMode) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_ruler_mode(pane, mode)
    }

    pub(super) fn set_secondary_ruler_mode(&mut self, mode: Option<RulerMode>) -> Result<bool> {
        let pane = self.active_pane();
        self.sequences.set_secondary_ruler_mode(pane, mode)
    }

    pub(super) fn toggle_pin_row(&mut self, track: TrackId) -> Result<bool> {
        let pane = self.active_pane();
        self.sequences.toggle_pin_row(pane, track)
    }

    pub(super) fn clear_pinned_rows(&mut self) -> Result<()> {
        let pane = self.active_pane();
        self.sequences.clear_pinned_rows(pane)
    }

    pub(super) fn is_row_pinned(&self, track: TrackId) -> Result<bool> {
        let pane = self.active_pane();
        self.sequences.is_row_pinned(pane, track)
    }

    pub(super) fn auto_key_mode(&self) -> Result<AutoKeyMode> {
        let pane = self.active_pane();
        self.sequences.auto_key_mode(pane)
    }

    pub(super) fn set_auto_key_mode(&mut self, mode: AutoKeyMode) -> Result<()> {
        let pane = self.active_pane();
        self.sequences.set_auto_key_mode(pane, mode)
    }

    pub(super) fn retime_pivot_mode(&self) -> Result<RetimePivotMode> {
        let pane = self.active_pane();
        self.sequences.retime_pivot_mode(pane)
    }

    pub(super) fn set_retime_pivot_mode(&mut self, mode: RetimePivotMode) -> Result<()> {
        let pane = self.active_pane();
        self.sequences.set_retime_pivot_mode(pane, mode)
    }

    pub(super) fn begin_time_extend(&mut self, side: TimeExtendSide, pivot: Tick) -> Result<bool> {
        let pane = self.active_pane();
        self.sequences.begin_time_extend(pane, side, pivot)
    }

    pub(super) fn update_time_extend(&mut self, delta_ticks: i64) -> Result<bool> {
        let pane = self.active_pane();
        self.sequences.update_time_extend(pane, delta_ticks)
    }

    pub(super) fn commit_time_extend(&mut self) -> Result<Option<ApplyReceipt>> {
        let pane = self.active_pane();
        self.sequences.commit_time_extend(pane)
    }

    pub(super) fn cancel_time_extend(&mut self) -> Result<bool> {
        let pane = self.active_pane();
        self.sequences.cancel_time_extend(pane)
    }

    pub(super) fn frame_all(&mut self) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.frame_all(pane)
    }

    pub(super) fn frame_selection(&mut self) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.frame_selection(pane)
    }

    pub(super) fn set_dense_curve_output(&mut self, mode: DenseCurveOutput) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_dense_curve_output(pane, mode)
    }

    pub(super) fn set_retime_cage_enabled(&mut self, enabled: bool) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_retime_cage_enabled(pane, enabled)
    }

    pub(super) fn set_track_filter(&mut self, filter: TrackFilter) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_track_filter(pane, filter)
    }

    pub(super) fn scroll_tracks(&mut self, delta: f32) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.scroll_tracks(pane, delta)
    }

    pub(super) fn set_row_height_anchored(
        &mut self,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_row_height_anchored(pane, new_row_height_px, anchor_y_px)
    }

    pub(super) fn set_layout_anchored(
        &mut self,
        new_layout: RowLayoutConfig,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_layout_anchored(pane, new_layout, anchor_y_px)
    }

    pub(super) fn set_row_height_policy(
        &mut self,
        policy: RowHeightPolicy,
        anchor_y_px: Option<f32>,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_row_height_policy(pane, policy, anchor_y_px)
    }

    pub(super) fn set_track_row_height(
        &mut self,
        track: TrackId,
        height_px: Option<f32>,
        anchor_y_px: Option<f32>,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.set_track_row_height(pane, track, height_px, anchor_y_px)
    }

    pub(super) fn scroll_to_track(
        &mut self,
        track: TrackId,
        alignment: ScrollAlignment,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.scroll_to_track(pane, track, alignment)
    }

    pub(super) fn time_range_bar(
        &self,
        domain: TimeBounds,
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        let pane = self.active_pane();
        self.host().time_range_bar(pane, domain, config)
    }

    pub(super) fn begin_time_range_drag(
        &self,
        domain: TimeBounds,
        config: RangeBarConfig,
        x_px: f32,
    ) -> Result<Option<TimeRangeDrag>> {
        let pane = self.active_pane();
        self.host()
            .begin_time_range_drag(pane, domain, config, x_px)
    }

    pub(super) fn apply_time_range_drag(
        &mut self,
        drag: &TimeRangeDrag,
        x_px: f32,
        min_span: TickReal,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.apply_time_range_drag(pane, drag, x_px, min_span)
    }

    pub(super) fn jump_time_range_bar(
        &mut self,
        domain: TimeBounds,
        config: RangeBarConfig,
        x_px: f32,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.jump_time_range_bar(pane, domain, config, x_px)
    }

    pub(super) fn value_range_bar(
        &self,
        domain: [f64; 2],
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        let pane = self.active_pane();
        self.host().value_range_bar(pane, domain, config)
    }

    pub(super) fn begin_value_range_drag(
        &self,
        domain: [f64; 2],
        config: RangeBarConfig,
        y_px: f32,
    ) -> Result<Option<ValueRangeDrag>> {
        let pane = self.active_pane();
        self.host()
            .begin_value_range_drag(pane, domain, config, y_px)
    }

    pub(super) fn apply_value_range_drag(
        &mut self,
        drag: &ValueRangeDrag,
        y_px: f32,
        min_span: f64,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.apply_value_range_drag(pane, drag, y_px, min_span)
    }

    pub(super) fn jump_value_range_bar(
        &mut self,
        domain: [f64; 2],
        config: RangeBarConfig,
        y_px: f32,
    ) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.jump_value_range_bar(pane, domain, config, y_px)
    }

    pub(super) fn begin_curve_sculpt(&mut self, mode: CurveSculptMode) -> Result<bool> {
        let keys = self.session().selection.keys.clone();
        if keys.is_empty() {
            return Ok(false);
        }
        let (host, pane) = self.parts_mut();
        host.begin_curve_sculpt(pane, &keys, mode).map(|_| true)
    }

    pub(super) fn update_curve_sculpt(&mut self, factor: f64) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.update_curve_sculpt(pane, factor)
    }

    pub(super) fn commit_curve_sculpt(&mut self) -> Result<Option<ApplyReceipt>> {
        let (host, pane) = self.parts_mut();
        host.commit_curve_sculpt(pane)
    }

    pub(super) fn cancel_curve_sculpt(&mut self) -> Result<bool> {
        let (host, pane) = self.parts_mut();
        host.cancel_curve_sculpt(pane)
    }

    pub(super) fn drill_into_clip(&mut self, track: TrackId, clip: ClipId) -> Result<DocId> {
        let pane = self.active_pane();
        self.sequences.drill_into_clip(pane, track, clip)
    }

    pub(super) fn pop_subsequence(&mut self) -> Result<Option<DocId>> {
        self.sequences.pop_subsequence()
    }

    pub(super) fn pop_to_depth(&mut self, depth: usize) -> Result<usize> {
        self.sequences.pop_to_depth(depth)
    }

    #[cfg(feature = "binary")]
    pub(super) fn reload_doc(&mut self, doc: TimelineDoc, viewport: Viewport2D) -> Result<()> {
        let caps = self.edit_capabilities();
        let key_map = self.session().key_map.clone();
        let profile = self.session().profile;
        let mut seq = SequenceWorkspace::with_name(doc, "Main", viewport)?;
        if let Some(pane) = seq.active_primary_pane() {
            let host = seq.active_host_mut();
            let _ = host.set_edit_capabilities(pane, caps);
            let _ = host.set_key_map(pane, key_map);
            if let Some(p) = host.pane_mut(pane) {
                p.session_mut().profile = profile;
                #[cfg(feature = "nle")]
                {
                    p.session_mut().ripple_options.preview =
                        dopesheet::nle::RipplePreviewMode::LiveReflow;
                }
            }
        }
        self.sequences = seq;
        Ok(())
    }
}
