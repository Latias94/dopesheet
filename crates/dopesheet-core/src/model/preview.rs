//! Document-owned leases and allocation-free projection of warmed scalar gestures.

use alloc::{collections::BTreeSet, vec::Vec};

use crate::curve::{EasingDir, Interpolation, KeyTangent, SpanValueBounds};
use crate::error::{CoreError, Result};
use crate::id::{DocId, HistoryHeadId, KeyId, LeaseId, SessionId, TrackId};
use crate::time::{Tick, TickReal};

use super::{
    CurveKey, CurveSamples, CurveTrack, PreValues, TimelineDoc, TrackKind,
    envelope::CurveEnvelopeTree, scale::scale_offset,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReadView {
    #[default]
    Committed,
    Preview(LeaseId),
    ActivePreview,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KeyCollisionPolicy {
    /// Prefer a moved key over the key originally at the destination. Later keys break ties.
    #[default]
    OverwriteExisting,
    /// Prefer the key originally at the destination. Otherwise use the earliest Begin key.
    KeepExisting,
    Reject,
    /// Preserve the earliest incoming value and handle, and the latest outgoing/exact key.
    DualValuedKnot,
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewKey {
    pub id: KeyId,
    pub begin_order: usize,
    pub begin: CurveKey,
    pub current: CurveKey,
}

/// One curve's full gesture buffer and its eval projection, with reusable sort and staging storage.
#[derive(Debug, Default)]
pub struct PreviewCurveTrack {
    track: Option<TrackId>,
    default_value: f64,
    keys: Vec<PreviewKey>,
    staged: Vec<CurveKey>,
    order: Vec<usize>,
    projected: ProjectedCurveTrack,
}

/// Collapsed, strictly increasing scalar samples with right-continuous exact values.
#[derive(Debug, Default)]
pub struct ProjectedCurveTrack {
    times: Vec<Tick>,
    values: Vec<f64>,
    tangents: Vec<KeyTangent>,
    dense_to_key: Vec<KeyId>,
    pre_values: Vec<(KeyId, f64)>,
    survivor_map: Vec<(KeyId, KeyId)>,
    envelope: CurveEnvelopeTree,
}

impl ProjectedCurveTrack {
    pub fn samples(&self) -> CurveSamples<'_> {
        CurveSamples::new(
            &self.times,
            &self.values,
            PreValues::new(&self.dense_to_key, &self.pre_values),
            &self.tangents,
        )
    }

    pub fn dense_to_key(&self) -> &[KeyId] {
        &self.dense_to_key
    }

    /// Every gesture key maps to its projected key, including survivors mapping to themselves.
    pub fn survivor_map(&self) -> &[(KeyId, KeyId)] {
        &self.survivor_map
    }

    pub fn left_in_value(&self, index: usize) -> Option<f64> {
        self.samples().right_in_value(index)
    }

    pub fn right_out_value(&self, index: usize) -> Option<f64> {
        self.samples().left_out_value(index)
    }

    pub fn exact_value(&self, index: usize) -> Option<f64> {
        self.samples().exact_value(index)
    }

    pub fn query_range_bounds(&mut self, min: TickReal, max: TickReal) -> Option<SpanValueBounds> {
        self.envelope.query_range_bounds(
            &self.times,
            &self.values,
            PreValues::new(&self.dense_to_key, &self.pre_values),
            &self.tangents,
            min,
            max,
        )
    }

    fn prewarm(&mut self, keys: usize) {
        reserve(&mut self.times, keys);
        reserve(&mut self.values, keys);
        reserve(&mut self.tangents, keys);
        reserve(&mut self.dense_to_key, keys);
        reserve(&mut self.pre_values, keys);
        reserve(&mut self.survivor_map, keys);
        self.envelope.prewarm(keys);
    }

    fn clear(&mut self) {
        self.times.clear();
        self.values.clear();
        self.tangents.clear();
        self.dense_to_key.clear();
        self.pre_values.clear();
        self.survivor_map.clear();
        self.envelope.invalidate_from(0);
    }

    fn push(&mut self, id: KeyId, key: CurveKey) {
        self.times.push(key.tick);
        self.values.push(key.value);
        self.tangents.push(key.tangent);
        self.dense_to_key.push(id);
        if let Some(value) = key.pre_value {
            self.pre_values.push((id, value));
        }
    }
}

impl PreviewCurveTrack {
    pub fn gesture_keys(&self) -> &[PreviewKey] {
        &self.keys
    }

    pub const fn projected(&self) -> &ProjectedCurveTrack {
        &self.projected
    }

    pub const fn default_value(&self) -> f64 {
        self.default_value
    }

    fn prewarm(&mut self, keys: usize) {
        reserve(&mut self.keys, keys);
        reserve(&mut self.staged, keys);
        reserve(&mut self.order, keys);
        self.projected.prewarm(keys);
    }

    fn capture(&mut self, track: TrackId, curve: &CurveTrack) {
        self.track = Some(track);
        self.default_value = curve.default_value();
        self.keys.clear();
        self.projected.clear();
        for (begin_order, &id) in curve.dense_to_key().iter().enumerate() {
            let begin = curve.key_at(begin_order);
            self.keys.push(PreviewKey {
                id,
                begin_order,
                begin,
                current: begin,
            });
            self.projected.push(id, begin);
            self.projected.survivor_map.push((id, id));
        }
        self.sort_projection_indices();
    }

    fn update(
        &mut self,
        policy: KeyCollisionPolicy,
        mut transform: impl FnMut(PreviewKey, Option<PreviewKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        self.staged.clear();
        for (index, &key) in self.keys.iter().enumerate() {
            let previous = index.checked_sub(1).map(|i| self.keys[i]);
            let current = transform(key, previous)?;
            current.validate()?;
            self.staged.push(current);
        }
        self.order.clear();
        self.order.extend(0..self.keys.len());
        self.order.sort_unstable_by_key(|&i| {
            (
                self.staged[i].tick,
                self.keys[i].begin_order,
                self.keys[i].id,
            )
        });
        if policy == KeyCollisionPolicy::Reject
            && self
                .order
                .windows(2)
                .any(|pair| self.staged[pair[0]].tick == self.staged[pair[1]].tick)
        {
            return Err(CoreError::EditRejected("preview contains coincident keys"));
        }
        self.projected.clear();
        for group in self
            .order
            .chunk_by(|&a, &b| self.staged[a].tick == self.staged[b].tick)
        {
            let first = group[0];
            let last = group[group.len() - 1];
            let stationary = |index: usize| self.staged[index].tick == self.keys[index].begin.tick;
            let survivor = match policy {
                KeyCollisionPolicy::OverwriteExisting => group
                    .iter()
                    .copied()
                    .rfind(|&i| !stationary(i))
                    .unwrap_or(last),
                KeyCollisionPolicy::KeepExisting => group
                    .iter()
                    .copied()
                    .find(|&i| stationary(i))
                    .unwrap_or(first),
                KeyCollisionPolicy::Reject | KeyCollisionPolicy::DualValuedKnot => last,
            };
            let id = self.keys[survivor].id;
            let mut key = self.staged[survivor];
            if policy == KeyCollisionPolicy::DualValuedKnot && first != last {
                let earliest = self.staged[first];
                key.pre_value = Some(earliest.pre_value.unwrap_or(earliest.value));
                key.tangent.in_dt = earliest.tangent.in_dt;
                key.tangent.in_dv = earliest.tangent.in_dv;
            }
            self.projected.push(id, key);
            self.projected
                .survivor_map
                .extend(group.iter().map(|&i| (self.keys[i].id, id)));
        }
        self.sort_projection_indices();
        for (gesture, &current) in self.keys.iter_mut().zip(&self.staged) {
            gesture.current = current;
        }
        Ok(())
    }

    fn sort_projection_indices(&mut self) {
        self.projected
            .pre_values
            .sort_unstable_by_key(|&(id, _)| id);
        self.projected
            .survivor_map
            .sort_unstable_by_key(|&(id, _)| id);
    }
}

#[derive(Clone, Copy, Debug)]
struct ActivePreview {
    lease: LeaseId,
    tracks: usize,
    policy: KeyCollisionPolicy,
}

/// Storage owned by the document across lease boundaries.
#[derive(Debug, Default)]
pub struct PreviewWorkspace {
    active: Option<ActivePreview>,
    tracks: Vec<PreviewCurveTrack>,
}

impl PreviewWorkspace {
    pub fn active_lease(&self) -> Option<LeaseId> {
        self.active.map(|active| active.lease)
    }

    pub(super) fn invalidate(&mut self) {
        self.active = None;
    }

    fn active_tracks(&self) -> &[PreviewCurveTrack] {
        &self.tracks[..self.active.map_or(0, |active| active.tracks)]
    }

    fn track_index(&self, id: TrackId) -> Option<usize> {
        self.active_tracks()
            .iter()
            .position(|preview| preview.track == Some(id))
    }

    fn prewarm(&mut self, track_index: usize, keys: usize) {
        if track_index >= self.tracks.len() {
            self.tracks
                .resize_with(track_index + 1, PreviewCurveTrack::default);
        }
        self.tracks[track_index].prewarm(keys);
    }
}

/// A scalar track resolved through the document's read-view rules.
#[derive(Clone, Copy, Debug)]
pub enum ResolvedCurveTrack<'a> {
    Committed(&'a CurveTrack),
    Preview(&'a PreviewCurveTrack),
}

impl<'a> ResolvedCurveTrack<'a> {
    pub fn samples(self) -> CurveSamples<'a> {
        match self {
            Self::Committed(track) => track.samples(),
            Self::Preview(track) => track.projected.samples(),
        }
    }

    pub const fn default_value(self) -> f64 {
        match self {
            Self::Committed(track) => track.default_value(),
            Self::Preview(track) => track.default_value(),
        }
    }
}

/// A proposed scalar track edit in projected tick order and its key selection mapping.
#[derive(Debug)]
pub struct ProposedCurveEdit {
    pub track: TrackId,
    pub keys: Vec<(KeyId, CurveKey)>,
    /// Newly created keys (e.g. from blank-tick live Breakdown/Tween) to insert atomically on commit.
    pub inserted_keys: Vec<CurveKey>,
    pub survivor_map: Vec<(KeyId, KeyId)>,
}

/// A branch-bound result for the host to validate and translate into its edit transaction.
#[derive(Debug)]
pub struct CommitProposal {
    pub doc_id: DocId,
    pub expected_head: HistoryHeadId,
    pub curves: Vec<ProposedCurveEdit>,
}

impl TimelineDoc {
    pub const fn preview(&self) -> &PreviewWorkspace {
        &self.preview
    }

    /// Reserves scratch for the requested curve tracks in their upcoming Begin order.
    pub fn prewarm_preview(&mut self, tracks: &[TrackId]) -> Result<()> {
        for &track in tracks {
            self.curve_track(track)?;
        }
        for (i, &track) in tracks.iter().enumerate() {
            let keys = self.curve_track(track)?.times().len();
            self.preview.prewarm(i, keys);
        }
        Ok(())
    }

    pub fn begin_lease(
        &mut self,
        owner: SessionId,
        tracks: &[TrackId],
        policy: KeyCollisionPolicy,
    ) -> Result<LeaseId> {
        if self.preview.active.is_some() {
            return Err(CoreError::LeaseAlreadyActive);
        }
        let mut seen = BTreeSet::new();
        for &track in tracks {
            if !seen.insert(track) {
                return Err(CoreError::EditRejected("duplicate preview track"));
            }
        }
        let seq = self.next_preview_seq()?;
        self.prewarm_preview(tracks)?;
        for (i, &track) in tracks.iter().enumerate() {
            let Some(TrackKind::Curve(curve)) = self.tracks.get(track).map(super::TrackEntry::kind)
            else {
                return Err(CoreError::TrackKindMismatch { track });
            };
            self.preview.tracks[i].capture(track, curve);
        }
        let lease = LeaseId {
            doc_id: self.doc_id,
            owner,
            lease_seq: seq,
            base_head: self.history_head,
        };
        self.preview.active = Some(ActivePreview {
            lease,
            tracks: tracks.len(),
            policy,
        });
        self.preview_seq = seq;
        Ok(lease)
    }

    pub fn validate_lease(&self, lease: LeaseId) -> Result<()> {
        if lease.doc_id != self.doc_id
            || lease.base_head != self.history_head
            || self.preview.active_lease() != Some(lease)
        {
            return Err(CoreError::InvalidLease { lease });
        }
        Ok(())
    }

    /// Recomputes a live curve from gesture keys. Rejected transforms leave the last view intact.
    pub fn update_lease_curve(
        &mut self,
        lease: LeaseId,
        track: TrackId,
        mut transform: impl FnMut(PreviewKey) -> Result<CurveKey>,
    ) -> Result<()> {
        self.update_preview(lease, track, |key, _| transform(key))
    }

    /// Scales every key on a leased curve about `pivot` from its immutable Begin snapshot.
    pub fn scale_lease_curve(
        &mut self,
        lease: LeaseId,
        track: TrackId,
        pivot: Tick,
        factor: f64,
    ) -> Result<()> {
        if !factor.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("gesture scale"));
        }
        self.update_preview(lease, track, |key, previous| {
            scale_key(key, previous, pivot, factor)
        })
    }

    /// Ends a lease and returns a proposal tied to its Begin history head.
    pub fn commit_lease(&mut self, lease: LeaseId) -> Result<CommitProposal> {
        self.validate_lease(lease)?;
        let curves = self
            .preview
            .active_tracks()
            .iter()
            .map(|preview| {
                let projected = preview.projected();
                let keys = projected
                    .dense_to_key()
                    .iter()
                    .enumerate()
                    .map(|(i, &id)| {
                        let pre_value = projected.samples().pre_values().by_key(id);
                        (
                            id,
                            CurveKey {
                                tick: projected.times[i],
                                value: projected.values[i],
                                tangent: projected.tangents[i],
                                pre_value,
                            },
                        )
                    })
                    .collect();
                ProposedCurveEdit {
                    track: preview.track.expect("active preview track"),
                    keys,
                    inserted_keys: Vec::new(),
                    survivor_map: projected.survivor_map.clone(),
                }
            })
            .collect();
        self.invalidate_preview()?;
        Ok(CommitProposal {
            doc_id: self.doc_id,
            expected_head: lease.base_head,
            curves,
        })
    }

    /// Cancels only the matching lease. A stale cancellation leaves the document untouched.
    pub fn cancel_lease(&mut self, lease: LeaseId) -> Result<bool> {
        if self.validate_lease(lease).is_err() {
            return Ok(false);
        }
        self.invalidate_preview()?;
        Ok(true)
    }

    pub fn resolve_curve_track(
        &self,
        track: TrackId,
        view: ReadView,
    ) -> Result<ResolvedCurveTrack<'_>> {
        if let Some(index) = self.preview_index(track, view)? {
            return Ok(ResolvedCurveTrack::Preview(&self.preview.tracks[index]));
        }
        self.curve_track(track).map(ResolvedCurveTrack::Committed)
    }

    /// Reads the same curve selected for evaluation and updates only its lazy bounds cache.
    pub fn query_curve_range_bounds(
        &mut self,
        track: TrackId,
        view: ReadView,
        min: TickReal,
        max: TickReal,
    ) -> Result<Option<SpanValueBounds>> {
        if let Some(index) = self.preview_index(track, view)? {
            return Ok(self.preview.tracks[index]
                .projected
                .query_range_bounds(min, max));
        }
        let entry = self
            .tracks
            .get_mut(track)
            .ok_or(CoreError::InvalidHandle("track"))?;
        let TrackKind::Curve(curve) = &mut entry.kind else {
            return Err(CoreError::TrackKindMismatch { track });
        };
        Ok(curve.query_range_bounds(min, max))
    }

    /// Read-only range bounds query that reuses already-populated `CurveEnvelopeTree` nodes
    /// (zero mutation, zero allocations), matching [`Self::query_curve_range_bounds`] bit-for-bit.
    pub fn query_curve_range_bounds_cached(
        &self,
        track: TrackId,
        view: ReadView,
        min: TickReal,
        max: TickReal,
    ) -> Result<Option<SpanValueBounds>> {
        match self.resolve_curve_track(track, view)? {
            ResolvedCurveTrack::Preview(preview) => Ok(preview
                .projected
                .envelope
                .query_range_bounds_cached(preview.projected.samples(), min, max)),
            ResolvedCurveTrack::Committed(curve) => Ok(curve.query_range_bounds_cached(min, max)),
        }
    }

    fn update_preview(
        &mut self,
        lease: LeaseId,
        track: TrackId,
        transform: impl FnMut(PreviewKey, Option<PreviewKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        self.validate_lease(lease)?;
        let index = self
            .preview
            .track_index(track)
            .ok_or(CoreError::InvalidHandle("track in preview"))?;
        let seq = self.next_preview_seq()?;
        let policy = self
            .preview
            .active
            .expect("validated active preview")
            .policy;
        self.preview.tracks[index].update(policy, transform)?;
        self.preview_seq = seq;
        Ok(())
    }

    fn preview_index(&self, track: TrackId, view: ReadView) -> Result<Option<usize>> {
        match view {
            ReadView::Committed => return Ok(None),
            ReadView::Preview(lease) => self.validate_lease(lease)?,
            ReadView::ActivePreview => {}
        }
        Ok(self.preview.track_index(track))
    }

    fn next_preview_seq(&self) -> Result<u64> {
        self.preview_seq
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)
    }
}

