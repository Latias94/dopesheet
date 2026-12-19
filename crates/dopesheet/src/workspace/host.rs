//! Document ownership, pane lifetime and publication ordering.

use super::TimelineEditor;
use crate::error::{CoreError, Result};
use crate::eval::EvalInterval;
use crate::id::{DocId, DocumentStamp, SessionId, TrackId};
use crate::interaction::{EditCapabilities, InteractionProfile, TimelineCommand};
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
    update_view_snapshot_with_changes,
};
use crate::{LinkGroupId, PaneLinkPolicy, PendingPaneChanges, PublicationLog};
use alloc::{collections::BTreeMap, vec::Vec};

const MISSING_PANE: CoreError = CoreError::InvalidHandle("timeline pane");

/// Independent interaction state and reusable projection owned by a host.
#[derive(Debug)]
pub struct TimelinePaneView {
    session: TimelineSession,
    snapshot: TimelineViewSnapshot,
    graph_rows: Vec<VisibleTrackRow>,
    graph_scroll: f32,
    consumed_publish_rev: u64,
    links: Option<(LinkGroupId, PaneLinkPolicy)>,
    last_link: Option<(SessionId, u64)>,
    link_state: Option<LinkState>,
}

impl TimelinePaneView {
    /// Graph-only snapshots omit sheet geometry. Keep their header rows per pane.
    pub fn header_rows(&self) -> &[VisibleTrackRow] {
        if self.session.viewport.pane_y_ranges().dopesheet.is_none() {
            &self.graph_rows
        } else {
            &self.snapshot.visible_rows
        }
    }

    pub fn consumed_publish_rev(&self) -> u64 {
        self.consumed_publish_rev
    }
    pub fn last_link(&self) -> Option<(SessionId, u64)> {
        self.last_link
    }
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
        new.profile = old.profile;
        new.set_edit_capabilities(doc, old.edit_capabilities())?;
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
    publications: PublicationLog,
    link_rev: u64,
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
            publications: PublicationLog::default(),
            link_rev: 0,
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
        self.publications.clear();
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
            pane.last_link = None;
            pane.link_state = None;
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

