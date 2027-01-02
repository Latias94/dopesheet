//! Single-view and controlled multi-view authoring workspaces.

mod controls;
mod host;
mod intervals;
mod subsequence;
pub use host::{
    CommitDecision, CommitPolicy, FrameOutcome, HistoryPolicy, MultiViewHost, PendingTransaction,
    PublishedTransaction, SnapshotUpdate, TimelinePaneView,
};
pub use intervals::{ClockBinding, ClockGroupId, PanePlaybackInterval, PlaybackIntervals};
pub use subsequence::{SequenceInputOutcome, SequenceSlot, SequenceWorkspace};

use crate::curve::{
    BakeOptions, Interpolation, SimplifyOptions, SmoothOptions, TangentMode, plan_bake_curve,
    plan_clean_redundant_keys, plan_resample_curve, plan_simplify_curve, plan_smooth_curve,
};
use crate::error::Result;
use crate::eval::EvalInterval;
use crate::id::{DocId, DocumentStamp, KeyId, SessionId, TrackId};
use crate::interaction::{
    EditPolicy, GestureCancellation, GestureKind, HitTarget, InputOutcome, KeyClipboard,
    MirrorAxis, PasteOptions, PlaybackController, PointerButton, QuantizeGrid, SelectionSet,
    TimelineInput, TimelineSession, plan_breakdown_tween, plan_copy_keys, plan_duplicate_keys,
    plan_mirror_keys, plan_move_sibling, plan_move_track, plan_paste_keys, plan_quantize_keys,
    plan_set_key_tangents,
};
use crate::model::preview::{KeyCollisionPolicy, ReadView};
use crate::model::{TimelineDoc, TrackFlags};
use crate::nle::PlanResult;
use crate::time::{Tick, TickRange, TickReal};
use crate::transaction::{ApplyReceipt, EditDelta, EditOutcome, HistoryStack};
use crate::view::{
    RowLayoutConfig, RowMetrics, TimelineViewSnapshot, TrackFilter, UpdatedLayers, Viewport2D,
    VisibleTrackRow,
};
use crate::{
    CommitSummary, EditCapabilities, HistoryJumpStamp, HistoryLimits, InteractionProfile,
    LayerRevisions, PaneQuery, ScrollAlignment, TimelineCommand,
};
use alloc::vec::Vec;

/// Commands shared by outliner menus, headers and keyboard navigation.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutlinerCommand {
    SelectTrack {
        track: TrackId,
        intent: crate::interaction::SelectionIntent,
    },
    ToggleCollapsed(TrackId),
    ToggleFlag {
        track: TrackId,
        flag: TrackFlags,
    },
    MoveTrack {
        track: TrackId,
        parent: Option<TrackId>,
        index: usize,
    },
    MoveSibling {
        track: TrackId,
        forward: bool,
    },
    RevealTrack {
        track: TrackId,
        alignment: ScrollAlignment,
    },
}

/// Single-view workspace. The one pane lives for the entire workspace lifetime.
#[derive(Debug)]
pub struct DopesheetWorkspace {
    host: MultiViewHost,
    id: SessionId,
}

impl DopesheetWorkspace {
    /// # Panics
    /// Panics if the viewport is invalid. Use this type's `try_new` for fallible input.
    #[must_use]
    pub fn new(doc_id: DocId, viewport: Viewport2D) -> Self {
        Self::try_new(doc_id, viewport).expect("invalid initial timeline viewport")
    }

    pub fn try_new(doc_id: DocId, viewport: Viewport2D) -> Result<Self> {
        Self::from_doc(TimelineDoc::new(doc_id), viewport)
    }

    pub fn from_doc(doc: TimelineDoc, viewport: Viewport2D) -> Result<Self> {
        viewport.validate_for_projection()?;
        let mut host = MultiViewHost::from_doc(doc)?;
        let id = host.create_pane(viewport)?;
        Ok(Self { host, id })
    }

    pub fn reload_doc(&mut self, doc: TimelineDoc) -> Result<()> {
        self.host.reload_doc(doc)
    }

    pub fn editor(&mut self) -> TimelineEditor<'_> {
        TimelineEditor::Workspace(self)
    }

    pub const fn doc(&self) -> &TimelineDoc {
        self.host.doc()
    }

    pub fn doc_mut(&mut self) -> &mut TimelineDoc {
        self.host.doc_mut()
    }

    pub const fn stamp(&self) -> DocumentStamp {
        self.host.stamp()
    }

    pub fn last_commit(&self) -> Option<&CommitSummary> {
        self.host.last_commit()
    }

    pub const fn history(&self) -> &HistoryStack {
        self.host.history()
    }

    pub const fn history_limits(&self) -> HistoryLimits {
        self.history().limits()
    }

    pub fn set_history_limits(&mut self, limits: HistoryLimits) {
        self.host.set_history_limits(limits);
    }

    pub fn edit_capabilities(&self) -> EditCapabilities {
        self.session().edit_capabilities()
    }

    pub fn set_edit_capabilities(
        &mut self,
        capabilities: EditCapabilities,
    ) -> Result<GestureCancellation> {
        self.host.set_edit_capabilities(self.id, capabilities)
    }

    pub fn interaction_profile(&self) -> InteractionProfile {
        self.session().profile
    }

    pub fn set_interaction_profile(&mut self, profile: InteractionProfile) {
        self.session_mut().set_interaction_profile(profile);
    }

    pub fn execute_command(&mut self, command: TimelineCommand) -> PlanResult<InputOutcome> {
        self.editor().execute_command(command)
    }

    fn pane(&self) -> &TimelinePaneView {
        self.host.pane(self.id).expect("permanent workspace pane")
    }

    pub fn session(&self) -> &TimelineSession {
        self.pane().session()
    }

    pub fn session_mut(&mut self) -> &mut TimelineSession {
        self.host
            .pane_mut(self.id)
            .expect("permanent workspace pane")
            .session_mut()
    }

    pub fn header_rows(&self) -> &[VisibleTrackRow] {
        self.pane().header_rows()
    }

    pub fn header_row_metrics(&self) -> RowMetrics {
        self.pane().header_row_metrics()
    }

    pub fn header_rows_revision(&self) -> u64 {
        self.pane().header_rows_revision()
    }

    pub fn layer_revisions(&self) -> LayerRevisions {
        self.pane().layer_revisions()
    }

    pub fn pane_query(&self) -> Result<PaneQuery<'_>> {
        self.session().pane_query(self.doc())
    }

    pub fn primary_editable_curve(&self) -> Option<TrackId> {
        self.session().primary_editable_curve(self.doc())
    }

    pub fn execute_outliner_command(&mut self, cmd: OutlinerCommand) -> Result<InputOutcome> {
        let (host, id) = self.parts_mut();
        host.execute_outliner_command(id, cmd)
    }

    pub fn scroll_to_track(&mut self, track: TrackId, alignment: ScrollAlignment) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.scroll_to_track(id, track, alignment)
    }

    pub fn set_row_height_anchored(
        &mut self,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.set_row_height_anchored(id, new_row_height_px, anchor_y_px)
    }

    pub fn set_layout_anchored(
        &mut self,
        new_layout: RowLayoutConfig,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.set_layout_anchored(id, new_layout, anchor_y_px)
    }

    pub fn reconcile_viewport(&mut self) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.reconcile_viewport(id)
    }

    pub fn snapshot(&self) -> &TimelineViewSnapshot {
        self.pane().snapshot()
    }

    pub fn playback(&self) -> PlaybackController {
        *self.session().playback()
    }

    pub fn set_playback(&mut self, playback: PlaybackController) {
        self.host.set_playback(playback);
    }

    // Single-view clients may also edit session.playback directly.
    fn parts_mut(&mut self) -> (&mut MultiViewHost, SessionId) {
        self.host.mirror_shared_playback(self.id);
        (&mut self.host, self.id)
    }

    pub fn reconcile_external_doc_edit(&mut self) -> Result<()> {
        self.host.reconcile_external_doc_edit()
    }

    pub fn sync_session(&mut self) -> Result<()> {
        let (host, id) = self.parts_mut();
        host.sync_pane(id)?;
        Ok(())
    }

    /// Produce a controlled action or a sparse pending lease without publishing.
    pub fn handle_input(&mut self, input: TimelineInput) -> PlanResult<InputOutcome> {
        let (host, id) = self.parts_mut();
        if matches!(input, TimelineInput::TickDt(_)) {
            host.controlled_input(id, input, true)
        } else {
            host.handle_input(id, input)
        }
    }
    pub fn dispatch_input(&mut self, input: TimelineInput) -> PlanResult<InputOutcome> {
        if matches!(input, TimelineInput::TickDt(_)) {
            return self.handle_input(input);
        }
        let (host, id) = self.parts_mut();
        host.dispatch_input(id, input)
    }
    pub fn stop(&mut self) -> PlanResult<InputOutcome> {
        self.editor().stop()
    }
    pub fn play(&mut self) {
        self.editor().play();
    }
    pub fn pause(&mut self) {
        self.editor().pause();
    }
    pub fn toggle_playback(&mut self) {
        self.editor().toggle_playback();
    }
    pub fn seek(&mut self, tick: TickReal) -> EvalInterval {
        self.editor().seek(tick)
    }
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        self.editor().set_loop_enabled(enabled);
    }
    pub fn set_loop_range(&mut self, range: Option<TickRange>) {
        self.editor().set_loop_range(range);
    }
    pub fn toggle_loop(&mut self, default_range: Option<TickRange>) {
        self.editor().toggle_loop(default_range);
    }
    pub fn step_playback(&mut self, dt_secs: f64) -> Result<EvalInterval> {
        let (host, id) = self.parts_mut();
        host.mirror_shared_playback(id);
        host.step_playback(dt_secs)
    }

    /// Advances playback and clockless view motion (`EdgeAutoPan`, `ViewportAnimator`,
    /// `PlayheadFollowMode`) by `dt_secs` wall-clock seconds.
    pub fn advance_frame(&mut self, dt_secs: f64) -> PlanResult<FrameOutcome> {
        let (host, id) = self.parts_mut();
        host.mirror_shared_playback(id);
        host.advance_frame(dt_secs)
    }

    /// Advances only clockless wall-clock UI view motion (`EdgeAutoPan`, `ViewportAnimator`,
    /// `PlayheadFollowMode`) without stepping playback clocks.
    pub fn advance_view(&mut self, dt_secs: f64) -> PlanResult<InputOutcome> {
        let (host, id) = self.parts_mut();
        host.reconcile_external_doc_edit()?;
        let (doc, pane) = host.prepare_input(id)?;
        let out = pane.session_mut().advance_view(doc, dt_secs)?;
        host.mirror_shared_playback(id);
        Ok(out)
    }

    pub fn edit_policy(&self) -> EditPolicy {
        self.session().edit_policy()
    }

    pub fn active_gesture(&self) -> Option<GestureKind> {
        self.session().active_gesture()
    }

    pub fn has_active_mutation(&self) -> bool {
        self.session().has_active_mutation()
    }

    pub fn captured_button(&self) -> Option<PointerButton> {
        self.session().captured_button()
    }

    pub fn set_edit_policy(&mut self, policy: EditPolicy) -> Result<GestureCancellation> {
        self.editor().set_edit_policy(policy)
    }

    /// Drain a pending release before the next input event.
    pub fn take_pending_capture_release(&mut self) -> crate::CaptureEffect {
        self.session_mut().take_pending_capture_release()
    }

    pub fn cancel_gesture(&mut self) -> Result<GestureCancellation> {
        self.editor().cancel_gesture()
    }

    pub fn commit_active_gesture(&mut self) -> Result<Option<ApplyReceipt>> {
        self.editor().commit_active_gesture()
    }

    pub fn apply_input_outcome(
        &mut self,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        self.host.apply_input_outcome(self.id, outcome)
    }

    pub fn frame_all(&mut self) -> Result<bool> {
        self.editor().frame_all()
    }

    pub fn frame_selection(&mut self) -> Result<bool> {
        self.editor().frame_selection()
    }

    pub fn frame_visible(&mut self) -> Result<bool> {
        self.editor().frame_visible()
    }

    pub fn hit_test_point(&mut self, px: (f32, f32)) -> Result<Option<HitTarget>> {
        self.editor().hit_test_point(px)
    }

    pub fn rebuild_snapshot(&mut self) -> Result<&TimelineViewSnapshot> {
        let (host, id) = self.parts_mut();
        host.rebuild_snapshot(id)
    }

    pub fn update_snapshot(&mut self) -> Result<(UpdatedLayers, &TimelineViewSnapshot)> {
        let (host, id) = self.parts_mut();
        host.update_snapshot(id)
    }

    pub fn project_track_rows(&mut self, out: &mut Vec<VisibleTrackRow>) -> Result<RowMetrics> {
        self.editor().project_track_rows(out)
    }

    pub fn toggle_collapsed(&mut self, track: TrackId) -> Result<bool> {
        self.editor().toggle_collapsed(track)
    }

    pub fn set_track_filter(&mut self, filter: TrackFilter) -> Result<bool> {
        self.editor().set_track_filter(filter)
    }

    pub fn scroll_tracks(&mut self, delta_px: f32) -> Result<bool> {
        self.editor().scroll_tracks(delta_px)
    }

    pub fn clamp_track_scroll(&mut self) -> Result<bool> {
        self.editor().clamp_track_scroll()
    }

    pub fn apply_edit(&mut self, delta: &EditDelta, label: &str) -> Result<Option<ApplyReceipt>> {
        self.editor().apply_edit(delta, label)
    }

    pub fn apply_outcome(
        &mut self,
        outcome: EditOutcome,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        self.editor().apply_outcome(outcome, label)
    }

    pub fn move_track(
        &mut self,
        track: TrackId,
        parent: Option<TrackId>,
        index: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.editor().move_track(track, parent, index)
    }

    pub fn move_sibling(&mut self, track: TrackId, forward: bool) -> Result<Option<ApplyReceipt>> {
        self.editor().move_sibling(track, forward)
    }

    pub fn can_undo(&self) -> bool {
        self.undo_label().is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.redo_label().is_some()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.edit_capabilities()
            .contains(EditCapabilities::HISTORY)
            .then(|| self.host.undo_label())
            .flatten()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.edit_capabilities()
            .contains(EditCapabilities::HISTORY)
            .then(|| self.host.redo_label())
            .flatten()
    }

    pub fn undo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.editor().undo()
    }

    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.editor().redo()
    }

    pub fn jump_history(
        &mut self,
        expected_stamp: DocumentStamp,
        target_position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc().validate_stamp(expected_stamp)?;
        self.editor().jump_history(expected_stamp, target_position)
    }

    pub fn jump_history_stamped(
        &mut self,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.editor().jump_history_stamped(stamp, position)
    }

    /// Copies the currently selected keys into a value-owned [`KeyClipboard`].
    pub fn copy_selection(&self) -> Result<KeyClipboard> {
        self.host.copy_selection_from(self.id)
    }

    /// Pastes a [`KeyClipboard`] into the document in one atomic undoable edit.
    pub fn paste_keys(
        &mut self,
        clipboard: &KeyClipboard,
        options: PasteOptions<'_>,
    ) -> Result<bool> {
        self.editor().paste_keys(clipboard, options)
    }

    /// Duplicates the current key selection at a signed tick `offset` in one undoable edit.
    pub fn duplicate_selection(
        &mut self,
        offset: Tick,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        self.host.require_capabilities(
            self.id,
            EditCapabilities::KEY_EDIT | EditCapabilities::CLIPBOARD,
        )?;
        let outcome = plan_duplicate_keys(
            self.doc(),
            &self.session().selection,
            offset,
            collision_policy,
        )?;
        Ok(self
            .host
            .insert_keys(Some(self.id), outcome, "Duplicate keys")?
            .is_some())
    }

    /// Mirrors the current key selection across time or value in one undoable edit.
    pub fn mirror_selection(&mut self, axis: MirrorAxis) -> Result<bool> {
        let outcome = plan_mirror_keys(self.doc(), &self.session().selection, axis)?;
        Ok(self.apply_outcome(outcome, "Mirror keys")?.is_some())
    }

    /// Quantizes the current key selection onto `grid` in one undoable edit.
    pub fn quantize_selection(
        &mut self,
        grid: QuantizeGrid,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome = plan_quantize_keys(
            self.doc(),
            &self.session().selection,
            grid,
            collision_policy,
        )?;
        Ok(self.apply_outcome(outcome, "Quantize keys")?.is_some())
    }

    /// Updates interpolation and/or tangent mode on selected curve keys in one undoable edit.
    pub fn set_selection_tangents(
        &mut self,
        interp: Option<Interpolation>,
        tangent_mode: Option<TangentMode>,
        recalc_neighbors: bool,
    ) -> Result<bool> {
        let outcome = plan_set_key_tangents(
            self.doc(),
            &self.session().selection,
            interp,
            tangent_mode,
            recalc_neighbors,
        )?;
        Ok(self.apply_outcome(outcome, "Set key tangents")?.is_some())
    }

    /// Inserts or updates breakdown/tween keys across `tracks` at `at_tick` in one undoable edit.
    pub fn breakdown_tween(
        &mut self,
        tracks: &[TrackId],
        at_tick: Tick,
        factor: f64,
        tangent_mode: Option<TangentMode>,
    ) -> Result<bool> {
        let outcome = plan_breakdown_tween(self.doc(), tracks, at_tick, factor, tangent_mode)?;
        Ok(self.apply_outcome(outcome, "Breakdown tween")?.is_some())
    }

    /// Bakes a scalar curve track over `options` in one undoable edit.
    pub fn bake_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_bake_curve(self.doc(), track, view, options)?;
        Ok(self.apply_outcome(outcome, "Bake curve")?.is_some())
    }

    /// Resamples a scalar curve track over `options` in one undoable edit.
    pub fn resample_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_resample_curve(self.doc(), track, view, options)?;
        Ok(self.apply_outcome(outcome, "Resample curve")?.is_some())
    }

    /// Simplifies a scalar curve track (or inclusive tick subrange) in one undoable edit.
    pub fn simplify_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        pinned: &[KeyId],
        options: SimplifyOptions,
    ) -> Result<bool> {
        let outcome = plan_simplify_curve(self.doc(), track, bounds, pinned, options)?;
        Ok(self.apply_outcome(outcome, "Simplify curve")?.is_some())
    }

    /// Applies a denoising smooth filter to a scalar curve track in one undoable edit.
    pub fn smooth_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        options: SmoothOptions,
    ) -> Result<bool> {
        let outcome = plan_smooth_curve(self.doc(), track, bounds, options)?;
        Ok(self.apply_outcome(outcome, "Smooth curve")?.is_some())
    }

    /// Removes provably redundant interior keys from a scalar curve track in one undoable edit.
    pub fn clean_redundant_keys(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        epsilon: f64,
    ) -> Result<bool> {
        let outcome = plan_clean_redundant_keys(self.doc(), track, bounds, epsilon)?;
        Ok(self
            .apply_outcome(outcome, "Clean redundant keys")?
            .is_some())
    }
}

