//! Document ownership, pane lifetime and publication ordering.

use super::{OutlinerCommand, TimelineEditor};
use crate::error::{CoreError, Result};
use crate::eval::EvalInterval;
use crate::id::{DocId, DocumentStamp, SessionId, TrackId};
use crate::interaction::{
    EditCapabilities, GestureKind, InputChanges, InteractionProfile, LeaseEvent, PointerButton,
    TimelineCommand, plan_toggle_track_flag,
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
    RowLayoutConfig, RowMetrics, TimelineViewSnapshot, TrackFilter, UpdatedLayers, ViewRevisions,
    Viewport2D, VisibleTrackRow, update_view_snapshot_with_changes,
};
use crate::{
    CaptureEffect, CommitKind, CommitSummary, HistoryCommand, HistoryJumpStamp, LayerRevisions,
    LeaseId, LinkGroupId, PaneLinkPolicy, PaneQuery, PendingAction, PendingPaneChanges,
    PublicationLog, ScrollAlignment, TickReal,
};
use alloc::{
    collections::{BTreeMap, VecDeque},
    string::String,
    vec::Vec,
};

const MISSING_PANE: CoreError = CoreError::InvalidHandle("timeline pane");

mod clocks;
pub use clocks::FrameOutcome;
mod transactions;
pub use transactions::{
    CommitDecision, CommitPolicy, HistoryPolicy, PendingTransaction, PublishedTransaction,
};
pub use view::SnapshotUpdate;
mod edit;
mod input;
mod links;
mod pane;
#[cfg(test)]
mod tests;
mod view;

