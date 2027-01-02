use super::{
    ApplyReceipt, CoalesceKey, CommitKind, CoreError, DocumentStamp, EditCapabilities, EditDelta,
    EditOutcome, HistoryCommand, HistoryJumpStamp, KeyClipboard, MISSING_PANE, MultiViewHost,
    PaneLinkPolicy, Result, SessionId, String, TrackId, Vec, plan_move_sibling, plan_move_track,
    transactions::{Payload, PendingPreviewOwnership},
};
use crate::PreviewStamp;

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
        self.expected_head = self.doc.stamp();
        self.compound_edit = None;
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
            viewport.secondary_ruler_mode = viewport
                .secondary_ruler_mode
                .map(|mode| mode.resolve_for_timebase(self.doc.timebase()));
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
        self.doc.validate_stamp(delta.stamp)?;
        let forward = EditDelta {
            stamp: delta.stamp,
            forward_ops: delta.forward_ops.clone(),
            dirty_tracks: delta.dirty_tracks.clone(),
            selection: delta.selection.clone(),
            inverse_ops: Vec::new(),
        };
        self.publish_outcome(origin, EditOutcome::Changed(forward), label, coalesce)
    }

    /// Submit an owned NLE plan including split handles and affected tracks.
    #[cfg(feature = "nle")]
    pub fn apply_edit_plan(
        &mut self,
        origin: Option<SessionId>,
        plan: crate::EditPlan,
        kind: CommitKind,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        self.stage(
            origin,
            Payload::Plan(plan),
            kind,
            label,
            EditCapabilities::CLIP_EDIT,
            None,
        )?;
        self.route_pending()
    }

    /// Returns the currently active host-managed compound inspector live-edit session, if any.
    pub fn active_compound_edit(&self) -> Option<(SessionId, &crate::studio::CompoundEditSession)> {
        self.compound_edit
            .as_ref()
            .map(|(owner, session)| (*owner, session))
    }

    /// Starts a pane-owned [`crate::studio::CompoundEditSession`] registered with this host so
    /// live preview updates are visible across all panes and survive snapshot rebuilds.
    pub fn begin_compound_edit(
        &mut self,
        id: SessionId,
        snapshot: &crate::studio::CompoundInspectorSnapshot,
    ) -> Result<()> {
        self.ensure_available()?;
        self.sync_pane(id)?;
        self.require_capabilities(id, EditCapabilities::KEY_EDIT)?;
        if self.compound_edit.is_some() {
            let _ = self.cancel_compound_edit();
        }
        let session = crate::studio::CompoundEditSession::begin(&mut self.doc, id, snapshot)?;
        self.compound_edit = Some((id, session));
        self.observe_preview();
        Ok(())
    }

    /// Applies live preview values to the active host-managed compound edit session owned by `id`.
    pub fn update_compound_edit(
        &mut self,
        id: SessionId,
        values: &[f64],
        dirty_mask: u8,
    ) -> Result<bool> {
        self.reconcile_external_doc_edit()?;
        self.require_capabilities(id, EditCapabilities::KEY_EDIT)?;
        let Some((owner, _)) = self.compound_edit.as_ref() else {
            return Err(CoreError::EditRejected("no active compound edit"));
        };
        if *owner != id {
            return Err(CoreError::EditRejected(
                "compound edit owned by another pane",
            ));
        }
        let (_, session) = self
            .compound_edit
            .as_mut()
            .expect("validated active compound edit");
        let changed = session.update(&mut self.doc, values, dirty_mask)?;
        self.observe_preview();
        Ok(changed)
    }

    /// Commits (or freezes under [`crate::CommitPolicy::External`]) the active host-managed
    /// compound edit session owned by `id`, preserving exact [`crate::PreviewStamp`] validation
    /// and emitting a single Undo step.
    pub fn commit_compound_edit(
        &mut self,
        id: SessionId,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        self.ensure_available()?;
        self.reconcile_external_doc_edit()?;
        self.require_capabilities(id, EditCapabilities::KEY_EDIT)?;
        let Some((owner, _)) = self.compound_edit.as_ref() else {
            return Err(CoreError::EditRejected("no active compound edit"));
        };
        if *owner != id {
            return Err(CoreError::EditRejected(
                "compound edit owned by another pane",
            ));
        }
        let plan_result = {
            let (_, session) = self
                .compound_edit
                .as_mut()
                .expect("validated active compound edit");
            session.prepare_commit(&self.doc)
        };
        let plan = match plan_result {
            Ok(Some(plan)) => plan,
            Ok(None) => {
                let _ = self.cancel_compound_edit();
                return Ok(None);
            }
            Err(err) => {
                let _ = self.cancel_compound_edit();
                return Err(err);
            }
        };
        let active_compound_preview = self
            .compound_edit
            .as_ref()
            .and_then(|(_, session)| session.lease())
            .and_then(|lease| {
                self.doc
                    .active_preview_stamp()
                    .filter(|&(active, _)| active == lease)
                    .map(|(lease, preview_seq)| PreviewStamp { lease, preview_seq })
            });
        let stage_res = match plan {
            crate::studio::CompoundCommitPlan::Prepared(prepared) => {
                let preview = prepared.preview_stamp().or(active_compound_preview);
                self.stage_with_ownership(
                    Some(id),
                    Payload::Prepared(alloc::boxed::Box::new(prepared)),
                    CommitKind::Edited,
                    label,
                    EditCapabilities::KEY_EDIT,
                    None,
                    PendingPreviewOwnership::CompoundEdit { preview },
                )
            }
            crate::studio::CompoundCommitPlan::Delta(delta) => self.stage_with_ownership(
                Some(id),
                Payload::Delta(delta),
                CommitKind::Edited,
                label,
                EditCapabilities::KEY_EDIT,
                None,
                PendingPreviewOwnership::CompoundEdit {
                    preview: active_compound_preview,
                },
            ),
        };
        if let Err(err) = stage_res {
            let _ = self.cancel_compound_edit();
            return Err(err);
        }
        self.route_pending()
    }

    /// Cancels the active host-managed compound edit session and any frozen pending transaction
    /// bound to it, restoring Begin preview state.
    pub fn cancel_compound_edit(&mut self) -> Result<bool> {
        let Some((owner, session)) = self.compound_edit.take() else {
            return Ok(false);
        };
        let lease = session.lease();
        let was_frozen = session.is_frozen();
        let cancelled = session.cancel(&mut self.doc)?;
        self.observe_preview();
        self.clear_stale_frozen_pending(owner);
        if self.pending.as_ref().is_some_and(|tx| {
            tx.origin() == Some(owner)
                && ((lease.is_some() && tx.preview_stamp().map(|s| s.lease) == lease) || was_frozen)
        }) {
            self.pending = None;
        }
        Ok(cancelled || lease.is_none())
    }

    /// Submit a pre-validated [`crate::PreparedEdit`] (preserving any live `PreviewStamp`
    /// binding) through the host's configured `CommitPolicy` and `HistoryPolicy`.
    pub fn apply_prepared_from(
        &mut self,
        origin: Option<SessionId>,
        prepared: crate::PreparedEdit,
        kind: CommitKind,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        self.stage(
            origin,
            Payload::Prepared(alloc::boxed::Box::new(prepared)),
            kind,
            label,
            EditCapabilities::empty(),
            None,
        )?;
        self.route_pending()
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
        let Some(delta) = outcome.into_inner() else {
            return Ok(None);
        };
        let kind = if matches!(
            delta.forward_ops.as_slice(),
            [crate::transaction::EditOp::MoveTrack { .. }]
        ) {
            CommitKind::Reordered
        } else {
            CommitKind::Edited
        };
        self.stage(
            origin,
            Payload::Delta(delta),
            kind,
            label,
            EditCapabilities::empty(),
            coalesce,
        )?;
        self.route_pending()
    }

    pub fn break_history_coalescing(&mut self) {
        self.history.break_coalescing();
    }

    pub(in crate::workspace) fn require_capabilities(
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

    /// Applies Auto-Key changes at pane `id`'s current playhead according to its
    /// [`crate::AutoKeyMode`], respecting [`EditCapabilities::KEY_EDIT`], `CommitPolicy`, and
    /// `HistoryPolicy`.
    pub fn apply_auto_key(
        &mut self,
        id: SessionId,
        changes: &[crate::AutoKeyChange],
    ) -> Result<Option<ApplyReceipt>> {
        let (mode, tick) = {
            let (_, pane) = self.sync_pane(id)?;
            (
                pane.session.auto_key_mode,
                pane.session.playback().playhead().floor_tick(),
            )
        };
        if mode == crate::AutoKeyMode::Off || changes.is_empty() {
            return Ok(None);
        }
        self.require_capabilities(id, EditCapabilities::KEY_EDIT)?;
        let Some(delta) = crate::plan_auto_key(&self.doc, mode, tick, changes)? else {
            return Ok(None);
        };
        self.apply_outcome_from(Some(id), EditOutcome::Changed(delta), "Auto-key")
    }

    pub fn apply_key_field_edit(
        &mut self,
        id: SessionId,
        track: TrackId,
        key: crate::KeyId,
        edit: crate::KeyFieldEdit,
        coalesce: Option<CoalesceKey>,
    ) -> Result<Option<ApplyReceipt>> {
        self.require_capabilities(id, edit.required_capability())?;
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
        self.require_capabilities(id, edit.required_capability())?;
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
        self.require_capabilities(id, edit.required_capability())?;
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
        self.history_from(None, HistoryCommand::Undo)
    }
    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.history_from(None, HistoryCommand::Redo)
    }
    pub(in crate::workspace) fn history_from(
        &mut self,
        origin: Option<SessionId>,
        command: HistoryCommand,
    ) -> Result<Option<ApplyReceipt>> {
        self.stage_history(origin, command)?;
        self.route_pending()
    }
    pub(super) fn stage_history(
        &mut self,
        origin: Option<SessionId>,
        command: HistoryCommand,
    ) -> Result<()> {
        self.ensure_available()?;
        self.reconcile_external_doc_edit()?;
        if let Some(id) = origin {
            self.ensure_editable(id)?;
        }
        let current = self.history.current_position();
        let position = match command {
            HistoryCommand::Undo if self.can_undo() => current - 1,
            HistoryCommand::Redo if self.can_redo() => current + 1,
            _ => return Ok(()),
        };
        self.stage_jump(
            origin,
            self.history.jump_stamp().expect("bound history"),
            position,
        )
    }
    fn stage_jump(
        &mut self,
        origin: Option<SessionId>,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<()> {
        self.ensure_available()?;
        self.doc.validate_stamp(stamp.doc)?;
        self.reconcile_external_doc_edit()?;
        if Some(stamp) != self.history.jump_stamp() {
            return Err(CoreError::EditRejected("stale history positions"));
        }
        let current = self.history.current_position();
        if position == current {
            return Ok(());
        }
        let (cmd, kind, index) = if position < current {
            (HistoryCommand::Undo, CommitKind::Undo, position + 1)
        } else {
            (HistoryCommand::Redo, CommitKind::Redo, position)
        };
        let label = String::from(
            self.history
                .entry_at(index)
                .ok_or(CoreError::EditRejected("invalid history position"))?
                .label,
        );
        self.stage(
            origin,
            Payload::History(cmd, stamp, position),
            kind,
            &label,
            EditCapabilities::HISTORY,
            None,
        )
    }
    pub fn jump_history_stamped(
        &mut self,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.jump_from(None, stamp, position)
    }

    /// Jumps history on behalf of pane `id`, enforcing `EditCapabilities::HISTORY`.
    pub fn jump_history_stamped_from(
        &mut self,
        id: SessionId,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.jump_from(Some(id), stamp, position)
    }
    pub(in crate::workspace) fn jump_from(
        &mut self,
        origin: Option<SessionId>,
        stamp: HistoryJumpStamp,
        position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.stage_jump(origin, stamp, position)?;
        self.route_pending()
    }
    pub fn jump_history(
        &mut self,
        expected_stamp: DocumentStamp,
        target_position: usize,
    ) -> Result<Option<ApplyReceipt>> {
        self.doc.validate_stamp(expected_stamp)?;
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

    pub(in crate::workspace) fn insert_keys(
        &mut self,
        origin: Option<SessionId>,
        outcome: EditOutcome,
        label: &str,
    ) -> Result<Option<ApplyReceipt>> {
        let Some(delta) = outcome.into_inner() else {
            return Ok(None);
        };
        self.stage(
            origin,
            Payload::Delta(delta),
            CommitKind::Inserted,
            label,
            EditCapabilities::CLIPBOARD | EditCapabilities::KEY_EDIT,
            None,
        )?;
        self.route_pending()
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
        let outcome = crate::interaction::plan_paste_keys(&self.doc, keys, options)?;
        self.insert_keys(Some(id), outcome, "Paste keys")
    }
}
