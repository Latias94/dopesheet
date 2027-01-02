use super::{
    CommitProposal, CoreError, Gesture, LeaseId, Result, TangentMode, Tick, TimelineDoc,
    TimelineSession, TrackId,
};

impl TimelineSession {
    /// Begins an explicit slider gesture, capturing the surrounding keys at `at_tick`.
    /// Call [`Self::update_breakdown_scrub`] to produce the first preview.
    pub fn begin_breakdown_scrub(
        &mut self,
        doc: &mut TimelineDoc,
        tracks: &[TrackId],
        at_tick: Tick,
        tangent_mode: Option<TangentMode>,
    ) -> Result<LeaseId> {
        self.require_editable()?;
        if tangent_mode.is_some() && !self.capabilities.contains(super::Caps::TANGENT_EDIT) {
            return Err(CoreError::EditRejected("missing tangent capability"));
        }
        self.sync_document(doc)?;
        if self.gesture.is_some() {
            return Err(CoreError::EditRejected(
                "session already has an active gesture",
            ));
        }
        for &track in tracks {
            doc.ensure_track_editable(track)?;
        }
        let lease = doc.begin_breakdown_lease(self.id, tracks, at_tick, tangent_mode)?;
        self.hovered = None;
        self.hover_time = None;
        self.gesture = Some(Gesture::Breakdown {
            lease,
            changed: false,
            factor: 0.5,
        });
        Ok(lease)
    }

    /// Updates the scrub from its Begin values. Returns whether the preview differs from
    /// the committed curves. Values outside the slider's endpoints overshoot the blend.
    pub fn update_breakdown_scrub(&mut self, doc: &mut TimelineDoc, factor: f64) -> Result<bool> {
        self.check_document(doc)?;
        let Some(Gesture::Breakdown {
            lease,
            changed,
            factor: stored_factor,
        }) = &mut self.gesture
        else {
            return Err(CoreError::EditRejected("no active breakdown scrub"));
        };
        match doc.update_lease_breakdown(*lease, factor) {
            Ok(next) => {
                *changed = next;
                *stored_factor = factor;
                self.refresh_cage(doc);
                Ok(next)
            }
            Err(error) => self.breakdown_error(doc, error),
        }
    }

    /// Ends the scrub and returns a proposal for the host to publish in one transaction.
    /// An unchanged scrub returns `None`. [`Self::commit_and_apply_uncontrolled`] also
    /// supports scrubs when the session should publish directly into a history stack.
    pub fn commit_breakdown_scrub(
        &mut self,
        doc: &mut TimelineDoc,
    ) -> Result<Option<CommitProposal>> {
        self.check_document(doc)?;
        let Some(Gesture::Breakdown { lease, changed, .. }) = self.gesture else {
            return Ok(None);
        };
        let proposal = match finish_breakdown(doc, lease, changed) {
            Ok(proposal) => proposal,
            Err(error) => return self.breakdown_error(doc, error),
        };
        self.gesture = None;
        self.clear_drag_overlays();
        self.refresh_cage(doc);
        Ok(proposal)
    }

    /// Cancels an explicit scrub and releases its preview keys. Returns whether the lease
    /// was still active when cancelled.
    pub fn cancel_breakdown_scrub(&mut self, doc: &mut TimelineDoc) -> Result<bool> {
        self.check_document(doc)?;
        let Some(Gesture::Breakdown { lease, .. }) = self.gesture else {
            return Ok(false);
        };
        let cancelled = doc.cancel_lease(lease)?;
        self.gesture = None;
        self.clear_drag_overlays();
        self.refresh_cage(doc);
        Ok(cancelled)
    }

    fn breakdown_error<T>(&mut self, doc: &mut TimelineDoc, error: CoreError) -> Result<T> {
        if matches!(error, CoreError::InvalidLease { .. }) {
            self.sync_document(doc)?;
        }
        Err(error)
    }
}
pub(super) fn finish_breakdown(
    doc: &mut TimelineDoc,
    lease: LeaseId,
    changed: bool,
) -> Result<Option<CommitProposal>> {
    if changed {
        doc.commit_lease(lease).map(Some)
    } else {
        doc.cancel_lease(lease)?;
        Ok(None)
    }
}