impl MultiViewHost {
    pub fn copy_selection(&self, selection: &SelectionSet) -> Result<KeyClipboard> {
        plan_copy_keys(self.doc(), selection)
    }

    pub fn paste_keys(
        &mut self,
        clipboard: &KeyClipboard,
        options: PasteOptions<'_>,
    ) -> Result<bool> {
        let outcome = plan_paste_keys(self.doc(), clipboard, options)?;
        Ok(self.insert_keys(None, outcome, "Paste keys")?.is_some())
    }

    pub fn duplicate_selection(
        &mut self,
        selection: &SelectionSet,
        offset: Tick,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome = plan_duplicate_keys(self.doc(), selection, offset, collision_policy)?;
        Ok(self.insert_keys(None, outcome, "Duplicate keys")?.is_some())
    }

    pub fn mirror_selection(&mut self, selection: &SelectionSet, axis: MirrorAxis) -> Result<bool> {
        let outcome = plan_mirror_keys(self.doc(), selection, axis)?;
        Ok(self.apply_outcome(outcome, "Mirror keys")?.is_some())
    }

    pub fn quantize_selection(
        &mut self,
        selection: &SelectionSet,
        grid: QuantizeGrid,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome = plan_quantize_keys(self.doc(), selection, grid, collision_policy)?;
        Ok(self.apply_outcome(outcome, "Quantize keys")?.is_some())
    }

    pub fn set_selection_tangents(
        &mut self,
        selection: &SelectionSet,
        interp: Option<Interpolation>,
        tangent_mode: Option<TangentMode>,
        recalc_neighbors: bool,
    ) -> Result<bool> {
        let outcome = plan_set_key_tangents(
            self.doc(),
            selection,
            interp,
            tangent_mode,
            recalc_neighbors,
        )?;
        Ok(self.apply_outcome(outcome, "Set key tangents")?.is_some())
    }

    pub fn breakdown_tween(
        &mut self,
        tracks: &[TrackId],
        at_tick: Tick,
        factor: f64,
        tangent_mode: Option<TangentMode>,
    ) -> Result<bool> {
        let outcome = plan_breakdown_tween(self.doc(), tracks, at_tick, factor, tangent_mode)?;
        Ok(self.apply_outcome(outcome, "Breakdown tween")?.is_some())
    }

    pub fn bake_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_bake_curve(self.doc(), track, view, options)?;
        Ok(self.apply_outcome(outcome, "Bake curve")?.is_some())
    }

    pub fn resample_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_resample_curve(self.doc(), track, view, options)?;
        Ok(self.apply_outcome(outcome, "Resample curve")?.is_some())
    }

    pub fn simplify_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        pinned: &[KeyId],
        options: SimplifyOptions,
    ) -> Result<bool> {
        let outcome = plan_simplify_curve(self.doc(), track, bounds, pinned, options)?;
        Ok(self.apply_outcome(outcome, "Simplify curve")?.is_some())
    }

    pub fn smooth_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        options: SmoothOptions,
    ) -> Result<bool> {
        let outcome = plan_smooth_curve(self.doc(), track, bounds, options)?;
        Ok(self.apply_outcome(outcome, "Smooth curve")?.is_some())
    }

    pub fn clean_redundant_keys(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        epsilon: f64,
    ) -> Result<bool> {
        let outcome = plan_clean_redundant_keys(self.doc(), track, bounds, epsilon)?;
        Ok(self
            .apply_outcome(outcome, "Clean redundant keys")?
            .is_some())
    }
}

/// Borrowed authoring interface for a workspace or a managed pane. Use
/// `MultiViewHost::editor` to validate a pane ID before borrowing it. A manually
/// constructed Pane must name a live pane for the infallible accessors.
#[derive(Debug)]
pub enum TimelineEditor<'a> {
    Workspace(&'a mut DopesheetWorkspace),
    Pane {
        host: &'a mut MultiViewHost,
        pane: SessionId,
    },
}

