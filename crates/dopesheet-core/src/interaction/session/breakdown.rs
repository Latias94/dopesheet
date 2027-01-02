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
        if self.gesture.is_present() {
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
        self.gesture_token = super::state::token();
        self.gesture.set_active(Gesture::Breakdown {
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
        if self.gesture.is_frozen() {
            return Err(CoreError::EditRejected("gesture awaiting commit"));
        }
        let Some(Gesture::Breakdown {
            lease,
            changed,
            factor: stored_factor,
        }) = self.gesture.as_mut_active()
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
        let Some(&Gesture::Breakdown { lease, changed, .. }) = self.gesture.as_ref() else {
            return Ok(None);
        };
        let proposal = match finish_breakdown(doc, lease, changed) {
            Ok(proposal) => proposal,
            Err(error) => return self.breakdown_error(doc, error),
        };
        self.end_gesture(None);
        self.refresh_cage(doc);
        Ok(proposal)
    }

    /// Cancels an explicit scrub and releases its preview keys. Returns whether the lease
    /// was still active when cancelled.
    pub fn cancel_breakdown_scrub(&mut self, doc: &mut TimelineDoc) -> Result<bool> {
        self.check_document(doc)?;
        let Some(&Gesture::Breakdown { lease, .. }) = self.gesture.as_ref() else {
            return Ok(false);
        };
        let cancelled = doc.cancel_lease(lease)?;
        self.end_gesture(None);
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
        if !self.capabilities.contains(super::Caps::KEY_EDIT) {
            return Err(CoreError::EditRejected("read-only session"));
        }
        self.sync_document(doc)?;
        if self.gesture.is_present() {
            return Err(CoreError::EditRejected(
                "session already has an active gesture",
            ));
        }
        let mut sorted_keys = keys.to_vec();
        sorted_keys.sort_unstable();
        sorted_keys.dedup();
        let mut curves: alloc::vec::Vec<(TrackId, alloc::vec::Vec<super::KeyId>)> =
            alloc::vec::Vec::new();
        let mut tracks = alloc::vec::Vec::new();
        let mut max_per_track = 0usize;
        let mut total_keys = 0usize;
        for group in sorted_keys.chunk_by(|a, b| a.0 == b.0) {
            let track = group[0].0;
            doc.ensure_track_editable(track)?;
            let curve = doc.curve_track(track)?;
            let mut dense_pairs = alloc::vec::Vec::with_capacity(group.len());
            for &(_, key) in group {
                let dense = curve
                    .dense_index(key)
                    .ok_or(CoreError::InvalidHandle("key"))?;
                dense_pairs.push((dense, key));
            }
            dense_pairs.sort_unstable_by_key(|&(dense, _)| dense);
            let track_ids: alloc::vec::Vec<super::KeyId> =
                dense_pairs.into_iter().map(|(_, id)| id).collect();
            max_per_track = max_per_track.max(track_ids.len());
            total_keys += track_ids.len();
            tracks.push(track);
            curves.push((track, track_ids));
        }
        if curves.is_empty() {
            return Err(CoreError::EditRejected("no curve keys to sculpt"));
        }
        let lease = doc.begin_multi_key_lease(
            self.id,
            &curves,
            &[],
            &[],
            self.key_collision_policy,
            crate::model::preview::LocalEditIntent {
                collision_policy: self.key_collision_policy,
                recalculate_tangents: true,
            },
        )?;
        let mut ordered_keys = alloc::vec::Vec::with_capacity(total_keys);
        for (track, ids) in &curves {
            for &id in ids {
                ordered_keys.push((*track, id));
            }
        }
        let initial_factor = match mode {
            crate::CurveSculptMode::BreakdownSelection => 0.5,
            crate::CurveSculptMode::BlendToNeighbor | crate::CurveSculptMode::BlendToDefault => 0.0,
            crate::CurveSculptMode::PushPull => 1.0,
        };
        self.hovered = None;
        self.hover_time = None;
        self.gesture_token = super::state::token();
        self.gesture.set_active(Gesture::CurveSculpt {
            lease,
            mode,
            factor: initial_factor,
            last_applied_factor: None,
            keys: ordered_keys,
            tracks,
            updates: alloc::vec::Vec::with_capacity(total_keys),
            track_updates: alloc::vec::Vec::with_capacity(max_per_track),
            track_key_ids: alloc::vec::Vec::with_capacity(max_per_track),
            changed: false,
        });
        Ok(lease)
    }

    /// Updates the live curve sculpt lease from its Begin values at `factor`.
    pub fn update_curve_sculpt(&mut self, doc: &mut TimelineDoc, factor: f64) -> Result<bool> {
        self.check_document(doc)?;
        if self.gesture.is_frozen() {
            return Err(CoreError::EditRejected("gesture awaiting commit"));
        }
        if !self.capabilities.contains(super::Caps::KEY_EDIT) {
            return Err(CoreError::EditRejected("read-only session"));
        }
        if !factor.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve sculpt factor"));
        }
        let Some(Gesture::CurveSculpt {
            lease,
            mode,
            factor: stored_factor,
            last_applied_factor,
            keys,
            tracks,
            updates,
            track_updates,
            track_key_ids,
            changed,
        }) = self.gesture.as_mut_active()
        else {
            return Err(CoreError::EditRejected("no active curve sculpt"));
        };
        let lease_id = *lease;
        let sculpt_mode = *mode;
        let any_diff = compute_curve_sculpt_updates(
            doc,
            tracks,
            keys,
            sculpt_mode,
            factor,
            updates,
            track_updates,
            track_key_ids,
        )?;
        let res = doc.update_local_lease(lease_id, |track, key| {
            if let Ok(pos) = updates.binary_search_by_key(&(track, key.id), |&(t, id, _)| (t, id)) {
                return Ok(updates[pos].2);
            }
            Ok(key.begin)
        });
        if let Err(error) = res {
            return self.breakdown_error(doc, error);
        }
        let mut warp_ok = true;
        for &track in tracks.iter() {
            if !super::super::curve_gesture::validate_preview_warp_track(doc, lease_id, track)? {
                warp_ok = false;
                break;
            }
        }
        if !warp_ok {
            if let Some(prev_factor) = *last_applied_factor {
                let _ = compute_curve_sculpt_updates(
                    doc,
                    tracks,
                    keys,
                    sculpt_mode,
                    prev_factor,
                    updates,
                    track_updates,
                    track_key_ids,
                );
                let _ = doc.update_local_lease(lease_id, |track, key| {
                    if let Ok(pos) =
                        updates.binary_search_by_key(&(track, key.id), |&(t, id, _)| (t, id))
                    {
                        return Ok(updates[pos].2);
                    }
                    Ok(key.begin)
                });
            } else {
                let _ = doc.update_local_lease(lease_id, |_, key| Ok(key.begin));
            }
            let prev_changed = *changed;
            self.refresh_cage(doc);
            return Ok(prev_changed);
        }
        *stored_factor = factor;
        *last_applied_factor = Some(factor);
        *changed = any_diff;
        self.refresh_cage(doc);
        Ok(any_diff)
    }

    /// Prepares a validated edit from an active curve sculpt lease without consuming
    /// the lease (for `CommitPolicy::External` host approval).
    pub fn prepare_curve_sculpt_commit(
        &self,
        doc: &TimelineDoc,
    ) -> Result<Option<crate::transaction::PreparedEdit>> {
        self.check_document(doc)?;
        let Some(&Gesture::CurveSculpt { lease, changed, .. }) = self.gesture.as_ref() else {
            return Ok(None);
        };
        if !self.capabilities.contains(super::Caps::KEY_EDIT) {
            return Err(CoreError::EditRejected("read-only session"));
        }
        if !changed {
            return Ok(None);
        }
        let edit = doc.prepare_lease(lease)?.into_inner();
        if let Some(ref prepared) = edit
            && !self.capabilities.allows_delta(doc, prepared.delta())
        {
            return Err(CoreError::EditRejected("read-only session"));
        }
        Ok(edit)
    }

    /// Ends the curve sculpt lease and returns a commit proposal if keys changed.
    pub fn commit_curve_sculpt(&mut self, doc: &mut TimelineDoc) -> Result<Option<CommitProposal>> {
        self.check_document(doc)?;
        let Some(&Gesture::CurveSculpt { lease, changed, .. }) = self.gesture.as_ref() else {
            return Ok(None);
        };
        let proposal = match finish_breakdown(doc, lease, changed) {
            Ok(proposal) => proposal,
            Err(error) => return self.breakdown_error(doc, error),
        };
        self.end_gesture(None);
        self.refresh_cage(doc);
        Ok(proposal)
    }

    /// Cancels an active curve sculpt gesture and releases its preview lease.
    pub fn cancel_curve_sculpt(&mut self, doc: &mut TimelineDoc) -> Result<bool> {
        self.check_document(doc)?;
        let Some(&Gesture::CurveSculpt { lease, .. }) = self.gesture.as_ref() else {
            return Ok(false);
        };
        let cancelled = doc.cancel_lease(lease)?;
        self.end_gesture(None);
        self.refresh_cage(doc);
        Ok(cancelled)
    }

    /// Begins a live keyframe `TimeExtend` gesture across all visible editable `Curve`, `Quat`,
    /// and `Discrete` tracks, capturing keys strictly on `side` of `pivot`.
    /// Returns `Ok(false)` when no editable keys lie on the requested side of `pivot`.
    pub fn begin_time_extend(
        &mut self,
        doc: &mut TimelineDoc,
        side: super::TimeExtendSide,
        pivot: Tick,
    ) -> Result<bool> {
        self.require_editable()?;
        self.sync_document(doc)?;
        if self.gesture.is_present() {
            return Err(CoreError::EditRejected(
                "session already has an active gesture",
            ));
        }
        let mut curves: alloc::vec::Vec<(TrackId, alloc::vec::Vec<super::KeyId>)> =
            alloc::vec::Vec::new();
        let mut quats: alloc::vec::Vec<(TrackId, alloc::vec::Vec<super::KeyId>)> =
            alloc::vec::Vec::new();
        let mut discretes: alloc::vec::Vec<(TrackId, alloc::vec::Vec<super::KeyId>)> =
            alloc::vec::Vec::new();
        let mut curve_tracks = alloc::vec::Vec::new();
        let mut min_overflow = i128::from(i64::MIN);
        let mut max_overflow = i128::from(i64::MAX);
        let mut min_order = i128::from(i64::MIN);
        let mut max_order = i128::from(i64::MAX);
        let mut tighten_bounds = |times: &[Tick]| match side {
            super::TimeExtendSide::Right => {
                let split = times.partition_point(|&t| t <= pivot);
                if split < times.len() {
                    let first_moving = i128::from(times[split].0);
                    let last_moving = i128::from(times[times.len() - 1].0);
                    min_overflow = min_overflow.max(i128::from(i64::MIN) - first_moving);
                    max_overflow = max_overflow.min(i128::from(i64::MAX) - last_moving);
                    if split > 0 {
                        let last_fixed = i128::from(times[split - 1].0);
                        min_order = min_order.max(last_fixed + 1 - first_moving);
                    }
                }
            }
            super::TimeExtendSide::Left => {
                let split = times.partition_point(|&t| t < pivot);
                if split > 0 {
                    let first_moving = i128::from(times[0].0);
                    let last_moving = i128::from(times[split - 1].0);
                    min_overflow = min_overflow.max(i128::from(i64::MIN) - first_moving);
                    max_overflow = max_overflow.min(i128::from(i64::MAX) - last_moving);
                    if split < times.len() {
                        let first_fixed = i128::from(times[split].0);
                        max_order = max_order.min(first_fixed - 1 - last_moving);
                    }
                }
            }
        };
        let in_side = |tick: Tick| match side {
            super::TimeExtendSide::Left => tick < pivot,
            super::TimeExtendSide::Right => tick > pivot,
        };
        for (track, entry) in self.geometry(doc).rows() {
            if !super::editable(doc, track) {
                continue;
            }
            match entry.kind() {
                crate::model::TrackKind::Curve(c) => {
                    let ids: alloc::vec::Vec<_> = c
                        .times()
                        .iter()
                        .zip(c.dense_to_key())
                        .filter_map(|(&t, &id)| in_side(t).then_some(id))
                        .collect();
                    if !ids.is_empty() {
                        tighten_bounds(c.times());
                        curve_tracks.push(track);
                        curves.push((track, ids));
                    }
                }
                crate::model::TrackKind::Quat(q) => {
                    let ids: alloc::vec::Vec<_> = q
                        .times()
                        .iter()
                        .zip(q.dense_to_key())
                        .filter_map(|(&t, &id)| in_side(t).then_some(id))
                        .collect();
                    if !ids.is_empty() {
                        tighten_bounds(q.times());
                        quats.push((track, ids));
                    }
                }
                crate::model::TrackKind::Discrete(d) => {
                    let ids: alloc::vec::Vec<_> = d
                        .times()
                        .iter()
                        .zip(d.dense_to_key())
                        .filter_map(|(&t, &id)| in_side(t).then_some(id))
                        .collect();
                    if !ids.is_empty() {
                        tighten_bounds(d.times());
                        discretes.push((track, ids));
                    }
                }
                _ => {}
            }
        }
        if curves.is_empty() && quats.is_empty() && discretes.is_empty() {
            return Ok(false);
        }
        let clamp_i64 = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        let lease = doc.begin_multi_key_lease(
            self.id,
            &curves,
            &quats,
            &discretes,
            self.key_collision_policy,
            crate::model::preview::LocalEditIntent::default(),
        )?;
        self.hovered = None;
        self.hover_time = None;
        self.gesture_token = super::state::token();
        self.gesture
            .set_active(Gesture::TimeExtend(super::TimeExtendGesture {
                lease,
                side,
                pivot,
                min_overflow_delta: clamp_i64(min_overflow),
                max_overflow_delta: clamp_i64(max_overflow),
                min_order_delta: clamp_i64(min_order),
                max_order_delta: clamp_i64(max_order),
                delta_ticks: 0,
                changed: false,
                curve_tracks,
            }));
        Ok(true)
    }

    /// Updates an active `TimeExtend` gesture live at `0 B` heap allocation across Curve, Quat,
    /// and Discrete tracks from their Begin timestamps.
    pub fn update_time_extend(&mut self, doc: &mut TimelineDoc, delta_ticks: i64) -> Result<bool> {
        self.check_document(doc)?;
        if self.gesture.is_frozen() {
            return Err(CoreError::EditRejected("gesture awaiting commit"));
        }
        self.require_editable()?;
        let (lease, min_overflow, max_overflow, min_order, max_order, prev_delta, prev_changed) = {
            let Some(Gesture::TimeExtend(drag)) = self.gesture.as_ref() else {
                return Err(CoreError::EditRejected("no active time extend"));
            };
            (
                drag.lease,
                drag.min_overflow_delta,
                drag.max_overflow_delta,
                drag.min_order_delta,
                drag.max_order_delta,
                drag.delta_ticks,
                drag.changed,
            )
        };
        // Validate lease before the no-op fast path so externally invalidated leases are never masked.
        if let Err(error) = doc.validate_lease(lease) {
            return self.breakdown_error(doc, error);
        }
        if delta_ticks < min_overflow || delta_ticks > max_overflow {
            return Err(CoreError::ArithmeticOverflow);
        }
        if delta_ticks < min_order || delta_ticks > max_order {
            return Err(CoreError::EditRejected(
                "authoring edit contains coincident keys",
            ));
        }
        if prev_delta == delta_ticks {
            return Ok(prev_changed);
        }
        let Some(Gesture::TimeExtend(drag)) = self.gesture.as_mut_active() else {
            return Err(CoreError::EditRejected("no active time extend"));
        };
        let offset = Tick(delta_ticks);
        let res = doc.update_multi_key_lease(
            lease,
            |_, key| {
                let mut next = key.begin;
                next.tick = next
                    .tick
                    .checked_add(offset)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                Ok(next)
            },
            |_, _, tick| {
                tick.checked_add(offset)
                    .ok_or(CoreError::ArithmeticOverflow)
            },
        );
        if let Err(error) = res {
            return self.breakdown_error(doc, error);
        }
        let mut warp_ok = true;
        for &track in &drag.curve_tracks {
            if !super::super::curve_gesture::validate_preview_warp_track(doc, lease, track)? {
                warp_ok = false;
                break;
            }
        }
        if !warp_ok {
            let rollback = Tick(prev_delta);
            let _ = doc.update_multi_key_lease(
                lease,
                |_, key| {
                    let mut next = key.begin;
                    next.tick = next
                        .tick
                        .checked_add(rollback)
                        .ok_or(CoreError::ArithmeticOverflow)?;
                    Ok(next)
                },
                |_, _, tick| {
                    tick.checked_add(rollback)
                        .ok_or(CoreError::ArithmeticOverflow)
                },
            );
            let prev_changed = drag.changed;
            self.refresh_cage(doc);
            return Ok(prev_changed);
        }
        drag.delta_ticks = delta_ticks;
        drag.changed = delta_ticks != 0;
        let changed = drag.changed;
        self.refresh_cage(doc);
        Ok(changed)
    }

    /// Prepares a validated atomic `PreparedEdit` from an active or frozen `TimeExtend` gesture
    /// without consuming the preview lease (for `CommitPolicy::External` host approval).
    pub fn prepare_time_extend(
        &self,
        doc: &TimelineDoc,
    ) -> Result<Option<crate::transaction::PreparedEdit>> {
        self.check_document(doc)?;
        let Some(Gesture::TimeExtend(drag)) = self.gesture.as_ref() else {
            return Ok(None);
        };
        self.require_editable()?;
        if !drag.changed {
            return Ok(None);
        }
        let edit = doc.prepare_lease(drag.lease)?.into_inner();
        if let Some(ref prepared) = edit
            && !self.capabilities.allows_delta(doc, prepared.delta())
        {
            return Err(CoreError::EditRejected("read-only session"));
        }
        Ok(edit)
    }

    /// Ends an active or frozen `TimeExtend` gesture and returns its `CommitProposal` if changed.
    pub fn commit_time_extend(&mut self, doc: &mut TimelineDoc) -> Result<Option<CommitProposal>> {
        self.check_document(doc)?;
        let Some(Gesture::TimeExtend(drag)) = self.gesture.as_ref() else {
            return Ok(None);
        };
        let (lease, changed) = (drag.lease, drag.changed);
        let proposal = match finish_breakdown(doc, lease, changed) {
            Ok(proposal) => proposal,
            Err(error) => return self.breakdown_error(doc, error),
        };
        self.end_gesture(None);
        self.refresh_cage(doc);
        Ok(proposal)
    }

    /// Cancels an active or frozen `TimeExtend` gesture and releases its preview lease.
    pub fn cancel_time_extend(&mut self, doc: &mut TimelineDoc) -> Result<bool> {
        self.check_document(doc)?;
        let Some(Gesture::TimeExtend(drag)) = self.gesture.as_ref() else {
            return Ok(false);
        };
        let lease = drag.lease;
        let cancelled = doc.cancel_lease(lease)?;
        self.end_gesture(None);
        self.refresh_cage(doc);
        Ok(cancelled)
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_curve_sculpt_updates(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    keys: &[(TrackId, super::KeyId)],
    mode: crate::CurveSculptMode,
    factor: f64,
    updates: &mut alloc::vec::Vec<(TrackId, super::KeyId, crate::model::CurveKey)>,
    track_updates: &mut alloc::vec::Vec<(super::KeyId, crate::model::CurveKey)>,
    track_key_ids: &mut alloc::vec::Vec<super::KeyId>,
) -> Result<bool> {
    updates.clear();
    let mut any_diff = false;
    for &track in tracks {
        let curve = doc.curve_track(track)?;
        track_key_ids.clear();
        let start = keys.partition_point(|&(t, _)| t < track);
        let end = keys.partition_point(|&(t, _)| t <= track);
        track_key_ids.extend(keys[start..end].iter().map(|&(_, id)| id));
        super::super::ops::sculpt_curve_keys_into(
            curve,
            track_key_ids,
            mode,
            factor,
            track_updates,
        )?;
        for &(id, next) in track_updates.iter() {
            if curve.key(id).is_some_and(|orig| orig != next) {
                any_diff = true;
            }
            updates.push((track, id, next));
        }
    }
    updates.sort_unstable_by_key(|&(t, id, _)| (t, id));
    Ok(any_diff)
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
