//! A host owns one outstanding approval. Edits retain their original representation
//! until publication, including sparse staged restores and structural split maps.
use super::{
    ApplyReceipt, CoalesceKey, CommitKind, CommitSummary, CoreError, EditCapabilities as Caps,
    EditDelta, GestureCancellation, HistoryCommand, HistoryJumpStamp, MISSING_PANE, MultiViewHost,
    PaneLinkPolicy, ReadView, Result, SessionId, String,
};
use crate::{
    EditPlan, HistoryLimits, PreparedEdit, PreviewStamp, PublicationStamp, TimelineUndoRecord,
    transaction::AppliedDelta,
};
use crate::{Tick, model::preview::KeyCollisionPolicy};
use alloc::boxed::Box;

/// Select automatic publication or one outstanding approval at a time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CommitPolicy {
    /// Publish eligible edits immediately during `dispatch_input` and command helpers.
    #[default]
    Immediate,
    /// Hold each edit in [`PendingTransaction`] until accepted or rejected by the host.
    External,
}

/// Store restores in the host stack or transfer them to the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryPolicy {
    /// Maintain an internal [`crate::HistoryStack`] bounded by [`HistoryLimits`].
    Internal(HistoryLimits),
    /// Transfer each sparse [`TimelineUndoRecord`] to the host's external Undo stack.
    External,
}
impl Default for HistoryPolicy {
    fn default() -> Self {
        Self::Internal(HistoryLimits::default())
    }
}

/// Host verdict returned from a synchronous gate such as
/// [`MultiViewHost::dispatch_input_with_gate`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitDecision {
    /// Atomically publish the staged transaction and broadcast incremental pane updates.
    Accept,
    /// Abort the transaction and roll back any active live preview across linked panes.
    Reject,
}

/// Result of a publication. An external inverse can be consumed exactly once.
#[derive(Debug)]
pub struct PublishedTransaction {
    pub receipt: ApplyReceipt,
    pub summary: CommitSummary,
    pub undo: Option<TimelineUndoRecord>,
}

#[derive(Debug)]
pub(super) enum Payload {
    Prepared(Box<PreparedEdit>),
    Plan(EditPlan),
    Delta(EditDelta),
    Paste {
        proposal_id: u64,
        delta: EditDelta,
        at_tick: Tick,
        collision_policy: KeyCollisionPolicy,
    },
    History(HistoryCommand, HistoryJumpStamp, usize),
}

/// Explicit ownership of live gesture or preview state bound to a [`PendingTransaction`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum PendingPreviewOwnership {
    #[default]
    None,
    /// Bound to a frozen session gesture token on `origin`, optionally tied to a live preview.
    FrozenGesture {
        token: u64,
        preview: Option<PreviewStamp>,
    },
    /// Bound to a frozen host-managed [`crate::studio::CompoundEditSession`] on `origin`.
    CompoundEdit { preview: Option<PreviewStamp> },
}

impl PendingPreviewOwnership {
    pub(super) const fn frozen_gesture_token(self) -> Option<u64> {
        match self {
            Self::FrozenGesture { token, .. } => Some(token),
            Self::None | Self::CompoundEdit { .. } => None,
        }
    }

    pub(super) const fn preview_stamp(self) -> Option<PreviewStamp> {
        match self {
            Self::FrozenGesture { preview, .. } | Self::CompoundEdit { preview } => preview,
            Self::None => None,
        }
    }
}

