//! Document ownership, pane lifetime and publication ordering.

use super::TimelineEditor;
use crate::error::{CoreError, Result};
use crate::eval::EvalInterval;
use crate::id::{DocId, DocumentStamp, SessionId, TrackId};
use crate::interaction::{
    EditCapabilities, InputChanges, InteractionProfile, LeaseEvent, PointerButton, TimelineCommand,
};
use crate::interaction::{
    EditPolicy, GestureCancellation, HitTarget, InputOutcome, PlayState, PlaybackController,
    TimelineInput, TimelineSession, plan_move_sibling, plan_move_track,
};
use crate::model::TimelineDoc;
use crate::model::preview::ReadView;
use crate::nle::{ConstraintBlocker, PlanError, PlanResult};
use crate::transaction::{
    ApplyReceipt, EditDelta, EditOutcome, HistoryStack, apply_delta, delta_from_commit_proposal,
};
use crate::view::{
    RowMetrics, TimelineViewSnapshot, TrackFilter, UpdatedLayers, ViewRevisions, Viewport2D,
    VisibleTrackRow, update_view_snapshot_with_changes,
};
use crate::{
    HistoryJumpStamp, LeaseId, LinkGroupId, PaneLinkPolicy, PendingPaneChanges, PublicationLog,
    TickReal,
};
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
    link_state: LinkState,
    last_interval: Option<EvalInterval>,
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

    /// Traversal of this pane's source in the most recent host step, including full laps.
    pub fn playback_interval(&self) -> Option<EvalInterval> {
        self.last_interval
    }

    fn clear_projection(&mut self) {
        self.snapshot.clear();
        self.graph_rows.clear();
        self.graph_scroll = 0.;
    }

    fn project_graph_rows(&mut self, doc: &TimelineDoc) -> Result<()> {
        if let Err(err) = self.session.project_track_rows(doc, &mut self.graph_rows) {
            self.clear_projection();
            return Err(err);
        }
        self.graph_scroll = self.session.viewport.scroll_y_px;
        Ok(())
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
        new.clamp_track_scroll(doc)?;
        Ok(new)
    }
}

struct InputState {
    stamp: DocumentStamp,
    revisions: ViewRevisions,
    playback: PlaybackController,
    preview: Option<(LeaseId, u64)>,
    read_view: ReadView,
    button: Option<PointerButton>,
}

impl InputState {
    fn finish(self, host: &MultiViewHost, id: SessionId, out: &mut InputOutcome) {
        let session = &host.panes[&id].session;
        let after = session.revisions();
        let before = self.revisions;
        let playback = session.playback;
        let preview = host.doc.active_preview_stamp();
        let lost_lease = matches!(self.read_view, ReadView::Preview(lease)
            if session.read_view() != ReadView::Preview(lease));
        if lost_lease && let ReadView::Preview(lease) = self.read_view {
            out.lease_event.get_or_insert(LeaseEvent::Cancelled(lease));
        }
        out.changes.or_assign(InputChanges {
            document_changed: self.stamp != host.stamp(),
            selection_changed: before.selection != after.selection,
            playhead_changed: self.playback.playhead != playback.playhead,
            playback_changed: self.playback.state != playback.state
                || self.playback.loop_mode != playback.loop_mode,
            viewport_changed: before.viewport != after.viewport,
            visibility_changed: before.visibility != after.visibility,
            preview_changed: self.preview != preview || (lost_lease && self.preview.is_none()),
            overlay_changed: before.overlay != after.overlay,
        });
        out.captured_button = session.captured_button();
        out.needs_redraw |= !out.changes.is_empty() || self.button != out.captured_button;
        out.needs_tick = playback.state == PlayState::Playing;
    }
}

