//! Document ownership, pane lifetime and publication ordering.

use super::TimelineEditor;
use crate::error::{CoreError, Result};
use crate::eval::EvalInterval;
use crate::id::{DocId, DocumentStamp, SessionId, TrackId};
use crate::interaction::{
    EditPolicy, GestureCancellation, HitTarget, InputOutcome, PlayState, PlaybackController,
    TimelineInput, TimelineSession, plan_move_sibling, plan_move_track,
};
use crate::model::TimelineDoc;
use crate::nle::{ConstraintBlocker, PlanError, PlanResult};
use crate::transaction::{
    ApplyReceipt, EditDelta, EditOutcome, HistoryStack, apply_delta, delta_from_commit_proposal,
};
use crate::view::{
    RowMetrics, TimelineViewSnapshot, TrackFilter, UpdatedLayers, Viewport2D, VisibleTrackRow,
    build_view_snapshot, project_track_rows, update_view_snapshot,
};
use alloc::{collections::BTreeMap, vec::Vec};

const MISSING_PANE: CoreError = CoreError::InvalidHandle("timeline pane");

/// Independent interaction state and reusable projection owned by a host.
#[derive(Debug)]
pub struct TimelinePaneView {
    session: TimelineSession,
    snapshot: TimelineViewSnapshot,
}

impl TimelinePaneView {
    pub const fn session(&self) -> &TimelineSession {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut TimelineSession {
        &mut self.session
    }

    pub const fn snapshot(&self) -> &TimelineViewSnapshot {
        &self.snapshot
    }

    fn fresh_session(&self, doc: &mut TimelineDoc, id: SessionId) -> Result<TimelineSession> {
        let old = &self.session;
        old.viewport.validate_for_projection()?;
        let mut new = TimelineSession::new(id, old.viewport);
        new.snap_config = old.snap_config;
        new.hit_radii = old.hit_radii;
        new.frame_key_behavior = old.frame_key_behavior;
        new.shift_click_behavior = old.shift_click_behavior;
        new.ripple_options = old.ripple_options;
        new.soft_selection = old.soft_selection;
        new.key_collision_policy = old.key_collision_policy;
        new.retime_cage_enabled = old.retime_cage_enabled;
        new.follow_active_preview = old.follow_active_preview;
        *new.track_filter = old.track_filter.clone();
        new.set_edit_policy(doc, old.edit_policy())?;
        new.sync_document(doc)?;
        Ok(new)
    }
}

/// One publication chain and one clock shared by all managed panes.
#[derive(Debug)]
pub struct MultiViewHost {
    doc: TimelineDoc,
    history: HistoryStack,
    panes: BTreeMap<SessionId, TimelinePaneView>,
    pub playback: PlaybackController,
}

fn prepare(doc: &mut TimelineDoc) -> Result<()> {
    if doc.preview().active_lease().is_some() {
        doc.invalidate_preview()?;
    }
    Ok(())
}

impl MultiViewHost {
    pub fn new(doc_id: DocId) -> Self {
        Self::with_document(TimelineDoc::new(doc_id))
    }

    pub fn from_doc(mut doc: TimelineDoc) -> Result<Self> {
        prepare(&mut doc)?;
        Ok(Self::with_document(doc))
    }

    fn with_document(doc: TimelineDoc) -> Self {
        let mut history = HistoryStack::default();
        history.reset_to_document(&doc);
        Self {
            doc,
            history,
            panes: BTreeMap::new(),
            playback: PlaybackController::default(),
        }
    }

    /// Prepare every replacement session before switching documents. Only the old
    /// projection contents are dropped, so the next frame can reuse all allocations.
    pub fn reload_doc(&mut self, mut doc: TimelineDoc) -> Result<()> {
        prepare(&mut doc)?;
        Self::replace_sessions(&mut self.panes, &mut doc)?;
        self.playback = PlaybackController::default();
        self.doc = doc;
        self.history.reset_to_document(&self.doc);
        Ok(())
    }

    fn replace_sessions(
        panes: &mut BTreeMap<SessionId, TimelinePaneView>,
        doc: &mut TimelineDoc,
    ) -> Result<()> {
        let sessions = panes
            .iter()
            .map(|(&id, pane)| pane.fresh_session(doc, id))
            .collect::<Result<Vec<_>>>()?;
        for (pane, session) in panes.values_mut().zip(sessions) {
            pane.session = session;
            pane.snapshot.clear();
        }
        Ok(())
    }

    pub const fn doc(&self) -> &TimelineDoc {
        &self.doc
    }

