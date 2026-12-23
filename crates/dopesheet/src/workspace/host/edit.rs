use super::{
    ApplyReceipt, CoalesceKey, CommitKind, CommitSummary, CoreError, DocumentStamp,
    EditCapabilities, EditDelta, EditOutcome, EditPolicy, HistoryJumpStamp, KeyClipboard,
    MISSING_PANE, MultiViewHost, PaneLinkPolicy, Result, SessionId, String, TrackId, Vec,
    apply_delta, plan_move_sibling, plan_move_track,
};

impl MultiViewHost {
    /// Finish all interrupted gestures first, then replay replacements in order.
    /// Only after the final step is it safe to prune against the new document.
    pub(super) fn broadcast(
        &mut self,
        origin: Option<SessionId>,
        receipts: &[ApplyReceipt],
    ) -> Result<()> {
        if receipts.is_empty() {
            return Ok(());
        }
        self.observe_preview();
        let mut restored = Vec::new();
        for (&id, pane) in &mut self.panes {
            if pane
                .session
                .cancel_for_publication(&mut self.doc)?
                .selection_changed
            {
                restored.push(id);
            }
        }
        for (&id, pane) in &mut self.panes {
            // Core's reconcile_publication calls sync_document, which clamps scroll
            // only for valid viewports. Resolve the ruler even on a dirty peer.
            let viewport = &mut pane.session.viewport;
            viewport.ruler_mode = viewport
                .ruler_mode
                .resolve_for_timebase(self.doc.timebase());
            pane.session
                .reconcile_publication(&mut self.doc, receipts, origin == Some(id))?;
        }
        for receipt in receipts {
            self.publications.push(receipt);
        }
        if let Some(origin) = origin {
            self.sync_links(origin)?;
        }
        for id in restored {
            if origin != Some(id) {
                self.sync_known_fields(id, PaneLinkPolicy::SELECTION);
            }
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
        self.publish_delta(origin, delta, label, None)
    }

    /// A shared key joins consecutive publications into a single undo step.
    pub fn apply_edit_coalesced(
        &mut self,
        delta: &EditDelta,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.publish_delta(None, delta, label, coalesce)
    }

    pub fn apply_edit_from_coalesced(
        &mut self,
        origin: SessionId,
        delta: &EditDelta,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.publish_delta(Some(origin), delta, label, coalesce)
    }

    fn publish_delta(
        &mut self,
        origin: Option<SessionId>,
        delta: &EditDelta,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        let kind = if matches!(
            delta.forward_ops.as_slice(),
            [crate::transaction::EditOp::MoveTrack { .. }]
        ) {
            CommitKind::Reordered
        } else {
            CommitKind::Edited
        };
        self.publish_edit(origin, delta, kind, label, coalesce)
    }

    pub(super) fn publish_edit(
        &mut self,
        origin: Option<SessionId>,
        delta: &EditDelta,
        kind: CommitKind,
        label: &str,
        coalesce: Option<CoalesceKey>,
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
        let summary = CommitSummary::from_delta(kind, label, applied.delta(), &receipt);
        self.history.record_coalesced(applied, label, coalesce)?;
        self.last_commit = Some(summary);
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
        self.publish_outcome(origin, outcome, label, None)
    }

    pub fn apply_outcome_coalesced(
        &mut self,
        outcome: EditOutcome,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.publish_outcome(None, outcome, label, coalesce)
    }

    pub fn apply_outcome_from_coalesced(
        &mut self,
        origin: SessionId,
        outcome: EditOutcome,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.publish_outcome(Some(origin), outcome, label, coalesce)
    }

    fn publish_outcome(
        &mut self,
        origin: Option<SessionId>,
        outcome: EditOutcome,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        match outcome {
            EditOutcome::NoChange => Ok(None),
            EditOutcome::Changed(delta) => self.publish_delta(origin, &delta, label, coalesce),
        }
    }

    pub fn break_history_coalescing(&mut self) {
        self.history.break_coalescing();
    }

    pub(super) fn require_capabilities(
        &self,
        id: SessionId,
        required: EditCapabilities,
    ) -> Result<()> {
        let session = self.pane(id).ok_or(MISSING_PANE)?.session();
        if !session.edit_capabilities().contains(required) {
            return Err(CoreError::EditRejected("missing edit capability"));
        }
        Ok(())
    }

    pub fn apply_key_field_edit(
        &mut self,
        id: SessionId,
        track: TrackId,
        key: crate::KeyId,
        edit: crate::KeyFieldEdit,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.require_capabilities(id, edit.required_capability() | EditCapabilities::HISTORY)?;
        let outcome = crate::plan_key_field_edit(&self.doc, track, key, edit)?;
        self.apply_outcome_from_coalesced(id, outcome, edit.label(), coalesce)
    }

    pub fn apply_clip_field_edit(
        &mut self,
        id: SessionId,
        clip: crate::ClipId,
        edit: crate::ClipFieldEdit,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.require_capabilities(id, edit.required_capability() | EditCapabilities::HISTORY)?;
        let outcome = crate::plan_clip_field_edit(&self.doc, clip, edit)?;
        self.apply_outcome_from_coalesced(id, outcome, edit.label(), coalesce)
    }

    pub fn apply_marker_field_edit(
        &mut self,
        id: SessionId,
        marker: crate::MarkerId,
        edit: crate::MarkerFieldEdit,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.require_capabilities(id, edit.required_capability() | EditCapabilities::HISTORY)?;
        let label = edit.label();
        let outcome = crate::plan_marker_field_edit(&self.doc, marker, edit)?;
        self.apply_outcome_from_coalesced(id, outcome, label, coalesce)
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
        let label = self.history.undo_label().map(String::from);
        let receipt = self.history.undo(&mut self.doc)?;
        self.publish_history(CommitKind::Undo, label, receipt.as_slice())?;
        Ok(receipt)
    }

    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.reconcile_external_doc_edit()?;
        let label = self.history.redo_label().map(String::from);
        let receipt = self.history.redo(&mut self.doc)?;
        self.publish_history(CommitKind::Redo, label, receipt.as_slice())?;
        Ok(receipt)
    }

