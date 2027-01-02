use super::{
    ApplyReceipt, CaptureEffect, CommitKind, ConstraintBlocker, CoreError, DocumentStamp,
    EditCapabilities, EditPolicy, GestureCancellation, GestureKind, InputChanges, InputOutcome,
    LeaseEvent, LeaseId, MISSING_PANE, MultiViewHost, OutlinerCommand, PaneLinkPolicy,
    PendingAction, PlanError, PlanResult, PlaybackController, PointerButton, ReadView, Result,
    SessionId, TimelineCommand, TimelineDoc, TimelineInput, TimelinePaneView, ViewRevisions,
    Viewport2D, delta_from_commit_proposal, plan_move_sibling, plan_move_track,
    plan_toggle_track_flag,
};
use super::{
    CommitDecision, PendingTransaction, PublishedTransaction,
    transactions::{Payload, PendingPreviewOwnership},
};
use crate::PreviewStamp;
use alloc::boxed::Box;

struct InputState {
    stamp: DocumentStamp,
    revisions: ViewRevisions,
    playback: PlaybackController,
    preview: Option<(LeaseId, u64)>,
    read_view: ReadView,
    before_viewport: Viewport2D,
    before_button: Option<PointerButton>,
}

impl InputState {
    fn finish(self, host: &mut MultiViewHost, id: SessionId, out: &mut InputOutcome) {
        let pane = &host.panes[&id];
        let session = &pane.session;
        let after = session.revisions();
        let before = self.revisions;
        let playback = *session.playback();
        let preview = host.doc.active_preview_stamp();
        let lost_lease = matches!(self.read_view, ReadView::Preview(lease)
            if session.read_view() != ReadView::Preview(lease));
        if lost_lease && let ReadView::Preview(lease) = self.read_view {
            out.lease_event.get_or_insert(LeaseEvent::Cancelled(lease));
        }
        let old = self.before_viewport;
        let new = session.viewport;
        out.changes.or_assign(InputChanges {
            document_changed: self.stamp != host.stamp(),
            selection_changed: before.selection != after.selection,
            playhead_changed: self.playback.playhead() != playback.playhead(),
            playback_changed: self.playback.state() != playback.state()
                || self.playback.loop_mode() != playback.loop_mode()
                || self.playback.loop_selection() != playback.loop_selection(),
            viewport_changed: old != new,
            zoom_changed: new.zoom_changed_from(&old),
            scroll_changed: old.scroll_y_px.to_bits() != new.scroll_y_px.to_bits(),
            visibility_changed: before.visibility != after.visibility
                || (session.track_filter.selected_only && before.selection != after.selection),
            preview_changed: self.preview != preview || (lost_lease && self.preview.is_none()),
            overlay_changed: before.overlay != after.overlay,
        });
        out.captured_button = session.captured_button();
        let mut repaint_hint = session.view_repaint_hint();
        if pane.clock != crate::ClockBinding::External
            && playback.state() == super::PlayState::Playing
            && playback.speed() != 0.0
        {
            repaint_hint = repaint_hint.merge(crate::RepaintHint::Continuous);
        }
        // A controlled release can be finalized again when its proposal is applied.
        let pending = host.take_pending_capture_release(id);
        let effect = if pending == CaptureEffect::NoChange {
            CaptureEffect::from_transition(self.before_button, out.captured_button)
        } else {
            out.captured_button.map_or(pending, CaptureEffect::Acquire)
        };
        if effect != CaptureEffect::NoChange {
            out.capture = effect;
        }
        out.needs_redraw |= !out.changes.is_empty() || out.capture != CaptureEffect::NoChange;
        out.repaint_hint = repaint_hint;
        out.needs_tick = repaint_hint.needs_tick();
    }
}

