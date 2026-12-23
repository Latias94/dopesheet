use super::{
    ApplyReceipt, CaptureEffect, CommitKind, ConstraintBlocker, CoreError, DocumentStamp,
    EditCapabilities, EditPolicy, GestureCancellation, GestureKind, HistoryCommand, InputChanges,
    InputOutcome, LeaseEvent, LeaseId, MISSING_PANE, MultiViewHost, OutlinerCommand,
    PaneLinkPolicy, PendingAction, PlanError, PlanResult, PlayState, PlaybackController,
    PointerButton, ReadView, Result, SessionId, TimelineCommand, TimelineDoc, TimelineInput,
    TimelinePaneView, ViewRevisions, Viewport2D, delta_from_commit_proposal, plan_move_sibling,
    plan_move_track, plan_toggle_track_flag,
};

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
        let old = self.before_viewport;
        let new = session.viewport;
        out.changes.or_assign(InputChanges {
            document_changed: self.stamp != host.stamp(),
            selection_changed: before.selection != after.selection,
            playhead_changed: self.playback.playhead != playback.playhead,
            playback_changed: self.playback.state != playback.state
                || self.playback.loop_mode != playback.loop_mode,
            viewport_changed: old != new,
            zoom_changed: new.zoom_changed_from(&old),
            scroll_changed: old.scroll_y_px.to_bits() != new.scroll_y_px.to_bits(),
            visibility_changed: before.visibility != after.visibility
                || (session.track_filter.selected_only && before.selection != after.selection),
            preview_changed: self.preview != preview || (lost_lease && self.preview.is_none()),
            overlay_changed: before.overlay != after.overlay,
        });
        out.captured_button = session.captured_button();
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
        out.needs_tick = playback.state == PlayState::Playing;
    }
}