/// One publication chain with a shared clock and pane-local playback groups.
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
            pane.last_interval = None;
            pane.consumed_publish_rev = doc.publish_rev();
            pane.last_link = None;
            pane.link_state = LinkState::default();
            pane.clear_projection();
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
                link_state: LinkState::default(),
                last_interval: None,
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
                pane.clear_projection();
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

    /// Step each independent clock once. The first playing pane in a PLAYHEAD
    /// group drives its followers. Read each pane's [`TimelinePaneView::playback_interval`] for all
    /// traversals. Prefer the shared interval when it actually advanced.
    pub fn step_playback(&mut self, dt_secs: f64) -> Result<EvalInterval> {
        use core::ops::Bound::{Excluded, Unbounded};

        let rate = self.doc.timebase().ticks_per_second;
        let shared = self.playback.step_seconds(dt_secs, rate)?;
        let mut result = shared;
        for pane in self.panes.values_mut() {
            pane.last_interval = None;
            if pane.links.is_none() {
                pane.session.playback = self.playback;
                pane.last_interval = Some(shared);
            }
        }

        let mut start = Unbounded;
        while let Some((&id, pane)) = self.panes.range((start, Unbounded)).find(|(_, pane)| {
            pane.last_interval.is_none() && pane.session.playback.state == PlayState::Playing
        }) {
            let links = pane.links;
            let source = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
            let interval = source.session.playback.step_seconds(dt_secs, rate)?;
            source.last_interval = Some(interval);
            if result.delta == TickReal::ZERO {
                result = interval;
            }
            if let Some((group, policy)) = links
                && policy.contains(PaneLinkPolicy::PLAYHEAD)
            {
                self.sync_fields(id, PaneLinkPolicy::PLAYHEAD)?;
                for peer in self.panes.values_mut() {
                    if peer
                        .links
                        .is_some_and(|(g, p)| g == group && p.contains(PaneLinkPolicy::PLAYHEAD))
                    {
                        peer.last_interval = Some(interval);
                    }
                }
            }
            start = Excluded(id);
        }
        Ok(result)
    }

    fn mirror_shared_playback(&mut self, id: SessionId) {
        let pane = &self.panes[&id];
        if pane.links.is_none() && self.playback != pane.session.playback {
            self.playback = pane.session.playback;
            for peer in self.panes.values_mut().filter(|peer| peer.links.is_none()) {
                peer.session.playback = self.playback;
            }
        }
    }

    pub(super) fn transport(
        &mut self,
        id: SessionId,
        command: impl FnOnce(&mut TimelineSession),
    ) -> Result<()> {
        let session = &mut self.panes.get_mut(&id).ok_or(MISSING_PANE)?.session;
        if !session
            .edit_capabilities()
            .contains(EditCapabilities::TRANSPORT)
        {
            return Ok(());
        }
        command(session);
        self.mirror_shared_playback(id);
        self.sync_fields(id, PaneLinkPolicy::PLAYHEAD)
    }

    /// Controlled input. The caller decides whether to accept a proposal or plan.
    pub fn handle_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        self.controlled_input(id, input, false)
    }

    fn before_input(&self, id: SessionId) -> Result<InputState> {
        let session = self.pane(id).ok_or(MISSING_PANE)?.session();
        Ok(InputState {
            stamp: self.history.current_head().unwrap_or_else(|| self.stamp()),
            revisions: session.revisions(),
            playback: session.playback,
            preview: self.doc.active_preview_stamp(),
            read_view: session.read_view(),
            button: session.captured_button(),
        })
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
        let before = self.before_input(id)?;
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
        self.mirror_shared_playback(id);
        self.reconcile_external_doc_edit()?;
        let mut outcome = result?;
        before.finish(self, id, &mut outcome);
        if outcome.changes.viewport_changed
            || outcome.changes.selection_changed
            || outcome.changes.visibility_changed
            || outcome.changes.playhead_changed
        {
            self.sync_links(id)?;
        }
        if sync_only {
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
            let before = self.before_input(id)?;
            self.reconcile_external_doc_edit()?;
            let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
            let (mut outcome, receipt) =
                pane.session
                    .dispatch_with_receipt(&mut self.doc, &mut self.history, input)?;
            if let Some(receipt) = receipt {
                self.broadcast(None, core::slice::from_ref(&receipt))?;
            }
            self.mirror_shared_playback(id);
            before.finish(self, id, &mut outcome);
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
        if let Some(cmd) = outcome.history_command {
            self.doc.validate_stamp(
                outcome
                    .history_command_stamp
                    .ok_or(CoreError::EditRejected("missing history command stamp"))?,
            )?;
            self.ensure_editable(id)?;
            let before = self.before_input(id)?;
            let receipt = match cmd {
                TimelineCommand::Undo => self.undo()?,
                TimelineCommand::Redo => self.redo()?,
                _ => return Err(CoreError::EditRejected("invalid history command")),
            };
            outcome.history_command = None;
            outcome.history_command_stamp = None;
            before.finish(self, id, outcome);
            return Ok(receipt);
        }
        let pane = self.pane(id).ok_or(MISSING_PANE)?;
        if outcome.commit_proposal.is_none() && outcome.nle_plan.is_none() {
            return Ok(None);
        }
        if pane.session.edit_policy() == EditPolicy::ReadOnly {
            return Err(CoreError::EditRejected("read-only session"));
        }

        let before = self.before_input(id)?;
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
        before.finish(self, id, outcome);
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
        let cancelled = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .cancel_gesture(&mut self.doc)?;
        if cancelled.selection_changed {
            self.sync_fields(id, PaneLinkPolicy::SELECTION)?;
        }
        Ok(cancelled)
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

    pub fn jump_history_stamped(
        &mut self,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc.validate_stamp(stamp.doc)?;
        let mut receipts = self
            .history
            .jump_to_stamped(&mut self.doc, stamp, position)?;
        self.broadcast(None, &receipts)?;
        Ok(receipts.pop())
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
            pane.clear_projection();
        }
        let previous = pane.snapshot.view_stamp;
        let mut layers = match update_view_snapshot_with_changes(
            &mut self.doc,
            &pane.session,
            &mut pane.snapshot,
            self.publications.scopes(count),
        ) {
            Ok(update) => update.layers,
            Err(err) => {
                pane.clear_projection();
                return Err(err);
            }
        };
        // Graph scrolling affects only the outliner. Core also classifies row
        // selection as a style change, so propagate it to packed header buffers.
        let graph_only = pane.session.viewport.pane_y_ranges().dopesheet.is_none();
        let scroll = pane.session.viewport.scroll_y_px;
        let selection_changed = previous.map(|stamp| stamp.view.selection)
            != pane.snapshot.view_stamp.map(|stamp| stamp.view.selection);
        if graph_only && (layers.rows || scroll.to_bits() != pane.graph_scroll.to_bits()) {
            pane.project_graph_rows(&self.doc)?;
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

/// Record only fields actually sent or accepted. A received selection must
/// never acknowledge a pending time-window, collapse or filter change.
#[derive(Clone, Copy, Debug, Default)]
struct LinkState {
    time: Option<(TickReal, f64)>,
    graph: Option<(f64, f64)>,
    playhead: Option<TickReal>,
    collapse: Option<u64>,
    filter: Option<u64>,
    selection: Option<u64>,
    follow: Option<bool>,
}

impl LinkState {
    fn observe(&mut self, session: &TimelineSession, fields: PaneLinkPolicy) -> PaneLinkPolicy {
        use PaneLinkPolicy as Link;
        let viewport = session.viewport;
        let mut changed = Link::empty();
        macro_rules! observe {
            ($policy:ident, $field:ident, $value:expr) => {
                let next = $value;
                if fields.contains(Link::$policy) && self.$field.replace(next) != Some(next) {
                    changed = changed | Link::$policy;
                }
            };
        }
        observe!(
            TIME_WINDOW,
            time,
            (viewport.time_min, viewport.time_spanned)
        );
        observe!(GRAPH_Y, graph, (viewport.value_min, viewport.value_max));
        observe!(PLAYHEAD, playhead, session.playback.playhead);
        observe!(COLLAPSE, collapse, session.collapsed_tracks.revision());
        observe!(FILTER, filter, session.track_filter.revision());
        observe!(SELECTION, selection, session.selection.revision());
        observe!(FOLLOW_PREVIEW, follow, session.follow_active_preview);
        changed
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
        pane.link_state = LinkState::default();
        for peer in self
            .panes
            .values_mut()
            .filter(|peer| peer.links.map(|link| link.0) == group)
        {
            peer.link_state = LinkState::default();
        }
        Ok(())
    }

    /// Call after direct session writes. Input dispatch and framing propagate automatically.
    pub fn sync_links(&mut self, origin: SessionId) -> Result<()> {
        self.sync_fields(origin, PaneLinkPolicy::all())
    }

    fn sync_fields(&mut self, origin: SessionId, fields: PaneLinkPolicy) -> Result<()> {
        use PaneLinkPolicy as Link;
        let source = self.pane(origin).ok_or(MISSING_PANE)?;
        let Some((group, policy)) = source.links else {
            return Ok(());
        };
        let session = &source.session;
        let mut baseline = source.link_state;
        let changed = baseline.observe(session, policy & fields);
        if changed == Link::empty() {
            return Ok(());
        }
        let viewport = session.viewport;
        let playhead = session.playback.playhead;
        let follow = session.follow_active_preview;
        let selected = changed
            .contains(Link::SELECTION)
            .then(|| session.selection.clone());
        let collapsed = changed
            .contains(Link::COLLAPSE)
            .then(|| session.collapsed_tracks.clone());
        let filter = changed
            .contains(Link::FILTER)
            .then(|| session.track_filter.clone());

        self.link_rev = self
            .link_rev
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let stamp = (origin, self.link_rev);
        for (&id, pane) in &mut self.panes {
            let Some((target, accept)) = pane.links else {
                continue;
            };
            let link = changed & accept;
            if id == origin || target != group || link == Link::empty() {
                continue;
            }
            let session = &mut pane.session;
            if link.contains(Link::TIME_WINDOW) {
                session.viewport.time_min = viewport.time_min;
                session.viewport.time_spanned = viewport.time_spanned;
            }
            if link.contains(Link::GRAPH_Y) {
                session.viewport.value_min = viewport.value_min;
                session.viewport.value_max = viewport.value_max;
            }
            if link.contains(Link::PLAYHEAD) {
                session.playback.playhead = playhead;
            }
            if link.contains(Link::FOLLOW_PREVIEW) {
                session.follow_active_preview = follow;
            }
            let mut rows_changed = false;
            if let Some(selection) = &selected
                && link.contains(Link::SELECTION)
                && session
                    .edit_capabilities()
                    .contains(EditCapabilities::SELECTION)
                && *session.selection != *selection
            {
                session.selection.clone_from(selection);
                rows_changed = session.track_filter.selected_only;
            }
            if let Some(collapse) = &collapsed
                && link.contains(Link::COLLAPSE)
                && *session.collapsed_tracks != *collapse
            {
                session.collapsed_tracks.clone_from(collapse);
                rows_changed = true;
            }
            if let Some(filter) = &filter
                && link.contains(Link::FILTER)
                && *session.track_filter != *filter
            {
                session.track_filter.clone_from(filter);
                rows_changed = true;
            }
            if rows_changed {
                session.clamp_track_scroll(&self.doc)?;
            }
            pane.last_link = Some(stamp);
            pane.link_state.observe(session, link);
        }
        let source = self.panes.get_mut(&origin).ok_or(MISSING_PANE)?;
        source.last_link = Some(stamp);
        source.link_state = baseline;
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
        let before = self.before_input(id)?;
        let (doc, pane) = self.sync_pane(id)?;
        let mut out = pane.session.execute_command(doc, cmd)?;
        self.mirror_shared_playback(id);
        self.apply_input_outcome(id, &mut out)?;
        self.sync_links(id)?;
        before.finish(self, id, &mut out);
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
    fn shared_playhead_preserves_laps_and_steps_independent_sources_once() {
        use crate::interaction::{Modifiers, TimelineKey};
        let (mut host, a, _, _) = fixture();
        let b = host.create_pane(Viewport2D::default()).unwrap();
        let c = host.create_pane(Viewport2D::default()).unwrap();
        for (id, group) in [(a, 1), (b, 1), (c, 2)] {
            host.set_pane_link(
                id,
                Some(LinkGroupId::from_raw(group, 1)),
                PaneLinkPolicy::PLAYHEAD,
            )
            .unwrap();
        }
        let range = TickRange::try_new(Tick(10), Tick(100)).unwrap();
        let mut editor = host.editor(a).unwrap();
        editor.set_loop_range(Some(range));
        editor.seek(Tick(100).into());
        editor
            .dispatch_input(TimelineInput::KeyDown {
                key: TimelineKey::Space,
                modifiers: Modifiers::default(),
            })
            .unwrap();
        assert_eq!(host.playback().state, PlayState::Paused);
        let dt = 225. / host.doc().timebase().ticks_per_second as f64;
        let interval = host.step_playback(dt).unwrap();
        assert_eq!(interval.start, Tick(100).into());
        assert_eq!(interval.delta, Tick(225).into());
        assert_eq!(interval.loop_window, Some(range));
        for id in [a, b] {
            assert_eq!(host.panes[&id].session.playback.playhead, Tick(25).into());
            assert_eq!(host.panes[&id].playback_interval(), Some(interval));
        }
        assert_eq!(host.panes[&b].session.playback.state, PlayState::Paused);
        host.editor(b).unwrap().play();
        host.editor(c).unwrap().play();
        let interval = host.step_playback(dt).unwrap();
        assert_eq!(interval.start, Tick(25).into());
        assert_eq!(host.panes[&b].session.playback.playhead, Tick(50).into());
        assert_eq!(host.panes[&b].playback_interval(), Some(interval));
        assert_eq!(
            host.panes[&c].playback_interval().unwrap().delta,
            Tick(225).into()
        );
        assert_eq!(host.panes[&c].session.playback.playhead, Tick(225).into());
    }

    #[test]
    fn pane_transport_respects_capabilities_and_group_boundaries() {
        let (mut host, a, _, _) = fixture();
        let b = host.create_pane(Viewport2D::default()).unwrap();
        let c = host.create_pane(Viewport2D::default()).unwrap();
        for (id, group) in [(a, 1), (b, 1), (c, 2)] {
            host.set_pane_link(
                id,
                Some(LinkGroupId::from_raw(group, 1)),
                PaneLinkPolicy::PLAYHEAD,
            )
            .unwrap();
        }
        let range = TickRange::try_new(Tick(0), Tick(100)).unwrap();
        let mut editor = host.editor(a).unwrap();
        editor.play();
        editor.set_loop_range(Some(range));
        editor.set_loop_enabled(false);
        assert_eq!(editor.playback().loop_mode.range(), None);
        editor.toggle_loop(None);
        editor.seek(Tick(20).into());
        let saved = editor.playback();
        assert_eq!(saved.loop_mode.range(), Some(range));
        assert_eq!(host.panes[&b].session.playback.playhead, Tick(20).into());
        assert!(!host.panes[&b].session.loop_enabled());
        host.set_edit_capabilities(a, EditCapabilities::SELECTION)
            .unwrap();
        let mut editor = host.editor(a).unwrap();
        editor.pause();
        editor.toggle_playback();
        editor.stop().unwrap();
        editor.set_loop_enabled(false);
        editor.set_loop_range(None);
        editor.set_playback(PlaybackController::default());
        assert_eq!(editor.seek(Tick(75).into()).delta, TickReal::ZERO);
        assert_eq!(editor.playback(), saved);
        host.set_edit_capabilities(a, EditCapabilities::TRANSPORT)
            .unwrap();
        host.editor(a).unwrap().stop().unwrap();
        assert_eq!(host.panes[&a].session.playback.state, PlayState::Paused);
        assert_eq!(host.panes[&b].session.playback.playhead, Tick(50).into());
        assert_eq!(
            host.panes[&c].session.playback,
            PlaybackController::default()
        );
        assert_eq!(host.playback(), PlaybackController::default());
    }

    #[test]
    fn selection_delivery_preserves_pending_time_in_intersecting_links() {
        use PaneLinkPolicy as Link;
        let (mut host, a, track, _) = fixture();
        let b = host.create_pane(Viewport2D::default()).unwrap();
        let c = host.create_pane(Viewport2D::default()).unwrap();
        let group = Some(LinkGroupId::from_raw(1, 1));
        host.set_pane_link(a, group, Link::SELECTION).unwrap();
        host.set_pane_link(b, group, Link::SELECTION | Link::TIME_WINDOW)
            .unwrap();
        host.set_pane_link(c, group, Link::TIME_WINDOW).unwrap();
        host.sync_links(b).unwrap();
        host.pane_mut(b).unwrap().session.viewport.time_min = Tick(88).into();
        host.pane_mut(a)
            .unwrap()
            .session
            .selection
            .tracks
            .push(track);
        host.editor(a).unwrap().sync_links().unwrap();
        assert_eq!(host.panes[&b].session.selection.tracks, [track]);
        let received = host.panes[&a].last_link();
        host.sync_links(b).unwrap();
        assert_eq!(host.panes[&a].last_link(), received);
        assert_eq!(host.panes[&c].session.viewport.time_min, Tick(88).into());
    }

    #[test]
    fn linked_row_changes_and_reload_clamp_outliner_scroll() {
        let mut doc = TimelineDoc::new(DocId(99));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        for _ in 0..30 {
            doc.add_track(Some(group), TrackKind::Group).unwrap();
        }
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let viewport = Viewport2D {
            canvas_px: (400., 120.),
            ..Default::default()
        };
        let [a, b] = core::array::from_fn(|_| host.create_pane(viewport).unwrap());
        for id in [a, b] {
            host.set_pane_link(id, Some(LinkGroupId::from_raw(1, 1)), PaneLinkPolicy::all())
                .unwrap();
        }
        let scroll = |host: &mut MultiViewHost| {
            assert!(host.scroll_tracks(b, 500.).unwrap());
            assert!(host.panes[&b].session.viewport.scroll_y_px > 0.);
        };
        scroll(&mut host);
        host.toggle_collapsed(a, group).unwrap();
        assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
        host.toggle_collapsed(a, group).unwrap();
        scroll(&mut host);
        host.set_track_filter(
            a,
            TrackFilter {
                name_query: "missing".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
        let tracks = host.doc().tracks().map(|(id, _)| id).collect();
        host.pane_mut(a).unwrap().session.selection.tracks = tracks;
        host.set_track_filter(
            a,
            TrackFilter {
                selected_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        scroll(&mut host);
        host.pane_mut(a).unwrap().session.selection.clear();
        host.sync_links(a).unwrap();
        assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
        host.set_track_filter(a, TrackFilter::default()).unwrap();
        scroll(&mut host);
        host.reload_doc(TimelineDoc::new(DocId(100))).unwrap();
        assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
    }

    #[test]
    fn graph_headers_clear_on_reload_reconciliation_and_failed_projection() {
        let (mut host, a, _, _) = fixture();
        host.pane_mut(a).unwrap().session.viewport.mode = crate::view::ViewMode::GraphEditor {
            y_mode: crate::view::YAxisMode::Raw,
        };
        for action in 0..3 {
            host.update_snapshot(a).unwrap();
            let capacity = host.panes[&a].graph_rows.capacity();
            assert_ne!(host.panes[&a].header_rows(), []);
            match action {
                0 => host.reload_doc(host.doc().clone()).unwrap(),
                1 => {
                    host.doc_mut().add_track(None, TrackKind::Group).unwrap();
                    host.reconcile_external_doc_edit().unwrap();
                }
                _ => {
                    host.pane_mut(a).unwrap().session.viewport.time_spanned = 0.;
                    assert!(host.update_snapshot(a).is_err());
                }
            }
            let pane = &host.panes[&a];
            assert!(pane.snapshot.identity.is_none() && pane.graph_rows.is_empty());
            assert_eq!(pane.graph_rows.capacity(), capacity);
            assert_eq!(pane.graph_scroll, 0.);
        }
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