    fn publish_history(
        &mut self,
        kind: CommitKind,
        label: Option<String>,
        receipts: &[ApplyReceipt],
    ) -> Result<()> {
        if let Some(receipt) = receipts.last() {
            self.last_commit = Some(CommitSummary::from_history(
                kind,
                label.unwrap_or_default(),
                receipt,
            ));
        }
        self.broadcast(None, receipts)
    }

    pub fn jump_history_stamped(
        &mut self,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc.validate_stamp(stamp.doc)?;
        self.reconcile_external_doc_edit()?;
        let undo = position < self.history.current_position();
        // Entries are one-based. The summary describes the final replayed edit.
        let index = if undo { position + 1 } else { position };
        let label = self
            .history
            .entry_at(index)
            .map(|entry| String::from(entry.label));
        let mut receipts = self
            .history
            .jump_to_stamped(&mut self.doc, stamp, position)?;
        self.publish_history(
            if undo {
                CommitKind::Undo
            } else {
                CommitKind::Redo
            },
            label,
            &receipts,
        )?;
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
        let stamp = self
            .history
            .jump_stamp()
            .ok_or(CoreError::EditRejected("unbound history"))?;
        self.jump_history_stamped(stamp, target_position)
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

    pub fn clipboard(&self) -> Option<&KeyClipboard> {
        self.clipboard.as_ref()
    }

    pub fn set_clipboard(&mut self, clipboard: Option<KeyClipboard>) {
        self.clipboard = clipboard;
    }

    pub fn copy_selection_from(&self, id: SessionId) -> Result<KeyClipboard> {
        self.require_capabilities(id, EditCapabilities::CLIPBOARD)?;
        crate::interaction::plan_copy_keys(&self.doc, &self.panes[&id].session.selection)
    }

    pub fn paste_keys_from(
        &mut self,
        id: SessionId,
        clipboard: &KeyClipboard,
        options: crate::interaction::PasteOptions<'_>,
    ) -> Result<Option<ApplyReceipt>> {
        self.paste_keys_into(id, Some(clipboard), options)
    }

    /// Use the shared clipboard when no explicit source was supplied. Plan while
    /// borrowing the source so a paste never needs to clone the clipboard.
    pub(in crate::workspace) fn paste_keys_into(
        &mut self,
        id: SessionId,
        source: Option<&KeyClipboard>,
        options: crate::interaction::PasteOptions<'_>,
    ) -> Result<Option<ApplyReceipt>> {
        self.require_capabilities(id, EditCapabilities::CLIPBOARD | EditCapabilities::KEY_EDIT)?;
        let Some(keys) = source.or(self.clipboard.as_ref()) else {
            return Ok(None);
        };
        let EditOutcome::Changed(delta) =
            crate::interaction::plan_paste_keys(&self.doc, keys, options)?
        else {
            return Ok(None);
        };
        self.publish_edit(Some(id), &delta, CommitKind::Inserted, "Paste keys", None)
    }
}
