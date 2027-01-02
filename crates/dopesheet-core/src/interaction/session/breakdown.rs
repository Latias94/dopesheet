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

    /// Begins a live multi-key curve sculpt gesture (`BreakdownSelection`, `BlendToNeighbor`,
    /// `PushPull`, `BlendToDefault`) backed by a local `PreviewWorkspace` curve lease.
    pub fn begin_curve_sculpt(
        &mut self,
        doc: &mut TimelineDoc,
        keys: &[(TrackId, super::KeyId)],
        mode: crate::CurveSculptMode,
    ) -> Result<LeaseId> {
        self.require_editable()?;
        self.sync_document(doc)?;
        if self.gesture.is_some() {
            return Err(CoreError::EditRejected(
                "session already has an active gesture",
            ));
        }
        let mut sorted_keys = keys.to_vec();
        sorted_keys.sort_unstable();
        sorted_keys.dedup();
        let mut tracks = alloc::vec::Vec::new();
        for &(track, key) in &sorted_keys {
            doc.ensure_track_editable(track)?;
            let curve = doc.curve_track(track)?;
            if curve.dense_index(key).is_none() {
                return Err(CoreError::InvalidHandle("key"));
            }
            if tracks.last() != Some(&track) {
                tracks.push(track);
            }
        }
        if tracks.is_empty() {
            return Err(CoreError::EditRejected("no curve keys to sculpt"));
        }
        let lease = doc.begin_lease(self.id, &tracks, self.key_collision_policy)?;
        let initial_factor = match mode {
            crate::CurveSculptMode::BreakdownSelection => 0.5,
            crate::CurveSculptMode::BlendToNeighbor | crate::CurveSculptMode::BlendToDefault => 0.0,
            crate::CurveSculptMode::PushPull => 1.0,
        };
        self.hovered = None;
        self.hover_time = None;
        self.gesture = Some(Gesture::CurveSculpt {
            lease,
            mode,
            factor: initial_factor,
            keys: sorted_keys,
            tracks,
            changed: false,
        });
        Ok(lease)
    }

    /// Updates the live curve sculpt lease from its Begin values at `factor`.
    pub fn update_curve_sculpt(&mut self, doc: &mut TimelineDoc, factor: f64) -> Result<bool> {
        self.check_document(doc)?;
        if !factor.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve sculpt factor"));
        }
        let Some(Gesture::CurveSculpt {
            lease,
            mode,
            factor: stored_factor,
            keys,
            tracks,
            changed,
        }) = &mut self.gesture
        else {
            return Err(CoreError::EditRejected("no active curve sculpt"));
        };
        let lease_id = *lease;
        let sculpt_mode = *mode;
        let mut per_track_updates = alloc::collections::BTreeMap::<
            TrackId,
            alloc::vec::Vec<(super::KeyId, crate::model::CurveKey)>,
        >::new();
        let mut track_key_ids = alloc::vec::Vec::new();
        let mut any_diff = false;
        for &track in tracks.iter() {
            let curve = doc.curve_track(track)?;
            track_key_ids.clear();
            track_key_ids.extend(
                keys.iter()
                    .filter_map(|&(t, id)| (t == track).then_some(id)),
            );
            let mut sculpted = alloc::vec::Vec::with_capacity(track_key_ids.len());
            super::super::ops::sculpt_curve_keys_into(
                curve,
                &track_key_ids,
                sculpt_mode,
                factor,
                &mut sculpted,
            )?;
            if sculpted
                .iter()
                .any(|&(id, next)| curve.key(id).is_some_and(|orig| orig != next))
            {
                any_diff = true;
            }
            per_track_updates.insert(track, sculpted);
        }
        let res = doc.update_lease_curves(lease_id, |track, key, _| {
            if let Some(updates) = per_track_updates.get(&track)
                && let Ok(pos) = updates.binary_search_by_key(&key.id, |&(id, _)| id)
            {
                return Ok(updates[pos].1);
            }
            Ok(key.begin)
        });
        match res {
            Ok(()) => {
                *stored_factor = factor;
                *changed = any_diff;
                self.refresh_cage(doc);
                Ok(any_diff)
            }
            Err(error) => self.breakdown_error(doc, error),
        }
    }

    /// Ends the curve sculpt lease and returns a commit proposal if keys changed.
    pub fn commit_curve_sculpt(&mut self, doc: &mut TimelineDoc) -> Result<Option<CommitProposal>> {
        self.check_document(doc)?;
        let Some(Gesture::CurveSculpt { lease, changed, .. }) = self.gesture else {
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

    /// Cancels an active curve sculpt gesture and releases its preview lease.
    pub fn cancel_curve_sculpt(&mut self, doc: &mut TimelineDoc) -> Result<bool> {
        self.check_document(doc)?;
        let Some(Gesture::CurveSculpt { lease, .. }) = self.gesture else {
            return Ok(false);
        };
        let cancelled = doc.cancel_lease(lease)?;
        self.gesture = None;
        self.clear_drag_overlays();
        self.refresh_cage(doc);
        Ok(cancelled)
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
