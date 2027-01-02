use super::{
    CaptureEffect, EvalInterval, LayerRevisions, LinkGroupId, LinkState, PaneLinkPolicy, Result,
    RowMetrics, SessionId, TimelineDoc, TimelineSession, TimelineViewSnapshot, VisibleTrackRow,
};

/// Independent interaction state and reusable projection owned by a host.
#[derive(Debug)]
pub struct TimelinePaneView {
    pub(super) session: TimelineSession,
    pub(super) snapshot: TimelineViewSnapshot,
    pub(super) consumed_publish_rev: u64,
    pub(super) observed_clock: crate::TransportRevisions,
    pub(super) observed_local: crate::TransportRevisions,
    pub(super) clock: crate::ClockBinding,
    pub(super) links: Option<(LinkGroupId, PaneLinkPolicy)>,
    pub(super) last_link: Option<(SessionId, u64)>,
    pub(super) link_state: LinkState,
    pub(super) last_interval: Option<EvalInterval>,
}

impl TimelinePaneView {
    /// The outliner uses the snapshot's row layer in every view mode.
    pub fn header_rows(&self) -> &[VisibleTrackRow] {
        &self.snapshot.visible_rows
    }
    pub fn header_row_metrics(&self) -> RowMetrics {
        self.snapshot.row_metrics
    }
    pub const fn header_rows_revision(&self) -> u64 {
        self.snapshot.layer_revisions.rows
    }
    pub const fn layer_revisions(&self) -> LayerRevisions {
        self.snapshot.layer_revisions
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

    /// Drain a release queued by a publication or an early document sync.
    pub fn take_pending_capture_release(&mut self) -> CaptureEffect {
        self.session.take_pending_capture_release()
    }

    pub const fn snapshot(&self) -> &TimelineViewSnapshot {
        &self.snapshot
    }

    /// Traversal of this pane's source in the most recent host step, including full laps.
    pub fn playback_interval(&self) -> Option<EvalInterval> {
        self.last_interval
    }

    pub(super) fn clear_projection(&mut self) {
        self.snapshot.clear();
    }
    pub(super) fn fresh_session(
        &self,
        doc: &mut TimelineDoc,
        id: SessionId,
    ) -> Result<TimelineSession> {
        let old = &self.session;
        let mut viewport = old.viewport;
        viewport.ruler_mode = viewport.ruler_mode.resolve_for_timebase(doc.timebase());
        viewport.secondary_ruler_mode = viewport
            .secondary_ruler_mode
            .map(|mode| mode.resolve_for_timebase(doc.timebase()));
        viewport.validate_for_projection()?;
        let mut new = TimelineSession::new(id, viewport);
        *new.playback_mut() = *old.playback();
        new.playback_mut().reset_for_reload();
        new.apply_preferences(doc, old.preferences())?;
        new.sync_document(doc)?;
        new.reconcile_viewport(doc)?;
        Ok(new)
    }
}