    pub fn set_history_limits(&mut self, limits: crate::HistoryLimits) {
        self.history.set_limits(limits);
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

    /// Compatibility entry point for adapters that consume a Begin event on press.
    pub fn create_pane(&mut self, viewport: Viewport2D) -> Result<SessionId> {
        self.create_pane_with_profile(
            viewport,
            InteractionProfile {
                drag_threshold_px: 0.,
                ..Default::default()
            },
        )
    }

    pub fn create_pane_with_profile(
        &mut self,
        viewport: Viewport2D,
        profile: InteractionProfile,
    ) -> Result<SessionId> {
        viewport.validate_for_projection()?;
        self.reconcile_external_doc_edit()?;
        let id = SessionId::next();
        let mut session = TimelineSession::new(id, viewport);
        session.profile = profile;
        session.follow_active_preview = true;
        session.playback = self.playback;
        session.sync_document(&mut self.doc)?;
        self.panes.insert(
            id,
            TimelinePaneView {
                session,
                snapshot: TimelineViewSnapshot::default(),
                graph_rows: Vec::new(),
                graph_scroll: 0.,
                consumed_publish_rev: self.doc.publish_rev(),
                links: None,
                last_link: None,
                link_state: None,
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
        self.publications.clear();
        self.history.reset_to_document(&self.doc);
        Ok(())
    }

    pub(super) fn sync_pane(
        &mut self,
        id: SessionId,
    ) -> Result<(&mut TimelineDoc, &mut TimelinePaneView)> {
        self.reconcile_external_doc_edit()?;
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        if pane.links.is_none() {
            pane.session.playback = self.playback;
        }
        pane.session.sync_document(&mut self.doc)?;
        Ok((&mut self.doc, pane))
    }

    pub(super) fn ensure_editable(&self, id: SessionId) -> Result<()> {
        let pane = self.pane(id).ok_or(MISSING_PANE)?;
        if !pane
            .session
            .edit_capabilities()
            .contains(EditCapabilities::HISTORY)
        {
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
        use core::ops::Bound::{Excluded, Unbounded};

        let interval = self
            .playback
            .step_seconds(dt_secs, self.doc.timebase().ticks_per_second)?;
        for pane in self.panes.values_mut() {
            if pane.links.is_none() {
                pane.session.playback = self.playback;
            } else {
                pane.session
                    .playback
                    .step_seconds(dt_secs, self.doc.timebase().ticks_per_second)?;
            }
        }
        // A paused peer still follows a playing pane. Advance all clocks first,
        // then propagate once per group, without stepping the received time again.
        let mut start = Unbounded;
        while let Some((&id, _)) = self.panes.range((start, Unbounded)).find(|(_, pane)| {
            let playback = pane.session.playback;
            playback.state == PlayState::Playing
                && pane
                    .links
                    .is_some_and(|(_, policy)| policy.contains(PaneLinkPolicy::PLAYHEAD))
                && pane
                    .link_state
                    .is_none_or(|old| old.playhead != playback.playhead)
        }) {
            self.sync_links(id)?;
            start = Excluded(id);
        }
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
        if pane.links.is_none() {
            pane.session.playback = self.playback;
        }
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
        if pane.links.is_none() && playback != self.playback {
            self.playback = playback;
            for peer in self.panes.values_mut().filter(|peer| peer.links.is_none()) {
                peer.session.playback = playback;
            }
        }
        self.reconcile_external_doc_edit()?;
        let mut outcome = result?;
        if outcome.changes.viewport_changed
            || outcome.changes.selection_changed
            || outcome.changes.visibility_changed
            || outcome.changes.playhead_changed
        {
            self.sync_links(id)?;
        }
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
        if matches!(input, TimelineInput::PointerUp { .. }) {
            self.reconcile_external_doc_edit()?;
            let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
            let (outcome, receipt) =
                pane.session
                    .dispatch_with_receipt(&mut self.doc, &mut self.history, input)?;
            if let Some(receipt) = receipt {
                self.broadcast(None, core::slice::from_ref(&receipt))?;
            }
            if outcome.changes.playhead_changed && self.panes[&id].links.is_none() {
                self.playback = self.panes[&id].session.playback;
                for peer in self.panes.values_mut().filter(|p| p.links.is_none()) {
                    peer.session.playback = self.playback;
                }
            }
            self.sync_links(id)?;
            return Ok(outcome);
        }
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
        }
        for receipt in receipts {
            self.publications.push(receipt);
        }
        if let Some(origin) = origin {
            self.sync_links(origin)?;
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
            let capabilities = self
                .pane(id)
                .ok_or(MISSING_PANE)?
                .session
                .edit_capabilities();
            if self.panes[&id].session.edit_policy() == EditPolicy::ReadOnly
                || !capabilities.allows_delta(&self.doc, delta)
                || (label == "Paste keys" && !capabilities.contains(EditCapabilities::CLIPBOARD))
            {
                return Err(CoreError::EditRejected("read-only session"));
            }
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
        if let Some(cmd) = outcome.history_command {
            self.ensure_editable(id)?;
            let receipt = match cmd {
                TimelineCommand::Undo => self.undo()?,
                TimelineCommand::Redo => self.redo()?,
                _ => return Err(CoreError::EditRejected("invalid history command")),
            };
            outcome.history_command = None;
            outcome.changes.document_changed |= receipt.is_some();
            return Ok(receipt);
        }
        if outcome.commit_proposal.is_none() && outcome.nle_plan.is_none() {
            return Ok(None);
        }
        if pane.session.edit_policy() == EditPolicy::ReadOnly {
            return Err(CoreError::EditRejected("read-only session"));
        }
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
            self.sync_links(id)?;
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
            .snapshot
            .clear();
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
        if pane.snapshot.identity.is_none() || !self.history.is_current(&self.doc) {
            return PendingPaneChanges::FullRebuild;
        }
        self.publications
            .pending(pane.consumed_publish_rev, self.doc.publication_stamp())
    }

    pub fn update_snapshot(
        &mut self,
        id: SessionId,
    ) -> Result<(UpdatedLayers, &TimelineViewSnapshot)> {
        self.sync_pane(id)?;
        let (reset, count) = match self.pending_changes(id) {
            PendingPaneChanges::FullRebuild => (true, 0),
            PendingPaneChanges::Incremental(changes) => (false, changes.len()),
            PendingPaneChanges::UpToDate => (false, 0),
        };
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        if reset {
            pane.snapshot.clear();
        }
        let previous = pane.snapshot.view_stamp;
        let mut layers = update_view_snapshot_with_changes(
            &mut self.doc,
            &pane.session,
            &mut pane.snapshot,
            self.publications.scopes(count),
        )?
        .layers;
        // Graph scrolling affects only the outliner. Core also classifies row
        // selection as a style change, so propagate it to packed header buffers.
        let graph_only = pane.session.viewport.pane_y_ranges().dopesheet.is_none();
        let scroll = pane.session.viewport.scroll_y_px;
        let selection_changed = previous.map(|stamp| stamp.view.selection)
            != pane.snapshot.view_stamp.map(|stamp| stamp.view.selection);
        if graph_only && (layers.rows || scroll.to_bits() != pane.graph_scroll.to_bits()) {
            pane.session
                .project_track_rows(&self.doc, &mut pane.graph_rows)?;
            pane.graph_scroll = scroll;
            layers.rows = true;
        } else if selection_changed && !layers.rows {
            if graph_only {
                for row in &mut pane.graph_rows {
                    row.selected = pane.session.selection.tracks.contains(&row.track_id);
                }
            }
            layers.rows = true;
        }
        pane.consumed_publish_rev = self.doc.publish_rev();
        Ok((layers, &pane.snapshot))
    }

    pub fn project_track_rows(
        &mut self,
        id: SessionId,
        out: &mut Vec<VisibleTrackRow>,
    ) -> Result<RowMetrics> {
        let (doc, pane) = self.sync_pane(id)?;
        pane.session.project_track_rows(doc, out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LinkState {
    viewport: Viewport2D,
    playhead: crate::TickReal,
    visibility: u64,
    selection: u64,
    follow: bool,
}

impl LinkState {
    fn of(session: &TimelineSession) -> Self {
        let rev = session.revisions();
        Self {
            viewport: session.viewport,
            playhead: session.playback.playhead,
            visibility: rev.visibility,
            selection: rev.selection,
            follow: session.follow_active_preview,
        }
    }
}

impl MultiViewHost {
    pub fn set_edit_capabilities(
        &mut self,
        id: SessionId,
        capabilities: EditCapabilities,
    ) -> Result<GestureCancellation> {
        self.panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .set_edit_capabilities(&mut self.doc, capabilities)
    }

    pub fn set_pane_link(
        &mut self,
        id: SessionId,
        group: Option<LinkGroupId>,
        policy: PaneLinkPolicy,
    ) -> Result<()> {
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.links = group.map(|group| (group, policy));
        pane.last_link = None;
        pane.link_state = None;
        for peer in self
            .panes
            .values_mut()
            .filter(|peer| peer.links.map(|link| link.0) == group)
        {
            peer.link_state = None;
        }
        Ok(())
    }

    /// Call after direct session writes. Input dispatch and framing propagate automatically.
    pub fn sync_links(&mut self, origin: SessionId) -> Result<()> {
        use PaneLinkPolicy as Link;
        let source = self.pane(origin).ok_or(MISSING_PANE)?;
        let Some((group, policy)) = source.links else {
            return Ok(());
        };
        let session = &source.session;
        let state = LinkState::of(session);
        if source.link_state == Some(state) {
            return Ok(());
        }
        let selected = (policy.contains(Link::SELECTION)
            && source
                .link_state
                .is_none_or(|old| old.selection != state.selection))
        .then(|| session.selection.clone());
        let visibility = source
            .link_state
            .is_none_or(|old| old.visibility != state.visibility);
        let collapsed = (visibility && policy.contains(Link::COLLAPSE))
            .then(|| session.collapsed_tracks.clone());
        let filter =
            (visibility && policy.contains(Link::FILTER)).then(|| session.track_filter.clone());
        self.link_rev = self
            .link_rev
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let stamp = (origin, self.link_rev);
        for (&id, pane) in &mut self.panes {
            let Some((target, accept)) = pane.links else {
                continue;
            };
            if target != group || pane.last_link == Some(stamp) {
                continue;
            }
            let link = policy & accept;
            if link == Link::empty() {
                continue;
            }
            let session = &mut pane.session;
            if id != origin {
                if link.contains(Link::TIME_WINDOW) {
                    session.viewport.time_min = state.viewport.time_min;
                    session.viewport.time_spanned = state.viewport.time_spanned;
                }
                if link.contains(Link::GRAPH_Y) {
                    session.viewport.value_min = state.viewport.value_min;
                    session.viewport.value_max = state.viewport.value_max;
                }
                if link.contains(Link::PLAYHEAD) {
                    session.playback.playhead = state.playhead;
                }
                if link.contains(Link::FOLLOW_PREVIEW) {
                    session.follow_active_preview = state.follow;
                }
                if let Some(selection) = &selected
                    && accept.contains(Link::SELECTION)
                    && session
                        .edit_capabilities()
                        .contains(EditCapabilities::SELECTION)
                    && *session.selection != *selection
                {
                    session.selection.clone_from(selection);
                }
                if let Some(collapse) = &collapsed
                    && accept.contains(Link::COLLAPSE)
                    && *session.collapsed_tracks != *collapse
                {
                    session.collapsed_tracks.clone_from(collapse);
                }
                if let Some(filter) = &filter
                    && accept.contains(Link::FILTER)
                    && *session.track_filter != *filter
                {
                    session.track_filter.clone_from(filter);
                }
            }
            pane.last_link = Some(stamp);
            pane.link_state = Some(LinkState::of(session));
        }
        Ok(())
    }

    pub fn copy_selection_from(&self, id: SessionId) -> Result<crate::interaction::KeyClipboard> {
        let session = self.pane(id).ok_or(MISSING_PANE)?.session();
        if !session
            .edit_capabilities()
            .contains(EditCapabilities::CLIPBOARD)
        {
            return Err(CoreError::EditRejected("clipboard disabled"));
        }
        crate::interaction::plan_copy_keys(self.doc(), &session.selection)
    }

    pub fn paste_keys_from(
        &mut self,
        id: SessionId,
        clipboard: &crate::interaction::KeyClipboard,
        options: crate::interaction::PasteOptions<'_>,
    ) -> Result<Option<ApplyReceipt>> {
        if !self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session()
            .edit_capabilities()
            .contains(EditCapabilities::CLIPBOARD | EditCapabilities::KEY_EDIT)
        {
            return Err(CoreError::EditRejected("clipboard disabled"));
        }
        let outcome = crate::interaction::plan_paste_keys(self.doc(), clipboard, options)?;
        self.apply_outcome_from(Some(id), outcome, "Paste keys")
    }

    pub fn execute_command(
        &mut self,
        id: SessionId,
        cmd: TimelineCommand,
    ) -> PlanResult<InputOutcome> {
        let (doc, pane) = self.sync_pane(id)?;
        let mut out = pane.session.execute_command(doc, cmd)?;
        if pane.links.is_none() {
            let playback = pane.session.playback;
            self.playback = playback;
            for peer in self.panes.values_mut().filter(|p| p.links.is_none()) {
                peer.session.playback = playback;
            }
        }
        self.apply_input_outcome(id, &mut out)?;
        self.sync_links(id)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CurveKey, CurveTrack, Marker, MarkerTrack, TrackKind, TrackProperties};
    use crate::transaction::EditOp;
    use crate::view::ProjectionDamage as Damage;
    use crate::{PayloadId, Tick, TickRange};

    fn fixture() -> (MultiViewHost, SessionId, TrackId, crate::KeyId) {
        let mut doc = TimelineDoc::new(DocId(601));
        let mut curve = CurveTrack::default();
        let key = curve
            .insert_key(CurveKey::new(
                Tick(50),
                1.,
                crate::curve::KeyTangent::default(),
            ))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let pane = host
            .create_pane_with_profile(
                Viewport2D {
                    time_spanned: 400.,
                    canvas_px: (400., 280.),
                    ..Default::default()
                },
                InteractionProfile::default(),
            )
            .unwrap();
        (host, pane, track, key)
    }

    fn rename(host: &mut MultiViewHost, track: TrackId, name: &str) {
        let delta = EditDelta::new(
            host.doc(),
            alloc::vec![EditOp::SetTrackProperties {
                track,
                properties: TrackProperties {
                    name: name.into(),
                    ..Default::default()
                }
            }],
        );
        host.apply_edit(&delta, "Rename").unwrap().unwrap();
    }

    #[test]
    fn pane_cursors_retain_unaffected_layers_and_detect_gaps() {
        let (mut host, pane, track, key) = fixture();
        host.set_publication_log_capacity(2);
        let slow = host.create_pane(Viewport2D::default()).unwrap();
        let (all_layers, _) = host.update_snapshot(slow).unwrap();
        let initial = host.update_snapshot(pane).unwrap().1.identity.unwrap();
        rename(&mut host, track, "first");
        assert_eq!(host.pane(pane).unwrap().snapshot.identity, Some(initial));
        assert!(matches!(
            host.pending_changes(pane),
            PendingPaneChanges::Incremental([_])
        ));
        let (layers, out) = host.update_snapshot(pane).unwrap();
        assert_eq!(
            layers,
            UpdatedLayers {
                rows: true,
                ..Default::default()
            }
        );
        assert_eq!(out.damage(), [Damage::Rows]);
        assert!(matches!(
            host.pending_changes(pane),
            PendingPaneChanges::UpToDate
        ));
        let delta = EditDelta::new(
            host.doc(),
            alloc::vec![EditOp::UpdateCurveKey {
                track,
                id: key,
                key: CurveKey::new(Tick(100), 2., crate::curve::KeyTangent::default())
            }],
        );
        host.apply_edit(&delta, "Edit").unwrap();
        assert!(matches!(
            host.pending_changes(slow),
            PendingPaneChanges::Incremental([_, _])
        ));
        let (layers, out) = host.update_snapshot(pane).unwrap();
        assert!(layers.geometry && !layers.ruler && !layers.curves);
        assert_eq!(out.dopesheet_keys[0].tick, Tick(100));
        assert_eq!(out.damage(), [Damage::Rows, Damage::Track(track)]);
        host.undo().unwrap();
        assert_eq!(host.pending_changes(slow), PendingPaneChanges::FullRebuild);
        let overflow = allocation_counter::measure(|| {
            let (layers, snapshot) = host.update_snapshot(slow).unwrap();
            assert_eq!(layers, all_layers);
            assert_eq!(snapshot.damage(), [Damage::FullRebuild]);
            assert_eq!(snapshot.dopesheet_keys[0].tick, Tick(50));
        });
        assert_eq!(overflow.bytes_total, 0);
        host.redo().unwrap();
        assert!(matches!(
            host.pending_changes(pane),
            PendingPaneChanges::Incremental([_, _])
        ));
        let alloc = allocation_counter::measure(|| {
            let (layers, out) = host.update_snapshot(pane).unwrap();
            assert!(layers.geometry && !layers.ruler);
            assert_eq!(out.dopesheet_keys[0].tick, Tick(100));
        });
        assert_eq!(alloc.bytes_total, 0);
        host.doc_mut().add_track(None, TrackKind::Group).unwrap();
        host.reconcile_external_doc_edit().unwrap();
        assert_eq!(host.pending_changes(pane), PendingPaneChanges::FullRebuild);
        host.update_snapshot(pane).unwrap();
        host.reload_doc(host.doc().clone()).unwrap();
        assert_eq!(host.pending_changes(pane), PendingPaneChanges::FullRebuild);
    }

    #[test]
    fn linked_panes_accept_only_shared_fields_without_echo() {
        let (mut host, origin, track, key) = fixture();
        let target = host.create_pane(Viewport2D::default()).unwrap();
        let group = Some(LinkGroupId::from_raw(3, 1));
        host.set_pane_link(origin, group, PaneLinkPolicy::all())
            .unwrap();
        host.set_pane_link(
            target,
            group,
            PaneLinkPolicy::TIME_WINDOW | PaneLinkPolicy::SELECTION | PaneLinkPolicy::PLAYHEAD,
        )
        .unwrap();
        let source = host.pane_mut(origin).unwrap().session_mut();
        source.selection.keys.push((track, key));
        source.viewport.time_min = Tick(14).into();
        source.viewport.value_max = 36.;
        source.playback.playhead = Tick(90).into();
        host.sync_links(origin).unwrap();
        let target_pane = host.pane(target).unwrap();
        let stamp = target_pane.last_link().unwrap();
        assert_eq!(stamp.0, origin);
        assert_eq!(target_pane.session.viewport.time_min, Tick(14).into());
        assert_ne!(target_pane.session.viewport.value_max, 36.);
        assert_eq!(target_pane.session.playback.playhead, Tick(90).into());
        assert_eq!(target_pane.session.selection.keys, [(track, key)]);
        host.sync_links(target).unwrap();
        assert_eq!(host.pane(origin).unwrap().last_link(), Some(stamp));

        host.execute_command(origin, TimelineCommand::TogglePlayback)
            .unwrap();
        host.step_playback(0.125).unwrap();
        let advanced = host.pane(origin).unwrap().session.playback.playhead;
        assert!(advanced > Tick(90).into());
        let peer = host.pane(target).unwrap();
        assert_eq!(peer.session.playback.playhead, advanced);
        assert_eq!(peer.session.playback.state, PlayState::Paused);
        let next_stamp = peer.last_link().unwrap();
        assert_eq!(next_stamp.0, origin);
        assert!(next_stamp.1 > stamp.1);
        host.sync_links(target).unwrap();
        assert_eq!(host.pane(origin).unwrap().last_link(), Some(next_stamp));
    }

    #[test]
    fn reviewer_can_publish_markers_but_cannot_edit_keys_clips_or_history() {
        let (mut host, pane, track, key) = fixture();
        let row = host
            .doc_mut()
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        host.reconcile_external_doc_edit().unwrap();
        host.set_edit_capabilities(pane, EditCapabilities::review_markers_only())
            .unwrap();
        let marker = Marker::new(
            TickRange::try_new(Tick(30), Tick(0)).unwrap(),
            PayloadId(1),
            "cue".into(),
        );
        let add = EditDelta::new(
            host.doc(),
            alloc::vec![EditOp::AddMarker { track: row, marker }],
        );
        host.apply_edit_from(Some(pane), &add, "Review")
            .unwrap()
            .unwrap();
        for op in [
            EditOp::RemoveCurveKey { track, id: key },
            EditOp::RemoveClip {
                track,
                id: crate::ClipId::from_raw(0, 1),
            },
        ] {
            let delta = EditDelta::new(host.doc(), alloc::vec![op]);
            assert!(matches!(
                host.apply_edit_from(Some(pane), &delta, "Denied"),
                Err(CoreError::EditRejected(_))
            ));
        }
        assert!(host.copy_selection_from(pane).is_err());
        assert!(host.editor(pane).unwrap().undo().is_err());
        assert_eq!(host.history().undo_len(), 1);
    }
}
