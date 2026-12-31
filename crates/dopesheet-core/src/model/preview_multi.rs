//! Non-scalar mirrors share a lease, change scope and publication barrier with local curves.
use super::{
    Box, CoreError, CurveKey, EditDelta, EditOp, KeyCollisionPolicy, KeyId, LeaseId,
    LocalEditIntent, PreviewChangeScope, PreviewKey, PreviewStamp, PreviewTrackDamage,
    PreviewWorkspace, ReadView, Result, SessionId, Tick, TimeDamage, TimelineDoc, TrackId,
    TrackKind, Vec, scale_curve_key, scale_offset,
};
use crate::interaction::ops::{KeyTrack, QuatKey, append_timed_projection, quat_key};
use crate::model::{DiscreteTrack, Marker, MarkerTrack, QuatTrack, arena::KeyIndex};
use crate::{MarkerId, PayloadId, TickRange};

#[path = "preview_markers.rs"]
mod markers;
use markers::PreviewMarkerTrack;
#[cfg(feature = "nle")]
#[path = "preview_placements.rs"]
mod placements;

#[derive(Debug, Clone, Copy)]
pub struct TimedPreviewKey<K> {
    pub id: KeyId,
    pub begin_order: usize,
    pub begin: K,
    pub current: K,
}

#[derive(Debug)]
pub struct TimedPreviewTrack<K, T> {
    track: TrackId,
    keys: Vec<TimedPreviewKey<K>>,
    selected: Vec<usize>,
    staged: Vec<K>,
    order: Vec<usize>,
    gesture_times: Vec<Tick>,
    gesture_ids: Vec<KeyId>,
    replaced: Vec<(KeyId, KeyId)>,
    projected: T,
}

// Only the column layout differs between the two non-scalar key types.
trait Projection<K> {
    fn tick(key: K) -> Tick;
    fn index(&mut self) -> &mut KeyIndex;
    fn clear_columns(&mut self);
    fn push_columns(&mut self, key: K);
}
impl Projection<QuatKey> for QuatTrack {
    fn tick(key: QuatKey) -> Tick {
        key.tick
    }
    fn index(&mut self) -> &mut KeyIndex {
        &mut self.keys
    }
    fn clear_columns(&mut self) {
        self.times.clear();
        self.quats.clear();
        self.interps.clear();
        self.in_tangents.clear();
        self.out_tangents.clear();
    }
    fn push_columns(&mut self, key: QuatKey) {
        self.times.push(key.tick);
        self.quats.push(key.quat);
        self.interps.push(key.interp);
        // Captured tracks without derivative storage cannot acquire Hermite spans by retiming.
        if self.in_tangents.capacity() != 0 {
            self.in_tangents.push(key.in_tangent);
            self.out_tangents.push(key.out_tangent);
        }
    }
}
impl Projection<(Tick, PayloadId)> for DiscreteTrack {
    fn tick(key: (Tick, PayloadId)) -> Tick {
        key.0
    }
    fn index(&mut self) -> &mut KeyIndex {
        &mut self.keys
    }
    fn clear_columns(&mut self) {
        self.times.clear();
        self.payloads.clear();
    }
    fn push_columns(&mut self, (tick, payload): (Tick, PayloadId)) {
        self.times.push(tick);
        self.payloads.push(payload);
    }
}

pub type PreviewQuatTrack = TimedPreviewTrack<QuatKey, QuatTrack>;
pub type PreviewDiscreteTrack = TimedPreviewTrack<(Tick, PayloadId), DiscreteTrack>;

impl<K: Copy, T> TimedPreviewTrack<K, T> {
    pub fn gesture_keys(&self) -> &[TimedPreviewKey<K>] {
        &self.keys
    }
    pub(crate) fn gesture_layout(&self) -> (&[Tick], &[KeyId]) {
        (&self.gesture_times, &self.gesture_ids)
    }
    pub fn projected(&self) -> &T {
        &self.projected
    }