impl TimelineEditor<'_> {
    fn parts(&self) -> (&MultiViewHost, SessionId) {
        match self {
            Self::Workspace(ws) => (&ws.host, ws.id),
            Self::Pane { host, pane } => (host, *pane),
        }
    }

    fn parts_mut(&mut self) -> (&mut MultiViewHost, SessionId) {
        match self {
            Self::Workspace(ws) => ws.parts_mut(),
            Self::Pane { host, pane } => (host, *pane),
        }
    }

    fn pane(&self) -> &TimelinePaneView {
        let (host, id) = self.parts();
        host.pane(id).expect("editor requires a live pane")
    }

    pub fn doc(&self) -> &TimelineDoc {
        self.parts().0.doc()
    }

    pub fn stamp(&self) -> DocumentStamp {
        self.doc().stamp()
    }

    pub fn last_commit(&self) -> Option<&CommitSummary> {
        self.parts().0.last_commit()
    }

    pub fn history(&self) -> &HistoryStack {
        self.parts().0.history()
    }

    pub fn edit_capabilities(&self) -> EditCapabilities {
        self.session().edit_capabilities()
    }

    pub fn execute_command(&mut self, command: TimelineCommand) -> PlanResult<InputOutcome> {
        let (host, id) = self.parts_mut();
        host.execute_command(id, command)
    }

    pub fn session(&self) -> &TimelineSession {
        self.pane().session()
    }

    /// Use the transport helpers to apply playback edits with this pane’s link policy.
    pub fn session_mut(&mut self) -> &mut TimelineSession {
        let (host, id) = self.parts_mut();
        host.pane_mut(id)
            .expect("editor requires a live pane")
            .session_mut()
    }

    pub fn header_rows(&self) -> &[VisibleTrackRow] {
        self.pane().header_rows()
    }

    pub fn header_row_metrics(&self) -> RowMetrics {
        self.pane().header_row_metrics()
    }

    pub fn header_rows_revision(&self) -> u64 {
        self.pane().header_rows_revision()
    }

    pub fn layer_revisions(&self) -> LayerRevisions {
        self.pane().layer_revisions()
    }

    pub fn pane_query(&self) -> Result<PaneQuery<'_>> {
        self.session().pane_query(self.doc())
    }

    pub fn primary_editable_curve(&self) -> Option<TrackId> {
        self.session().primary_editable_curve(self.doc())
    }

    pub fn execute_outliner_command(&mut self, cmd: OutlinerCommand) -> Result<InputOutcome> {
        let (host, id) = self.parts_mut();
        host.execute_outliner_command(id, cmd)
    }

    pub fn scroll_to_track(&mut self, track: TrackId, alignment: ScrollAlignment) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.scroll_to_track(id, track, alignment)
    }

    pub fn set_row_height_anchored(
        &mut self,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.set_row_height_anchored(id, new_row_height_px, anchor_y_px)
    }

    pub fn set_layout_anchored(
        &mut self,
        new_layout: RowLayoutConfig,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.set_layout_anchored(id, new_layout, anchor_y_px)
    }

    pub fn reconcile_viewport(&mut self) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.reconcile_viewport(id)
    }

    pub fn snapshot(&self) -> &TimelineViewSnapshot {
        self.pane().snapshot()
    }

    pub fn playback(&self) -> PlaybackController {
        *self.session().playback()
    }

    fn transport(&mut self, command: impl FnOnce(&mut TimelineSession)) {
        let (host, id) = self.parts_mut();
        host.transport(id, command).expect("live editor transport");
    }

    pub fn set_playback(&mut self, playback: PlaybackController) {
        self.transport(|session| {
            MultiViewHost::apply_playback_snapshot(session.playback_mut(), &playback);
        });
    }

    pub fn play(&mut self) {
        self.transport(|session| session.playback_mut().play());
    }
    pub fn pause(&mut self) {
        self.transport(|session| session.playback_mut().pause());
    }
    pub fn toggle_playback(&mut self) {
        self.transport(|session| session.playback_mut().toggle());
    }
    /// Stop at the work range, active loop, filtered content start or zero.
    pub fn stop(&mut self) -> PlanResult<InputOutcome> {
        let (host, id) = self.parts_mut();
        host.stop(id)
    }
    pub fn seek(&mut self, tick: TickReal) -> EvalInterval {
        let mut interval = EvalInterval {
            start: self.playback().playhead(),
            ..Default::default()
        };
        self.transport(|session| interval = session.playback_mut().seek(tick));
        interval
    }
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        self.transport(|session| session.set_loop_enabled(enabled));
    }
    pub fn set_loop_range(&mut self, range: Option<TickRange>) {
        self.transport(|session| session.set_loop_range(range));
    }

    /// Restore this pane's remembered loop or initialize it from the toolbar
    /// default and the visible window.
    pub fn toggle_loop(&mut self, default_range: Option<TickRange>) {
        if self.session().loop_selection().is_some() {
            self.set_loop_enabled(!self.session().loop_enabled());
            return;
        }
        let viewport = self.session().viewport;
        let visible = || {
            let start = viewport.time_min.floor_tick();
            let end = viewport.time_max().ok()?.floor_tick();
            let duration = i64::try_from(end.diff_i128(start)).ok()?;
            TickRange::try_new(start, Tick(duration)).ok()
        };
        self.set_loop_range(
            default_range
                .or_else(visible)
                .filter(|range| !range.is_empty()),
        );
    }

    pub fn sync_links(&mut self) -> Result<()> {
        let (host, id) = self.parts_mut();
        host.sync_links(id)
    }

    pub fn paste_keys(
        &mut self,
        clipboard: &KeyClipboard,
        options: PasteOptions<'_>,
    ) -> Result<bool> {
        let (host, id) = self.parts_mut();
        Ok(host.paste_keys_from(id, clipboard, options)?.is_some())
    }

    /// Pastes the shared clipboard with caller-supplied time and track mapping.
    pub fn paste_from_clipboard(&mut self, options: PasteOptions<'_>) -> Result<bool> {
        let (host, id) = self.parts_mut();
        Ok(host.paste_keys_into(id, None, options)?.is_some())
    }

    /// Scroll the outliner with the same logical pixel scale as canvas wheel panning.
    pub fn scroll_tracks_wheel(&mut self, delta_px: f32) -> Result<bool> {
        let scaled = delta_px * self.session().profile.wheel_pan_px_per_line;
        if scaled == 0. {
            return Ok(false);
        }
        self.scroll_tracks(scaled)
    }

    /// Controlled input. A workspace advances on `TickDt`. Multiple panes share
    /// one `step_playback` call per frame and only synchronize on `TickDt`.
    pub fn handle_input(&mut self, input: TimelineInput) -> PlanResult<InputOutcome> {
        match self {
            Self::Workspace(ws) => ws.handle_input(input),
            Self::Pane { host, pane } => host.handle_input(*pane, input),
        }
    }

    pub fn dispatch_input(&mut self, input: TimelineInput) -> PlanResult<InputOutcome> {
        match self {
            Self::Workspace(ws) => ws.dispatch_input(input),
            Self::Pane { host, pane } => host.dispatch_input(*pane, input),
        }
    }

    pub fn step_playback(&mut self, dt_secs: f64) -> Result<EvalInterval> {
        let (host, id) = self.parts_mut();
        host.mirror_shared_playback(id);
        host.step_playback(dt_secs)
    }

    /// Advances playback and clockless view motion (`EdgeAutoPan`, `ViewportAnimator`,
    /// `PlayheadFollowMode`) by `dt_secs` wall-clock seconds.
    pub fn advance_frame(&mut self, dt_secs: f64) -> PlanResult<FrameOutcome> {
        let (host, id) = self.parts_mut();
        host.mirror_shared_playback(id);
        host.advance_frame(dt_secs)
    }

    /// Advances only clockless wall-clock UI view motion (`EdgeAutoPan`, `ViewportAnimator`,
    /// `PlayheadFollowMode`) without stepping playback clocks.
    pub fn advance_view(&mut self, dt_secs: f64) -> PlanResult<InputOutcome> {
        let (host, id) = self.parts_mut();
        host.reconcile_external_doc_edit()?;
        let (doc, pane) = host.prepare_input(id)?;
        let out = pane.session_mut().advance_view(doc, dt_secs)?;
        host.mirror_shared_playback(id);
        Ok(out)
    }

    pub fn edit_policy(&self) -> EditPolicy {
        self.session().edit_policy()
    }

    pub fn active_gesture(&self) -> Option<GestureKind> {
        self.session().active_gesture()
    }

    pub fn has_active_mutation(&self) -> bool {
        self.session().has_active_mutation()
    }

    pub fn captured_button(&self) -> Option<PointerButton> {
        self.session().captured_button()
    }

    pub fn set_edit_policy(&mut self, policy: EditPolicy) -> Result<GestureCancellation> {
        let (host, id) = self.parts_mut();
        host.set_edit_policy(id, policy)
    }

    /// Drain a pending release before the next input event.
    pub fn take_pending_capture_release(&mut self) -> crate::CaptureEffect {
        self.session_mut().take_pending_capture_release()
    }

    pub fn cancel_gesture(&mut self) -> Result<GestureCancellation> {
        let (host, id) = self.parts_mut();
        host.cancel_gesture(id)
    }

    pub fn commit_active_gesture(&mut self) -> Result<Option<ApplyReceipt>> {
        let (host, id) = self.parts_mut();
        host.commit_active_gesture(id)
    }

    pub fn apply_input_outcome(
        &mut self,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        match self {
            Self::Workspace(workspace) => workspace.apply_input_outcome(outcome),
            Self::Pane { host, pane } => host.apply_input_outcome(*pane, outcome),
        }
    }

    pub fn frame_all(&mut self) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.frame_all(id)
    }

    pub fn frame_selection(&mut self) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.frame_selection(id)
    }

    pub fn frame_visible(&mut self) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.frame_visible(id)
    }

    pub fn hit_test_point(&mut self, px: (f32, f32)) -> Result<Option<HitTarget>> {
        let (host, id) = self.parts_mut();
        host.hit_test_point(id, px)
    }

    pub fn rebuild_snapshot(&mut self) -> Result<&TimelineViewSnapshot> {
        let (host, id) = self.parts_mut();
        host.rebuild_snapshot(id)
    }

    pub fn update_snapshot(&mut self) -> Result<(UpdatedLayers, &TimelineViewSnapshot)> {
        let (host, id) = self.parts_mut();
        host.update_snapshot(id)
    }

    pub fn project_track_rows(&mut self, out: &mut Vec<VisibleTrackRow>) -> Result<RowMetrics> {
        let (host, id) = self.parts_mut();
        host.project_track_rows(id, out)
    }

    pub fn toggle_collapsed(&mut self, track: TrackId) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.toggle_collapsed(id, track)
    }

    pub fn set_track_filter(&mut self, filter: TrackFilter) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.set_track_filter(id, filter)
    }

    pub fn scroll_tracks(&mut self, delta_px: f32) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.scroll_tracks(id, delta_px)
    }

    pub fn clamp_track_scroll(&mut self) -> Result<bool> {
        let (host, id) = self.parts_mut();
        host.clamp_track_scroll(id)
    }

    pub fn apply_edit(&mut self, delta: &EditDelta, label: &str) -> Result<Option<ApplyReceipt>> {
        let (host, id) = self.parts_mut();
        host.apply_edit_from(Some(id), delta, label)
    }

    pub fn apply_outcome(
        &mut self,
        outcome: EditOutcome,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        let (host, id) = self.parts_mut();
        host.apply_outcome_from(Some(id), outcome, label)
    }

    pub fn move_track(
        &mut self,
        track: TrackId,
        parent: Option<TrackId>,
        index: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.apply_outcome(
            plan_move_track(self.doc(), track, parent, index)?,
            "Move track",
        )
    }

    pub fn move_sibling(&mut self, track: TrackId, forward: bool) -> Result<Option<ApplyReceipt>> {
        self.apply_outcome(plan_move_sibling(self.doc(), track, forward)?, "Move track")
    }

    pub fn can_undo(&self) -> bool {
        self.undo_label().is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.redo_label().is_some()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.edit_capabilities()
            .contains(EditCapabilities::HISTORY)
            .then(|| self.parts().0.undo_label())
            .flatten()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.edit_capabilities()
            .contains(EditCapabilities::HISTORY)
            .then(|| self.parts().0.redo_label())
            .flatten()
    }

    pub fn undo(&mut self) -> Result<Option<ApplyReceipt>> {
        let (host, id) = self.parts_mut();
        host.ensure_editable(id)?;
        host.history_from(Some(id), crate::HistoryCommand::Undo)
    }

    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        let (host, id) = self.parts_mut();
        host.ensure_editable(id)?;
        host.history_from(Some(id), crate::HistoryCommand::Redo)
    }

    pub fn jump_history(
        &mut self,
        expected_stamp: DocumentStamp,
        target_position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc().validate_stamp(expected_stamp)?;
        let (host, id) = self.parts_mut();
        host.ensure_editable(id)?;
        let stamp = host
            .history()
            .jump_stamp()
            .ok_or(crate::CoreError::EditRejected("unbound history"))?;
        host.jump_from(Some(id), stamp, target_position)
    }

    pub fn jump_history_stamped(
        &mut self,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc().validate_stamp(stamp.doc)?;
        let (host, id) = self.parts_mut();
        host.ensure_editable(id)?;
        host.jump_from(Some(id), stamp, position)
    }
}

