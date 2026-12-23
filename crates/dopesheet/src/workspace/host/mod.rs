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
use alloc::{collections::BTreeMap, string::String, vec::Vec};

const MISSING_PANE: CoreError = CoreError::InvalidHandle("timeline pane");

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
    expected_preview: Option<(LeaseId, u64)>,
    clipboard: Option<KeyClipboard>,
    last_commit: Option<CommitSummary>,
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
            last_commit: None,
            expected_preview: None,
            clipboard: None,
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
        self.expected_preview = None;
        self.last_commit = None;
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

    pub fn last_commit(&self) -> Option<&CommitSummary> {
        self.last_commit.as_ref()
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
        session.set_interaction_profile(profile);
        session.follow_active_preview = true;
        session.playback = self.playback;
        session.sync_document(&mut self.doc)?;
        self.panes.insert(
            id,
            TimelinePaneView {
                session,
                snapshot: TimelineViewSnapshot::default(),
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
        self.cancel_gesture(id)?;

        self.panes.remove(&id);
        Ok(true)
    }

    fn instance_replaced(&self) -> bool {
        self.history
            .current_head()
            .is_some_and(|head| head.instance_id != self.doc.instance_id())
    }

    fn observe_preview(&mut self) {
        self.expected_preview = self.doc.active_preview_stamp();
    }

    /// Discard untracked previews without disconnecting an otherwise current history.
    pub fn reconcile_external_doc_edit(&mut self) -> Result<()> {
        let disconnected = !self.history.is_current(&self.doc);
        let preview_changed = self.expected_preview != self.doc.active_preview_stamp();
        if !disconnected && !preview_changed {
            return Ok(());
        }
        if preview_changed || self.instance_replaced() {
            prepare(&mut self.doc)?;
        }
        if self.instance_replaced() {
            Self::replace_sessions(&mut self.panes, &mut self.doc)?;
            self.playback = PlaybackController::default();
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
            self.history.reset_to_document(&self.doc);
        }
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
}