impl MultiViewHost {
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
            before_viewport: session.viewport,
            before_button: session.captured_button(),
        })
    }

    pub(super) fn prepare_input(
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

    pub(in crate::workspace) fn controlled_input(
        &mut self,
        id: SessionId,
        input: TimelineInput,
        advance_clock: bool,
    ) -> PlanResult<InputOutcome> {
        let before = self.before_input(id)?;
        // Reconcile external leases even when history has also disconnected.
        // Otherwise let core see the old pane state before a new press.
        let disconnected = !self.history.is_current(&self.doc);
        let active = self.doc.active_preview_stamp();
        if self.expected_preview != active && (!disconnected || active.is_some()) {
            self.reconcile_external_doc_edit()?;
        }
        let (doc, pane) = self.prepare_input(id)?;
        let transport = pane.session.playback;
        let sync_only = !advance_clock && matches!(input, TimelineInput::TickDt(_));
        if sync_only {
            pane.session.playback.pause();
        }
        let preview = doc.active_preview_stamp();
        let result = pane.session.handle_input(doc, input);
        if sync_only {
            pane.session.playback = transport;
        }
        if preview != doc.active_preview_stamp() {
            self.observe_preview();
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
            return self.dispatch_release(id, input).map(|(out, _)| out);
        }
        let mut outcome = self.handle_input(id, input)?;
        self.apply_input_outcome(id, &mut outcome)?;
        Ok(outcome)
    }

    fn dispatch_release(
        &mut self,
        id: SessionId,
        input: TimelineInput,
    ) -> PlanResult<(InputOutcome, Option<ApplyReceipt>)> {
        let before = self.before_input(id)?;
        self.reconcile_external_doc_edit()?;
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        let result = pane
            .session
            .dispatch_with_receipt(&mut self.doc, &mut self.history, input);
        self.observe_preview();
        let (mut outcome, receipt) = result?;
        if let Some(receipt) = &receipt {
            // Core has already remapped the initiating pane and summarized the prepared delta.
            self.last_commit = outcome.committed.clone();
            self.broadcast(None, core::slice::from_ref(receipt))?;
        }
        self.mirror_shared_playback(id);
        before.finish(self, id, &mut outcome);
        self.sync_links(id)?;
        Ok((outcome, receipt))
    }

    /// A rejected outcome remains available to the host. `NoChange` consumes the
    /// proposal without invalidating peer previews or the redo branch.
    pub fn apply_input_outcome(
        &mut self,
        id: SessionId,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        let before = self.before_input(id)?;
        let Some(action) = &outcome.pending_action else {
            before.finish(self, id, outcome);
            return Ok(None);
        };
        let receipt = match action {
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
                outcome.consumed = true;
                match command {
                    crate::ClipboardCommand::Copy => {
                        let keys = self.copy_selection_from(id)?;
                        if !keys.tracks.is_empty() {
                            self.clipboard = Some(keys);
                        }
                        None
                    }
                    crate::ClipboardCommand::PasteAtPlayhead => self.paste_keys_into(
                        id,
                        None,
                        crate::interaction::PasteOptions {
                            time_mode: crate::interaction::PasteTimeMode::AtPlayhead(*at_tick),
                            collision_policy: *collision_policy,
                            ..Default::default()
                        },
                    )?,
                    _ => return Err(CoreError::EditRejected("unsupported clipboard command")),
                }
            }
            PendingAction::History { command, stamp } => {
                self.doc.validate_stamp(*stamp)?;
                self.ensure_editable(id)?;
                match command {
                    HistoryCommand::Undo => self.undo()?,
                    HistoryCommand::Redo => self.redo()?,
                }
            }
            PendingAction::Curve {
                proposal,
                kind,
                label,
            } => {
                let delta = delta_from_commit_proposal(&self.doc, proposal)?;
                self.publish_edit(Some(id), &delta, *kind, label, None)?
            }
            PendingAction::Timeline {
                plan,
                kind,
                label,
                required_capabilities,
            } => {
                self.require_capabilities(id, *required_capabilities)?;
                self.doc.validate_stamp(plan.stamp)?;
                self.publish_edit(Some(id), &plan.delta, *kind, label, None)?
            }
            _ => return Err(CoreError::EditRejected("unsupported pending action")),
        };
        outcome.pending_action = None;
        outcome.committed = receipt.as_ref().and(self.last_commit.as_ref()).cloned();
        before.finish(self, id, outcome);
        Ok(receipt)
    }

    pub fn commit_active_gesture(&mut self, id: SessionId) -> Result<Option<ApplyReceipt>> {
        let (doc, pane) = self.sync_pane(id)?;
        if let Some(button) = pane.session.captured_button() {
            // A release without a finite sample commits the last Live position.
            // Share Core's prepared publish path, including its exact semantic summary.
            let release = TimelineInput::PointerUp {
                button,
                pointer_px: (f32::NAN, f32::NAN),
                modifiers: crate::interaction::Modifiers::default(),
            };
            return self
                .dispatch_release(id, release)
                .map(|(_, receipt)| receipt)
                .map_err(|err| match err {
                    PlanError::Core(error) => error,
                    PlanError::Blocked(ConstraintBlocker::LockedTrack(track)) => {
                        CoreError::LockedTrack(track)
                    }
                    PlanError::Blocked(_) => {
                        CoreError::EditRejected("gesture blocked by clip constraints")
                    }
                });
        }
        // Slider-driven breakdown scrubs do not capture a pointer.
        let proposal = pane.session.commit_breakdown_scrub(doc);
        self.observe_preview();
        let Some(proposal) = proposal? else {
            return Ok(None);
        };
        let delta = delta_from_commit_proposal(&self.doc, &proposal)?;
        self.publish_edit(
            Some(id),
            &delta,
            CommitKind::Breakdown,
            "Breakdown tween",
            None,
        )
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
        let cancelled = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .cancel_gesture(&mut self.doc)?;
        self.observe_preview();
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
        let cancelled = self
            .panes
            .get_mut(&id)
            .ok_or(MISSING_PANE)?
            .session
            .set_edit_capabilities(&mut self.doc, capabilities)?;
        self.observe_preview();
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
        use EditCapabilities as Caps;
        use OutlinerCommand as Cmd;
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
        if let Some((edit, label)) = edit
            && self.apply_outcome_from(Some(id), edit, label)?.is_some()
        {
            out.committed.clone_from(&self.last_commit);
        } else {
            self.sync_links(id)?;
        }
        before.finish(self, id, &mut out);
        Ok(out)
    }

    pub fn execute_command(
        &mut self,
        id: SessionId,
        cmd: TimelineCommand,
    ) -> PlanResult<InputOutcome> {
        let before = self.before_input(id)?;
        let (doc, pane) = self.sync_pane(id)?;
        let result = pane.session.execute_command(doc, cmd);
        self.observe_preview();
        let mut out = result?;
        self.mirror_shared_playback(id);
        self.apply_input_outcome(id, &mut out)?;
        self.sync_links(id)?;
        before.finish(self, id, &mut out);
        Ok(out)
    }
}