    /// Prefer `reload_doc` for instance replacement. Call `reconcile_external_doc_edit`
    /// after editing through this reference to discard a disconnected undo chain.
    pub fn doc_mut(&mut self) -> &mut TimelineDoc {
        &mut self.doc
    }

    pub const fn stamp(&self) -> DocumentStamp {
        self.doc.stamp()
    }

    pub const fn history(&self) -> &HistoryStack {
        &self.history
    }

    pub fn pane_ids(&self) -> impl ExactSizeIterator<Item = SessionId> + '_ {
        self.panes.keys().copied()
    }

    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    pub fn contains_pane(&self, id: SessionId) -> bool {
        self.panes.contains_key(&id)
    }

    pub fn pane(&self, id: SessionId) -> Option<&TimelinePaneView> {
        self.panes.get(&id)
    }

    pub fn pane_mut(&mut self, id: SessionId) -> Option<&mut TimelinePaneView> {
        self.panes.get_mut(&id)
    }

    pub fn editor(&mut self, id: SessionId) -> Result<TimelineEditor<'_>> {
        self.prepare_input(id)?;
        Ok(TimelineEditor::Pane {
            host: self,
            pane: id,
        })
    }

    pub fn create_pane(&mut self, viewport: Viewport2D) -> Result<SessionId> {
        viewport.validate_for_projection()?;
        self.reconcile_external_doc_edit()?;
        let id = SessionId::next();
        let mut session = TimelineSession::new(id, viewport);
        session.follow_active_preview = true;
        session.playback = self.playback;
        session.sync_document(&mut self.doc)?;
        self.panes.insert(
            id,
            TimelinePaneView {
                session,
                snapshot: TimelineViewSnapshot::default(),
            },
        );
        Ok(id)
    }

    pub fn close_pane(&mut self, id: SessionId) -> Result<bool> {
        if !self.contains_pane(id) {
            return Ok(false);
        }
        self.reconcile_external_doc_edit()?;
        self.cancel_gesture(id)?;
        // A host may also have opened a lease directly through doc_mut.
        if let Some(lease) = self
            .doc
            .preview()
            .active_lease()
            .filter(|lease| lease.owner == id)
        {
            self.doc.cancel_lease(lease)?;
        }
        self.panes.remove(&id);
        Ok(true)
    }

    fn instance_replaced(&self) -> bool {
        self.history
            .current_head()
            .is_some_and(|head| head.instance_id != self.doc.instance_id())
    }

    pub fn reconcile_external_doc_edit(&mut self) -> Result<()> {
        if self.history.is_current(&self.doc) {
            return Ok(());
        }
        if self.instance_replaced() {
            prepare(&mut self.doc)?;
            Self::replace_sessions(&mut self.panes, &mut self.doc)?;
            self.playback = PlaybackController::default();
        } else {
            for pane in self.panes.values_mut() {
                pane.session.sync_document(&mut self.doc)?;
                pane.snapshot.clear();
            }
        }
        self.history.reset_to_document(&self.doc);
        Ok(())
    }

    pub(super) fn sync_pane(
        &mut self,
        id: SessionId,
    ) -> Result<(&mut TimelineDoc, &mut TimelinePaneView)> {
        self.reconcile_external_doc_edit()?;
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.session.playback = self.playback;
        pane.session.sync_document(&mut self.doc)?;
        Ok((&mut self.doc, pane))
    }

    pub(super) fn ensure_editable(&self, id: SessionId) -> Result<()> {
        let pane = self.pane(id).ok_or(MISSING_PANE)?;
        if pane.session.edit_policy() == EditPolicy::ReadOnly {
            return Err(CoreError::EditRejected("read-only session"));
        }
        Ok(())
    }

    pub const fn playback(&self) -> PlaybackController {
        self.playback
    }

    pub fn set_playback(&mut self, playback: PlaybackController) {
        self.playback = playback;
        for pane in self.panes.values_mut() {
            pane.session.playback = playback;
        }
    }

    /// Advance the shared transport once per frame. Per-pane `TickDt` events only synchronize.
    pub fn step_playback(&mut self, dt_secs: f64) -> Result<EvalInterval> {
        let interval = self
            .playback
            .step_seconds(dt_secs, self.doc.timebase().ticks_per_second)?;
        self.set_playback(self.playback);
        Ok(interval)
    }

    /// Controlled input. The caller decides whether to accept a proposal or plan.
    pub fn handle_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        self.controlled_input(id, input, false)
    }

    fn prepare_input(
        &mut self,
        id: SessionId,
    ) -> Result<(&mut TimelineDoc, &mut TimelinePaneView)> {
        // On an external edit to the same instance, let core observe the old pane state
        // even when the caller borrows an editor just before delivering the event.
        if self.instance_replaced() {
            self.reconcile_external_doc_edit()?;
        }
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.session.playback = self.playback;
        Ok((&mut self.doc, pane))
    }

    pub(super) fn controlled_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
        advance_clock: bool,
    ) -> PlanResult<InputOutcome> {
        let (doc, pane) = self.prepare_input(id)?;
        let transport = pane.session.playback;
        let sync_only = !advance_clock && matches!(input, TimelineInput::TickDt(_));
        if sync_only {
            pane.session.playback.pause();
        }
        let result = pane.session.handle_input(doc, input);
        if sync_only {
            pane.session.playback = transport;
        }
        let playback = pane.session.playback;
        if playback != self.playback {
            self.set_playback(playback);
        }
        self.reconcile_external_doc_edit()?;
        let mut outcome = result?;
        if sync_only {
            outcome.needs_tick = playback.state == PlayState::Playing;
            outcome.needs_redraw |= outcome.needs_tick;
        }
        Ok(outcome)
    }

    /// Handle input and publish any resulting edit once through shared history.
    pub fn dispatch_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        let mut outcome = self.handle_input(id, input)?;
        self.apply_input_outcome(id, &mut outcome)?;
        Ok(outcome)
    }

    /// Finish all interrupted gestures first, then replay replacements in order.
    /// Only after the final step is it safe to prune against the new document.
    fn broadcast(&mut self, origin: Option<SessionId>, receipts: &[ApplyReceipt]) -> Result<()> {
        if receipts.is_empty() {
            return Ok(());
        }
        for pane in self.panes.values_mut() {
            pane.session.cancel_for_publication(&mut self.doc)?;
        }
        for (&id, pane) in &mut self.panes {
            pane.session
                .reconcile_publication(&mut self.doc, receipts, origin == Some(id))?;
            pane.snapshot.clear();
        }
        Ok(())
    }

    /// Publish a host operation without a selecting pane. For pane-local commands
    /// use [`Self::apply_edit_from`] or a borrowed editor.
    pub fn apply_edit(&mut self, delta: &EditDelta, label: &str) -> Result<Option<ApplyReceipt>> {
        self.apply_edit_from(None, delta, label)
    }

    pub fn apply_edit_from(
        &mut self,
        origin: Option<SessionId>,
        delta: &EditDelta,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        if let Some(id) = origin {
            self.ensure_editable(id)?;
        }
        self.doc.validate_stamp(delta.stamp)?;
        self.reconcile_external_doc_edit()?;
        let Some(applied) = apply_delta(&mut self.doc, delta)?.into_inner() else {
            return Ok(None);
        };
        let receipt = applied.receipt.clone();
        self.history.record(applied, label)?;
        self.broadcast(origin, core::slice::from_ref(&receipt))?;
        Ok(Some(receipt))
    }

    pub fn apply_outcome(
        &mut self,
        outcome: EditOutcome,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        self.apply_outcome_from(None, outcome, label)
    }

    pub fn apply_outcome_from(
        &mut self,
        origin: Option<SessionId>,
        outcome: EditOutcome,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        match outcome {
            EditOutcome::NoChange => Ok(None),
            EditOutcome::Changed(delta) => self.apply_edit_from(origin, &delta, label),
        }
    }

    /// A rejected outcome remains available to the host. `NoChange` consumes the
    /// proposal without invalidating peer previews or the redo branch.
    pub fn apply_input_outcome(
        &mut self,
        id: SessionId,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        let pane = self.pane(id).ok_or(MISSING_PANE)?;
        if outcome.commit_proposal.is_none() && outcome.nle_plan.is_none() {
            return Ok(None);
        }
        self.ensure_editable(id)?;
        let before = pane.session.revisions();
        let seq = self.doc.active_preview_stamp();
        let receipt = if let Some(proposal) = &outcome.commit_proposal {
            let delta = delta_from_commit_proposal(&self.doc, proposal)?;
            let receipt = self.apply_edit_from(Some(id), &delta, "Edit keys")?;
            outcome.commit_proposal = None;
            receipt
        } else if let Some(plan) = &outcome.nle_plan {
            self.doc.validate_stamp(plan.stamp)?;
            let receipt = self.apply_edit_from(Some(id), &plan.delta, "Edit timeline")?;
            outcome.nle_plan = None;
            receipt
        } else {
            return Ok(None);
        };
        if receipt.is_some() {
            let session = &self.panes[&id].session;
            let after = session.revisions();
            outcome.changes.document_changed = true;
            outcome.changes.selection_changed |= before.selection != after.selection;
            outcome.changes.visibility_changed |= before.visibility != after.visibility;
            outcome.changes.preview_changed |= seq != self.doc.active_preview_stamp();
            outcome.changes.overlay_changed |= before.overlay != after.overlay;
            outcome.captured_button = session.captured_button();
            outcome.needs_redraw = true;
        }
        Ok(receipt)
    }

    pub fn commit_active_gesture(&mut self, id: SessionId) -> Result<Option<ApplyReceipt>> {
        self.reconcile_external_doc_edit()?;
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        // Core owns the gesture's final pointer and performs the origin's remap.
        let receipt = pane
            .session
            .commit_and_apply_uncontrolled(&mut self.doc, &mut self.history)
            .map_err(|err| match err {
                PlanError::Core(error) => error,
                PlanError::Blocked(ConstraintBlocker::LockedTrack(track)) => {
                    CoreError::LockedTrack(track)
                }
                PlanError::Blocked(_) => {
                    CoreError::EditRejected("gesture blocked by clip constraints")
                }
            })?;
        if let Some(receipt) = &receipt {
            self.broadcast(None, core::slice::from_ref(receipt))?;
        }
        Ok(receipt)
    }

    pub fn cancel_gesture(&mut self, id: SessionId) -> Result<GestureCancellation> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .cancel_gesture(&mut self.doc)
    }

    pub fn set_edit_policy(
        &mut self,
        id: SessionId,
        policy: EditPolicy,
    ) -> Result<GestureCancellation> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .set_edit_policy(&mut self.doc, policy)
    }

    pub fn can_undo(&self) -> bool {
        self.undo_label().is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.redo_label().is_some()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.history
            .undo_label()
            .filter(|_| self.history.is_current(&self.doc))
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.history
            .redo_label()
            .filter(|_| self.history.is_current(&self.doc))
    }

    pub fn undo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.reconcile_external_doc_edit()?;
        let receipt = self.history.undo(&mut self.doc)?;
        self.broadcast(None, receipt.as_slice())?;
        Ok(receipt)
    }

    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.reconcile_external_doc_edit()?;
        let receipt = self.history.redo(&mut self.doc)?;
        self.broadcast(None, receipt.as_slice())?;
        Ok(receipt)
    }

    /// Returns the last publication, after broadcasting every intermediate step.
    pub fn jump_history(
        &mut self,
        expected_stamp: DocumentStamp,
        target_position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc().validate_stamp(expected_stamp)?;
        self.reconcile_external_doc_edit()?;
        let mut receipts = self
            .history
            .jump_to(&mut self.doc, expected_stamp, target_position)?;
        self.broadcast(None, &receipts)?;
        Ok(receipts.pop())
    }

    pub fn move_track(
        &mut self,
        track: TrackId,
        parent: Option<TrackId>,
        index: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.apply_outcome(
            plan_move_track(&self.doc, track, parent, index)?,
            "Move track",
        )
    }

    pub fn move_sibling(&mut self, track: TrackId, forward: bool) -> Result<Option<ApplyReceipt>> {
        self.apply_outcome(plan_move_sibling(&self.doc, track, forward)?, "Move track")
    }

    pub fn frame_all(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.frame_all(doc)
    }

    pub fn frame_selection(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.frame_selection(doc)
    }

    pub fn frame_visible(&mut self, id: SessionId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.frame_visible(doc)
    }

    pub fn toggle_collapsed(&mut self, id: SessionId, track: TrackId) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.toggle_collapsed(doc, track)
    }

    pub fn set_track_filter(&mut self, id: SessionId, filter: TrackFilter) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.set_track_filter(doc, filter)
    }

    pub fn scroll_tracks(&mut self, id: SessionId, delta_px: f32) -> Result<bool> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.scroll_tracks(doc, delta_px)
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
        let (doc, pane) = self.sync_pane(id)?;
        let session = &pane.session;
        build_view_snapshot(
            doc,
            session.read_view(),
            &session.viewport,
            &session.overlay_input(),
            &mut pane.snapshot,
        )?;
        Ok(&pane.snapshot)
    }

    pub fn update_snapshot(
        &mut self,
        id: SessionId,
    ) -> Result<(UpdatedLayers, &TimelineViewSnapshot)> {
        let (doc, pane) = self.sync_pane(id)?;
        let layers = update_view_snapshot(doc, &pane.session, &mut pane.snapshot)?;
        Ok((layers, &pane.snapshot))
    }

    pub fn project_track_rows(
        &mut self,
        id: SessionId,
        out: &mut Vec<VisibleTrackRow>,
    ) -> Result<RowMetrics> {
        let (doc, pane) = self.sync_pane(id)?;
        project_track_rows(
            doc,
            &pane.session.viewport,
            &pane.session.overlay_input(),
            out,
        )
    }
}