fn scale_key(
    key: PreviewKey,
    previous: Option<PreviewKey>,
    pivot: Tick,
    factor: f64,
) -> Result<CurveKey> {
    let mut scaled = key.begin;
    let tick = scale_offset(i128::from(pivot.0), key.begin.tick.diff_i128(pivot), factor)?;
    scaled.tick = Tick(i64::try_from(tick).map_err(|_| CoreError::ArithmeticOverflow)?);
    let original = key.begin.tangent;
    if factor < 0.0 {
        let incoming = key.begin.pre_value.unwrap_or(key.begin.value);
        let previous_key = previous.map(|key| key.begin);
        let interpolation = previous_key.map_or(original.interpolation, |previous| {
            previous.tangent.interpolation
        });
        scaled.value = if let Some(previous) = previous_key
            .filter(|previous| previous.tangent.interpolation == Interpolation::Constant)
        {
            previous.value
        } else {
            incoming
        };
        scaled.pre_value = Some(key.begin.value);
        scaled.tangent = KeyTangent {
            in_dt: original.out_dt * factor,
            in_dv: original.out_dv,
            out_dt: original.in_dt * factor,
            out_dv: original.in_dv,
            interpolation: reverse_interpolation(interpolation),
            tangent_mode: original.tangent_mode,
        };
    } else {
        scaled.tangent.in_dt *= factor;
        scaled.tangent.out_dt *= factor;
    }
    Ok(scaled)
}

fn reverse_interpolation(interpolation: Interpolation) -> Interpolation {
    let Interpolation::Easing(mut easing) = interpolation else {
        return interpolation;
    };
    easing.dir = match easing.dir {
        EasingDir::In => EasingDir::Out,
        EasingDir::Out => EasingDir::In,
        EasingDir::InOut => EasingDir::InOut,
    };
    Interpolation::Easing(easing)
}

fn reserve<T>(items: &mut Vec<T>, capacity: usize) {
    if items.capacity() < capacity {
        items.reserve(capacity - items.len());
    }
}
