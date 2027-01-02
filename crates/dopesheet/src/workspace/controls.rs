//! Controls shared by a single-pane workspace and a borrowed pane editor.
use super::{
    ApplyReceipt, DopesheetWorkspace, EditDelta, EditOutcome, KeyClipboard, KeyId, MultiViewHost,
    Result, SessionId, TimelineEditor, TrackId, Viewport2D,
};
use crate::{
    BoundsScope, CommitDecision, CommitKind, CommitPolicy, DenseCurveOutput, EvalInterval,
    HistoryPolicy, OutlinerCommand, PendingTransaction, PlanResult, PublishedTransaction,
    RangeBarConfig, RangeBarGeometry, SeekCause, SnapshotUpdate, TickRange, TickReal, TimeBounds,
    TimeRangeDrag, TimelineCommand, TimelineUndoRecord, TransportRevisions, ValueRangeDrag,
    interaction::{GestureCancellation, InputOutcome, TimelineInput},
};
use crate::{
    ClipFieldEdit, ClipId, CoalesceKey, KeyFieldEdit, KeyMap, MarkerFieldEdit, MarkerId,
    RowHeightPolicy, time::ruler::RulerMode, view::ViewMode,
};

impl DopesheetWorkspace {
    fn parts(&self) -> (&MultiViewHost, SessionId) {
        (&self.host, self.id)
    }
}

