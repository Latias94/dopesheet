use super::{
    ApplyReceipt, BeforeInput, Caps, CommitKind, CommitProposal, CommitSummary, CoreError,
    DocumentStamp, Gesture, HistoryCommand, HistoryStack, InputOutcome, LeaseEvent, PendingAction,
    PlanResult, PlayState, PointerButton, Result, TimelineDoc, TimelineInput, TimelineSession,
    delta_from_commit_proposal, finite_point,
};

impl TimelineSession {
    /// A repeated release sample would erase the direction of the last movement, unless the
    /// viewport shifted (e.g. via a linked pane) since the last drag sample.
    pub fn needs_release_sample(&self, pointer: (f32, f32), modifiers: super::Modifiers) -> bool {
        finite_point(pointer)
            && (Some(pointer) != self.last_pointer
                || modifiers != self.last_modifiers
                || self
                    .last_drag_viewport
                    .is_some_and(|vp| vp != self.viewport))
    }

    /// Handles input in controlled mode. The host publishes proposals and plans through
    /// the transaction layer. Clip Trim, Roll, Ripple, and Razor operations are controlled via
    /// `EditToolMode`; `Alt+Click` selects key columns and `Alt+Drag` duplicates keys via overlay.
    pub fn handle_input(
        &mut self,
        doc: &mut TimelineDoc,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        if let TimelineInput::KeyDown { key, modifiers } = input {
            if key == super::TimelineKey::Escape {
                return self.execute_command(doc, super::TimelineCommand::Cancel);
            }
            if let Some(cmd) = self.resolve_key(key, modifiers) {
                return self.execute_command(doc, cmd);
            }
        }
        let before = BeforeInput::capture(self, doc);
        let was_active = self.gesture.is_present();
        let lease_event = self.sync_document(doc)?;
        let cancelled = was_active && self.gesture.is_idle();
        let rows_before = self.row_versions();
        let mut outcome = InputOutcome {
            lease_event,
            needs_redraw: cancelled,
            ..InputOutcome::default()
        };
        match input {
            TimelineInput::WindowBlur => {
                let frozen = self.gesture.is_frozen();
                if !frozen && outcome.lease_event.is_none() {
                    outcome.lease_event = self.cancel_if_active(doc)?;
                }
                let active_cancelled = was_active && !frozen;
                outcome.consumed = active_cancelled;
                outcome.needs_redraw |= active_cancelled
                    || self.hovered.is_some()
                    || self.hover_time.is_some()
                    || self.cursor != super::CursorHint::Default;
                self.hovered = None;
                self.hover_time = None;
                self.cursor = super::CursorHint::Default;
            }
            TimelineInput::TickDt(dt)
                if self.capabilities.contains(Caps::TRANSPORT)
                    && self.playback.state() == PlayState::Playing =>
            {
                outcome.playback_interval = Some(self.playback.step(dt));
                outcome.needs_redraw = true;
            }
            TimelineInput::PointerDown {
                button,
                pointer_px,
                modifiers,
            } if self.gesture.is_idle() && !cancelled => {
                self.pointer_down(doc, button, pointer_px, modifiers, &mut outcome)?;
                if self.gesture.is_present() {
                    if outcome.consumed {
                        self.cursor = outcome.cursor;
                    }
                    self.hovered = None;
                    self.hover_time = None;
                }
            }
            TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px,
                ..
            } if self.gesture.is_idle()
                && !cancelled
                && finite_point(pointer_px)
                && self.contains(pointer_px) =>
            {
                let hit = self.hit_test(doc, pointer_px);
                if self.tool_mode != super::EditToolMode::Razor
                    && let super::HitTarget::ClipBody { track, clip } = hit
                    && let Some(data) = doc.clip(clip)
                {
                    outcome.activated_clip = Some((track, clip, data.payload));
                    outcome.consumed = true;
                    outcome.needs_redraw = true;
                } else if let super::HitTarget::CurveSegment {
                    track,
                    left_key,
                    right_key,
                    tick,
                    stamp,
                    ..
                } = hit
                    && stamp == doc.publication_stamp()
                    && self.capabilities.contains(Caps::KEY_EDIT)
                    && super::editable(doc, track)
                    && let Some(delta) = super::super::ops::plan_insert_bezier_key_on_span(
                        doc, track, left_key, right_key, tick,
                    )?
                    .into_inner()
                {
                    let required = Caps::required_for_delta(doc, &delta)
                        .unwrap_or(Caps::KEY_EDIT | Caps::TANGENT_EDIT);
                    if self.capabilities.contains(required) {
                        outcome.pending_action = Some(PendingAction::Timeline {
                            plan: super::command::timeline_plan(delta),
                            required_capabilities: required,
                            kind: CommitKind::Inserted,
                            label: "Insert key",
                        });
                        outcome.consumed = true;
                        outcome.needs_redraw = true;
                    }
                }
            }
            TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            } if finite_point(pointer_px) => {
                self.pointer_move(doc, pointer_px, modifiers, &mut outcome)?;
            }
            TimelineInput::PointerUp {
                button,
                pointer_px,
                modifiers,
            } if self.captured_button() == Some(button) => {
                if self.needs_release_sample(pointer_px, modifiers)
                    && let Err(err) = self.pointer_move(doc, pointer_px, modifiers, &mut outcome)
                {
                    self.cancel_if_active(doc)?;
                    return Err(err);
                }
                self.finish(doc, &mut outcome)?;
            }
            TimelineInput::Wheel {
                delta_x,
                delta_y,
                pointer_px,
                modifiers,
                granularity,
            } if self.gesture.is_idle() && self.contains(pointer_px) => {
                self.wheel(doc, (delta_x, delta_y), pointer_px, modifiers, granularity)?;
                self.update_hover(doc, pointer_px, &mut outcome);
                outcome.consumed = true;
                outcome.needs_redraw = true;
            }
            _ => {}
        }
        if self.track_filter.selected_only
            && rows_before != self.row_versions()
            && self.viewport.validate_for_projection().is_ok()
        {
            self.reconcile_viewport(doc)?;
        }
        self.refresh_cage(doc);
        before.finish(self, doc, &mut outcome);
        outcome.repaint_hint = self.repaint_hint();
        outcome.needs_tick = outcome.repaint_hint.needs_tick();
        Ok(outcome)
    }

    /// Handles input and publishes any resulting transaction once through the supplied history.
    pub fn handle_input_uncontrolled(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        self.dispatch_with_receipt(doc, history, input)
            .map(|(outcome, _)| outcome)
    }

    /// Publish pointer releases directly from the lease while the last Live stamp is valid.
    pub fn dispatch_with_receipt(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        input: TimelineInput,
    ) -> PlanResult<(InputOutcome, Option<ApplyReceipt>)> {
        if let TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px,
            modifiers,
        } = input
            && !self.gesture.is_frozen()
            && matches!(
                self.gesture.as_ref(),
                Some(Gesture::Curve(_) | Gesture::Marker(_) | Gesture::Pending(_))
            )
        {
            let before = BeforeInput::capture(self, doc);
            let rows_before = self.row_versions();
            let mut out = InputOutcome {
                lease_event: self.sync_document(doc)?,
                ..Default::default()
            };
            if self.gesture.is_present() {
                if self.needs_release_sample(pointer_px, modifiers)
                    && let Err(err) = self.pointer_move(doc, pointer_px, modifiers, &mut out)
                {
                    self.cancel_if_active(doc)?;
                    return Err(err);
                }
                let lease = matches!(
                    self.gesture.as_ref(),
                    Some(Gesture::Curve(_) | Gesture::Marker(_))
                )
                .then(|| self.gesture.as_ref().and_then(Gesture::lease))
                .flatten();
                let receipt = self.commit_gesture(doc, history, &mut out)?;
                out.consumed = true;
                out.needs_redraw = true;
                out.repaint_hint = self.repaint_hint();
                out.needs_tick = out.repaint_hint.needs_tick();
                if let Some(id) = lease {
                    out.lease_event = Some(if receipt.is_some() {
                        LeaseEvent::ProposedCommit(id)
                    } else {
                        LeaseEvent::Cancelled(id)
                    });
                }
                if self.track_filter.selected_only
                    && rows_before != self.row_versions()
                    && self.viewport.validate_for_projection().is_ok()
                {
                    self.reconcile_viewport(doc)?;
                }
                self.refresh_cage(doc);
                before.finish(self, doc, &mut out);
                return Ok((out, receipt));
            }
            if self.track_filter.selected_only
                && rows_before != self.row_versions()
                && self.viewport.validate_for_projection().is_ok()
            {
                self.reconcile_viewport(doc)?;
            }
            self.refresh_cage(doc);
            before.finish(self, doc, &mut out);
            out.repaint_hint = self.repaint_hint();
            out.needs_tick = out.repaint_hint.needs_tick();
            return Ok((out, None));
        }
        let mut outcome = self.handle_input(doc, input)?;
        let receipt = self.apply_input_outcome(doc, history, &mut outcome)?;
        Ok((outcome, receipt))
    }

    /// Commits an in-progress gesture at its last live position and records one history entry.
    pub fn commit_and_apply_uncontrolled(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
    ) -> PlanResult<Option<ApplyReceipt>> {
        self.sync_document(doc)?;
        self.commit_gesture(doc, history, &mut InputOutcome::default())
    }

    fn commit_gesture(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        outcome: &mut InputOutcome,
    ) -> PlanResult<Option<ApplyReceipt>> {
        let commit = match self.gesture.as_ref() {
            Some(Gesture::Curve(drag)) => Some((drag.lease, drag.action.commit_intent())),
            Some(Gesture::Marker(drag)) => Some((drag.lease, drag.intent())),
            Some(Gesture::CurveSculpt { lease, .. }) => {
                Some((*lease, (CommitKind::Edited, "Curve sculpt")))
            }
            Some(Gesture::TimeExtend(drag)) => {
                Some((drag.lease, (CommitKind::Retimed, "Time extend")))
            }
            _ => None,
        };
        if let Some((lease, (kind, label))) = commit {
            let publish = (|| -> Result<_> {
                history.validate(doc)?;
                let Some(edit) = doc.prepare_lease(lease)?.into_inner() else {
                    return Ok(None);
                };
                if !self.capabilities.allows_delta(doc, edit.delta()) {
                    return Err(CoreError::EditRejected("read-only session"));
                }
                Ok(doc.publish_prepared(edit)?.into_inner())
            })();
            if !matches!(publish, Ok(Some(_))) {
                self.cancel_gesture(doc)?;
            }
            let Some(applied) = publish? else {
                return Ok(None);
            };
            self.end_gesture(None);
            outcome.cursor = super::CursorHint::Default;
            return Ok(Some(
                self.record_commit(doc, history, outcome, applied, kind, label)?,
            ));
        }
        self.finish(doc, outcome)?;
        self.apply_input_outcome(doc, history, outcome)
            .map_err(Into::into)
    }

    /// Updates selection after the host successfully applies a controlled proposal. Call
    /// this before processing the next input so colliding key IDs can be remapped before pruning.
    pub fn accept_commit(
        &mut self,
        doc: &TimelineDoc,
        proposal: &CommitProposal,
        receipt: &ApplyReceipt,
    ) -> Result<()> {
        self.check_document(doc)?;
        doc.validate_stamp(receipt.stamp)?;
        doc.validate_stamp(DocumentStamp {
            history_head: receipt.new_head,
            ..proposal.stamp
        })?;
        if proposal.stamp.history_head != receipt.old_head {
            return Err(CoreError::HistoryHeadMismatch {
                expected: proposal.stamp.history_head,
                actual: receipt.old_head,
            });
        }
        self.selection
            .update(|set| set.apply_commit(proposal) | set.prune_stale(doc));
        if self.viewport.validate_for_projection().is_ok() {
            self.reconcile_viewport(doc)?;
        }
        self.refresh_cage(doc);
        Ok(())
    }

    /// Publishes a controlled input outcome, records it, and remaps this session's selection.
    /// A rejected proposal or plan remains in the outcome for the caller to inspect.
    pub fn apply_input_outcome(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        self.check_document(doc)?;
        let Some(action) = &outcome.pending_action else {
            return Ok(None);
        };
        let before = BeforeInput::capture(self, doc);
        let receipt = match action {
            // The workspace owns clipboard contents and consumes this request.
            PendingAction::Clipboard { .. } => return Ok(None),
            PendingAction::History { command, stamp } => {
                doc.validate_stamp(*stamp)?;
                if !self.capabilities.contains(Caps::HISTORY) {
                    return Err(CoreError::EditRejected("history disabled"));
                }
                let (kind, label, receipt) = match command {
                    HistoryCommand::Undo => (
                        CommitKind::Undo,
                        history.undo_label().map(alloc::string::String::from),
                        history.undo(doc)?,
                    ),
                    HistoryCommand::Redo => (
                        CommitKind::Redo,
                        history.redo_label().map(alloc::string::String::from),
                        history.redo(doc)?,
                    ),
                };
                if let Some(receipt) = &receipt {
                    outcome.committed = Some(CommitSummary::from_history(
                        kind,
                        label.unwrap_or_default(),
                        receipt,
                    ));
                    self.reconcile_publication(doc, core::slice::from_ref(receipt), false)?;
                }
                receipt
            }
            PendingAction::Curve {
                proposal,
                kind,
                label,
            } => {
                if !self
                    .capabilities
                    .intersects(Caps::KEY_EDIT | Caps::TANGENT_EDIT | Caps::MARKER_EDIT)
                {
                    return Err(CoreError::EditRejected("read-only session"));
                }
                history.validate(doc)?;
                let delta = delta_from_commit_proposal(doc, proposal)?;
                if !self.capabilities.allows_delta(doc, &delta) {
                    return Err(CoreError::EditRejected("read-only session"));
                }
                let applied = doc.apply_owned(delta)?.into_inner();
                let (kind, label) = (*kind, *label);
                applied
                    .map(|edit| self.record_commit(doc, history, outcome, edit, kind, label))
                    .transpose()?
            }
            PendingAction::Timeline {
                plan,
                kind,
                label,
                required_capabilities,
            } => {
                if !self.capabilities.contains(*required_capabilities)
                    || !self.capabilities.allows_delta(doc, &plan.delta)
                {
                    return Err(CoreError::EditRejected("read-only session"));
                }
                history.validate(doc)?;
                let applied = crate::nle::apply_plan(doc, plan)?.into_inner();
                let (kind, label) = (*kind, *label);
                applied
                    .map(|edit| self.record_commit(doc, history, outcome, edit, kind, label))
                    .transpose()?
            }
        };
        outcome.pending_action = None;
        before.finish(self, doc, outcome);
        Ok(receipt)
    }

    fn record_commit(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        outcome: &mut InputOutcome,
        applied: crate::transaction::AppliedDelta,
        kind: CommitKind,
        label: &'static str,
    ) -> Result<ApplyReceipt> {
        let receipt = applied.receipt.clone();
        let summary = CommitSummary::from_delta(kind, label, applied.delta(), &receipt);
        history.record(applied, label)?;
        outcome.committed = Some(summary);
        self.reconcile_publication(doc, core::slice::from_ref(&receipt), true)?;
        Ok(receipt)
    }
}