#[cfg(test)]
mod tests {
    mod audit;
    mod wave3;
    mod wave4;
    mod wave8;

    use super::*;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{Modifiers, PointerButton};
    use crate::model::{CurveKey, CurveTrack, TrackKind};
    use crate::time::FLICKS_PER_SECOND;
    use crate::view::{ViewMode, YAxisMode};

    use crate::interaction::{
        FrameKeyBehavior, PlayState, SelectionIntent, ShiftClickBehavior, TimelineKey,
    };
    use crate::transaction::EditOp;
    use crate::{CoreError, LeaseId};
    use alloc::vec;

    fn make_workspace() -> (DopesheetWorkspace, crate::TrackId) {
        let mut doc = TimelineDoc::new(DocId(100));
        let mut curve = CurveTrack::default();
        let linear = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        curve
            .insert_key(CurveKey::new(Tick(FLICKS_PER_SECOND), 0.0, linear))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(3 * FLICKS_PER_SECOND), 1.0, linear))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 5) as f64,
            value_min: -1.5,
            value_max: 1.5,
            canvas_px: (1000.0, 400.0),
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport).unwrap();
        ws.session_mut().snap_config.enabled_time = false;
        ws.session_mut().snap_config.enabled_value = false;
        ws.session_mut().profile.drag_threshold_px = 0.0;
        (ws, track)
    }

    #[test]
    fn controlled_panes_share_one_playback_and_follow_live_curve_commits() {
        let (ws, track) = make_workspace();
        let viewport = ws.session().viewport;
        let mut host = MultiViewHost::from_doc(ws.doc().clone()).unwrap();
        let first = host.create_pane(viewport).unwrap();
        let second = host.create_pane(viewport).unwrap();
        assert_ne!(first, second);
        for id in [first, second] {
            let pane = host.pane_mut(id).unwrap();
            pane.session_mut().snap_config.enabled_time = false;
            pane.session_mut().snap_config.enabled_value = false;
        }

        let modifiers = Modifiers::default();
        host.handle_input(
            first,
            TimelineInput::KeyDown {
                key: TimelineKey::Space,
                modifiers,
            },
        )
        .unwrap();
        assert_eq!(host.playback.state(), PlayState::Playing);
        let dt = TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2));
        let interval = host.step_playback(0.5).unwrap();
        assert_eq!((interval.start, interval.delta), (TickReal::ZERO, dt));
        for pane in [first, second] {
            let outcome = host.handle_input(pane, TimelineInput::TickDt(dt)).unwrap();
            assert!(outcome.playback_interval.is_none());
            assert_eq!(host.pane(pane).unwrap().session().playback().playhead(), dt);
            let snapshot = host.rebuild_snapshot(pane).unwrap();
            assert!((snapshot.playhead_x_px - 100.0).abs() < 0.001);
        }
        assert_eq!(host.playback.playhead(), dt);

        let start = host.pane(first).unwrap().snapshot().dopesheet_keys[0];
        let pointer_px = (start.x_px + 100.0, start.row_y_px);
        host.handle_input(
            first,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (start.x_px, start.row_y_px),
                modifiers,
            },
        )
        .unwrap();
        host.handle_input(
            first,
            TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            },
        )
        .unwrap();
        host.rebuild_snapshot(first).unwrap();
        host.rebuild_snapshot(second).unwrap();
        let a = host.pane(first).unwrap().snapshot();
        let b = host.pane(second).unwrap().snapshot();
        assert_eq!(a.identity, b.identity);
        let preview_tick = a.dopesheet_keys[0].tick;
        assert_eq!(preview_tick, Tick(FLICKS_PER_SECOND * 3 / 2));
        assert_eq!(b.dopesheet_keys[0].tick, preview_tick);
        assert!(a.interaction.is_dopesheet_key_selected(0));
        assert!(!b.interaction.is_dopesheet_key_selected(0));
        assert_eq!(
            host.doc().curve_track(track).unwrap().times()[0],
            start.tick
        );

        let mut outcome = host
            .handle_input(
                first,
                TimelineInput::PointerUp {
                    button: PointerButton::Primary,
                    pointer_px,
                    modifiers,
                },
            )
            .unwrap();
        assert!(
            host.pending_transaction()
                .unwrap()
                .preview_stamp()
                .is_some()
        );
        assert_eq!(host.history().current_position(), 0);
        let receipt = host
            .apply_input_outcome(first, &mut outcome)
            .unwrap()
            .unwrap();
        assert_eq!(host.history().current_position(), 1);
        assert_eq!(
            host.doc().curve_track(track).unwrap().times()[0],
            preview_tick
        );
        let b = host.rebuild_snapshot(second).unwrap();
        let identity = b.identity.unwrap();
        assert_eq!(identity.history_head, receipt.new_head);
        assert_eq!(identity.read_view, ReadView::Committed);
        assert_eq!(b.dopesheet_keys[0].tick, preview_tick);
        assert_eq!(host.playback.playhead(), dt);
        host.jump_history(host.stamp(), 0).unwrap();
        assert_eq!(
            host.rebuild_snapshot(second).unwrap().dopesheet_keys[0].tick,
            start.tick
        );
    }

    #[test]
    fn end_to_end_drag_preview_commit_undo_redo_and_zero_alloc_steady_state() {
        let (mut ws, track) = make_workspace();
        ws.rebuild_snapshot().unwrap();
        assert_eq!(ws.snapshot().dopesheet_keys.len(), 2);
        let key0 = ws.snapshot().dopesheet_keys[0];
        let start_px = (key0.x_px, key0.row_y_px);

        // Begin drag on key 0 in DopeSheet pane.
        let down = ws
            .handle_input(TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: start_px,
                modifiers: Modifiers::default(),
            })
            .unwrap();
        assert!(down.consumed);
        assert!(down.lease_event.is_some());

        // Warm live preview + snapshot buffers.
        for step in 1..=3 {
            ws.handle_input(TimelineInput::PointerMove {
                pointer_px: (start_px.0 + step as f32 * 10.0, start_px.1),
                modifiers: Modifiers::default(),
            })
            .unwrap();
            ws.rebuild_snapshot().unwrap();
        }

        // Steady-state live drag + snapshot rebuild must allocate 0 bytes!
        let allocs = allocation_counter::measure(|| {
            for step in 4..=10 {
                ws.handle_input(TimelineInput::PointerMove {
                    pointer_px: (start_px.0 + step as f32 * 10.0, start_px.1),
                    modifiers: Modifiers::default(),
                })
                .unwrap();
                ws.rebuild_snapshot().unwrap();
            }
        });
        assert_eq!(allocs.count_total, 0);
        assert_eq!(allocs.bytes_total, 0);

        // Live snapshot moved by +100px => +0.5s, while committed doc is still untouched.
        let moved_x = ws.snapshot().dopesheet_keys[0].x_px;
        assert!((moved_x - (start_px.0 + 100.0)).abs() < 1.0);
        assert_eq!(
            ws.doc().curve_track(track).unwrap().times()[0],
            Tick(FLICKS_PER_SECOND)
        );

        // Release pointer -> commits into HistoryStack.
        ws.dispatch_input(TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (start_px.0 + 100.0, start_px.1),
            modifiers: Modifiers::default(),
        })
        .unwrap();
        assert!(ws.can_undo());
        let committed_tick = ws.doc().curve_track(track).unwrap().times()[0];
        assert!(committed_tick > Tick(FLICKS_PER_SECOND));

        // Undo restores original tick; redo re-applies committed tick.
        ws.undo().unwrap();
        assert_eq!(
            ws.doc().curve_track(track).unwrap().times()[0],
            Tick(FLICKS_PER_SECOND)
        );
        assert!(ws.can_redo());

        ws.redo().unwrap();
        assert_eq!(
            ws.doc().curve_track(track).unwrap().times()[0],
            committed_tick
        );
    }

    #[test]
    #[cfg(feature = "nle")]
    fn live_reflow_snapshot_projects_reflowed_clips_autosplit_fragments_and_markers_zero_alloc() {
        use crate::PayloadId;
        use crate::model::{Clip, ClipLoopMode, ClipTrack, Marker, MarkerTrack};
        use crate::nle::{MarkerRipplePolicy, RipplePreviewMode, SpanningClipPolicy};
        use crate::time::{FrameRate, TickRange};

        let mut doc = TimelineDoc::new(DocId(101));
        let track_main = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let track_span = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let track_markers = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();

        let lead = doc
            .add_clip(
                track_main,
                Clip::new(
                    TickRange::try_new(Tick(100), Tick(200)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(1),
                )
                .unwrap(),
            )
            .unwrap();
        let downstream = doc
            .add_clip(
                track_main,
                Clip::new(
                    TickRange::try_new(Tick(400), Tick(200)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(2),
                )
                .unwrap(),
            )
            .unwrap();
        let mut spanning_clip = Clip::new(
            TickRange::try_new(Tick(0), Tick(600)).unwrap(),
            Tick(1040),
            FrameRate::FPS_24,
            PayloadId(3),
        )
        .unwrap();
        spanning_clip.available_range = Some(TickRange::try_new(Tick(1000), Tick(200)).unwrap());
        spanning_clip.warp_phase_offset = Tick(10);
        spanning_clip.loop_mode = ClipLoopMode::PingPong;
        let spanning = doc.add_clip(track_span, spanning_clip).unwrap();
        let marker = doc
            .add_marker(
                track_markers,
                Marker::new(
                    TickRange::try_new(Tick(450), Tick::ZERO).unwrap(),
                    PayloadId(9),
                    "cue".into(),
                ),
            )
            .unwrap();

        let viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 1000.0,
            canvas_px: (1000.0, 300.0),
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport).unwrap();
        ws.session_mut().snap_config.enabled_time = false;
        ws.session_mut().ripple_options.preview = RipplePreviewMode::LiveReflow;
        ws.session_mut().ripple_options.spanning = SpanningClipPolicy::AutoSplit;
        ws.session_mut().ripple_options.markers = MarkerRipplePolicy::RippleAll;
        *ws.session_mut().ripple_tracks = alloc::vec![track_main, track_span];

        ws.rebuild_snapshot().unwrap();
        let original = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == spanning)
            .unwrap();
        let source_before = ws.snapshot().clip_media_segments(original).to_vec();
        let lead_bar = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == lead)
            .copied()
            .expect("lead clip visible");
        let start_px = (
            f32::midpoint(lead_bar.x0, lead_bar.x1),
            lead_bar.row_y + lead_bar.height * 0.5,
        );
        ws.session_mut().tool_mode = crate::EditToolMode::Ripple;
        let none = Modifiers::default();

        ws.handle_input(TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: start_px,
            modifiers: none,
        })
        .unwrap();
        // Drag right by +100px => +100 ticks in LiveReflow mode before commit.
        for dx in [20.0_f32, 60.0, 100.0] {
            ws.handle_input(TimelineInput::PointerMove {
                pointer_px: (start_px.0 + dx, start_px.1),
                modifiers: none,
            })
            .unwrap();
            ws.rebuild_snapshot().unwrap();
        }

        // Committed doc is untouched, yet live snapshot reflects reflowed clips, AutoSplit fragment, and marker.
        assert_eq!(ws.doc().clip(downstream).unwrap().start, Tick(400));
        assert_eq!(ws.doc().marker(marker).unwrap().range.start(), Tick(450));
        assert_eq!(ws.snapshot().ripple_ghosts_px.len(), 0);

        let live_downstream = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == downstream)
            .expect("downstream clip visible");
        assert!(
            (live_downstream.x0 - 500.0).abs() < 1.5,
            "got {}",
            live_downstream.x0
        );

        let span_bars: alloc::vec::Vec<_> = ws
            .snapshot()
            .clips
            .iter()
            .filter(|c| c.track_id == track_span)
            .collect();
        assert_eq!(
            span_bars.len(),
            2,
            "AutoSplit in LiveReflow must show both left fragment and newly planned right fragment"
        );
        assert!(span_bars.iter().any(|c| c.clip_id == spanning));
        assert!(span_bars.iter().any(|c| c.clip_id != spanning));
        let right = *span_bars.iter().find(|c| c.clip_id != spanning).unwrap();
        let right_id = right.clip_id;
        assert!(ws.doc().clip(right_id).is_none());
        let point = (
            f32::midpoint(right.x0, right.x1),
            right.row_y + right.height * 0.5,
        );
        assert_eq!(
            ws.session().hit_test_point(ws.doc(), point).unwrap(),
            HitTarget::ClipBody {
                track: track_span,
                clip: right_id
            }
        );
        assert_eq!(
            (right.payload, right.loop_mode),
            (PayloadId(3), ClipLoopMode::PingPong)
        );
        let live_media = ws.snapshot().clip_media_segments(right).to_vec();
        let left = span_bars.iter().find(|c| c.clip_id == spanning).unwrap();
        let left_media = ws.snapshot().clip_media_segments(left);
        assert_eq!(left_media[0].source_end_tick, Tick(1150).into());
        let mut expected = source_before;
        expected[0].x0 = 100.0;
        expected[0].source_start_tick = Tick(1150).into();
        for segment in &mut expected {
            segment.x0 += 100.0;
            segment.x1 += 100.0;
        }
        assert_eq!(live_media, expected);

        let live_marker = ws
            .snapshot()
            .markers
            .iter()
            .find(|m| m.marker_id == marker)
            .expect("marker visible");
        assert!(
            (live_marker.x0 - 550.0).abs() < 1.5,
            "got {}",
            live_marker.x0
        );

        // Warmed LiveReflow updates + snapshot rebuilds allocate 0 bytes.
        let allocs = allocation_counter::measure(|| {
            for dx in [110.0_f32, 120.0, 90.0, 80.0] {
                ws.handle_input(TimelineInput::PointerMove {
                    pointer_px: (start_px.0 + dx, start_px.1),
                    modifiers: none,
                })
                .unwrap();
                ws.rebuild_snapshot().unwrap();
            }
        });
        assert_eq!(allocs.count_total, 0);
        assert_eq!(allocs.bytes_total, 0);

        ws.dispatch_input(TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (start_px.0 + 100.0, start_px.1),
            modifiers: none,
        })
        .unwrap();
        assert_eq!(
            ws.doc().clip(right_id).unwrap().warp_phase_offset,
            Tick(110)
        );
        ws.rebuild_snapshot().unwrap();
        let right = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == right_id)
            .unwrap();
        assert_eq!(ws.snapshot().clip_media_segments(right), live_media);
    }

    #[test]
    fn workspace_authoring_helpers_round_trip_and_preserve_redo_on_no_change() {
        use crate::curve::{BakeOptions, BakeStep, SimplifyOptions};
        use crate::interaction::{MirrorAxis, PasteOptions, PasteTimeMode, QuantizeGrid};
        use crate::model::preview::{KeyCollisionPolicy, ReadView};

        let (mut ws, track) = make_workspace();
        // Bake at 1/2 second steps across [1s, 3s] -> 5 keys.
        let baked = ws
            .bake_curve(
                track,
                ReadView::Committed,
                BakeOptions::new(BakeStep::FixedTickStep(Tick(FLICKS_PER_SECOND / 2))),
            )
            .unwrap();
        assert!(baked);
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 5);

        // Simplify straight line back down to 2 keys.
        let simplified = ws
            .simplify_curve(
                track,
                None,
                &[],
                SimplifyOptions {
                    max_error: 1e-6,
                    ..SimplifyOptions::default()
                },
            )
            .unwrap();
        assert!(simplified);
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 2);

        // Breakdown insert at midpoint (2s) with 0.75 bias -> 3 keys.
        assert!(
            ws.breakdown_tween(&[track], Tick(2 * FLICKS_PER_SECOND), 0.75, None)
                .unwrap()
        );
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 3);

        // Undo breakdown, then run a no-op quantize (all keys already on 1s grid):
        // Redo MUST stay intact!
        ws.undo().unwrap();
        assert!(ws.can_redo());
        let head_before = ws.doc().history_head();
        let all_keys: alloc::vec::Vec<_> = ws
            .doc()
            .curve_track(track)
            .unwrap()
            .dense_to_key()
            .iter()
            .map(|&k| (track, k))
            .collect();
        ws.session_mut().selection.keys = all_keys;
        let changed = ws
            .quantize_selection(
                QuantizeGrid::TickStep(Tick(FLICKS_PER_SECOND)),
                KeyCollisionPolicy::OverwriteExisting,
            )
            .unwrap();
        assert!(!changed);
        assert_eq!(ws.doc().history_head(), head_before);
        assert!(ws.can_redo());

        // Redo restores the 3-key breakdown state cleanly.
        ws.redo().unwrap();
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 3);

        // Copy, paste shifted by +5s, then mirror in value across 0.0.
        let clip = ws.copy_selection().unwrap();
        assert!(
            ws.paste_keys(
                &clip,
                PasteOptions {
                    time_mode: PasteTimeMode::Offset(Tick(5 * FLICKS_PER_SECOND)),
                    ..PasteOptions::default()
                },
            )
            .unwrap()
        );
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 5);
        assert!(ws.mirror_selection(MirrorAxis::Value(0.0)).unwrap());
    }

    #[test]
    fn workspace_profile_history_and_clipboard_follow_pane_capabilities() {
        let (doc, track, keys) = fixture();
        let mut workspace = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
        workspace.set_interaction_profile(InteractionProfile {
            drag_threshold_px: 6.,
            ..Default::default()
        });
        assert_eq!(workspace.interaction_profile().drag_threshold_px, 6.);
        workspace.set_history_limits(HistoryLimits {
            max_entries: 1,
            ..Default::default()
        });
        assert_eq!(workspace.history_limits().max_entries, 1);
        workspace
            .session_mut()
            .selection
            .keys
            .push((track, keys[0]));
        let clipboard = workspace.copy_selection().unwrap();
        let options = || PasteOptions {
            time_mode: crate::interaction::PasteTimeMode::Offset(Tick(50)),
            ..Default::default()
        };
        assert!(workspace.paste_keys(&clipboard, options()).unwrap());
        workspace
            .set_edit_capabilities(EditCapabilities::KEY_EDIT)
            .unwrap();
        assert!(workspace.copy_selection().is_err());
        assert!(workspace.paste_keys(&clipboard, options()).is_err());
        assert!(!workspace.can_undo());
        assert!(
            !workspace
                .execute_command(TimelineCommand::Undo)
                .unwrap()
                .consumed
        );
        workspace
            .set_edit_capabilities(EditCapabilities::HISTORY)
            .unwrap();
        let command = |shift| TimelineInput::KeyDown {
            key: TimelineKey::KeyZ,
            modifiers: Modifiers {
                ctrl: true,
                shift,
                ..Default::default()
            },
        };
        assert!(
            workspace
                .dispatch_input(command(false))
                .unwrap()
                .changes
                .document_changed
        );
        assert!(workspace.can_redo());
        assert!(
            workspace
                .dispatch_input(command(true))
                .unwrap()
                .changes
                .document_changed
        );
        assert!(workspace.can_undo());
    }

    fn fixture() -> (TimelineDoc, TrackId, [KeyId; 3]) {
        let mut doc = TimelineDoc::new(DocId(202));
        let mut curve = CurveTrack::default();
        let keys = [(90, 0.0), (100, 1.0), (120, 2.0)].map(|(t, v)| {
            curve
                .insert_key(CurveKey::new(Tick(t), v, KeyTangent::default()))
                .unwrap()
        });
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        (doc, track, keys)
    }

    fn viewport() -> Viewport2D {
        Viewport2D {
            time_spanned: 400.,
            canvas_px: (400., 240.),
            ..Viewport2D::default()
        }
    }

    fn down(x: f32) -> TimelineInput {
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (x, 40.),
            modifiers: Modifiers::default(),
        }
    }

    fn motion(x: f32) -> TimelineInput {
        TimelineInput::PointerMove {
            pointer_px: (x, 40.),
            modifiers: Modifiers::default(),
        }
    }

    fn up(x: f32) -> TimelineInput {
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (x, 40.),
            modifiers: Modifiers::default(),
        }
    }

    fn lease(doc: &mut TimelineDoc, track: TrackId) -> LeaseId {
        doc.begin_lease(SessionId(919), &[track], KeyCollisionPolicy::Reject)
            .unwrap()
    }

    fn host_fixture() -> (MultiViewHost, [SessionId; 3], TrackId, [KeyId; 3]) {
        let (doc, track, keys) = fixture();
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let panes = core::array::from_fn(|_| {
            let id = host.create_pane(viewport()).unwrap();
            let session = host.pane_mut(id).unwrap().session_mut();
            session.snap_config.enabled_time = false;
            session.profile.drag_threshold_px = 0.0;
            session.key_collision_policy = KeyCollisionPolicy::KeepExisting;
            session.selection.keys.push((track, keys[0]));
            id
        });
        (host, panes, track, keys)
    }

    fn select_all_panes(host: &mut MultiViewHost, track: TrackId, key: KeyId) {
        for id in host.pane_ids().collect::<Vec<_>>() {
            host.pane_mut(id)
                .unwrap()
                .session_mut()
                .selection
                .select_key(track, key, SelectionIntent::Replace);
        }
    }

    fn assert_all_panes(host: &MultiViewHost, track: TrackId, key: KeyId) {
        for id in host.pane_ids() {
            let session = host.pane(id).unwrap().session();
            assert_eq!(session.selection.keys, [(track, key)]);
            assert_eq!(session.active_gesture(), None);
        }
    }

    fn quantize(editor: &mut TimelineEditor<'_>, step: i64) -> ApplyReceipt {
        let plan = plan_quantize_keys(
            editor.doc(),
            &editor.session().selection,
            QuantizeGrid::TickStep(Tick(step)),
            KeyCollisionPolicy::KeepExisting,
        )
        .unwrap();
        editor.apply_outcome(plan, "Quantize").unwrap().unwrap()
    }

    #[test]
    fn adoption_validates_viewports_and_invalidates_only_dangling_leases() {
        let (mut doc, track, _) = fixture();
        let old = lease(&mut doc, track);
        let stamp = doc.stamp();
        let seq = doc.preview_seq();
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
        assert_eq!(ws.stamp(), stamp);
        assert_eq!(ws.doc().preview_seq(), seq + 1);
        assert!(ws.doc().validate_lease(old).is_err());
        ws.handle_input(down(90.)).unwrap();
        assert!(ws.has_active_mutation());
        let (mut doc, track, _) = fixture();
        let old = lease(&mut doc, track);
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        assert!(host.doc().validate_lease(old).is_err());
        assert!(host.doc().preview().active_lease().is_none());
        let mut bad = viewport();
        bad.time_spanned = f64::NAN;
        assert!(host.create_pane(bad).is_err());
        assert_eq!(host.pane_count(), 0);
        assert!(DopesheetWorkspace::try_new(DocId(1), bad).is_err());
        assert!(DopesheetWorkspace::from_doc(host.doc().clone(), bad).is_err());
        let doc = host.doc().clone();
        let seq = doc.preview_seq();
        host.reload_doc(doc).unwrap();
        assert_eq!(host.doc().preview_seq(), seq);
    }

    #[test]
    fn closing_a_pane_releases_only_its_own_gesture() {
        let (mut host, [a, b, c], _, _) = host_fixture();
        host.handle_input(a, down(90.)).unwrap();
        let active = host.doc().preview().active_lease().unwrap();
        assert!(host.close_pane(b).unwrap());
        host.doc().validate_lease(active).unwrap();
        assert!(host.close_pane(a).unwrap());
        assert!(!host.close_pane(a).unwrap());
        assert_eq!(host.pane_count(), 1);
        assert!(!host.contains_pane(a));
        assert!(host.doc().preview().active_lease().is_none());
        assert!(host.handle_input(a, down(90.)).is_err());
        assert!(host.editor(a).is_err());
        let new = host.create_pane(viewport()).unwrap();
        assert!(new > c);
        assert_eq!(host.pane_ids().collect::<Vec<_>>(), [c, new]);
        assert!(host.handle_input(c, down(90.)).unwrap().capture_active());
    }

    fn configure(editor: &mut TimelineEditor<'_>, track: TrackId) {
        let session = editor.session_mut();
        session.viewport.layout.header_width_px = 157.;
        session.snap_config.enabled_time = false;
        session.hit_radii.key_px = 4.;
        session.frame_key_behavior = FrameKeyBehavior::SelectionOrAllThenShiftAll;
        session.shift_click_behavior = ShiftClickBehavior::Toggle;
        session.track_filter.animated_only = true;

        session.collapsed_tracks.push(track);
        session.ripple_tracks.push(track);
        editor.handle_input(motion(90.)).unwrap();
        editor.update_snapshot().unwrap();
    }

    fn assert_reset(pane: &TimelinePaneView, id: SessionId, capacity: usize, policy: EditPolicy) {
        let session = pane.session();
        assert_eq!(session.id(), id);
        assert_eq!(session.edit_policy(), policy);
        assert_eq!(session.viewport.canvas_px, viewport().canvas_px);
        assert_eq!(session.viewport.layout.header_width_px, 157.);
        assert!(!session.snap_config.enabled_time);
        assert_eq!(session.hit_radii.key_px, 4.);
        assert_eq!(
            session.frame_key_behavior,
            FrameKeyBehavior::SelectionOrAllThenShiftAll
        );
        assert_eq!(session.shift_click_behavior, ShiftClickBehavior::Toggle);
        assert!(session.track_filter.animated_only);
        assert_eq!(session.active_gesture(), None);
        assert_eq!(session.overlay_input().hovered_key(), None);
        assert_eq!(session.selection.len(), 0);
        assert_eq!(session.collapsed_tracks.len(), 0);
        assert_eq!(session.ripple_tracks.len(), 0);
        assert_eq!(session.playback().playhead(), TickReal::ZERO);
        assert!(session.transport_revisions().reset > 0);
        assert!(pane.snapshot().identity.is_none() && pane.snapshot().view_stamp.is_none());
        assert!(capacity > 0);
        assert_eq!(pane.snapshot().dopesheet_keys.capacity(), capacity);
    }

    #[test]
    fn reload_preserves_pane_preferences_and_capacity_but_invalidates_same_head_work() {
        let (mut host, ids, track, _) = host_fixture();
        let [a, b, c] = ids;
        host.handle_input(a, down(90.)).unwrap();
        let mut proposal = host.handle_input(a, up(94.)).unwrap();
        assert!(
            host.pending_transaction()
                .unwrap()
                .preview_stamp()
                .is_some()
        );
        let mut incoming = host.doc().clone();
        let external = lease(&mut incoming, track);
        host.cancel_gesture(a).unwrap();
        let old = host.stamp();
        let stale = EditDelta::new(host.doc(), Vec::new());
        host.set_edit_policy(b, EditPolicy::ReadOnly).unwrap();
        let warm = ids.map(|id| {
            configure(&mut host.editor(id).unwrap(), track);
            host.pane(id).unwrap().snapshot().dopesheet_keys.capacity()
        });
        host.handle_input(c, down(90.)).unwrap();
        let active = host.doc().preview().active_lease().unwrap();
        let mut transport = host.playback();
        transport.play();
        host.set_playback(transport);
        host.reload_doc(incoming).unwrap();
        assert_eq!(host.stamp().doc_id, old.doc_id);
        assert_eq!(host.stamp().history_head, old.history_head);
        assert_ne!(host.stamp().instance_id, old.instance_id);
        assert_eq!(host.pane_ids().collect::<Vec<_>>(), ids);
        for (id, capacity) in ids.into_iter().zip(warm) {
            assert_reset(
                host.pane(id).unwrap(),
                id,
                capacity,
                if id == b {
                    EditPolicy::ReadOnly
                } else {
                    EditPolicy::Editable
                },
            );
        }
        assert!(host.history().is_current(host.doc()));
        assert_eq!(host.playback().playhead(), TickReal::ZERO);
        assert!(host.playback().revisions().reset > 0);
        assert!(host.doc().preview().active_lease().is_none());
        assert!(host.doc().validate_lease(external).is_err());
        host.handle_input(c, down(90.)).unwrap();
        assert!(host.doc().validate_lease(active).is_err());
        assert!(matches!(
            host.apply_input_outcome(a, &mut proposal),
            Err(CoreError::InstanceMismatch { .. })
        ));
        assert!(
            host.pending_transaction()
                .unwrap()
                .preview_stamp()
                .is_some()
        );
        assert!(matches!(
            host.apply_edit(&stale, "stale"),
            Err(CoreError::InstanceMismatch { .. })
        ));
        assert_eq!(host.doc().preview().active_lease().unwrap().owner, c);
    }

    #[test]
    fn single_workspace_reload_is_atomic_on_preview_overflow_and_keeps_warm_storage() {
        use crate::model::dto::TimelineDocDto;
        let (doc, track, [a, ..]) = fixture();
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
        ws.session_mut().selection.keys.push((track, a));
        quantize(&mut ws.editor(), 20);
        configure(&mut ws.editor(), track);
        ws.set_edit_policy(EditPolicy::ReadOnly).unwrap();
        let capacity = ws.snapshot().dopesheet_keys.capacity();
        let id = ws.session().id();
        let stamp = ws.stamp();
        let mut dto = TimelineDocDto::from(ws.doc());
        dto.preview_seq = u64::MAX - 1;
        let mut exhausted = TimelineDoc::try_from(dto).unwrap();
        lease(&mut exhausted, track);
        assert_eq!(ws.reload_doc(exhausted), Err(CoreError::ArithmeticOverflow));
        assert_eq!(ws.stamp(), stamp);
        assert_eq!(ws.history().undo_len(), 1);
        assert!(ws.snapshot().identity.is_some());
        let mut incoming = ws.doc().clone();
        lease(&mut incoming, track);
        ws.reload_doc(incoming).unwrap();
        assert_reset(ws.pane(), id, capacity, EditPolicy::ReadOnly);
        assert_eq!(ws.history().undo_len(), 0);
        assert!(ws.history().is_current(ws.doc()));
    }
    #[test]
    fn three_panes_follow_merges_in_order_even_with_an_interrupted_marquee() {
        let (mut host, [a, b, c], track, [source, middle, last]) = host_fixture();
        host.set_edit_policy(c, EditPolicy::ReadOnly).unwrap();
        host.handle_input(b, down(170.)).unwrap();
        host.handle_input(b, motion(230.)).unwrap();
        assert_eq!(host.pane(b).unwrap().session().selection.len(), 0);
        let receipt = quantize(&mut host.editor(a).unwrap(), 20);
        assert_eq!(receipt.selection.replaced_keys, [(track, source, middle)]);
        assert_all_panes(&host, track, middle);
        let receipt = quantize(&mut host.editor(b).unwrap(), 60);
        assert_eq!(receipt.selection.replaced_keys, [(track, middle, last)]);
        assert_all_panes(&host, track, last);
        host.undo().unwrap().unwrap();
        select_all_panes(&mut host, track, middle);
        host.redo().unwrap().unwrap();
        assert_all_panes(&host, track, last);
        host.jump_history(host.stamp(), 0).unwrap().unwrap();
        select_all_panes(&mut host, track, source);
        host.handle_input(b, down(175.)).unwrap();
        host.handle_input(b, motion(230.)).unwrap();
        let final_step = host.jump_history(host.stamp(), 2).unwrap().unwrap();
        assert_eq!(final_step.stamp, host.stamp());
        assert_all_panes(&host, track, last);
        assert!(host.jump_history(host.stamp(), 2).unwrap().is_none());
    }

    #[test]
    fn workspace_redo_and_forward_jump_remap_before_pruning() {
        let (doc, track, [source, middle, last]) = fixture();
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
        ws.session_mut().selection.keys.push((track, source));
        quantize(&mut ws.editor(), 20);
        quantize(&mut ws.editor(), 60);
        ws.undo().unwrap();
        ws.session_mut().selection.keys[0] = (track, middle);
        ws.redo().unwrap();
        assert_eq!(ws.session().selection.keys, [(track, last)]);
        ws.jump_history(ws.stamp(), 0).unwrap();
        ws.session_mut().selection.keys[0] = (track, source);
        ws.jump_history(ws.stamp(), 2).unwrap();
        assert_eq!(ws.session().selection.keys, [(track, last)]);
    }

    #[test]
    fn copy_collision_only_redirects_the_origin_and_never_replays_on_redo() {
        let (mut host, [a, b, c], track, [source, target, _]) = host_fixture();
        let plan = plan_duplicate_keys(
            host.doc(),
            &host.pane(a).unwrap().session().selection,
            Tick(10),
            KeyCollisionPolicy::OverwriteExisting,
        )
        .unwrap();
        let receipt = host
            .apply_outcome_from(Some(a), plan, "Duplicate")
            .unwrap()
            .unwrap();
        assert_eq!(receipt.selection.initiating_view, [(track, source, target)]);
        assert_eq!(
            host.pane(a).unwrap().session().selection.keys,
            [(track, target)]
        );
        for id in [b, c] {
            assert_eq!(
                host.pane(id).unwrap().session().selection.keys,
                [(track, source)]
            );
        }
        host.undo().unwrap();
        select_all_panes(&mut host, track, source);
        host.redo().unwrap();
        assert_all_panes(&host, track, source);
        host.undo().unwrap();
        let clipboard = host
            .copy_selection(&host.pane(c).unwrap().session().selection)
            .unwrap();
        let plan = plan_paste_keys(
            host.doc(),
            &clipboard,
            PasteOptions {
                time_mode: crate::interaction::PasteTimeMode::Offset(Tick(10)),
                collision_policy: KeyCollisionPolicy::OverwriteExisting,
                ..PasteOptions::default()
            },
        )
        .unwrap();
        host.apply_outcome(plan, "Paste without pane")
            .unwrap()
            .unwrap();
        assert_all_panes(&host, track, source);
    }

    #[test]
    fn controlled_dispatch_and_explicit_commit_broadcast_once_and_leave_no_change_alone() {
        for mode in 0..3 {
            let (mut host, [a, b, c], track, [source, target, _]) = host_fixture();
            host.handle_input(a, down(90.)).unwrap();
            host.handle_input(a, motion(100.)).unwrap();
            match mode {
                0 => {
                    let mut out = host.handle_input(a, up(100.)).unwrap();
                    assert!(!out.changes.document_changed);
                    assert!(
                        host.pending_transaction()
                            .unwrap()
                            .preview_stamp()
                            .is_some()
                    );
                    host.apply_input_outcome(a, &mut out).unwrap().unwrap();
                    assert!(out.changes.document_changed && out.changes.selection_changed);
                    assert!(host.apply_input_outcome(a, &mut out).unwrap().is_none());
                }
                1 => {
                    let out = host.dispatch_input(a, up(100.)).unwrap();
                    assert!(out.changes.document_changed && out.changes.selection_changed);
                    assert!(out.commit_proposal().is_none());
                }
                _ => {
                    host.commit_active_gesture(a).unwrap().unwrap();
                }
            }
            assert_eq!(host.history().undo_len(), 1);
            assert_all_panes(&host, track, target);
            host.undo().unwrap().unwrap();
            select_all_panes(&mut host, track, source);
            host.handle_input(b, down(90.)).unwrap();
            let active = host.doc().preview().active_lease().unwrap();
            host.handle_input(c, down(230.)).unwrap();
            host.update_snapshot(c).unwrap();
            let identity = host.pane(c).unwrap().snapshot().identity;
            let seq = host.doc().preview_seq();
            let empty = EditDelta::new(host.doc(), Vec::new());
            assert!(
                host.apply_edit_from(Some(a), &empty, "Empty")
                    .unwrap()
                    .is_none()
            );
            assert!(
                host.apply_outcome(EditOutcome::NoChange, "None")
                    .unwrap()
                    .is_none()
            );
            assert!(host.undo().unwrap().is_none());
            assert!(host.jump_history(host.stamp(), 0).unwrap().is_none());
            assert!(host.can_redo());
            host.doc().validate_lease(active).unwrap();
            assert_eq!(host.doc().preview_seq(), seq);
            assert_eq!(host.pane(c).unwrap().snapshot().identity, identity);
            assert_eq!(
                host.pane(c).unwrap().session().active_gesture(),
                Some(GestureKind::Marquee)
            );
        }
    }

    #[test]
    fn direct_edits_disconnect_history_and_prune_all_panes() {
        let (mut host, [a, ..], track, _) = host_fixture();
        quantize(&mut host.editor(a).unwrap(), 20);
        quantize(&mut host.editor(a).unwrap(), 60);
        host.undo().unwrap();
        assert!(host.can_undo() && host.can_redo());
        host.doc_mut().remove_track(track).unwrap();
        assert!(!host.can_undo() && !host.can_redo());
        assert_eq!(host.undo_label(), None);
        assert_eq!(host.redo_label(), None);
        host.reconcile_external_doc_edit().unwrap();
        assert!(host.history().is_current(host.doc()));
        assert_eq!(host.history().entries().len(), 0);
        for id in host.pane_ids() {
            assert_eq!(host.pane(id).unwrap().session().selection.len(), 0);
        }
        let (mut ws, track) = make_workspace();
        ws.breakdown_tween(&[track], Tick(2 * FLICKS_PER_SECOND), 0.5, None)
            .unwrap();
        assert!(ws.can_undo());
        ws.doc_mut().add_track(None, TrackKind::Group).unwrap();
        assert!(!ws.can_undo());
        ws.reconcile_external_doc_edit().unwrap();
        assert!(ws.history().is_current(ws.doc()));
        assert_eq!(ws.history().undo_len(), 0);
        *ws.doc_mut() = ws.doc().clone();
        ws.reconcile_external_doc_edit().unwrap();
        assert!(ws.update_snapshot().is_ok());
    }

    fn exercise_editor(mut editor: TimelineEditor<'_>, track: TrackId) {
        assert_eq!(editor.doc().stamp(), editor.stamp());
        editor.session_mut().snap_config.enabled_time = false;
        editor.session_mut().profile.drag_threshold_px = 0.0;
        assert_eq!(editor.edit_policy(), EditPolicy::Editable);
        assert!(matches!(
            editor.hit_test_point((90., 40.)).unwrap(),
            Some(HitTarget::Key { .. })
        ));
        assert_eq!(editor.hit_test_point((300., 180.)).unwrap(), None);
        editor.handle_input(down(90.)).unwrap();
        assert_eq!(editor.active_gesture(), Some(GestureKind::MoveKeys));
        assert_eq!(editor.captured_button(), Some(PointerButton::Primary));
        assert!(editor.has_active_mutation());
        assert!(
            editor
                .set_edit_policy(EditPolicy::ReadOnly)
                .unwrap()
                .lease_event
                .is_some()
        );
        assert!(!editor.has_active_mutation());
        assert!(editor.cancel_gesture().unwrap().gesture.is_none());
        editor.set_edit_policy(EditPolicy::Editable).unwrap();
        editor.handle_input(down(90.)).unwrap();
        let mut controlled = editor.handle_input(up(84.)).unwrap();
        assert!(
            editor
                .pending_transaction()
                .unwrap()
                .preview_stamp()
                .is_some()
        );
        assert!(!controlled.changes.document_changed);
        editor
            .apply_input_outcome(&mut controlled)
            .unwrap()
            .unwrap();
        assert!(controlled.changes.document_changed);
        assert!(editor.can_undo());
        assert_eq!(editor.undo_label(), Some("Move keys"));
        editor.undo().unwrap();
        assert!(editor.can_redo());
        assert_eq!(editor.redo_label(), Some("Move keys"));
        editor.redo().unwrap();
        editor.jump_history(editor.stamp(), 0).unwrap();
        editor.dispatch_input(down(90.)).unwrap();
        assert!(
            editor
                .dispatch_input(up(80.))
                .unwrap()
                .changes
                .document_changed
        );
        editor.handle_input(down(80.)).unwrap();
        editor.handle_input(motion(75.)).unwrap();
        editor.commit_active_gesture().unwrap().unwrap();
        assert_eq!(editor.history().current_position(), 2);
        let delta = EditDelta::new(
            editor.doc(),
            vec![EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Group,
            }],
        );
        editor.apply_edit(&delta, "Group").unwrap().unwrap();
        let group = editor.doc().root_tracks()[1];
        assert!(editor.move_sibling(track, true).unwrap().is_some());
        assert!(editor.move_sibling(track, true).unwrap().is_none());
        assert!(editor.move_track(track, Some(group), 0).unwrap().is_some());
        assert!(editor.toggle_collapsed(group).unwrap());
        let mut rows = Vec::new();
        assert_eq!(editor.project_track_rows(&mut rows).unwrap().total_rows, 1);
        editor.toggle_collapsed(group).unwrap();
        assert!(
            editor
                .set_track_filter(TrackFilter {
                    animated_only: true,
                    ..TrackFilter::default()
                })
                .unwrap()
        );
        assert!(!editor.scroll_tracks(1.).unwrap());
        assert!(!editor.clamp_track_scroll().unwrap());
        assert!(editor.frame_selection().unwrap());
        assert!(editor.frame_all().unwrap());
        assert!(!editor.frame_visible().unwrap());
        editor.rebuild_snapshot().unwrap();
        assert!(editor.snapshot().identity.is_some());
        assert!(editor.step_playback(-1.).is_err());
        assert!(editor.step_playback(f64::NAN).is_err());
        let mut transport = editor.playback();
        transport.stop_at(Tick(30).into());
        transport.set_loop_range(Some(
            TickRange::try_new(Tick(0), Tick(2 * FLICKS_PER_SECOND)).unwrap(),
        ));
        editor.set_playback(transport);
        editor
            .dispatch_input(TimelineInput::KeyDown {
                key: TimelineKey::Space,
                modifiers: Modifiers::default(),
            })
            .unwrap();
        assert_eq!(editor.playback().state(), PlayState::Playing);
        assert!(editor.step_playback(0.).unwrap().include_start_closed);
        editor.update_snapshot().unwrap();
        let allocs = allocation_counter::measure(|| {
            for _ in 0..64 {
                let interval = editor.step_playback(1.0 / 64.0).unwrap();
                assert_eq!(
                    interval.delta,
                    TickReal::from_tick(Tick(FLICKS_PER_SECOND / 64))
                );
                assert_eq!(
                    editor.update_snapshot().unwrap().0,
                    UpdatedLayers {
                        playhead: true,
                        ..UpdatedLayers::default()
                    }
                );
            }
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
        assert_eq!(
            editor.playback().playhead(),
            Tick(30 + FLICKS_PER_SECOND).into()
        );
    }

    #[test]
    fn workspace_and_pane_editors_have_identical_authoring_and_warm_playback() {
        let (doc, track, _) = fixture();
        let mut ws = DopesheetWorkspace::from_doc(doc.clone(), viewport()).unwrap();
        exercise_editor(ws.editor(), track);
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let a = host.create_pane(viewport()).unwrap();
        let b = host.create_pane(viewport()).unwrap();
        exercise_editor(host.editor(a).unwrap(), track);
        assert_eq!(ws.playback(), *host.pane(a).unwrap().session().playback());
        assert_eq!(
            host.pane(b).unwrap().session().playback().playhead(),
            host.playback().playhead()
        );
        let mut editor = host.editor(b).unwrap();
        let seek = editor
            .handle_input(TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (150., 10.),
                modifiers: Modifiers::default(),
            })
            .unwrap();
        assert!(seek.changes.playhead_changed);
        assert_eq!(
            host.pane(a).unwrap().session().playback().playhead(),
            host.playback().playhead()
        );
    }

    fn history_input(redo: bool) -> TimelineInput {
        TimelineInput::KeyDown {
            key: TimelineKey::KeyZ,
            modifiers: Modifiers {
                ctrl: true,
                shift: redo,
                ..Default::default()
            },
        }
    }

    #[test]
    fn delayed_history_commands_cannot_replay_another_panes_edit_or_a_reload() {
        let (mut host, [a, b, _], _, _) = host_fixture();
        quantize(&mut host.editor(a).unwrap(), 20);
        let mut undo = host.handle_input(a, history_input(false)).unwrap();
        quantize(&mut host.editor(b).unwrap(), 60);
        let head = host.stamp();
        assert!(host.apply_input_outcome(a, &mut undo).is_err());
        assert!(matches!(
            undo.history_command(),
            Some((crate::HistoryCommand::Undo, _))
        ));
        assert_eq!(host.stamp(), head);
        assert_eq!(host.history().undo_len(), 2);
        let mut undo = host.handle_input(a, history_input(false)).unwrap();
        host.set_edit_capabilities(a, EditCapabilities::read_only())
            .unwrap();
        assert!(host.apply_input_outcome(a, &mut undo).is_err());
        assert!(undo.has_pending_action());

        let (doc, track, [key, ..]) = fixture();
        let mut ws = DopesheetWorkspace::from_doc(doc.clone(), viewport()).unwrap();
        ws.session_mut().selection.keys.push((track, key));
        quantize(&mut ws.editor(), 20);
        let mut delayed = ws.handle_input(history_input(false)).unwrap();
        ws.undo().unwrap();
        let mut redo = ws.handle_input(history_input(true)).unwrap();
        ws.reload_doc(doc).unwrap();
        ws.session_mut().selection.keys.push((track, key));
        quantize(&mut ws.editor(), 20);
        let head = ws.stamp();
        assert!(ws.apply_input_outcome(&mut delayed).is_err());
        assert_eq!(ws.stamp(), head);
        ws.undo().unwrap();
        assert!(ws.apply_input_outcome(&mut redo).is_err());
        assert!(ws.can_redo());
    }

    #[test]
    fn history_replay_and_fast_release_report_changes_across_sync() {
        let (mut host, [a, _, _], track, [key, ..]) = host_fixture();
        quantize(&mut host.editor(a).unwrap(), 20);
        host.undo().unwrap();
        select_all_panes(&mut host, track, key);
        let mut redo = host.handle_input(a, history_input(true)).unwrap();
        host.handle_input(a, down(90.)).unwrap();
        let lease = host.doc().preview().active_lease().unwrap();
        host.apply_input_outcome(a, &mut redo).unwrap().unwrap();
        assert!(redo.changes.document_changed && redo.changes.selection_changed);
        assert!(redo.changes.preview_changed && redo.needs_redraw && !redo.capture_active());
        assert_eq!(
            redo.lease_event,
            Some(crate::interaction::LeaseEvent::Cancelled(lease))
        );
        assert!(redo.pending_action.is_none());

        for command in [false, true] {
            let (mut host, [a, _, _], track, _) = host_fixture();
            host.dispatch_input(a, down(90.)).unwrap();
            let lease = host.doc().preview().active_lease().unwrap();
            host.doc_mut().remove_track(track).unwrap();
            let out = if command {
                host.execute_command(a, TimelineCommand::Undo).unwrap()
            } else {
                host.dispatch_input(a, up(110.)).unwrap()
            };
            assert!(out.needs_redraw && !out.capture_active());
            assert!(out.changes.selection_changed && out.changes.document_changed);
            assert!(out.changes.preview_changed);
            assert_eq!(
                out.lease_event,
                Some(crate::interaction::LeaseEvent::Cancelled(lease))
            );
        }
    }

    #[test]
    fn cancelling_marquee_restores_linked_selection() {
        let (mut host, [a, b, _], track, [key, ..]) = host_fixture();
        for id in [a, b] {
            host.set_pane_link(
                id,
                Some(crate::LinkGroupId::from_raw(1, 1)),
                crate::PaneLinkPolicy::SELECTION,
            )
            .unwrap();
        }
        host.handle_input(a, down(170.)).unwrap();
        host.handle_input(a, motion(230.)).unwrap();
        assert!(host.pane(b).unwrap().session().selection.is_empty());
        host.cancel_gesture(a).unwrap();
        assert_eq!(
            host.pane(b).unwrap().session().selection.keys,
            [(track, key)]
        );
    }

    #[test]
    fn workspace_release_checks_tangent_permissions_and_keeps_controlled_proposals() {
        for controlled in [false, true] {
            let mut doc = TimelineDoc::new(DocId(77));
            let mut curve = CurveTrack::default();
            let tangent = KeyTangent {
                out_dt: 5.,
                ..Default::default()
            };
            let a = curve
                .insert_key(CurveKey::new(Tick(100), 1., tangent))
                .unwrap();
            let b = curve
                .insert_key(CurveKey::new(Tick(140), 2., KeyTangent::default()))
                .unwrap();
            let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
            let mut workspace = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
            workspace
                .set_edit_capabilities(EditCapabilities::SELECTION | EditCapabilities::KEY_EDIT)
                .unwrap();
            let session = workspace.session_mut();
            session.retime_cage_enabled = true;
            session.snap_config.enabled_time = false;
            session.selection.keys = vec![(track, a), (track, b)];
            let stamp = workspace.stamp();
            workspace.dispatch_input(down(140.)).unwrap();
            workspace.dispatch_input(motion(180.)).unwrap();
            if controlled {
                assert!(workspace.handle_input(up(180.)).is_err());
                assert!(workspace.pending_transaction().is_none());
            } else {
                assert!(workspace.dispatch_input(up(180.)).is_err());
            }
            assert_eq!(workspace.stamp(), stamp);
            assert_eq!(workspace.history().undo_len(), 0);
            assert_eq!(workspace.captured_button(), None);
            assert_eq!(workspace.doc().preview().active_lease(), None);
        }
    }

    #[test]
    fn paste_requires_both_capabilities_independently_of_history_label() {
        let (mut host, [a, _, _], _, _) = host_fixture();
        let clipboard = host.copy_selection_from(a).unwrap();
        let options = || PasteOptions {
            time_mode: crate::interaction::PasteTimeMode::Offset(Tick(50)),
            ..Default::default()
        };
        for caps in [EditCapabilities::CLIPBOARD, EditCapabilities::KEY_EDIT] {
            host.set_edit_capabilities(a, caps).unwrap();
            assert!(
                host.editor(a)
                    .unwrap()
                    .paste_keys(&clipboard, options())
                    .is_err()
            );
        }
        let mut editor = host.editor(a).unwrap();
        let edit = plan_quantize_keys(
            editor.doc(),
            &editor.session().selection,
            QuantizeGrid::TickStep(Tick(20)),
            KeyCollisionPolicy::KeepExisting,
        )
        .unwrap();
        assert!(editor.apply_outcome(edit, "Paste keys").unwrap().is_some());
    }

    #[test]
    fn external_mutation_is_visible_in_the_first_input_including_sync_only_ticks() {
        for via_editor in [false, true] {
            for event in [TimelineInput::TickDt(TickReal::ZERO), down(90.)] {
                let (mut host, [a, b, _], track, _) = host_fixture();
                host.handle_input(a, down(90.)).unwrap();
                let lease = host.doc().preview().active_lease().unwrap();
                host.doc_mut().remove_track(track).unwrap();
                let outcome = if via_editor {
                    host.editor(a).unwrap().handle_input(event)
                } else {
                    host.handle_input(a, event)
                }
                .unwrap();
                assert_eq!(
                    outcome.lease_event,
                    Some(crate::interaction::LeaseEvent::Cancelled(lease))
                );
                assert!(outcome.changes.selection_changed);
                assert!(!outcome.capture_active());
                assert_eq!(host.pane(b).unwrap().session().selection.len(), 0);
                assert!(host.history().is_current(host.doc()));
            }
        }
    }

    #[test]
    fn editor_transport_commands_reach_inactive_panes_and_ticks_do_not_advance_twice() {
        let (mut host, [a, b, c], _, _) = host_fixture();
        let range = TickRange::try_new(Tick(0), Tick(400)).unwrap();
        let mut editor = host.editor(a).unwrap();
        editor.play();
        editor.pause();
        editor.toggle_playback();
        editor.set_loop_range(Some(range));
        let interval = editor.seek(Tick(60).into());
        assert_eq!(interval.delta, Tick(60).into());
        for id in [a, b, c] {
            let session = host.pane(id).unwrap().session();
            assert_eq!(session.playback().state(), PlayState::Playing);
            assert_eq!(session.playback().playhead(), Tick(60).into());
            assert_eq!(session.playback().loop_mode().range(), Some(range));
            let out = host
                .handle_input(id, TimelineInput::TickDt(Tick(5).into()))
                .unwrap();
            assert!(out.needs_tick && out.playback_interval.is_none() && out.changes.is_empty());
        }
        assert_eq!(host.playback().playhead(), Tick(60).into());
    }

    #[test]
    #[cfg(feature = "nle")]
    fn nle_dispatch_and_deletion_reconcile_selection_and_ripple_tracks() {
        use crate::model::{Clip, ClipTrack};
        let mut doc = TimelineDoc::new(DocId(775));
        let track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let clip = doc
            .add_clip(
                track,
                Clip::new(
                    TickRange::try_new(Tick(40), Tick(100)).unwrap(),
                    Tick::ZERO,
                    crate::FrameRate::default(),
                    crate::PayloadId(1),
                )
                .unwrap(),
            )
            .unwrap();
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let [a, b] = core::array::from_fn(|_| {
            let id = host.create_pane(viewport()).unwrap();
            let session = host.pane_mut(id).unwrap().session_mut();
            session.snap_config.enabled_time = false;
            session.selection.clips.push(clip);
            session.ripple_tracks.push(track);
            id
        });
        host.handle_input(a, down(80.)).unwrap();
        let mut out = host.handle_input(a, up(100.)).unwrap();
        assert!(
            host.pending_transaction()
                .and_then(PendingTransaction::edit_plan)
                .is_some()
                && !out.changes.document_changed
        );
        let old = host.stamp();
        let mut stale_plan = host
            .pending_transaction()
            .and_then(PendingTransaction::edit_plan)
            .unwrap()
            .clone();
        host.apply_input_outcome(a, &mut out).unwrap().unwrap();
        assert!(out.changes.document_changed && !out.changes.selection_changed);
        assert!(!out.changes.preview_changed);
        assert_eq!(host.doc().clip(clip).unwrap().start, Tick(60));
        stale_plan.stamp.instance_id = host.doc().clone().instance_id();
        let mut stale_out = InputOutcome {
            pending_action: Some(crate::PendingAction::Timeline {
                plan: stale_plan,
                kind: crate::CommitKind::Moved,
                label: "Move clips",
                required_capabilities: EditCapabilities::CLIP_EDIT,
            }),
            ..InputOutcome::default()
        };
        assert!(matches!(
            host.apply_input_outcome(a, &mut stale_out),
            Err(CoreError::InstanceMismatch { .. })
        ));
        assert_ne!(host.stamp(), old);
        let out = host
            .dispatch_input(
                a,
                TimelineInput::KeyDown {
                    key: TimelineKey::Delete,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert!(out.changes.document_changed && out.changes.selection_changed);
        assert_eq!(host.pane(b).unwrap().session().selection.len(), 0);
        let remove = EditDelta::new(host.doc(), vec![EditOp::RemoveTrack { track }]);
        host.apply_edit(&remove, "Remove track").unwrap().unwrap();
        for id in [a, b] {
            assert_eq!(host.pane(id).unwrap().session().ripple_tracks.len(), 0);
        }
    }

    #[test]
    fn history_jump_rejects_same_head_after_reload_before_sync() {
        let (mut host, [pane, _, _], track, _) = host_fixture();
        let advance = |host: &mut MultiViewHost| {
            for i in 1..=4 {
                let edit = EditDelta::new(
                    host.doc(),
                    vec![EditOp::InsertCurveKey {
                        track,
                        key: CurveKey::new(Tick(i), 1., KeyTangent::default()),
                    }],
                );
                host.apply_edit(&edit, "key").unwrap().unwrap();
            }
        };
        advance(&mut host);
        let saved = host.stamp();
        assert_eq!(saved.history_head.0, 5);
        host.reload_doc(fixture().0).unwrap();
        advance(&mut host);
        assert_eq!(saved.doc_id, host.stamp().doc_id);
        assert_eq!(saved.history_head, host.stamp().history_head);
        let current = host.stamp();
        assert!(matches!(
            host.editor(pane).unwrap().jump_history(saved, 0),
            Err(CoreError::InstanceMismatch { .. })
        ));
        assert!(matches!(
            host.jump_history(saved, 0),
            Err(CoreError::InstanceMismatch { .. })
        ));
        assert_eq!(host.stamp(), current);
        assert_eq!(host.history().current_position(), 4);
        let mut workspace = DopesheetWorkspace::from_doc(host.doc().clone(), viewport()).unwrap();
        assert!(matches!(
            workspace.jump_history(saved, 0),
            Err(CoreError::InstanceMismatch { .. })
        ));
    }

    #[test]
    fn mixed_duplicate_and_new_paste_redirect_only_writes_in_the_origin() {
        for (offset, policy) in [
            (10, KeyCollisionPolicy::OverwriteExisting),
            (10, KeyCollisionPolicy::KeepExisting),
            (50, KeyCollisionPolicy::Reject),
        ] {
            let (mut host, panes, track, [a, b, _]) = host_fixture();
            for id in panes {
                host.pane_mut(id)
                    .unwrap()
                    .session_mut()
                    .selection
                    .keys
                    .push((track, b));
            }
            let origin = panes[0];
            let selected = &host.pane(origin).unwrap().session().selection;
            let plan = if offset == 50 {
                let clipboard = plan_copy_keys(host.doc(), selected).unwrap();
                plan_paste_keys(
                    host.doc(),
                    &clipboard,
                    PasteOptions {
                        time_mode: crate::interaction::PasteTimeMode::Offset(Tick(offset)),
                        collision_policy: policy,
                        ..Default::default()
                    },
                )
                .unwrap()
            } else {
                plan_duplicate_keys(host.doc(), selected, Tick(offset), policy).unwrap()
            };
            let receipt = host
                .apply_outcome_from(Some(origin), plan, "copy")
                .unwrap()
                .unwrap();
            assert_eq!(receipt.selection.replaced_keys, []);
            let curve = host.doc().curve_track(track).unwrap();
            let at = |tick| curve.dense_to_key()[curve.times().binary_search(&Tick(tick)).unwrap()];
            let dest = at(100 + offset);
            let first = if policy == KeyCollisionPolicy::KeepExisting {
                a
            } else {
                at(90 + offset)
            };
            assert_eq!(
                host.pane(origin).unwrap().session().selection.keys,
                [(track, first), (track, dest)]
            );
            assert!(
                receipt
                    .selection
                    .initiating_view
                    .contains(&(track, b, dest))
            );
            for id in &panes[1..] {
                assert_eq!(
                    host.pane(*id).unwrap().session().selection.keys,
                    [(track, a), (track, b)]
                );
            }
            host.undo().unwrap();
            host.pane_mut(origin).unwrap().session_mut().selection.keys =
                vec![(track, a), (track, b)];
            let redo = host.redo().unwrap().unwrap();
            assert_eq!(redo.selection.initiating_view, []);
            for id in panes {
                assert_eq!(
                    host.pane(id).unwrap().session().selection.keys,
                    [(track, a), (track, b)]
                );
            }
        }
    }
}