impl MultiViewHost {
    /// Controlled input. Sparse releases and clipboard pastes retain their prepared
    /// data on this host. Other proposals travel in the outcome until routed with
    /// `apply_input_outcome`. No document publication occurs here.
    pub fn handle_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        if let TimelineInput::KeyDown {
            key: crate::TimelineKey::Escape,
            ..
        } = input
            && self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.origin() == Some(id))
        {
            let before = self.before_input(id)?;
            let cancelled = self.reject_pending()?;
            let mut out = InputOutcome {
                consumed: true,
                needs_redraw: true,
                lease_event: cancelled.lease_event,
                ..Default::default()
            };
            before.finish(self, id, &mut out);
            return Ok(out);
        }
        if let TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px,
            modifiers,
        } = input
            && {
                let session = self.pane(id).ok_or(MISSING_PANE)?.session();
                (session.captured_button() == Some(PointerButton::Primary)
                    || session.is_awaiting_commit())
                    && !session.is_pending_below_threshold(pointer_px)
            }
            && let Some(intent) = self.gesture_intent(id)?
        {
            return self.prepare_release(id, pointer_px, modifiers, intent);
        }
        let mut out = self.controlled_input(id, input, false)?;
        self.freeze_paste(&mut out)?;
        Ok(out)
    }

    // Clipboard requests only carry the insertion point and collision policy.
    // Resolve the source now, while this event still owns the clipboard contents.
    fn freeze_paste(&mut self, out: &mut InputOutcome) -> Result<()> {
        let Some(PendingAction::Clipboard {
            command: crate::ClipboardCommand::PasteAtPlayhead,
            session,
            at_tick,
            collision_policy,
            ..
        }) = out.pending_action
        else {
            return Ok(());
        };
        self.ensure_available()?;
        let options = crate::interaction::PasteOptions {
            time_mode: crate::interaction::PasteTimeMode::AtPlayhead(at_tick),
            collision_policy,
            ..Default::default()
        };
        if let Some(keys) = &self.clipboard
            && let Some(delta) =
                crate::interaction::plan_paste_keys(&self.doc, keys, options)?.into_inner()
        {
            self.proposal_id = self
                .proposal_id
                .checked_add(1)
                .ok_or(CoreError::ArithmeticOverflow)?;
            out.proposal_id = self.proposal_id;
            self.stage(
                Some(session),
                Payload::Paste {
                    proposal_id: self.proposal_id,
                    delta,
                    at_tick,
                    collision_policy,
                },
                CommitKind::Inserted,
                "Paste keys",
                EditCapabilities::CLIPBOARD | EditCapabilities::KEY_EDIT,
                None,
            )?;
        } else {
            out.pending_action = None;
        }
        Ok(())
    }

    fn before_input(&self, id: SessionId) -> Result<InputState> {
        let session = self.pane(id).ok_or(MISSING_PANE)?.session();
        Ok(InputState {
            stamp: self.expected_head,
            revisions: session.revisions(),
            playback: *session.playback(),
            preview: self.doc.active_preview_stamp(),
            read_view: session.read_view(),
            before_viewport: session.viewport,
            before_button: session.captured_button(),
        })
    }

    pub(in crate::workspace) fn prepare_input(
        &mut self,
        id: SessionId,
    ) -> Result<(&mut TimelineDoc, &mut TimelinePaneView)> {
        // On an external edit to the same instance, let core observe the old pane state
        // even when the caller borrows an editor just before delivering the event.
        if self.instance_replaced() {
            self.reconcile_external_doc_edit()?;
        }
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.follow_clock(&self.playback, &self.clocks);
        Ok((&mut self.doc, pane))
    }

    pub(in crate::workspace) fn controlled_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
        advance_clock: bool,
    ) -> PlanResult<InputOutcome> {
        let before = self.before_input(id)?;
        // Reconcile external leases even when history has also disconnected.
        // Otherwise let core see the old pane state before a new press.
        let disconnected = self.expected_head != self.doc.stamp();
        let active = self.doc.active_preview_stamp();
        if self.expected_preview != active && (!disconnected || active.is_some()) {
            self.reconcile_external_doc_edit()?;
        }
        let (doc, pane) = self.prepare_input(id)?;
        let sync_only = !advance_clock && matches!(input, TimelineInput::TickDt(_));
        let preview = doc.active_preview_stamp();
        let result = if sync_only {
            pane.session
                .sync_document(doc)
                .map(|lease_event| InputOutcome {
                    lease_event,
                    ..Default::default()
                })
                .map_err(PlanError::from)
        } else {
            pane.session.handle_input(doc, input)
        };
        let anim_x = pane.session.is_viewport_x_animating();
        let anim_y = pane.session.is_viewport_y_animating();
        if preview != doc.active_preview_stamp() {
            self.observe_preview();
        }
        self.mirror_shared_playback(id);
        self.reconcile_external_doc_edit()?;
        let mut outcome = result?;
        if outcome.consumed && (anim_x || anim_y) {
            self.interrupt_linked_peer_animations(id, anim_x, anim_y);
        }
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

    fn gesture_intent(&self, id: SessionId) -> Result<Option<(CommitKind, &'static str)>> {
        use GestureKind as G;
        let session = self.pane(id).ok_or(MISSING_PANE)?.session();
        Ok(match session.active_gesture() {
            Some(G::MoveKeys) => Some((CommitKind::Moved, "Move keys")),
            Some(G::DuplicateKeys) => Some((CommitKind::Inserted, "Duplicate keys")),
            Some(G::Tangent) => Some((CommitKind::TangentEdited, "Edit tangent")),
            Some(G::RetimeCage) => Some((CommitKind::Retimed, "Retime keys")),
            Some(G::MoveMarkers) => Some((CommitKind::Moved, "Move markers")),
            Some(G::TrimMarker) => Some((CommitKind::Trimmed, "Trim marker")),
            #[cfg(feature = "nle")]
            Some(G::MoveClips) => Some((CommitKind::Moved, "Move clips")),
            #[cfg(feature = "nle")]
            Some(G::Trim) => Some((CommitKind::Trimmed, "Trim clip")),
            #[cfg(feature = "nle")]
            Some(G::Roll) => Some((CommitKind::Rolled, "Roll edit")),
            #[cfg(feature = "nle")]
            Some(G::Slip) => Some((CommitKind::Edited, "Slip clip")),
            #[cfg(feature = "nle")]
            Some(G::Slide) => Some((CommitKind::Moved, "Slide clip")),
            #[cfg(feature = "nle")]
            Some(G::Ripple) => Some((CommitKind::Rippled, "Ripple edit")),
            Some(G::ClipFade) => Some((CommitKind::Edited, "Edit clip fade")),
            _ => None,
        })
    }
    // Keep the lease alive for inspection. Core's ordinary controlled PointerUp
    // materializes a CommitProposal, losing the sparse local preview.
    fn prepare_release(
        &mut self,
        id: SessionId,
        pointer_px: (f32, f32),
        modifiers: crate::Modifiers,
        (kind, label): (CommitKind, &'static str),
    ) -> PlanResult<InputOutcome> {
        if let Err(error) = self.ensure_available() {
            let owns_pending = self.pending.as_ref().is_some_and(|pending| {
                let session = &self.panes[&id].session;
                pending
                    .preview_stamp()
                    .is_some_and(|stamp| session.read_view() == ReadView::Preview(stamp.lease))
                    || (pending.origin() == Some(id)
                        && session.is_awaiting_commit()
                        && pending.frozen_gesture_token() == Some(session.active_gesture_token()))
            });
            if !owns_pending {
                self.cancel_release(id)?;
            }
            return Err(error.into());
        }
        let before = self.before_input(id)?;
        let input = if self.panes[&id]
            .session
            .needs_release_sample(pointer_px, modifiers)
        {
            TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            }
        } else {
            // Synchronize external edits without sampling or stepping the clock.
            TimelineInput::TickDt(crate::TickReal::ZERO)
        };
        let mut out = match self.controlled_input(id, input, false) {
            Ok(out) => out,
            Err(err) => {
                self.cancel_release(id)?;
                return Err(err);
            }
        };
        out.consumed = true;
        out.needs_redraw = true;
        let active_gesture = self.panes[&id].session.active_gesture();
        #[cfg(feature = "nle")]
        let is_nle_clip_gesture = matches!(
            active_gesture,
            Some(
                GestureKind::MoveClips
                    | GestureKind::Trim
                    | GestureKind::Roll
                    | GestureKind::Slip
                    | GestureKind::Slide
                    | GestureKind::Ripple
            )
        );
        #[cfg(not(feature = "nle"))]
        let is_nle_clip_gesture = false;
        if is_nle_clip_gesture {
            #[cfg(feature = "nle")]
            match self.panes[&id].session.plan_clip_commit(&self.doc) {
                Ok(Some(plan)) => {
                    let lease_stamp = match self.panes[&id].session.read_view() {
                        ReadView::Preview(lease) => self
                            .doc
                            .active_preview_stamp()
                            .filter(|&(active, _)| active == lease),
                        _ => None,
                    };
                    self.panes
                        .get_mut(&id)
                        .unwrap()
                        .session
                        .enter_awaiting_commit();
                    let token = self.panes[&id].session.active_gesture_token();
                    if let Err(err) = self.stage_with_ownership(
                        Some(id),
                        Payload::Plan(plan),
                        kind,
                        label,
                        EditCapabilities::CLIP_EDIT,
                        None,
                        PendingPreviewOwnership::FrozenGesture {
                            token,
                            preview: lease_stamp
                                .map(|(lease, preview_seq)| PreviewStamp { lease, preview_seq }),
                        },
                    ) {
                        out.lease_event = self.cancel_release(id)?;
                        return Err(err.into());
                    }
                    if self.pending.is_none() {
                        out.lease_event = self.cancel_release(id)?;
                    } else {
                        out.lease_event =
                            lease_stamp.map(|(lease, _)| LeaseEvent::ProposedCommit(lease));
                        out.proposal_id = token;
                    }
                }
                Ok(None) => {
                    out.lease_event = self.cancel_release(id)?;
                }
                Err(err) => {
                    out.lease_event = self.cancel_release(id)?;
                    return Err(err);
                }
            }
        } else if active_gesture == Some(GestureKind::ClipFade) {
            match self.panes[&id].session.plan_clip_fade_commit(&self.doc) {
                Ok(Some(delta)) => {
                    let lease_stamp = match self.panes[&id].session.read_view() {
                        ReadView::Preview(lease) => self
                            .doc
                            .active_preview_stamp()
                            .filter(|&(active, _)| active == lease),
                        _ => None,
                    };
                    self.panes
                        .get_mut(&id)
                        .unwrap()
                        .session
                        .enter_awaiting_commit();
                    let token = self.panes[&id].session.active_gesture_token();
                    let affected_tracks = delta.dirty_tracks.clone();
                    let plan = crate::nle::EditPlan {
                        stamp: delta.stamp,
                        affected_tracks,
                        splits: crate::nle::SplitMap::default(),
                        delta,
                    };
                    if let Err(err) = self.stage_with_ownership(
                        Some(id),
                        Payload::Plan(plan),
                        kind,
                        label,
                        EditCapabilities::CLIP_EDIT,
                        None,
                        PendingPreviewOwnership::FrozenGesture {
                            token,
                            preview: lease_stamp
                                .map(|(lease, preview_seq)| PreviewStamp { lease, preview_seq }),
                        },
                    ) {
                        out.lease_event = self.cancel_release(id)?;
                        return Err(err.into());
                    }
                    if self.pending.is_none() {
                        out.lease_event = self.cancel_release(id)?;
                    } else {
                        out.lease_event =
                            lease_stamp.map(|(lease, _)| LeaseEvent::ProposedCommit(lease));
                        out.proposal_id = token;
                    }
                }
                Ok(None) => {
                    out.lease_event = self.cancel_release(id)?;
                }
                Err(err) => {
                    out.lease_event = self.cancel_release(id)?;
                    return Err(err.into());
                }
            }
        } else if active_gesture == Some(GestureKind::CurveSculpt) {
            match self
                .panes
                .get(&id)
                .unwrap()
                .session
                .prepare_curve_sculpt_commit(&self.doc)
            {
                Ok(Some(prepared)) => {
                    let preview = prepared.preview_stamp();
                    let lease = preview.map(|s| s.lease);
                    self.panes
                        .get_mut(&id)
                        .unwrap()
                        .session
                        .enter_awaiting_commit();
                    let token = self.panes[&id].session.active_gesture_token();
                    if let Err(err) = self.stage_with_ownership(
                        Some(id),
                        Payload::Prepared(Box::new(prepared)),
                        kind,
                        label,
                        EditCapabilities::KEY_EDIT,
                        None,
                        PendingPreviewOwnership::FrozenGesture { token, preview },
                    ) {
                        out.lease_event = self.cancel_release(id)?;
                        return Err(err.into());
                    }
                    if self.pending.is_none() {
                        out.lease_event = self.cancel_release(id)?;
                    } else {
                        out.lease_event = lease.map(LeaseEvent::ProposedCommit);
                        out.proposal_id = token;
                    }
                }
                Ok(None) => {
                    out.lease_event = self.cancel_release(id)?;
                }
                Err(err) => {
                    out.lease_event = self.cancel_release(id)?;
                    return Err(err.into());
                }
            }
        } else if let ReadView::Preview(lease) = self.panes[&id].session.read_view() {
            let staged = self.stage_lease(id, lease, kind, label);
            if !matches!(staged, Ok(true)) {
                out.lease_event = self.cancel_release(id)?;
            }
            if staged? {
                out.lease_event = Some(LeaseEvent::ProposedCommit(lease));
                out.proposal_id = self.panes[&id].session.active_gesture_token();
            }
        } else if active_gesture == Some(GestureKind::DuplicateKeys) {
            match self.panes[&id].session.plan_duplicate_commit(&self.doc) {
                Ok(Some(delta)) => {
                    self.panes
                        .get_mut(&id)
                        .unwrap()
                        .session
                        .enter_awaiting_commit();
                    let token = self.panes[&id].session.active_gesture_token();
                    let affected_tracks = delta.dirty_tracks.clone();
                    let plan = crate::nle::EditPlan {
                        stamp: delta.stamp,
                        affected_tracks,
                        splits: crate::nle::SplitMap::default(),
                        delta,
                    };
                    if let Err(err) = self.stage_with_ownership(
                        Some(id),
                        Payload::Plan(plan),
                        kind,
                        label,
                        EditCapabilities::KEY_EDIT,
                        None,
                        PendingPreviewOwnership::FrozenGesture {
                            token,
                            preview: None,
                        },
                    ) {
                        out.lease_event = self.cancel_release(id)?;
                        return Err(err.into());
                    }
                    if self.pending.is_none() {
                        out.lease_event = self.cancel_release(id)?;
                    } else {
                        out.proposal_id = token;
                    }
                }
                Ok(None) => {
                    out.lease_event = self.cancel_release(id)?;
                }
                Err(err) => {
                    out.lease_event = self.cancel_release(id)?;
                    return Err(err.into());
                }
            }
        } else if self.panes[&id].session.captured_button() == Some(PointerButton::Primary) {
            // A press below the activation threshold has no lease.
            self.cancel_gesture(id)?;
        }
        before.finish(self, id, &mut out);
        Ok(out)
    }
    // Errors have no outcome to carry the capture transition. Leave it queued.
    fn cancel_release(&mut self, id: SessionId) -> Result<Option<LeaseEvent>> {
        let event = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .cancel_if_active(&mut self.doc)?;
        self.observe_preview();
        Ok(event)
    }
    fn stage_lease(
        &mut self,
        id: SessionId,
        lease: LeaseId,
        kind: CommitKind,
        label: &str,
    ) -> Result<bool> {
        self.ensure_available()?;
        let Some(edit) = self.doc.prepare_lease(lease)?.into_inner() else {
            return Ok(false);
        };
        if !self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session()
            .edit_capabilities()
            .allows_delta(&self.doc, edit.delta())
        {
            return Err(CoreError::EditRejected("missing edit capability"));
        }
        let preview = edit.preview_stamp();
        let session = &mut self.panes.get_mut(&id).ok_or(MISSING_PANE)?.session;
        if !session.is_awaiting_commit() {
            session.enter_awaiting_commit();
        }
        let token = session.active_gesture_token();
        self.stage_with_ownership(
            Some(id),
            Payload::Prepared(Box::new(edit)),
            kind,
            label,
            EditCapabilities::empty(),
            None,
            PendingPreviewOwnership::FrozenGesture { token, preview },
        )?;
        Ok(self.pending.is_some())
    }
    pub fn stop(&mut self, id: SessionId) -> PlanResult<InputOutcome> {
        let before = self.before_input(id)?;
        let (doc, pane) = self.sync_pane(id)?;
        let session = &pane.session;
        let mut out = InputOutcome::default();
        if session
            .edit_capabilities()
            .contains(EditCapabilities::TRANSPORT)
        {
            let target = match session
                .work_range()
                .or_else(|| session.playback().loop_mode().range())
            {
                Some(range) => crate::TickReal::from_tick(range.start()),
                None => {
                    session
                        .time_bounds(doc, crate::BoundsScope::Filtered)?
                        .unwrap_or_default()
                        .min
                }
            };
            let mut transport = *session.playback();
            out.playback_interval = Some(transport.seek_with_cause(target, crate::SeekCause::Stop));
            self.transport(id, |s| s.playback_mut().stop_at(target))?;
            out.consumed = true;
            out.needs_redraw = true;
        }
        before.finish(self, id, &mut out);
        Ok(out)
    }
    pub fn dispatch_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        let mut out = self.handle_input(id, input)?;
        self.apply_input_outcome(id, &mut out)?;
        Ok(out)
    }
    /// Invoke the gate only for a proposed transaction. The decision overrides
    /// commit routing for this event and leaves history ownership unchanged.
    pub fn dispatch_input_with_gate(
        &mut self,
        id: SessionId,
        input: TimelineInput,
        gate: impl FnMut(&PendingTransaction) -> CommitDecision,
    ) -> PlanResult<(InputOutcome, Option<PublishedTransaction>)> {
        self.ensure_available()?;
        let out = self.handle_input(id, input)?;
        Ok(self.decide(id, out, gate)?)
    }
    fn decide(
        &mut self,
        id: SessionId,
        mut out: InputOutcome,
        mut gate: impl FnMut(&PendingTransaction) -> CommitDecision,
    ) -> Result<(InputOutcome, Option<PublishedTransaction>)> {
        let before = self.before_input(id)?;
        self.stage_action(id, &mut out)?;
        let published = match self.pending_transaction().map(&mut gate) {
            None => None,
            Some(CommitDecision::Accept) => self.accept_pending()?,
            Some(CommitDecision::Reject) => {
                let cancelled = self.reject_pending()?;
                if cancelled.lease_event.is_some() {
                    out.lease_event = cancelled.lease_event;
                }
                None
            }
        };
        out.committed = published.as_ref().map(|tx| tx.summary.clone());
        before.finish(self, id, &mut out);
        Ok((out, published))
    }
    /// Consume only the transaction proposed by this event. A later input must
    /// never implicitly approve an older release awaiting a host decision.
    pub fn apply_input_outcome(
        &mut self,
        id: SessionId,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        let before = self.before_input(id)?;
        let receipt = if self.stage_action(id, outcome)? {
            self.route_pending()?
        } else {
            None
        };
        if receipt.is_some() {
            outcome.committed.clone_from(&self.last_commit);
        }
        before.finish(self, id, outcome);
        Ok(receipt)
    }
    fn stage_action(&mut self, id: SessionId, out: &mut InputOutcome) -> Result<bool> {
        let Some(action) = &out.pending_action else {
            if let Some(LeaseEvent::ProposedCommit(lease)) = out.lease_event
                && out.committed.is_none()
            {
                if lease.owner != id {
                    return Err(CoreError::EditRejected("gesture session mismatch"));
                }
                return if self
                    .pending_transaction()
                    .and_then(PendingTransaction::preview_stamp)
                    .is_some_and(|s| s.lease == lease)
                {
                    Ok(true)
                } else {
                    Err(CoreError::EditRejected("gesture lease mismatch"))
                };
            }
            if out.proposal_id != 0
                && out.committed.is_none()
                && let Some(tx) = self.pending_transaction()
                && tx.origin() == Some(id)
                && tx.frozen_gesture_token() == Some(out.proposal_id)
            {
                return Ok(true);
            }
            return Ok(false);
        };
        match action {
            PendingAction::Clipboard {
                command,
                stamp,
                session,
                at_tick,
                collision_policy,
            } => {
                if *session != id {
                    return Err(CoreError::EditRejected("clipboard session mismatch"));
                }
                self.doc.validate_stamp(*stamp)?;
                match command {
                    crate::ClipboardCommand::Copy => {
                        let keys = self.copy_selection_from(id)?;
                        if !keys.tracks.is_empty() {
                            self.clipboard = Some(keys);
                        }
                        out.pending_action = None;
                        out.consumed = true;
                        return Ok(false);
                    }
                    crate::ClipboardCommand::PasteAtPlayhead => {
                        let tx = self
                            .pending_transaction()
                            .ok_or(CoreError::EditRejected("paste no longer pending"))?;
                        if !tx.matches_paste(id, out.proposal_id, *at_tick, *collision_policy) {
                            return Err(CoreError::EditRejected("paste request mismatch"));
                        }
                        self.require_capabilities(id, tx.required_capabilities())?;
                    }
                    _ => return Err(CoreError::EditRejected("unsupported clipboard command")),
                }
                out.consumed = true;
            }
            PendingAction::History { command, stamp } => {
                self.doc.validate_stamp(*stamp)?;
                self.stage_history(Some(id), *command)?;
            }
            PendingAction::Curve {
                proposal,
                kind,
                label,
            } => {
                let delta = delta_from_commit_proposal(&self.doc, proposal)?;
                self.stage(
                    Some(id),
                    Payload::Delta(delta),
                    *kind,
                    label,
                    EditCapabilities::empty(),
                    None,
                )?;
            }
            PendingAction::Timeline {
                plan,
                required_capabilities,
                ..
            } => {
                // Preserve a refused controlled action for inspection. Once validated,
                // transfer the potentially large plan and split map without copying.
                self.ensure_available()?;
                self.doc.validate_stamp(plan.stamp)?;
                self.doc.validate_stamp(plan.delta.stamp)?;
                self.require_capabilities(id, *required_capabilities)?;
                if !self.panes[&id]
                    .session
                    .edit_capabilities()
                    .allows_delta(&self.doc, &plan.delta)
                {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                let Some(PendingAction::Timeline {
                    plan,
                    kind,
                    label,
                    required_capabilities,
                }) = out.pending_action.take()
                else {
                    unreachable!("validated timeline action")
                };
                let ownership = if self.panes[&id].session.is_awaiting_commit() {
                    PendingPreviewOwnership::FrozenGesture {
                        token: self.panes[&id].session.active_gesture_token(),
                        preview: None,
                    }
                } else {
                    PendingPreviewOwnership::None
                };
                self.stage_with_ownership(
                    Some(id),
                    Payload::Plan(plan),
                    kind,
                    label,
                    required_capabilities,
                    None,
                    ownership,
                )?;
            }
            _ => return Err(CoreError::EditRejected("unsupported pending action")),
        }
        out.pending_action = None;
        Ok(self.pending.is_some())
    }
    pub fn commit_active_gesture(&mut self, id: SessionId) -> Result<Option<ApplyReceipt>> {
        let (captured, active, read_view) = {
            let (_, pane) = self.sync_pane(id)?;
            (
                pane.session.captured_button(),
                pane.session.active_gesture(),
                pane.session.read_view(),
            )
        };
        if let Some(button) = captured {
            let release = TimelineInput::PointerUp {
                button,
                pointer_px: (f32::NAN, f32::NAN),
                modifiers: crate::Modifiers::default(),
            };
            let mut out = self.handle_input(id, release).map_err(|err| match err {
                PlanError::Core(error) => error,
                PlanError::Blocked(ConstraintBlocker::LockedTrack(track)) => {
                    CoreError::LockedTrack(track)
                }
                PlanError::Blocked(_) => {
                    CoreError::EditRejected("gesture blocked by clip constraints")
                }
            })?;
            return self.apply_input_outcome(id, &mut out);
        }
        if active == Some(GestureKind::Breakdown)
            && let ReadView::Preview(lease) = read_view
        {
            self.ensure_available()?;
            let staged = self.stage_lease(id, lease, CommitKind::Breakdown, "Breakdown tween");
            if !matches!(staged, Ok(true)) {
                self.cancel_gesture(id)?;
            }
            if staged? {
                return self.route_pending();
            }
        }
        if active == Some(GestureKind::CurveSculpt) {
            return self.commit_curve_sculpt(id);
        }
        if active == Some(GestureKind::TimeExtend) {
            return self.commit_time_extend(id);
        }
        Ok(None)
    }
    pub fn begin_breakdown_scrub(
        &mut self,
        id: SessionId,
        tracks: &[crate::TrackId],
        at_tick: crate::Tick,
        tangent_mode: Option<crate::curve::TangentMode>,
    ) -> Result<LeaseId> {
        self.ensure_available()?;
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane
            .session
            .begin_breakdown_scrub(doc, tracks, at_tick, tangent_mode);
        self.observe_preview();
        result
    }
    pub fn update_breakdown_scrub(&mut self, id: SessionId, factor: f64) -> Result<bool> {
        if self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session()
            .is_awaiting_commit()
        {
            return Err(CoreError::EditRejected("gesture awaiting commit"));
        }
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.update_breakdown_scrub(doc, factor);
        self.observe_preview();
        result
    }
    pub fn begin_curve_sculpt(
        &mut self,
        id: SessionId,
        keys: &[(crate::TrackId, crate::KeyId)],
        mode: crate::CurveSculptMode,
    ) -> Result<LeaseId> {
        self.ensure_available()?;
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.begin_curve_sculpt(doc, keys, mode);
        self.observe_preview();
        result
    }
    pub fn update_curve_sculpt(&mut self, id: SessionId, factor: f64) -> Result<bool> {
        if self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session()
            .is_awaiting_commit()
        {
            return Err(CoreError::EditRejected("gesture awaiting commit"));
        }
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.update_curve_sculpt(doc, factor);
        self.observe_preview();
        result
    }
    pub fn commit_curve_sculpt(&mut self, id: SessionId) -> Result<Option<ApplyReceipt>> {
        let (_, pane) = self.sync_pane(id)?;
        if pane.session.active_gesture() != Some(GestureKind::CurveSculpt) {
            return Ok(None);
        }
        self.ensure_available()?;
        match self.panes[&id]
            .session
            .prepare_curve_sculpt_commit(&self.doc)
        {
            Ok(Some(prepared)) => {
                let preview = prepared.preview_stamp();
                self.panes
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .enter_awaiting_commit();
                let token = self.panes[&id].session.active_gesture_token();
                if let Err(err) = self.stage_with_ownership(
                    Some(id),
                    Payload::Prepared(Box::new(prepared)),
                    CommitKind::Edited,
                    "Curve sculpt",
                    EditCapabilities::KEY_EDIT,
                    None,
                    PendingPreviewOwnership::FrozenGesture { token, preview },
                ) {
                    self.cancel_gesture(id)?;
                    return Err(err);
                }
                if self.pending.is_none() {
                    self.cancel_gesture(id)?;
                    return Ok(None);
                }
                self.route_pending()
            }
            Ok(None) => {
                self.cancel_gesture(id)?;
                Ok(None)
            }
            Err(err) => {
                self.cancel_gesture(id)?;
                Err(err)
            }
        }
    }
    pub fn cancel_curve_sculpt(&mut self, id: SessionId) -> Result<bool> {
        self.reconcile_external_doc_edit()?;
        let active = self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session()
            .active_gesture();
        if active != Some(GestureKind::CurveSculpt) {
            return Ok(false);
        }
        let cancelled = self.cancel_gesture(id)?;
        Ok(cancelled.gesture == Some(GestureKind::CurveSculpt))
    }

    /// Begins a live keyframe `TimeExtend` gesture on pane `id` across all visible editable
    /// `Curve`, `Quat`, and `Discrete` tracks, capturing keys strictly on `side` of `pivot`.
    pub fn begin_time_extend(
        &mut self,
        id: SessionId,
        side: crate::TimeExtendSide,
        pivot: crate::Tick,
    ) -> Result<bool> {
        self.ensure_available()?;
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.begin_time_extend(doc, side, pivot);
        self.observe_preview();
        result
    }

    /// Updates an active `TimeExtend` gesture live at `0 B` heap allocation on pane `id`.
    pub fn update_time_extend(&mut self, id: SessionId, delta_ticks: i64) -> Result<bool> {
        if self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session()
            .is_awaiting_commit()
        {
            return Err(CoreError::EditRejected("gesture awaiting commit"));
        }
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.update_time_extend(doc, delta_ticks);
        self.observe_preview();
        result
    }

    /// Commits (or freezes non-consumingly under [`CommitPolicy::External`](crate::CommitPolicy::External))
    /// an active `TimeExtend` gesture on pane `id`.
    pub fn commit_time_extend(&mut self, id: SessionId) -> Result<Option<ApplyReceipt>> {
        let (_, pane) = self.sync_pane(id)?;
        if pane.session.active_gesture() != Some(GestureKind::TimeExtend) {
            return Ok(None);
        }
        self.ensure_available()?;
        match self.panes[&id].session.prepare_time_extend(&self.doc) {
            Ok(Some(prepared)) => {
                let preview = prepared.preview_stamp();
                self.panes
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .enter_awaiting_commit();
                let token = self.panes[&id].session.active_gesture_token();
                if let Err(err) = self.stage_with_ownership(
                    Some(id),
                    Payload::Prepared(Box::new(prepared)),
                    CommitKind::Retimed,
                    "Time extend",
                    EditCapabilities::KEY_EDIT,
                    None,
                    PendingPreviewOwnership::FrozenGesture { token, preview },
                ) {
                    let _ = self.cancel_time_extend(id)?;
                    return Err(err);
                }
                if self.pending.is_none() {
                    let _ = self.cancel_time_extend(id)?;
                    return Ok(None);
                }
                self.route_pending()
            }
            Ok(None) => {
                let _ = self.cancel_time_extend(id)?;
                Ok(None)
            }
            Err(err) => {
                let _ = self.cancel_time_extend(id)?;
                Err(err)
            }
        }
    }

    /// Cancels an active or frozen `TimeExtend` gesture on pane `id` and releases its lease,
    /// leaving any independent compound edit session and unrelated pending transaction untouched.
    pub fn cancel_time_extend(&mut self, id: SessionId) -> Result<bool> {
        self.reconcile_external_doc_edit()?;
        let (active, token, lease) = {
            let session = self.pane(id).ok_or(MISSING_PANE)?.session();
            let lease = match session.read_view() {
                ReadView::Preview(lease) => Some(lease),
                _ => None,
            };
            (
                session.active_gesture(),
                session.active_gesture_token(),
                lease,
            )
        };
        if active != Some(GestureKind::TimeExtend) {
            return Ok(false);
        }
        let cancelled = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .cancel_time_extend(&mut self.doc)?;
        self.observe_preview();
        let clear_pending = self.pending.as_ref().is_some_and(|tx| {
            tx.origin() == Some(id)
                && (tx.frozen_gesture_token() == Some(token)
                    || lease.is_some_and(|l| tx.preview_stamp().map(|s| s.lease) == Some(l)))
        });
        if clear_pending {
            self.pending = None;
        }
        Ok(cancelled)
    }
    /// Drain a pending release once. A closed pane has no pending capture.
    pub fn take_pending_capture_release(&mut self, id: SessionId) -> CaptureEffect {
        self.panes.get_mut(&id).map_or(
            CaptureEffect::NoChange,
            TimelinePaneView::take_pending_capture_release,
        )
    }

    pub fn cancel_gesture(&mut self, id: SessionId) -> Result<GestureCancellation> {
        self.reconcile_external_doc_edit()?;
        if self
            .compound_edit
            .as_ref()
            .is_some_and(|(owner, _)| *owner == id)
        {
            let _ = self.cancel_compound_edit();
        }
        let cancelled = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .cancel_gesture(&mut self.doc)?;
        self.observe_preview();
        self.clear_stale_frozen_pending(id);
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
        self.reconcile_external_doc_edit()?;
        if policy == EditPolicy::ReadOnly
            && self
                .compound_edit
                .as_ref()
                .is_some_and(|(owner, _)| *owner == id)
        {
            let _ = self.cancel_compound_edit();
        }
        let session = &mut self.panes.get_mut(&id).ok_or(MISSING_PANE)?.session;
        // Read-only still allows future selections. End an in-flight marquee
        // at this policy boundary so all linked views restore its baseline.
        let cancelled = if policy == EditPolicy::ReadOnly
            && session.active_gesture() == Some(GestureKind::Marquee)
        {
            let cancelled = session.cancel_gesture(&mut self.doc)?;
            session.set_edit_policy(&mut self.doc, policy)?;
            cancelled
        } else {
            session.set_edit_policy(&mut self.doc, policy)?
        };
        self.observe_preview();
        self.clear_stale_frozen_pending(id);
        if cancelled.selection_changed {
            self.sync_fields(id, PaneLinkPolicy::SELECTION)?;
        }
        Ok(cancelled)
    }

    pub fn set_edit_capabilities(
        &mut self,
        id: SessionId,
        capabilities: EditCapabilities,
    ) -> Result<GestureCancellation> {
        self.reconcile_external_doc_edit()?;
        if !capabilities.contains(EditCapabilities::KEY_EDIT)
            && self
                .compound_edit
                .as_ref()
                .is_some_and(|(owner, _)| *owner == id)
        {
            let _ = self.cancel_compound_edit();
        }
        let cancelled = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .set_edit_capabilities(&mut self.doc, capabilities)?;
        self.observe_preview();
        self.clear_stale_frozen_pending(id);
        if cancelled.selection_changed {
            self.sync_fields(id, PaneLinkPolicy::SELECTION)?;
        }
        Ok(cancelled)
    }

    /// Like timeline shortcuts, disabled commands remain unconsumed and preserve capture.
    pub fn execute_outliner_command(
        &mut self,
        id: SessionId,
        cmd: OutlinerCommand,
    ) -> Result<InputOutcome> {
        let mut out = self.plan_outliner(id, cmd)?;
        self.apply_input_outcome(id, &mut out)?;
        Ok(out)
    }
    pub fn execute_outliner_command_with_gate(
        &mut self,
        id: SessionId,
        cmd: OutlinerCommand,
        gate: impl FnMut(&PendingTransaction) -> CommitDecision,
    ) -> Result<(InputOutcome, Option<PublishedTransaction>)> {
        self.ensure_available()?;
        let out = self.plan_outliner(id, cmd)?;
        self.decide(id, out, gate)
    }
    fn plan_outliner(&mut self, id: SessionId, cmd: OutlinerCommand) -> Result<InputOutcome> {
        use EditCapabilities as Caps;
        use OutlinerCommand as Cmd;
        self.ensure_available()?;
        let before = self.before_input(id)?;
        let (doc, pane) = self.sync_pane(id)?;
        let mut out = InputOutcome::default();
        let required = match cmd {
            Cmd::SelectTrack { .. } => Caps::SELECTION,
            Cmd::ToggleFlag { .. } => Caps::TRACK_PROPERTIES,
            Cmd::MoveTrack { .. } | Cmd::MoveSibling { .. } => Caps::HIERARCHY,
            Cmd::ToggleCollapsed(_) | Cmd::RevealTrack { .. } => Caps::empty(),
        };
        let session = &mut pane.session;
        if !session.edit_capabilities().contains(required) {
            before.finish(self, id, &mut out);
            return Ok(out);
        }
        session.viewport.validate_for_projection()?;
        // Plan first so a rejected move cannot tear down a valid gesture.
        let edit = match cmd {
            Cmd::ToggleFlag { track, flag } => Some((
                plan_toggle_track_flag(doc, track, flag)?,
                "Toggle track flag",
            )),
            Cmd::MoveTrack {
                track,
                parent,
                index,
            } => Some((plan_move_track(doc, track, parent, index)?, "Move track")),
            Cmd::MoveSibling { track, forward } => {
                Some((plan_move_sibling(doc, track, forward)?, "Move track"))
            }
            Cmd::SelectTrack { track, .. }
            | Cmd::ToggleCollapsed(track)
            | Cmd::RevealTrack { track, .. } => {
                doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
                None
            }
        };
        let cancelled = session.cancel_gesture(doc)?;
        out.lease_event = cancelled.lease_event;
        out.consumed = true;
        out.needs_redraw = cancelled.gesture.is_some();
        match cmd {
            Cmd::SelectTrack { track, intent } => {
                use crate::interaction::SelectionIntent;
                let selection = &session.selection;
                let unchanged = match intent {
                    SelectionIntent::Replace => {
                        selection.len() == 1 && selection.primary_track() == Some(track)
                    }
                    SelectionIntent::Extend => selection.tracks.contains(&track),
                    SelectionIntent::Toggle => false,
                };
                if !unchanged {
                    session.selection.select_track(track, intent);
                }
            }
            Cmd::ToggleCollapsed(track) => {
                session.toggle_collapsed(doc, track)?;
            }
            Cmd::RevealTrack { track, alignment } => {
                session.scroll_to_track(doc, track, alignment)?;
            }
            _ => {}
        }
        session.sync_document(doc)?;
        self.observe_preview();
        if let Some((super::EditOutcome::Changed(delta), label)) = edit {
            let kind = if required == Caps::HIERARCHY {
                CommitKind::Reordered
            } else {
                CommitKind::Edited
            };
            let plan = crate::EditPlan {
                stamp: delta.stamp,
                affected_tracks: delta.dirty_tracks.clone(),
                delta,
                splits: alloc::vec::Vec::new(),
            };
            out.pending_action = Some(PendingAction::Timeline {
                plan,
                kind,
                label,
                required_capabilities: required,
            });
        }
        self.sync_links(id)?;
        before.finish(self, id, &mut out);
        Ok(out)
    }

    pub fn execute_command(
        &mut self,
        id: SessionId,
        cmd: TimelineCommand,
    ) -> PlanResult<InputOutcome> {
        let mut out = self.plan_command(id, cmd)?;
        self.apply_input_outcome(id, &mut out)?;
        Ok(out)
    }
    pub fn execute_command_with_gate(
        &mut self,
        id: SessionId,
        cmd: TimelineCommand,
        gate: impl FnMut(&PendingTransaction) -> CommitDecision,
    ) -> PlanResult<(InputOutcome, Option<PublishedTransaction>)> {
        self.ensure_available()?;
        let out = self.plan_command(id, cmd)?;
        Ok(self.decide(id, out, gate)?)
    }
    fn plan_command(&mut self, id: SessionId, cmd: TimelineCommand) -> PlanResult<InputOutcome> {
        if cmd == TimelineCommand::Cancel
            && self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.origin() == Some(id))
        {
            let before = self.before_input(id)?;
            let cancelled = self.reject_pending()?;
            let mut out = InputOutcome {
                consumed: true,
                needs_redraw: true,
                lease_event: cancelled.lease_event,
                ..Default::default()
            };
            before.finish(self, id, &mut out);
            return Ok(out);
        }
        let before = self.before_input(id)?;
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.execute_command(doc, cmd);
        let anim_x = pane.session.is_viewport_x_animating();
        let anim_y = pane.session.is_viewport_y_animating();
        self.observe_preview();
        let mut out = result?;
        if out.consumed && (anim_x || anim_y) {
            self.interrupt_linked_peer_animations(id, anim_x, anim_y);
        }
        self.freeze_paste(&mut out)?;
        self.mirror_shared_playback(id);
        self.sync_links(id)?;
        before.finish(self, id, &mut out);
        Ok(out)
    }
}