use crate::CoalesceKey;
use crate::interaction::KeyClipboard;
use links::LinkState;
pub use pane::TimelinePaneView;
/// One publication chain with a shared clock and pane-local playback groups.
#[derive(Debug)]
pub struct MultiViewHost {
    doc: TimelineDoc,
    history: HistoryStack,
    history_policy: HistoryPolicy,
    commit_policy: CommitPolicy,
    expected_head: DocumentStamp,
    proposal_id: u64,
    pending: Option<PendingTransaction>,
    pending_undos: VecDeque<crate::TimelineUndoRecord>,
    clocks: BTreeMap<crate::ClockGroupId, clocks::GroupClock>,
    expected_preview: Option<(LeaseId, u64)>,
    compound_edit: Option<(SessionId, crate::studio::CompoundEditSession)>,
    clipboard: Option<KeyClipboard>,
    last_commit: Option<CommitSummary>,
    panes: BTreeMap<SessionId, TimelinePaneView>,
    pane_id_scratch: Vec<SessionId>,
    pushed_time_window_scratch: Vec<SessionId>,
    interval_scratch: Vec<crate::PanePlaybackInterval>,
    selection_scratch: crate::interaction::SelectionSet,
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
            expected_head: doc.stamp(),
            history_policy: HistoryPolicy::default(),
            commit_policy: CommitPolicy::default(),
            proposal_id: 0,
            pending: None,
            pending_undos: VecDeque::new(),
            clocks: BTreeMap::new(),
            doc,
            history,
            last_commit: None,
            expected_preview: None,
            compound_edit: None,
            clipboard: None,
            panes: BTreeMap::new(),
            pane_id_scratch: Vec::new(),
            pushed_time_window_scratch: Vec::new(),
            interval_scratch: Vec::new(),
            selection_scratch: crate::interaction::SelectionSet::default(),
            publications: PublicationLog::default(),
            link_rev: 0,
            playback: PlaybackController::default(),
        }
    }

    /// Clears all host-local transient approval, preview, compound-edit, commit-summary, and
    /// incremental publication state during document replacement.
    fn clear_transient_state(&mut self) {
        self.pending = None;
        self.expected_preview = None;
        self.compound_edit = None;
        self.last_commit = None;
        self.publications.clear();
    }

    /// Prepare every replacement session before switching documents. Only the old
    /// projection contents are dropped, so the next frame can reuse all allocations.
    pub fn reload_doc(&mut self, mut doc: TimelineDoc) -> Result<()> {
        prepare(&mut doc)?;
        Self::replace_sessions(&mut self.panes, &mut doc)?;
        self.reset_clocks();
        self.doc = doc;
        self.clear_transient_state();
        self.reset_history();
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

    pub fn last_commit(&self) -> Option<&CommitSummary> {
        self.last_commit.as_ref()
    }

    pub fn set_history_limits(&mut self, limits: crate::HistoryLimits) {
        self.history.set_limits(limits);
        if matches!(self.history_policy, HistoryPolicy::Internal(_)) {
            self.history_policy = HistoryPolicy::Internal(limits);
        }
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

    /// Creates a new pane using the default DCC interaction profile.
    pub fn create_pane(&mut self, viewport: Viewport2D) -> Result<SessionId> {
        self.create_pane_with_profile(viewport, InteractionProfile::default())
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
        session.set_interaction_profile(profile);
        session.follow_active_preview = true;
        session
            .playback_mut()
            .adopt_state_preserving_revisions(&self.playback);
        session.sync_document(&mut self.doc)?;
        self.panes.insert(
            id,
            TimelinePaneView {
                observed_clock: self.playback.revisions(),
                observed_local: session.playback().revisions(),
                session,
                snapshot: TimelineViewSnapshot::default(),
                consumed_publish_rev: self.doc.publish_rev(),
                clock: crate::ClockBinding::Shared,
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
        if self
            .pending
            .as_ref()
            .is_some_and(|tx| tx.origin() == Some(id))
        {
            let _ = self.reject_pending()?;
        }
        if self
            .compound_edit
            .as_ref()
            .is_some_and(|(owner, _)| *owner == id)
        {
            let _ = self.cancel_compound_edit()?;
        }
        self.cancel_gesture(id)?;

        self.set_clock_binding(id, crate::ClockBinding::Independent)?;
        self.panes.remove(&id);
        Ok(true)
    }

    fn instance_replaced(&self) -> bool {
        self.expected_head.instance_id != self.doc.instance_id()
    }

    fn observe_preview(&mut self) {
        self.expected_preview = self.doc.active_preview_stamp();
    }

    /// Discard untracked previews without disconnecting an otherwise current history.
    pub fn reconcile_external_doc_edit(&mut self) -> Result<()> {
        let disconnected = self.expected_head != self.doc.stamp();
        let preview_changed = self.expected_preview != self.doc.active_preview_stamp();
        if !disconnected && !preview_changed {
            return Ok(());
        }
        if preview_changed || self.instance_replaced() {
            self.compound_edit = None;
            prepare(&mut self.doc)?;
        } else if disconnected {
            self.compound_edit = None;
        }
        if self.instance_replaced() {
            Self::replace_sessions(&mut self.panes, &mut self.doc)?;
            self.reset_clocks();
        } else {
            let mut restored = Vec::new();
            for (&id, pane) in &mut self.panes {
                if preview_changed
                    && pane
                        .session
                        .cancel_for_publication(&mut self.doc)?
                        .selection_changed
                {
                    restored.push(id);
                }
                pane.session.sync_document(&mut self.doc)?;
                pane.clear_projection();
            }
            for id in restored {
                self.sync_known_fields(id, PaneLinkPolicy::SELECTION);
            }
        }
        self.observe_preview();
        if disconnected {
            self.last_commit = None;
            self.publications.clear();
            self.reset_history();
        }
        Ok(())
    }

    pub(super) fn sync_pane(
        &mut self,
        id: SessionId,
    ) -> Result<(&mut TimelineDoc, &mut TimelinePaneView)> {
        self.reconcile_external_doc_edit()?;
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.follow_clock(&self.playback, &self.clocks);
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

    pub(super) fn transport(
        &mut self,
        id: SessionId,
        command: impl FnOnce(&mut TimelineSession),
    ) -> Result<()> {
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.follow_clock(&self.playback, &self.clocks);
        let session = &mut pane.session;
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
}