    fn capture(
        track: TrackId,
        ids: &[KeyId],
        index: &KeyIndex,
        mut at: impl FnMut(usize) -> K,
        mut projected: T,
    ) -> Result<Self>
    where
        T: Projection<K>,
    {
        projected.index().reserve_preview_collisions();
        let mut selected = ids
            .iter()
            .map(|&id| index.require(id))
            .collect::<Result<Vec<_>>>()?;
        selected.sort_unstable();
        if selected.is_empty() || selected.windows(2).any(|w| w[0] == w[1]) {
            return Err(CoreError::EditRejected("empty or duplicate selected keys"));
        }
        let n = index.dense_to_key.len();
        let keys: Vec<_> = index
            .dense_to_key
            .iter()
            .enumerate()
            .map(|(begin_order, &id)| {
                let begin = at(begin_order);
                TimedPreviewKey {
                    id,
                    begin_order,
                    begin,
                    current: begin,
                }
            })
            .collect();
        Ok(Self {
            track,
            selected,
            projected,
            staged: Vec::with_capacity(n),
            order: Vec::with_capacity(n),
            gesture_times: (0..n).map(|i| T::tick(keys[i].begin)).collect(),
            gesture_ids: index.dense_to_key.clone(),
            keys,
            replaced: Vec::with_capacity(n),
        })
    }

    fn stage(
        &mut self,
        policy: KeyCollisionPolicy,
        mut edit: impl FnMut(TrackId, TimedPreviewKey<K>, K) -> Result<K>,
    ) -> Result<()>
    where
        T: Projection<K>,
    {
        self.staged.clear();
        self.staged.extend(self.keys.iter().map(|k| k.begin));
        // The old right boundary owns the new terminal mode when time is reflected.
        let mut previous = self.keys[*self.selected.last().expect("nonempty selection")].begin;
        for &i in &self.selected {
            let key = self.keys[i];
            self.staged[i] = edit(self.track, key, previous)?;
            previous = key.begin;
        }
        self.order.clear();
        self.order.extend(0..self.keys.len());
        self.order
            .sort_unstable_by_key(|&i| (T::tick(self.staged[i]), i));
        if policy == KeyCollisionPolicy::Reject
            && self
                .order
                .windows(2)
                .any(|w| T::tick(self.staged[w[0]]) == T::tick(self.staged[w[1]]))
        {
            return Err(CoreError::CoincidentPreviewKeys);
        }
        Ok(())
    }

    fn publish(&mut self, policy: KeyCollisionPolicy)
    where
        T: Projection<K>,
    {
        let index = self.projected.index();
        index.restore_preview_collisions(&self.replaced);
        index.dense_to_key.clear();
        self.projected.clear_columns();
        self.replaced.clear();
        for (key, &current) in self.keys.iter_mut().zip(&self.staged) {
            key.current = current;
        }
        for (slot, &i) in self.order.iter().enumerate() {
            self.gesture_times[slot] = T::tick(self.staged[i]);
            self.gesture_ids[slot] = self.keys[i].id;
        }
        for group in self
            .order
            .chunk_by(|&a, &b| T::tick(self.staged[a]) == T::tick(self.staged[b]))
        {
            let winner = super::collision_winner(group, policy, |i| {
                T::tick(self.staged[i]) == T::tick(self.keys[i].begin)
            });
            let id = self.keys[winner].id;
            self.projected.index().dense_to_key.push(id);
            self.projected.push_columns(self.staged[winner]);
            self.replaced.extend(
                group
                    .iter()
                    .filter(|&&i| i != winner)
                    .map(|&i| (self.keys[i].id, id)),
            );
        }
        self.projected.index().project_survivors(&self.replaced);
    }
}

#[derive(Debug, Default)]
pub(super) struct MultiPreview {
    quats: Vec<PreviewQuatTrack>,
    discretes: Vec<PreviewDiscreteTrack>,
    markers: Vec<PreviewMarkerTrack>,
    #[cfg(feature = "nle")]
    clips: Vec<placements::PreviewClipTrack>,
    reflow: bool,
}

impl MultiPreview {
    fn mark(&self, scope: &mut PreviewChangeScope, seq: u64) {
        scope.stamp.preview_seq = seq;
        scope
            .dirty_tracks
            .extend(self.track_ids().map(|track| PreviewTrackDamage {
                track,
                track_preview_rev: seq,
                before: TimeDamage::WholeTrack,
                after: TimeDamage::WholeTrack,
                full_projection: true,
            }));
    }
    pub(super) fn track_ids(&self) -> impl Iterator<Item = TrackId> + '_ {
        let tracks = self
            .quats
            .iter()
            .map(|p| p.track)
            .chain(self.discretes.iter().map(|p| p.track))
            .chain(self.markers.iter().map(|p| p.track));
        #[cfg(feature = "nle")]
        let tracks = tracks.chain(self.clips.iter().map(|p| p.track));
        tracks
    }
    pub(super) fn append_delta(&self, doc: &TimelineDoc, delta: &mut EditDelta) -> Result<()> {
        if self.reflow {
            return Err(CoreError::EditRejected(
                "commit clip reflow through its NLE plan",
            ));
        }
        for q in &self.quats {
            append_timed_projection(doc, delta, q.track, KeyTrack::Quat(&q.projected))?;
            delta
                .selection
                .replaced_keys
                .extend(q.replaced.iter().map(|&(a, b)| (q.track, a, b)));
        }
        for d in &self.discretes {
            append_timed_projection(doc, delta, d.track, KeyTrack::Discrete(&d.projected))?;
            delta
                .selection
                .replaced_keys
                .extend(d.replaced.iter().map(|&(a, b)| (d.track, a, b)));
        }
        for m in &self.markers {
            m.append_delta(doc, delta)?;
        }
        Ok(())
    }
}