/// Read-only proposal bound to a publication and, for live edits, a preview sequence.
#[derive(Debug)]
pub struct PendingTransaction {
    origin: Option<SessionId>,
    base: PublicationStamp,
    kind: CommitKind,
    label: String,
    required: Caps,
    coalesce: Option<CoalesceKey>,
    ownership: PendingPreviewOwnership,
    payload: Payload,
}
impl PendingTransaction {
    pub fn origin(&self) -> Option<SessionId> {
        self.origin
    }
    pub fn base_stamp(&self) -> PublicationStamp {
        self.base
    }
    pub fn kind(&self) -> CommitKind {
        self.kind
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn required_capabilities(&self) -> Caps {
        self.required
    }
    pub fn coalesce(&self) -> Option<CoalesceKey> {
        self.coalesce
    }
    pub fn delta(&self) -> Option<&EditDelta> {
        match &self.payload {
            Payload::Prepared(e) => Some(e.delta()),
            Payload::Plan(p) => Some(&p.delta),
            Payload::Delta(d) | Payload::Paste { delta: d, .. } => Some(d),
            Payload::History(..) => None,
        }
    }
    pub fn edit_plan(&self) -> Option<&EditPlan> {
        if let Payload::Plan(p) = &self.payload {
            Some(p)
        } else {
            None
        }
    }
    pub fn history_command(&self) -> Option<HistoryCommand> {
        if let Payload::History(c, ..) = self.payload {
            Some(c)
        } else {
            None
        }
    }
    pub fn preview_stamp(&self) -> Option<PreviewStamp> {
        if let Payload::Prepared(e) = &self.payload {
            e.preview_stamp().or_else(|| self.ownership.preview_stamp())
        } else {
            self.ownership.preview_stamp()
        }
    }
    pub(super) fn frozen_gesture_token(&self) -> Option<u64> {
        self.ownership.frozen_gesture_token()
    }
    pub(super) fn matches_paste(
        &self,
        id: SessionId,
        proposal_id: u64,
        tick: Tick,
        policy: KeyCollisionPolicy,
    ) -> bool {
        self.origin == Some(id)
            && matches!(
                self.payload,
                Payload::Paste { proposal_id: frozen, at_tick, collision_policy, .. }
                    if frozen == proposal_id && at_tick == tick && collision_policy == policy
            )
    }
    fn validate(&self, host: &MultiViewHost) -> Result<()> {
        self.base.validate(host.doc.publication_stamp())?;
        if let Some(stamp) = self.preview_stamp()
            && host.doc.active_preview_stamp() != Some((stamp.lease, stamp.preview_seq))
        {
            return Err(CoreError::EditRejected("stale preview"));
        }
        if let Some(id) = self.origin {
            host.require_capabilities(id, self.required)?;
            let owns_compound_lease = |lease| {
                host.compound_edit
                    .as_ref()
                    .is_some_and(|(owner, session)| *owner == id && session.lease() == Some(lease))
            };
            if let Some(stamp) = self.preview_stamp()
                && host.panes[&id].session.read_view() != ReadView::Preview(stamp.lease)
                && !owns_compound_lease(stamp.lease)
            {
                return Err(CoreError::EditRejected("stale preview"));
            }
            match self.ownership {
                PendingPreviewOwnership::FrozenGesture { token, .. } => {
                    if !host.panes[&id].session.is_awaiting_commit()
                        || host.panes[&id].session.active_gesture_token() != token
                    {
                        return Err(CoreError::EditRejected("stale frozen gesture"));
                    }
                }
                PendingPreviewOwnership::CompoundEdit { .. } => {
                    let valid = host
                        .compound_edit
                        .as_ref()
                        .is_some_and(|(owner, session)| *owner == id && session.is_frozen());
                    if !valid {
                        return Err(CoreError::EditRejected("stale compound edit"));
                    }
                }
                PendingPreviewOwnership::None => {}
            }
        }
        if let Some(plan) = self.edit_plan() {
            host.doc.validate_stamp(plan.stamp)?;
        }
        if let Some(delta) = self.delta() {
            host.doc.validate_stamp(delta.stamp)?;
        }
        if let Payload::History(_, stamp, _) = self.payload
            && host.history.jump_stamp() != Some(stamp)
        {
            return Err(CoreError::EditRejected("stale history positions"));
        }
        Ok(())
    }
}

impl MultiViewHost {
    pub const fn commit_policy(&self) -> CommitPolicy {
        self.commit_policy
    }
    pub fn set_commit_policy(&mut self, policy: CommitPolicy) {
        self.commit_policy = policy;
    }
    pub const fn history_policy(&self) -> HistoryPolicy {
        self.history_policy
    }
    /// Start a new internal chain at this head or detach it and release its storage.
    /// Use `set_history_limits` to adjust a live chain without resetting it.
    pub fn set_history_policy(&mut self, policy: HistoryPolicy) {
        self.history_policy = policy;
        self.bind_history();
    }
    fn bind_history(&mut self) {
        self.pending_undos.clear();
        match self.history_policy {
            HistoryPolicy::Internal(limits) => {
                self.history.reset_to_document(&self.doc);
                self.history.set_limits(limits);
            }
            HistoryPolicy::External => self.history.clear_and_release(),
        }
    }
    pub(super) fn reset_history(&mut self) {
        self.expected_head = self.doc.stamp();
        self.pending_undos.clear();
        self.bind_history();
    }
    /// Number of FIFO inverse records queued by immediate receipt-only publications under
    /// [`HistoryPolicy::External`].
    pub fn pending_undo_count(&self) -> usize {
        self.pending_undos.len()
    }
    /// Pop the oldest queued inverse record in chronological (FIFO) publication order.
    /// Direct publication APIs (`accept_pending`, `dispatch_input_with_gate`, `replay_undo`,
    /// `apply_external_delta`) return their inverse inside [`PublishedTransaction`] directly.
    pub fn take_undo_record(&mut self) -> Option<TimelineUndoRecord> {
        self.pending_undos.pop_front()
    }
    /// Drain all queued inverse records in chronological (FIFO) publication order while
    /// retaining queue capacity for zero-allocation steady-state frames.
    pub fn drain_undo_records(
        &mut self,
    ) -> alloc::collections::vec_deque::Drain<'_, TimelineUndoRecord> {
        self.pending_undos.drain(..)
    }
    pub fn pending_transaction(&self) -> Option<&PendingTransaction> {
        self.pending.as_ref()
    }
    pub(super) fn ensure_available(&self) -> Result<()> {
        if self.pending.is_some() {
            return Err(CoreError::EditRejected("transaction awaiting approval"));
        }
        Ok(())
    }
    // Core exposes the authorization predicate. Recover its minimal mask without
    // duplicating op-specific rules for mixed key, tangent and structural edits.
    fn delta_capabilities(&self, delta: &EditDelta) -> Caps {
        let mut required = Caps::empty();
        let mut remaining = Caps::full().bits();
        while remaining != 0 {
            let flag = 1 << remaining.trailing_zeros();
            remaining &= !flag;
            let without = Caps::from_bits(Caps::full().bits() ^ flag).expect("known capability");
            if !without.allows_delta(&self.doc, delta) {
                required |= Caps::from_bits(flag).expect("known capability");
            }
        }
        required
    }
    pub(super) fn stage(
        &mut self,
        origin: Option<SessionId>,
        payload: Payload,
        kind: CommitKind,
        label: &str,
        required: Caps,
        coalesce: Option<CoalesceKey>,
    ) -> Result<()> {
        self.stage_with_ownership(
            origin,
            payload,
            kind,
            label,
            required,
            coalesce,
            PendingPreviewOwnership::None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_with_ownership(
        &mut self,
        origin: Option<SessionId>,
        payload: Payload,
        kind: CommitKind,
        label: &str,
        required: Caps,
        coalesce: Option<CoalesceKey>,
        ownership: PendingPreviewOwnership,
    ) -> Result<()> {
        self.ensure_available()?;
        self.reconcile_external_doc_edit()?;
        let mut tx = PendingTransaction {
            origin,
            base: self.doc.publication_stamp(),
            kind,
            label: label.into(),
            required,
            coalesce,
            ownership,
            payload,
        };
        if let Some(delta) = tx.delta()
            && !required.allows_delta(&self.doc, delta)
        {
            tx.required |= self.delta_capabilities(delta);
        }
        tx.validate(self)?;
        if tx.delta().is_none_or(|delta| !delta.forward_ops.is_empty()) {
            self.pending = Some(tx);
        }
        Ok(())
    }
    pub(super) fn clear_stale_frozen_pending(&mut self, id: SessionId) {
        let stale = self.pending.as_ref().is_some_and(|tx| {
            if tx.origin != Some(id) {
                return false;
            }
            let preview_stale = tx.preview_stamp().is_some_and(|stamp| {
                self.doc.active_preview_stamp() != Some((stamp.lease, stamp.preview_seq))
            });
            match tx.ownership {
                PendingPreviewOwnership::FrozenGesture { token, .. } => {
                    preview_stale
                        || self.panes.get(&id).is_none_or(|pane| {
                            !pane.session.is_awaiting_commit()
                                || pane.session.active_gesture_token() != token
                        })
                }
                PendingPreviewOwnership::CompoundEdit { .. } => {
                    preview_stale
                        || self
                            .compound_edit
                            .as_ref()
                            .is_none_or(|(owner, session)| *owner != id || !session.is_frozen())
                }
                PendingPreviewOwnership::None => preview_stale,
            }
        });
        if stale {
            self.pending = None;
        }
    }
    pub(super) fn route_pending(&mut self) -> Result<Option<ApplyReceipt>> {
        if self.commit_policy == CommitPolicy::External {
            return Ok(None);
        }
        let Some(tx) = self.accept_pending()? else {
            return Ok(None);
        };
        if let Some(undo) = tx.undo {
            self.pending_undos.push_back(undo);
        }
        Ok(Some(tx.receipt))
    }
    /// Drop only the gesture that owns this proposal. A subsequent lease can
    /// belong to the same pane, so a session ID alone is insufficient.
    pub fn reject_pending(&mut self) -> Result<GestureCancellation> {
        let Some(tx) = self.pending.take() else {
            return Ok(GestureCancellation::default());
        };
        if self.compound_edit.as_ref().is_some_and(|(owner, session)| {
            Self::matches_compound_edit(
                *owner,
                session,
                tx.origin,
                tx.ownership,
                tx.preview_stamp().map(|stamp| stamp.lease),
            )
        }) && let Some((_, session)) = self.compound_edit.take()
        {
            let _ = session.cancel(&mut self.doc);
            self.observe_preview();
        }
        if let Some(id) = tx.origin
            && let Some(pane) = self.panes.get_mut(&id)
            && self.doc.instance_id() == tx.base.document.instance_id
        {
            let owns_lease = tx
                .preview_stamp()
                .is_some_and(|stamp| pane.session.read_view() == ReadView::Preview(stamp.lease));
            let owns_frozen = tx.frozen_gesture_token().is_some_and(|token| {
                pane.session.is_awaiting_commit() && pane.session.active_gesture_token() == token
            });
            if owns_lease || owns_frozen {
                let cancelled = pane.session.cancel_gesture(&mut self.doc)?;
                self.observe_preview();
                if cancelled.selection_changed {
                    self.sync_known_fields(id, PaneLinkPolicy::SELECTION);
                }
                return Ok(cancelled);
            }
        }
        Ok(GestureCancellation::default())
    }
    /// Validation failures leave the transaction available for inspection or rejection.
    pub fn accept_pending(&mut self) -> Result<Option<PublishedTransaction>> {
        let Some(tx) = &self.pending else {
            return Ok(None);
        };
        tx.validate(self)?;
        let tx = self
            .pending
            .as_mut()
            .expect("validated pending transaction");
        let prepared = match &mut tx.payload {
            Payload::Prepared(_) => None,
            Payload::Delta(delta)
            | Payload::Paste { delta, .. }
            | Payload::Plan(EditPlan { delta, .. }) => {
                Some(PreparedEdit::prepare_pending(&self.doc, delta)?)
            }
            Payload::History(_, stamp, position) => {
                let mut receipts =
                    self.history
                        .jump_to_stamped(&mut self.doc, *stamp, *position)?;
                let tx = self.pending.take().expect("published history");
                self.broadcast(None, &receipts)?;
                return Ok(receipts
                    .pop()
                    .map(|receipt| self.history_publication(tx.kind, tx.label, receipt, None)));
            }
        };
        // Both paths have validated the exact publication and preflighted capacity.
        let PendingTransaction {
            origin,
            kind,
            label,
            coalesce,
            ownership,
            payload,
            ..
        } = self.pending.take().expect("staged transaction");
        let is_prepared = matches!(payload, Payload::Prepared(_));
        let edit = match (prepared, payload) {
            (Some(outcome), _) => {
                if let Some(edit) = outcome.into_inner() {
                    edit
                } else {
                    self.cleanup_no_change_pending(origin, ownership, None)?;
                    return Ok(None);
                }
            }
            (None, Payload::Prepared(edit)) => *edit,
            _ => unreachable!("prepared payload"),
        };
        let preview_lease = edit.preview_stamp().map(|stamp| stamp.lease);
        let mut cancelled_preview = false;
        if !is_prepared {
            if let Some(stamp) = ownership.preview_stamp() {
                let _ = self.doc.cancel_lease(stamp.lease);
                cancelled_preview = true;
            }
            if self.compound_edit.as_ref().is_some_and(|(owner, session)| {
                Self::matches_compound_edit(*owner, session, origin, ownership, preview_lease)
            }) && let Some((_, session)) = self.compound_edit.take()
            {
                let _ = session.cancel(&mut self.doc);
                cancelled_preview = true;
            }
        }
        let applied = match self.doc.publish_prepared(edit) {
            Ok(applied) => applied,
            Err(err) => {
                if cancelled_preview {
                    self.observe_preview();
                }
                return Err(err);
            }
        };
        if let Some(edit) = applied.into_inner() {
            self.compound_edit = None;
            self.publish_applied(origin, edit, kind, &label, coalesce)
                .map(Some)
        } else {
            self.cleanup_no_change_pending(origin, ownership, preview_lease)?;
            Ok(None)
        }
    }
    fn matches_compound_edit(
        owner: SessionId,
        session: &crate::studio::CompoundEditSession,
        origin: Option<SessionId>,
        ownership: PendingPreviewOwnership,
        preview_lease: Option<crate::LeaseId>,
    ) -> bool {
        (matches!(ownership, PendingPreviewOwnership::CompoundEdit { .. }) && origin == Some(owner))
            || ownership
                .preview_stamp()
                .is_some_and(|stamp| session.lease() == Some(stamp.lease))
            || preview_lease.is_some_and(|lease| session.lease() == Some(lease))
    }
    fn cleanup_no_change_pending(
        &mut self,
        origin: Option<SessionId>,
        ownership: PendingPreviewOwnership,
        preview_lease: Option<crate::LeaseId>,
    ) -> Result<()> {
        if self.compound_edit.as_ref().is_some_and(|(owner, session)| {
            Self::matches_compound_edit(*owner, session, origin, ownership, preview_lease)
        }) && let Some((_, session)) = self.compound_edit.take()
        {
            let _ = session.cancel(&mut self.doc);
        }
        if let Some(id) = origin
            && let Some(pane) = self.panes.get_mut(&id)
            && pane.session.is_awaiting_commit()
            && ownership
                .frozen_gesture_token()
                .is_none_or(|token| pane.session.active_gesture_token() == token)
        {
            let cancelled = pane.session.cancel_gesture(&mut self.doc)?;
            if cancelled.selection_changed {
                self.sync_known_fields(id, PaneLinkPolicy::SELECTION);
            }
        }
        if let Some(stamp) = ownership.preview_stamp() {
            let _ = self.doc.cancel_lease(stamp.lease);
        }
        if let Some(lease) = preview_lease {
            let _ = self.doc.cancel_lease(lease);
        }
        self.observe_preview();
        Ok(())
    }
    fn publish_applied(
        &mut self,
        origin: Option<SessionId>,
        edit: AppliedDelta,
        kind: CommitKind,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<PublishedTransaction> {
        let summary = CommitSummary::from_delta(kind, label, edit.delta(), &edit.receipt);
        let (receipt, undo) = match self.history_policy {
            HistoryPolicy::External => {
                let (receipt, record) = edit.into_undo_record(kind, label);
                (receipt, Some(record))
            }
            HistoryPolicy::Internal(_) => {
                let receipt = edit.receipt.clone();
                self.history.record_coalesced(edit, label, coalesce)?;
                (receipt, None)
            }
        };
        self.broadcast(origin, core::slice::from_ref(&receipt))?;
        self.last_commit = Some(summary.clone());
        Ok(PublishedTransaction {
            receipt,
            summary,
            undo,
        })
    }
    fn history_publication(
        &mut self,
        kind: CommitKind,
        label: String,
        receipt: ApplyReceipt,
        undo: Option<TimelineUndoRecord>,
    ) -> PublishedTransaction {
        let summary = CommitSummary::from_history(kind, label, &receipt);
        self.last_commit = Some(summary.clone());
        PublishedTransaction {
            receipt,
            summary,
            undo,
        }
    }
    /// Publish an already approved host edit, bypassing the input approval policy.
    pub fn apply_external_delta(
        &mut self,
        origin: Option<SessionId>,
        delta: &EditDelta,
        kind: CommitKind,
        label: &str,
    ) -> Result<Option<PublishedTransaction>> {
        self.doc.validate_stamp(delta.stamp)?;
        if let Some(id) = origin {
            let session = self.pane(id).ok_or(MISSING_PANE)?.session();
            if !session.edit_capabilities().allows_delta(&self.doc, delta) {
                return Err(CoreError::EditRejected("missing edit capability"));
            }
        }
        self.reconcile_external_doc_edit()?;
        let applied = super::apply_delta(&mut self.doc, delta)?;
        applied
            .into_inner()
            .map(|edit| self.publish_applied(origin, edit, kind, label, None))
            .transpose()
    }
    /// Swap a sparse restore for the next inverse, retaining all peer projection caches.
    pub fn replay_undo(&mut self, record: TimelineUndoRecord) -> Result<PublishedTransaction> {
        self.try_replay_undo(record).map_err(|(error, _)| error)
    }
    pub fn check_replay_undo(&self, record: &TimelineUndoRecord) -> Result<()> {
        record.check_replay(&self.doc)
    }
    #[allow(clippy::result_large_err)]
    pub fn try_replay_undo(
        &mut self,
        record: TimelineUndoRecord,
    ) -> core::result::Result<PublishedTransaction, (CoreError, TimelineUndoRecord)> {
        if let Err(error) = self
            .check_replay_undo(&record)
            .and_then(|()| self.reconcile_external_doc_edit())
        {
            return Err((error, record));
        }
        let kind = if record.is_redo() {
            CommitKind::Redo
        } else {
            CommitKind::Undo
        };
        // Core validates the logical restore head, including after undoing a later record.
        let (receipt, inverse) = record.try_replay(&mut self.doc)?;
        if matches!(self.history_policy, HistoryPolicy::Internal(_)) {
            self.history.reset_to_document(&self.doc);
        }
        // After replay the inverse is the only record valid at the new head.
        if let Err(error) = self.broadcast(None, core::slice::from_ref(&receipt)) {
            return Err((error, inverse));
        }
        Ok(self.history_publication(kind, inverse.label().into(), receipt, Some(inverse)))
    }
}