macro_rules! pane_controls {
    ($ty:ty) => {
        impl $ty {
            pub fn commit_policy(&self) -> CommitPolicy {
                self.parts().0.commit_policy()
            }
            pub fn set_commit_policy(&mut self, policy: CommitPolicy) {
                self.parts_mut().0.set_commit_policy(policy);
            }
            pub fn history_policy(&self) -> HistoryPolicy {
                self.parts().0.history_policy()
            }
            pub fn set_history_policy(&mut self, policy: HistoryPolicy) {
                self.parts_mut().0.set_history_policy(policy);
            }
            pub fn pending_transaction(&self) -> Option<&PendingTransaction> {
                self.parts().0.pending_transaction()
            }
            pub fn accept_pending(&mut self) -> Result<Option<PublishedTransaction>> {
                self.parts_mut().0.accept_pending()
            }
            pub fn reject_pending(&mut self) -> Result<GestureCancellation> {
                self.parts_mut().0.reject_pending()
            }
            pub fn pending_undo_count(&self) -> usize {
                self.parts().0.pending_undo_count()
            }
            pub fn take_undo_record(&mut self) -> Option<TimelineUndoRecord> {
                self.parts_mut().0.take_undo_record()
            }
            pub fn drain_undo_records(
                &mut self,
            ) -> alloc::collections::vec_deque::Drain<'_, TimelineUndoRecord> {
                self.parts_mut().0.drain_undo_records()
            }
            pub fn check_replay_undo(&self, record: &TimelineUndoRecord) -> Result<()> {
                self.parts().0.check_replay_undo(record)
            }
            #[allow(clippy::result_large_err)]
            pub fn try_replay_undo(
                &mut self,
                record: TimelineUndoRecord,
            ) -> core::result::Result<PublishedTransaction, (crate::CoreError, TimelineUndoRecord)>
            {
                self.parts_mut().0.try_replay_undo(record)
            }
            pub fn replay_undo(
                &mut self,
                record: TimelineUndoRecord,
            ) -> Result<PublishedTransaction> {
                self.parts_mut().0.replay_undo(record)
            }
            #[cfg(feature = "nle")]
            pub fn apply_edit_plan(
                &mut self,
                plan: crate::EditPlan,
                kind: CommitKind,
                label: &str,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_edit_plan(Some(id), plan, kind, label)
            }
            pub fn apply_prepared(
                &mut self,
                prepared: crate::PreparedEdit,
                kind: CommitKind,
                label: &str,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_prepared_from(Some(id), prepared, kind, label)
            }
            pub fn apply_external_delta(
                &mut self,
                delta: &EditDelta,
                kind: CommitKind,
                label: &str,
            ) -> Result<Option<PublishedTransaction>> {
                let (host, id) = self.parts_mut();
                host.apply_external_delta(Some(id), delta, kind, label)
            }
            pub fn dispatch_input_with_gate(
                &mut self,
                input: TimelineInput,
                gate: impl FnMut(&PendingTransaction) -> CommitDecision,
            ) -> PlanResult<(InputOutcome, Option<PublishedTransaction>)> {
                if matches!(input, TimelineInput::TickDt(_)) {
                    return Ok((self.handle_input(input)?, None));
                }
                let (host, id) = self.parts_mut();
                host.dispatch_input_with_gate(id, input, gate)
            }
            pub fn execute_command_with_gate(
                &mut self,
                command: TimelineCommand,
                gate: impl FnMut(&PendingTransaction) -> CommitDecision,
            ) -> PlanResult<(InputOutcome, Option<PublishedTransaction>)> {
                let (host, id) = self.parts_mut();
                host.execute_command_with_gate(id, command, gate)
            }
            pub fn execute_outliner_command_with_gate(
                &mut self,
                command: OutlinerCommand,
                gate: impl FnMut(&PendingTransaction) -> CommitDecision,
            ) -> Result<(InputOutcome, Option<PublishedTransaction>)> {
                let (host, id) = self.parts_mut();
                host.execute_outliner_command_with_gate(id, command, gate)
            }
            pub fn playhead_seek_revision(&self) -> u64 {
                self.session().playhead_seek_revision()
            }
            pub fn transport_revisions(&self) -> TransportRevisions {
                self.session().transport_revisions()
            }
            pub fn last_seek_cause(&self) -> Option<SeekCause> {
                self.session().last_seek_cause()
            }
            pub fn seek_with_cause(&mut self, target: TickReal, cause: SeekCause) -> EvalInterval {
                let (host, id) = self.parts_mut();
                host.seek_with_cause(id, target, cause)
                    .expect("live pane transport")
            }
            pub fn set_speed(&mut self, speed: f64) {
                let (host, id) = self.parts_mut();
                host.set_speed(id, speed).expect("live pane transport");
            }
            pub fn step_frame(&mut self, delta_frames: i64) -> Result<EvalInterval> {
                let (host, id) = self.parts_mut();
                host.step_frame(id, delta_frames)
            }
            pub fn work_range(&self) -> Option<TickRange> {
                self.session().work_range()
            }
            pub fn set_work_range(&mut self, range: Option<TickRange>) {
                self.session_mut().set_work_range(range);
            }
            pub fn time_bounds(&self, scope: BoundsScope) -> Result<Option<TimeBounds>> {
                self.session().time_bounds(self.doc(), scope)
            }
            pub fn begin_breakdown_scrub(
                &mut self,
                tracks: &[TrackId],
                at_tick: crate::Tick,
                tangent_mode: Option<crate::curve::TangentMode>,
            ) -> Result<crate::LeaseId> {
                let (host, id) = self.parts_mut();
                host.begin_breakdown_scrub(id, tracks, at_tick, tangent_mode)
            }
            pub fn update_breakdown_scrub(&mut self, factor: f64) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.update_breakdown_scrub(id, factor)
            }
            pub fn begin_curve_sculpt(
                &mut self,
                keys: &[(TrackId, KeyId)],
                mode: crate::CurveSculptMode,
            ) -> Result<crate::LeaseId> {
                let (host, id) = self.parts_mut();
                host.begin_curve_sculpt(id, keys, mode)
            }
            pub fn update_curve_sculpt(&mut self, factor: f64) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.update_curve_sculpt(id, factor)
            }
            pub fn commit_curve_sculpt(&mut self) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.commit_curve_sculpt(id)
            }
            pub fn cancel_curve_sculpt(&mut self) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.cancel_curve_sculpt(id)
            }
            pub fn begin_time_extend(
                &mut self,
                side: crate::TimeExtendSide,
                pivot: crate::Tick,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.begin_time_extend(id, side, pivot)
            }
            pub fn update_time_extend(&mut self, delta_ticks: i64) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.update_time_extend(id, delta_ticks)
            }
            pub fn commit_time_extend(&mut self) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.commit_time_extend(id)
            }
            pub fn cancel_time_extend(&mut self) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.cancel_time_extend(id)
            }
            pub fn active_compound_edit(
                &self,
            ) -> Option<(SessionId, &crate::studio::CompoundEditSession)> {
                let (host, _) = self.parts();
                host.active_compound_edit()
            }
            pub fn begin_compound_edit(
                &mut self,
                snapshot: &crate::studio::CompoundInspectorSnapshot,
            ) -> Result<()> {
                let (host, id) = self.parts_mut();
                host.begin_compound_edit(id, snapshot)
            }
            pub fn update_compound_edit(&mut self, values: &[f64], dirty_mask: u8) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.update_compound_edit(id, values, dirty_mask)
            }
            pub fn commit_compound_edit(&mut self, label: &str) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.commit_compound_edit(id, label)
            }
            pub fn cancel_compound_edit(&mut self) -> Result<bool> {
                let (host, _) = self.parts_mut();
                host.cancel_compound_edit()
            }
            pub fn jump_history_stamped_from(
                &mut self,
                stamp: crate::HistoryJumpStamp,
                position: usize,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.jump_history_stamped_from(id, stamp, position)
            }
            pub fn capture_ghost_curves(&mut self, tracks: &[TrackId]) -> Result<usize> {
                let (host, id) = self.parts_mut();
                host.capture_ghost_curves(id, tracks)
            }
            pub fn toggle_ghost_curves(&mut self) -> bool {
                self.session_mut().toggle_ghost_curves()
            }
            pub fn clear_ghost_curves(&mut self) {
                self.session_mut().clear_ghost_curves();
            }
            pub fn restore_ghost_curve(&mut self, track: TrackId) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.restore_ghost_curve(id, track)
            }
            pub fn toggle_pin_curve(&mut self, track: TrackId) -> bool {
                let (host, id) = self.parts_mut();
                host.toggle_pin_curve(id, track).expect("live pane")
            }
            pub fn clear_pinned_curves(&mut self) {
                let (host, id) = self.parts_mut();
                host.clear_pinned_curves(id).expect("live pane");
            }
            pub fn set_curve_isolation(&mut self, mode: crate::CurveIsolationMode) {
                let (host, id) = self.parts_mut();
                host.set_curve_isolation(id, mode).expect("live pane");
            }
            pub fn toggle_pin_row(&mut self, track: TrackId) -> bool {
                let (host, id) = self.parts_mut();
                host.toggle_pin_row(id, track).expect("live pane")
            }
            pub fn set_pinned_rows(&mut self, tracks: &[TrackId]) {
                let (host, id) = self.parts_mut();
                host.set_pinned_rows(id, tracks).expect("live pane");
            }
            pub fn clear_pinned_rows(&mut self) {
                let (host, id) = self.parts_mut();
                host.clear_pinned_rows(id).expect("live pane");
            }
            pub fn is_row_pinned(&self, track: TrackId) -> bool {
                self.session().is_row_pinned(track)
            }
            pub fn auto_key_mode(&self) -> crate::AutoKeyMode {
                self.session().auto_key_mode
            }
            pub fn set_auto_key_mode(&mut self, mode: crate::AutoKeyMode) {
                let (host, id) = self.parts_mut();
                host.set_auto_key_mode(id, mode).expect("live pane");
            }
            pub fn apply_auto_key(
                &mut self,
                changes: &[crate::AutoKeyChange],
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_auto_key(id, changes)
            }
            pub fn retime_pivot_mode(&self) -> crate::RetimePivotMode {
                self.session().retime_pivot_mode
            }
            pub fn set_retime_pivot_mode(&mut self, mode: crate::RetimePivotMode) {
                let (host, id) = self.parts_mut();
                host.set_retime_pivot_mode(id, mode).expect("live pane");
            }
            pub fn tool_mode(&self) -> crate::EditToolMode {
                self.session().tool_mode
            }
            pub fn set_tool_mode(&mut self, mode: crate::EditToolMode) {
                let (host, id) = self.parts_mut();
                host.set_tool_mode(id, mode).expect("live pane");
            }
            pub fn context_range(&self) -> Option<TickRange> {
                self.session().context_range()
            }
            pub fn set_context_range(&mut self, range: Option<TickRange>) {
                self.session_mut().set_context_range(range);
            }
            pub fn update_snapshot_detailed(&mut self) -> Result<SnapshotUpdate<'_>> {
                let (host, id) = self.parts_mut();
                host.update_snapshot_detailed(id)
            }
            pub fn set_dense_curve_output(&mut self, mode: DenseCurveOutput) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_dense_curve_output(id, mode)
            }
            pub fn time_window(&self) -> Result<TimeBounds> {
                let (host, id) = self.parts();
                host.time_window(id)
            }
            pub fn value_window(&self) -> [f64; 2] {
                let vp = &self.session().viewport;
                [vp.value_min, vp.value_max]
            }
            pub fn set_time_window(&mut self, bounds: TimeBounds) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_time_window(id, bounds)
            }
            pub fn time_range_bar(
                &self,
                domain: TimeBounds,
                config: RangeBarConfig,
            ) -> Result<RangeBarGeometry> {
                let (host, id) = self.parts();
                host.time_range_bar(id, domain, config)
            }
            pub fn begin_time_range_drag(
                &self,
                domain: TimeBounds,
                config: RangeBarConfig,
                x_px: f32,
            ) -> Result<Option<TimeRangeDrag>> {
                let (host, id) = self.parts();
                host.begin_time_range_drag(id, domain, config, x_px)
            }
            pub fn apply_time_range_drag(
                &mut self,
                drag: &TimeRangeDrag,
                x_px: f32,
                min_span: TickReal,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.apply_time_range_drag(id, drag, x_px, min_span)
            }
            pub fn jump_time_range_bar(
                &mut self,
                domain: TimeBounds,
                config: RangeBarConfig,
                x_px: f32,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.jump_time_range_bar(id, domain, config, x_px)
            }
            pub fn value_range_bar(
                &self,
                domain: [f64; 2],
                config: RangeBarConfig,
            ) -> Result<RangeBarGeometry> {
                let (host, id) = self.parts();
                host.value_range_bar(id, domain, config)
            }
            pub fn begin_value_range_drag(
                &self,
                domain: [f64; 2],
                config: RangeBarConfig,
                y_px: f32,
            ) -> Result<Option<ValueRangeDrag>> {
                let (host, id) = self.parts();
                host.begin_value_range_drag(id, domain, config, y_px)
            }
            pub fn apply_value_range_drag(
                &mut self,
                drag: &ValueRangeDrag,
                y_px: f32,
                min_span: f64,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.apply_value_range_drag(id, drag, y_px, min_span)
            }
            pub fn jump_value_range_bar(
                &mut self,
                domain: [f64; 2],
                config: RangeBarConfig,
                y_px: f32,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.jump_value_range_bar(id, domain, config, y_px)
            }
            pub fn mutate_viewport(
                &mut self,
                mutate: impl FnOnce(&mut Viewport2D),
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.mutate_viewport(id, mutate)
            }
            pub fn set_view_mode(&mut self, mode: ViewMode) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_view_mode(id, mode)
            }
            pub fn set_ruler_mode(&mut self, mode: RulerMode) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_ruler_mode(id, mode)
            }
            pub fn set_secondary_ruler_mode(&mut self, mode: Option<RulerMode>) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_secondary_ruler_mode(id, mode)
            }
            pub fn set_retime_cage_enabled(&mut self, enabled: bool) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_retime_cage_enabled(id, enabled)
            }
            pub fn set_row_height_policy(
                &mut self,
                policy: RowHeightPolicy,
                anchor_y_px: Option<f32>,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_row_height_policy(id, policy, anchor_y_px)
            }
            pub fn set_track_row_height(
                &mut self,
                track: TrackId,
                height_px: Option<f32>,
                anchor_y_px: Option<f32>,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_track_row_height(id, track, height_px, anchor_y_px)
            }
            pub fn set_key_map(&mut self, key_map: KeyMap) -> Result<()> {
                let (host, id) = self.parts_mut();
                host.set_key_map(id, key_map)
            }
            pub fn clipboard(&self) -> Option<&KeyClipboard> {
                self.parts().0.clipboard()
            }
            pub fn set_clipboard(&mut self, clipboard: Option<KeyClipboard>) {
                self.parts_mut().0.set_clipboard(clipboard);
            }
            pub fn break_history_coalescing(&mut self) {
                self.parts_mut().0.break_history_coalescing();
            }
            pub fn apply_edit_coalesced(
                &mut self,
                delta: &EditDelta,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_edit_from_coalesced(id, delta, label, coalesce)
            }
            pub fn apply_outcome_coalesced(
                &mut self,
                outcome: EditOutcome,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_outcome_from_coalesced(id, outcome, label, coalesce)
            }
            /// Check the supplied origin against this editor's bound pane.
            pub fn apply_edit_from_coalesced(
                &mut self,
                origin: SessionId,
                delta: &EditDelta,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                self.check_origin(origin)?;
                self.apply_edit_coalesced(delta, label, coalesce)
            }

            /// Check the supplied origin against this editor's bound pane.
            pub fn apply_outcome_from_coalesced(
                &mut self,
                origin: SessionId,
                outcome: EditOutcome,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                self.check_origin(origin)?;
                self.apply_outcome_coalesced(outcome, label, coalesce)
            }

            fn check_origin(&self, origin: SessionId) -> Result<()> {
                if self.parts().1 != origin {
                    return Err(crate::CoreError::InvalidHandle("timeline pane"));
                }
                Ok(())
            }

            pub fn apply_key_field_edit(
                &mut self,
                track: TrackId,
                key: KeyId,
                edit: KeyFieldEdit,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_key_field_edit(id, track, key, edit, coalesce)
            }
            pub fn apply_clip_field_edit(
                &mut self,
                clip: ClipId,
                edit: ClipFieldEdit,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_clip_field_edit(id, clip, edit, coalesce)
            }
            pub fn apply_marker_field_edit(
                &mut self,
                marker: MarkerId,
                edit: MarkerFieldEdit,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_marker_field_edit(id, marker, edit, coalesce)
            }
        }
    };
}

pane_controls!(DopesheetWorkspace);
pane_controls!(TimelineEditor<'_>);