impl PreviewWorkspace {
    pub fn quat(&self, track: TrackId) -> Option<&PreviewQuatTrack> {
        self.multi()?.quats.iter().find(|p| p.track == track)
    }
    pub fn discrete(&self, track: TrackId) -> Option<&PreviewDiscreteTrack> {
        self.multi()?.discretes.iter().find(|p| p.track == track)
    }
}

impl TimelineDoc {
    fn attach_multi(
        &mut self,
        owner: SessionId,
        curves: &[(TrackId, Vec<KeyId>)],
        intent: LocalEditIntent,
        multi: MultiPreview,
        bytes: usize,
    ) -> Result<LeaseId> {
        let limits = self.preview.limits;
        let available = limits.max_mirror_bytes;
        if bytes > available {
            return Err(CoreError::CapacityExceeded {
                required: bytes,
                available,
            });
        }
        // Account for the other mirrors when selecting or evicting cached scalar tracks.
        let lease = if curves.is_empty() {
            let seq = self.next_preview_seq()?;
            let lease = LeaseId {
                instance_id: self.instance_id(),
                doc_id: self.doc_id,
                owner,
                lease_seq: seq,
                base_head: self.history_head,
            };
            self.preview.limits.max_mirror_bytes -= bytes;
            self.preview.select_mirrors(&[], 0);
            self.preview.limits = limits;
            self.preview.active = Some(super::ActivePreview {
                multi: None,
                lease,
                tracks: 0,
                policy: intent.collision_policy,
            });
            self.preview_seq = seq;
            self.preview.scope = Some(PreviewChangeScope {
                stamp: PreviewStamp {
                    lease,
                    preview_seq: self.preview_seq,
                },
                dirty_tracks: Vec::new(),
            });
            lease
        } else {
            self.preview.limits.max_mirror_bytes -= bytes;
            let result = self.begin_local_lease(owner, curves, intent);
            self.preview.limits = limits;
            result?
        };
        let scope = self.preview.scope.as_mut().expect("local scope");
        scope
            .dirty_tracks
            .reserve(curves.len() + multi.track_ids().count());
        self.preview.active.as_mut().expect("new lease").multi = Some(Box::new(multi));
        Ok(lease)
    }

    /// Capture typed selections atomically. The explicit collision policy applies to every track.
    pub fn begin_multi_key_lease(
        &mut self,
        owner: SessionId,
        curves: &[(TrackId, Vec<KeyId>)],
        quats: &[(TrackId, Vec<KeyId>)],
        discretes: &[(TrackId, Vec<KeyId>)],
        policy: KeyCollisionPolicy,
        mut intent: LocalEditIntent,
    ) -> Result<LeaseId> {
        intent.collision_policy = policy;
        if quats.is_empty() && discretes.is_empty() {
            return self.begin_local_lease(owner, curves, intent);
        }
        if self.preview.active.is_some() {
            return Err(CoreError::LeaseAlreadyActive);
        }
        if policy == KeyCollisionPolicy::DualValuedKnot {
            return Err(CoreError::EditRejected(
                "dual-valued knots require scalar curves",
            ));
        }
        let mut multi = MultiPreview::default();
        let mut seen = super::BTreeSet::new();
        let mut bytes = 0usize;
        for (track, ids) in quats.iter().chain(discretes) {
            if !seen.insert(*track) {
                return Err(CoreError::EditRejected("duplicate preview track"));
            }
            self.ensure_track_editable(*track)?;
            let (index, per_key) = match self.require_track(*track)?.kind() {
                TrackKind::Quat(q) => (&q.keys, 576usize),
                TrackKind::Discrete(d) => (&d.keys, 192),
                _ => return Err(CoreError::TrackKindMismatch { track: *track }),
            };
            if ids.len() > index.dense_to_key.len() {
                return Err(CoreError::EditRejected("too many selected keys"));
            }
            bytes = bytes
                .saturating_add(1024)
                .saturating_add(index.key_slots.slot_count().saturating_mul(64))
                .saturating_add(index.dense_to_key.len().saturating_mul(per_key));
        }
        let available = self.preview.limits.max_mirror_bytes;
        if bytes > available {
            return Err(CoreError::CapacityExceeded {
                required: bytes,
                available,
            });
        }
        for (track, ids) in quats {
            let q = self.resolve_quat_track(*track, ReadView::Committed)?;
            multi.quats.push(TimedPreviewTrack::capture(
                *track,
                ids,
                &q.keys,
                |i| quat_key(q, i),
                q.clone(),
            )?);
        }
        for (track, ids) in discretes {
            let d = self.resolve_discrete_track(*track, ReadView::Committed)?;
            multi.discretes.push(TimedPreviewTrack::capture(
                *track,
                ids,
                &d.keys,
                |i| (d.times[i], d.payloads[i]),
                d.clone(),
            )?);
        }
        self.attach_multi(owner, curves, intent, multi, bytes)
    }

    /// Transform selected scalar keys and retime selected rotation and discrete keys from Begin.
    pub fn update_multi_key_lease(
        &mut self,
        lease: LeaseId,
        mut curve: impl FnMut(TrackId, PreviewKey) -> Result<CurveKey>,
        time: impl FnMut(TrackId, KeyId, Tick) -> Result<Tick>,
    ) -> Result<()> {
        self.update_timed(lease, None, |t, k, _| curve(t, k), time)
    }

    pub fn scale_multi_key_lease(
        &mut self,
        lease: LeaseId,
        pivot: Tick,
        factor: f64,
    ) -> Result<()> {
        if !factor.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("gesture scale"));
        }
        self.update_timed(
            lease,
            Some(factor),
            |_, k, p| scale_curve_key(k.begin, p, pivot, factor),
            |_, _, tick| {
                let t = scale_offset(i128::from(pivot.0), tick.diff_i128(pivot), factor)?;
                Ok(Tick(
                    i64::try_from(t).map_err(|_| CoreError::ArithmeticOverflow)?,
                ))
            },
        )
    }

    fn update_timed(
        &mut self,
        lease: LeaseId,
        scale: Option<f64>,
        curve: impl FnMut(TrackId, PreviewKey, Option<CurveKey>) -> Result<CurveKey>,
        mut time: impl FnMut(TrackId, KeyId, Tick) -> Result<Tick>,
    ) -> Result<()> {
        self.validate_lease(lease)?;
        let policy = self
            .preview
            .active
            .as_ref()
            .expect("validated lease")
            .policy;
        let reverse = scale.is_some_and(|f| f < 0.0);
        if let Some(m) = &mut self.preview.active.as_mut().expect("validated lease").multi {
            if m.reflow || !m.markers.is_empty() {
                return Err(CoreError::EditRejected("expected timed keys"));
            }
            for q in &mut m.quats {
                q.stage(policy, |track, k, previous| {
                    let mut next = k.begin;
                    next.tick = time(track, k.id, next.tick)?;
                    if reverse {
                        next.reflect(previous);
                    }
                    if let Some(factor) = scale.filter(|f| f.abs() > 0.0) {
                        // Incoming derivatives belong to the preceding segment,
                        // even when this key's outgoing mode is not Hermite.
                        for derivative in next.in_tangent.iter_mut().chain(&mut next.out_tangent) {
                            *derivative /= factor.abs();
                            if !derivative.is_finite() {
                                return Err(CoreError::NonFiniteOrOutOfDomain(
                                    "quaternion derivative",
                                ));
                            }
                        }
                    }
                    Ok(next)
                })?;
            }
            for d in &mut m.discretes {
                d.stage(policy, |track, k, _| {
                    Ok((time(track, k.id, k.begin.0)?, k.begin.1))
                })?;
            }
        }
        // The scalar path performs the last fallible stage. Everything below is infallible.
        self.update_local(lease, reverse, curve)?;
        if let Some(m) = &mut self.preview.active.as_mut().expect("validated lease").multi {
            for q in &mut m.quats {
                q.publish(policy);
            }
            for d in &mut m.discretes {
                d.publish(policy);
            }
            m.mark(
                self.preview.scope.as_mut().expect("local scope"),
                self.preview_seq,
            );
        }
        Ok(())
    }
}
