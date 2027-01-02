//! Document-owned leases and allocation-free projection of warmed gestures.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::curve::{
    CurveSmoothMode, EasingDir, Interpolation, KeyTangent, SpanValueBounds, TangentFlags,
    TangentMode, TangentScratch, lerp, range_bounds_with_modifiers, recalc_tangents_with_scratch,
};
use crate::error::{CoreError, Result};
use crate::id::{DocumentStamp, InstanceId, KeyId, LeaseId, PreviewStamp, SessionId, TrackId};
use crate::time::{Tick, TickReal};
use crate::transaction::{EditDelta, EditOp, TimeDamage, same_key};

use super::{
    CurveKey, CurveSamples, CurveTrack, PreValues, TimelineDoc, TrackKind,
    envelope::{CurveEnvelopeTree, base_bounds_with_extrapolation},
    scale::scale_offset,
};

#[path = "preview_multi.rs"]
mod multi;
pub use super::ReadView;
use alloc::boxed::Box;
pub use multi::{PreviewDiscreteTrack, PreviewQuatTrack, TimedPreviewKey};
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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

// Canonical key slots only issue nonzero generations.
pub(crate) const EPHEMERAL_KEY: KeyId = KeyId::from_raw(0, 0);

#[derive(Clone, Copy, Debug)]
pub struct PreviewKey {
    pub id: KeyId,
    pub begin_order: usize,
    pub begin: CurveKey,
    pub current: CurveKey,
}

/// Budget for retained local mirrors (including full projection scratch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewLimits {
    pub max_mirror_bytes: usize,
    pub auto_tangent_local_limit: usize,
}

impl Default for PreviewLimits {
    fn default() -> Self {
        Self {
            max_mirror_bytes: 128 * 1024 * 1024,
            auto_tangent_local_limit: 256,
        }
    }
}

impl PreviewLimits {
    /// Monotonically combines two preview budgets, taking the stricter cap for every field.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        const fn min_usize(a: usize, b: usize) -> usize {
            if a < b { a } else { b }
        }
        let Self {
            max_mirror_bytes: a_mirror,
            auto_tangent_local_limit: a_tangent,
        } = self;
        let Self {
            max_mirror_bytes: b_mirror,
            auto_tangent_local_limit: b_tangent,
        } = other;
        Self {
            max_mirror_bytes: min_usize(a_mirror, b_mirror),
            auto_tangent_local_limit: min_usize(a_tangent, b_tangent),
        }
    }

    /// Monotonically tightens this budget against `other`. Alias of [`Self::intersect`].
    #[must_use]
    pub const fn tighten(self, other: Self) -> Self {
        self.intersect(other)
    }
}

/// Explicit tangent writes use the default. Enable recalculation for automatic handles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalEditIntent {
    pub collision_policy: KeyCollisionPolicy,
    pub recalculate_tangents: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewTrackDamage {
    pub track: TrackId,
    pub track_preview_rev: u64,
    pub before: TimeDamage,
    pub after: TimeDamage,
    pub full_projection: bool,
}

#[derive(Debug)]
pub struct PreviewChangeScope {
    pub stamp: PreviewStamp,
    pub dirty_tracks: Vec<PreviewTrackDamage>,
}

#[derive(Debug, Default)]
struct LocalSelection {
    selected: Vec<usize>,
    pre_indices: Vec<usize>,
    // Dense windows include fixed boundary keys for the tangent solver.
    windows: Vec<core::ops::Range<usize>>,
    auto: bool,
    force_full: bool,
    promoted: bool,
    staged_full: bool,
    sorted: Vec<CurveKey>,
    edited: Vec<usize>,
}

impl LocalSelection {
    fn capture(
        &mut self,
        curve: &CurveTrack,
        selected: Vec<usize>,
        auto: bool,
        limit: usize,
        warp: bool,
    ) {
        if !auto && self.auto {
            self.sorted = Vec::new();
            self.edited = Vec::new();
        }
        self.auto = auto;
        self.force_full = warp || (auto && curve.cyclic_handles);
        self.promoted = false;
        self.staged_full = false;
        self.windows.clear();
        let n = curve.times.len();
        let radius = if auto { 2 } else { 0 };
        for &i in &selected {
            let mut start = i.saturating_sub(radius);
            let mut end = (i + radius + 1).min(n);
            if auto && curve.smooth_mode == CurveSmoothMode::ContinuousAccel && !self.force_full {
                // Include the entire connected automatic chain and its fixed boundaries.
                while start > 0 && auto_continuous(curve.key_at(start)) && end - start <= limit {
                    start -= 1;
                }
                while end < n && auto_continuous(curve.key_at(end - 1)) && end - start <= limit {
                    end += 1;
                }
                self.force_full |= end - start > limit;
            }
            if let Some(last) = self.windows.last_mut()
                && start <= last.end
            {
                last.start = last.start.min(start);
                last.end = last.end.max(end);
            } else {
                self.windows.push(start..end);
            }
        }
        if auto {
            self.force_full |= self
                .windows
                .iter()
                .map(core::ops::Range::len)
                .sum::<usize>()
                > limit;
            reserve(&mut self.sorted, n);
            reserve(&mut self.edited, n);
        }
        self.selected = selected;
    }
}

/// One curve's full gesture buffer and its eval projection, with reusable sort and staging storage.
#[derive(Debug, Default)]
pub struct PreviewCurveTrack {
    track: Option<TrackId>,
    default_value: f64,
    keys: Vec<PreviewKey>,
    staged: Vec<CurveKey>,
    order: Vec<usize>,
    published_order: Vec<usize>,
    projected: ProjectedCurveTrack,
    synced: Option<(InstanceId, u64)>,
    local: LocalSelection,
    track_preview_rev: u64,
    breakdown: Option<BreakdownKnot>,
    tangent_recalc: TangentRecalc,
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
    has_collisions: bool,
    by_key: Vec<(KeyId, usize)>,
    envelope: CurveEnvelopeTree,
}

impl ProjectedCurveTrack {
    pub const fn has_collisions(&self) -> bool {
        self.has_collisions
    }
    pub const fn envelope(&self) -> &CurveEnvelopeTree {
        &self.envelope
    }
    pub fn dense_index(&self, key: KeyId) -> Option<usize> {
        let key = if self.has_collisions {
            self.survivor_map
                .binary_search_by_key(&key, |p| p.0)
                .map_or(key, |i| self.survivor_map[i].1)
        } else {
            key
        };
        self.by_key
            .binary_search_by_key(&key, |p| p.0)
            .ok()
            .map(|i| self.by_key[i].1)
    }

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

    /// Every canonical gesture key maps to its projected key, including survivors mapping to themselves.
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

    fn query_modified_bounds(
        &mut self,
        curve: &CurveTrack,
        default_value: f64,
        min: TickReal,
        max: TickReal,
    ) -> Option<SpanValueBounds> {
        if curve.modifiers().is_empty() {
            return self.query_range_bounds(min, max);
        }
        let samples = CurveSamples::new(
            &self.times,
            &self.values,
            PreValues::new(&self.dense_to_key, &self.pre_values),
            &self.tangents,
        );
        range_bounds_with_modifiers(
            samples,
            default_value,
            curve.modifiers(),
            min,
            max,
            |lo, hi| {
                base_bounds_with_extrapolation(
                    samples,
                    default_value,
                    [curve.pre_extrapolation, curve.post_extrapolation],
                    lo,
                    hi,
                    |a, b| {
                        self.envelope.query_range_bounds(
                            samples.times(),
                            samples.values(),
                            samples.pre_values(),
                            samples.tangents(),
                            a,
                            b,
                        )
                    },
                )
            },
        )
    }

    fn prewarm(&mut self, keys: usize) {
        reserve(&mut self.times, keys);
        reserve(&mut self.values, keys);
        reserve(&mut self.tangents, keys);
        reserve(&mut self.dense_to_key, keys);
        reserve(&mut self.pre_values, keys);
        reserve(&mut self.survivor_map, keys);
        reserve(&mut self.by_key, keys);
        self.envelope.prewarm(keys);
    }

    fn clear(&mut self) {
        self.times.clear();
        self.values.clear();
        self.tangents.clear();
        self.dense_to_key.clear();
        self.pre_values.clear();
        self.survivor_map.clear();
        self.by_key.clear();
        self.has_collisions = false;
        self.envelope.invalidate_from(0);
    }

    fn push(&mut self, id: KeyId, key: CurveKey) {
        self.times.push(key.tick);
        self.values.push(key.value);
        self.tangents.push(key.tangent);
        self.by_key.push((id, self.dense_to_key.len()));
        self.dense_to_key.push(id);
        if let Some(value) = key.pre_value {
            self.pre_values.push((id, value));
        }
    }
}

impl PreviewCurveTrack {
    /// Begin and current data for the gesture, including any preview-only inserted key.
    pub fn gesture_keys(&self) -> &[PreviewKey] {
        &self.keys
    }

    /// Cached ascending tick permutation for `gesture_keys()`, or empty when already in index order.
    pub(crate) fn gesture_order(&self) -> &[usize] {
        &self.published_order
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
        reserve(&mut self.published_order, keys);
        self.projected.prewarm(keys);
    }

    fn capture(&mut self, track: TrackId, curve: &CurveTrack) {
        self.synced = None;
        self.track = Some(track);
        self.default_value = curve.default_value();
        self.breakdown = None;
        self.keys.clear();
        self.published_order.clear();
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

    pub const fn track_preview_rev(&self) -> u64 {
        self.track_preview_rev
    }

    pub const fn is_full_projection(&self) -> bool {
        self.synced.is_none() || self.local.promoted
    }

    fn write_slot(&mut self, i: usize, key: CurveKey) {
        let projected = &mut self.projected;
        projected.times[i] = key.tick;
        projected.values[i] = key.value;
        projected.tangents[i] = key.tangent;
        if let Some(value) = key.pre_value {
            let index = self.local.pre_indices[i];

            projected.pre_values[index].1 = value;
        }
        projected.envelope.invalidate_spans(i.saturating_sub(1), i);
        self.keys[i].current = key;
    }

    fn finish_local(&mut self, published: Option<u64>) {
        if self.local.promoted {
            self.synced = None;
            return;
        }
        let mut changed = false;
        for w in 0..self.local.windows.len() {
            for i in self.local.windows[w].clone() {
                if same_key(self.keys[i].begin, self.keys[i].current) {
                    continue;
                }
                if published.is_some() {
                    changed = true;
                    self.keys[i].begin = self.keys[i].current;
                } else {
                    self.write_slot(i, self.keys[i].begin);
                }
            }
        }
        if changed
            && let Some(rev) = published
            && let Some((_, synced)) = &mut self.synced
        {
            *synced = rev;
        }
    }

    fn stage_local(
        &mut self,
        curve: &CurveTrack,
        policy: KeyCollisionPolicy,
        force_full: bool,
        mut transform: impl FnMut(PreviewKey, Option<CurveKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        let selected = &self.local.selected;
        let mut full = force_full || self.local.force_full || self.local.promoted;
        for window in &self.local.windows {
            for i in window.clone() {
                self.staged[i] = self.keys[i].begin;
            }
        }
        for (j, &i) in selected.iter().enumerate() {
            let key = self.keys[i];
            let previous = i.checked_sub(1).map(|p| self.keys[p].begin);
            let previous_selected = j.checked_sub(1).map(|p| self.keys[selected[p]].begin);
            let next = transform(key, previous_selected)?;
            next.validate()?;
            // Adjacent selected keys move simultaneously. Only fixed neighbors
            // and the already staged predecessor constrain this slot.
            let left = if j > 0 && selected[j - 1] + 1 == i {
                Some(self.staged[i - 1])
            } else {
                previous
            };
            full |= left.is_some_and(|k| k.tick >= next.tick)
                || (selected.get(j + 1) != Some(&(i + 1))
                    && self
                        .keys
                        .get(i + 1)
                        .is_some_and(|k| k.begin.tick <= next.tick))
                || next.pre_value.is_some() != key.begin.pre_value.is_some();
            self.staged[i] = next;
        }
        self.local.staged_full = full;
        if full {
            let mut moving = selected.iter().copied().peekable();
            for (i, key) in self.keys.iter().enumerate() {
                if moving.peek() == Some(&i) {
                    moving.next();
                } else {
                    self.staged[i] = key.begin;
                }
            }
            self.sort_staged(policy)?;
            if self.local.auto {
                self.recalculate_projection(curve, policy)?;
            }
        } else if self.local.auto {
            let mut moving = selected.iter().copied().peekable();
            for window in &self.local.windows {
                self.local.edited.clear();
                while let Some(&i) = moving.peek()
                    && i < window.end
                {
                    self.local.edited.push(i - window.start);
                    moving.next();
                }
                let edited = self.local.edited.iter().copied();
                self.tangent_recalc.run(
                    &mut self.staged[window.clone()],
                    edited,
                    curve.smooth_mode,
                    false,
                )?;
            }
        }
        Ok(())
    }

    fn recalculate_projection(
        &mut self,
        curve: &CurveTrack,
        policy: KeyCollisionPolicy,
    ) -> Result<()> {
        let local = &mut self.local;
        local.sorted.clear();
        local.edited.clear();
        let mut previous = None;
        let mut previous_dirty = false;
        for group in self
            .order
            .chunk_by(|&a, &b| self.staged[a].tick == self.staged[b].tick)
        {
            let (survivor, key) = project_group(&self.keys, &self.staged, group, policy);
            // Compare Begin adjacency in survivor order. Delay each mark until
            // both neighbors are known so the scratch holds at most N indices.
            let changed_pair = survivor.checked_sub(1) != previous;
            if previous.is_some() && (previous_dirty || changed_pair) {
                local.edited.push(local.sorted.len() - 1);
            }
            previous_dirty = changed_pair
                || group
                    .iter()
                    .any(|i| local.selected.binary_search(i).is_ok());
            previous = Some(survivor);
            local.sorted.push(key);
        }
        if let Some(last) = previous
            && (previous_dirty || last + 1 != self.keys.len())
        {
            local.edited.push(local.sorted.len() - 1);
        }
        self.tangent_recalc.run(
            &mut local.sorted,
            local.edited.iter().copied(),
            curve.smooth_mode,
            curve.cyclic_handles,
        )?;
        let mut remaining = self.order.as_slice();
        for key in &local.sorted {
            let count = remaining
                .iter()
                .take_while(|&&i| self.staged[i].tick == key.tick)
                .count();
            let (group, tail) = remaining.split_at(count);
            remaining = tail;
            let (i, _) = project_group(&self.keys, &self.staged, group, policy);
            self.staged[i] = *key;
            if policy == KeyCollisionPolicy::DualValuedKnot {
                self.staged[group[0]].tangent.in_dt = key.tangent.in_dt;
                self.staged[group[0]].tangent.in_dv = key.tangent.in_dv;
            }
        }
        Ok(())
    }

    fn publish_local(
        &mut self,
        policy: KeyCollisionPolicy,
        seq: u64,
    ) -> Option<PreviewTrackDamage> {
        let mut before = TimeDamage::None;
        let mut after = TimeDamage::None;
        if self.local.staged_full {
            self.local.promoted = true;
            self.publish(policy);
            before = TimeDamage::WholeTrack;
            after = TimeDamage::WholeTrack;
        } else {
            for w in 0..self.local.windows.len() {
                for i in self.local.windows[w].clone() {
                    let old = self.keys[i].current;
                    let next = self.staged[i];
                    if !same_key(old, next) {
                        before.include(TimeDamage::Point(old.tick));
                        after.include(TimeDamage::Point(next.tick));
                        self.write_slot(i, next);
                    }
                }
            }
        }
        if before == TimeDamage::None {
            return None;
        }
        self.track_preview_rev = seq;
        Some(PreviewTrackDamage {
            track: self.track.expect("leased track"),
            track_preview_rev: seq,
            before,
            after,
            full_projection: self.local.promoted,
        })
    }

    fn stage(
        &mut self,
        policy: KeyCollisionPolicy,
        mut transform: impl FnMut(PreviewKey, Option<CurveKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        if self.breakdown.is_some() {
            return Err(CoreError::EditRejected("lease is a breakdown scrub"));
        }
        self.staged
            .resize_with(self.keys.len(), || self.keys[0].begin);
        let mut previous = None;
        for (slot, &key) in self.staged.iter_mut().zip(&self.keys) {
            let current = transform(key, previous)?;
            current.validate()?;
            *slot = current;
            previous = Some(key.begin);
        }
        self.sort_staged(policy)
    }

    fn stage_breakdown(&mut self, factor: f64) -> Result<()> {
        let breakdown = self
            .breakdown
            .ok_or(CoreError::EditRejected("lease is not a breakdown scrub"))?;
        self.staged.clear();
        self.staged.extend(
            self.keys
                .iter()
                .take_while(|key| key.id != EPHEMERAL_KEY)
                .map(|key| key.begin),
        );
        breakdown.apply(&mut self.staged, factor, &mut self.tangent_recalc)?;
        self.order.clear();
        let len = self.staged.len();
        if breakdown.insert {
            // Keep staging in Begin order, with the inserted key at the end.
            self.staged[breakdown.index..].rotate_left(1);
            self.order.extend(0..breakdown.index);
            self.order.push(len - 1);
            self.order.extend(breakdown.index..len - 1);
        } else {
            self.order.extend(0..len);
        }
        Ok(())
    }

    fn sort_staged(&mut self, policy: KeyCollisionPolicy) -> Result<()> {
        self.order.clear();
        self.order.extend(0..self.staged.len());
        self.order
            .sort_unstable_by_key(|&i| (self.staged[i].tick, i));
        if policy == KeyCollisionPolicy::Reject
            && self
                .order
                .windows(2)
                .any(|pair| self.staged[pair[0]].tick == self.staged[pair[1]].tick)
        {
            return Err(CoreError::CoincidentPreviewKeys);
        }
        Ok(())
    }

    /// Distinct pointer positions can clamp to the same authored tangent or rounded tick.
    fn staged_changed(&self) -> bool {
        self.staged.len() != self.keys.len()
            || self
                .staged
                .iter()
                .zip(&self.keys)
                .any(|(next, key)| !same_key(*next, key.current))
    }

    fn publish(&mut self, policy: KeyCollisionPolicy) {
        if self.staged.len() > self.keys.len() {
            let begin_order = self.keys.len();
            let begin = self.staged[begin_order];
            self.keys.push(PreviewKey {
                id: EPHEMERAL_KEY,
                begin_order,
                begin,
                current: begin,
            });
        }
        self.projected.clear();
        for group in self
            .order
            .chunk_by(|&a, &b| self.staged[a].tick == self.staged[b].tick)
        {
            self.projected.has_collisions |= group.len() > 1;
            let (survivor, key) = project_group(&self.keys, &self.staged, group, policy);
            let id = self.keys[survivor].id;
            self.projected.push(id, key);
            self.projected
                .survivor_map
                .extend(group.iter().filter_map(|&i| {
                    let source = self.keys[i].id;
                    (source != EPHEMERAL_KEY).then_some((source, id))
                }));
        }
        self.sort_projection_indices();
        self.published_order.clear();
        if self.order.iter().enumerate().any(|(i, &idx)| i != idx) {
            self.published_order.extend_from_slice(&self.order);
        }
        for (gesture, &current) in self.keys.iter_mut().zip(&self.staged) {
            gesture.current = current;
        }
    }

    fn sort_projection_indices(&mut self) {
        self.projected.by_key.sort_unstable_by_key(|p| p.0);
        self.projected
            .pre_values
            .sort_unstable_by_key(|&(id, _)| id);
        self.projected
            .survivor_map
            .sort_unstable_by_key(|&(id, _)| id);
    }
}

fn collision_winner(
    group: &[usize],
    policy: KeyCollisionPolicy,
    stationary: impl Fn(usize) -> bool,
) -> usize {
    let first = group[0];
    let last = group[group.len() - 1];

    match policy {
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
    }
}

fn project_group(
    keys: &[PreviewKey],
    staged: &[CurveKey],
    group: &[usize],
    policy: KeyCollisionPolicy,
) -> (usize, CurveKey) {
    let first = group[0];
    let last = group[group.len() - 1];
    let survivor = collision_winner(group, policy, |i| staged[i].tick == keys[i].begin.tick);
    let mut key = staged[survivor];
    if policy == KeyCollisionPolicy::DualValuedKnot && first != last {
        key = merge_curve_knot(staged[first], key);
    }
    (survivor, key)
}

pub(crate) fn merge_curve_knot(earliest: CurveKey, mut latest: CurveKey) -> CurveKey {
    latest.pre_value = Some(earliest.pre_value.unwrap_or(earliest.value));
    latest.tangent.in_dt = earliest.tangent.in_dt;
    latest.tangent.in_dv = earliest.tangent.in_dv;
    if earliest.tangent.is_weighted() || latest.tangent.is_weighted() {
        latest.tangent.flags = crate::curve::TangentFlags::WEIGHTED;
    } else {
        latest
            .tangent
            .flags
            .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
    }
    latest
}

#[derive(Debug)]
struct ActivePreview {
    multi: Option<Box<multi::MultiPreview>>,
    lease: LeaseId,
    tracks: usize,
    policy: KeyCollisionPolicy,
}

/// Storage owned by the document across lease boundaries.
#[derive(Debug, Default)]
pub struct PreviewWorkspace {
    active: Option<ActivePreview>,
    tracks: Vec<PreviewCurveTrack>,
    mirror_slots: BTreeMap<TrackId, usize>,
    mirror_bytes: usize,
    limits: PreviewLimits,
    scope: Option<PreviewChangeScope>,
    publishing: Option<u64>,
}

impl PreviewWorkspace {
    fn multi(&self) -> Option<&multi::MultiPreview> {
        self.active.as_ref()?.multi.as_deref()
    }

    pub fn active_lease(&self) -> Option<LeaseId> {
        self.active.as_ref().map(|active| active.lease)
    }

    pub(super) fn invalidate(&mut self) {
        if self.scope.take().is_some() {
            let published = self.publishing.take();
            for preview in &mut self.tracks[..self.active.as_ref().expect("local preview").tracks] {
                preview.finish_local(published);
            }
        }
        self.active = None;
    }

    pub const fn limits(&self) -> PreviewLimits {
        self.limits
    }

    pub fn set_limits(&mut self, limits: PreviewLimits) -> Result<()> {
        if self.active.is_some() {
            return Err(CoreError::LeaseAlreadyActive);
        }
        if limits.max_mirror_bytes < self.limits.max_mirror_bytes {
            self.tracks = Vec::new();
            self.mirror_slots.clear();
            self.mirror_bytes = 0;
        }
        self.limits = limits;
        Ok(())
    }

    pub fn change_scope(&self) -> Option<&PreviewChangeScope> {
        self.scope.as_ref()
    }

    pub(super) fn mark_publishing(&mut self, rev: u64) {
        if self.scope.is_some() {
            self.publishing = Some(rev);
        }
    }

    fn require_full(&mut self) {
        if self.scope.take().is_some() {
            for preview in &mut self.tracks[..self.active.as_ref().expect("validated lease").tracks]
            {
                preview.synced = None;
            }
        }
    }

    fn active_tracks(&self) -> &[PreviewCurveTrack] {
        &self.tracks[..self.active.as_ref().map_or(0, |active| active.tracks)]
    }

    /// Iterates tracks currently backed by an active preview lease in `O(active_tracks)`.
    pub fn active_track_ids(&self) -> impl Iterator<Item = TrackId> + '_ {
        self.active_tracks()
            .iter()
            .filter_map(|preview| preview.track)
            .chain(
                self.multi()
                    .into_iter()
                    .flat_map(multi::MultiPreview::track_ids),
            )
    }

    pub(crate) fn track_index(&self, id: TrackId) -> Option<usize> {
        let index = *self.mirror_slots.get(&id)?;
        (index < self.active_tracks().len()).then_some(index)
    }

    fn select_mirrors(&mut self, targets: &[(TrackId, Vec<KeyId>)], required: usize) {
        // Full leases index scratch tracks but do not retain budgeted local mirrors.
        if self.mirror_bytes == 0 {
            self.mirror_slots.clear();
            self.tracks.clear();
        }
        for (slot, (track, _)) in targets.iter().enumerate() {
            let index = if let Some(&index) = self.mirror_slots.get(track) {
                let cached = &self.tracks[index];
                self.mirror_bytes -= mirror_budget(cached.keys.len(), cached.local.auto);
                index
            } else {
                self.tracks.push(PreviewCurveTrack {
                    track: Some(*track),
                    ..PreviewCurveTrack::default()
                });
                self.tracks.len() - 1
            };
            if index != slot {
                self.tracks.swap(index, slot);
                let displaced = self.tracks[index].track.expect("cached track");
                self.mirror_slots.insert(displaced, index);
            }
            self.mirror_slots.insert(*track, slot);
        }
        while self.mirror_bytes > self.limits.max_mirror_bytes - required {
            let cached = self.tracks.pop().expect("inactive mirror");
            self.mirror_slots
                .remove(&cached.track.expect("cached track"));
            self.mirror_bytes -= mirror_budget(cached.keys.len(), cached.local.auto);
        }
        self.mirror_bytes += required;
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

/// A branch-bound result. Use [`crate::transaction::delta_from_commit_proposal`] to include
/// all non-scalar operations and track-qualified selection replacements.
#[derive(Debug)]
pub struct CommitProposal {
    pub stamp: DocumentStamp,
    pub curves: Vec<ProposedCurveEdit>,
    pub(crate) additional: Option<Box<EditDelta>>,
}

impl TimelineDoc {
    /// Effective preview identity for input and redraw reporting. Committed-only
    /// publications advance the cache sequence without creating a preview.
    pub fn active_preview_stamp(&self) -> Option<(LeaseId, u64)> {
        self.preview()
            .active_lease()
            .map(|lease| (lease, self.preview_seq()))
    }

    pub const fn preview(&self) -> &PreviewWorkspace {
        &self.preview
    }

    /// Reserves scratch for the requested curve tracks in their upcoming Begin order.
    pub fn prewarm_preview(&mut self, tracks: &[TrackId]) -> Result<()> {
        for &track in tracks {
            self.curve_track(track)?;
        }
        if !self.preview.mirror_slots.is_empty() {
            if self.preview.active.is_some() {
                return Err(CoreError::LeaseAlreadyActive);
            }
            self.preview.mirror_slots.clear();
            self.preview.mirror_bytes = 0;
        }
        for (i, &track) in tracks.iter().enumerate() {
            let keys = self.curve_track(track)?.times().len();
            self.preview.prewarm(i, keys);
        }
        Ok(())
    }

    /// Captures a sorted selection over revision-bound mirrors. Only cold tracks
    /// copy their samples. Scratch for promotion is reserved before Live begins.
    pub fn begin_local_lease(
        &mut self,
        owner: SessionId,
        targets: &[(TrackId, Vec<KeyId>)],
        intent: LocalEditIntent,
    ) -> Result<LeaseId> {
        if self.preview.active.is_some() {
            return Err(CoreError::LeaseAlreadyActive);
        }
        if targets.is_empty() {
            return Err(CoreError::EditRejected("empty local selection"));
        }
        let seq = self.next_preview_seq()?;
        let limits = self.preview.limits;
        let mut seen = BTreeSet::new();
        let mut required = 0usize;
        let mut selections = Vec::with_capacity(targets.len());
        for (track, ids) in targets {
            if ids.is_empty() || !seen.insert(*track) {
                return Err(CoreError::EditRejected("empty or duplicate preview track"));
            }
            self.ensure_track_editable(*track)?;
            let curve = self.curve_track(*track)?;
            required = required.saturating_add(mirror_budget(
                curve.times.len(),
                intent.recalculate_tangents,
            ));
            if required > limits.max_mirror_bytes {
                return Err(CoreError::CapacityExceeded {
                    required,
                    available: limits.max_mirror_bytes,
                });
            }
            let mut selected = ids
                .iter()
                .map(|&id| curve.keys.require(id))
                .collect::<Result<Vec<_>>>()?;
            selected.sort_unstable();
            if selected.windows(2).any(|w| w[0] == w[1]) {
                return Err(CoreError::EditRejected("duplicate selected key"));
            }
            selections.push(selected);
        }
        let instance = self.instance_id();
        let workspace = &mut self.preview;
        // Partition by requested order so all existing read paths can use the active prefix.
        workspace.select_mirrors(targets, required);
        for (i, ((track, _), selected)) in targets.iter().zip(selections).enumerate() {
            let entry = self.tracks.get(*track).expect("validated track");
            let TrackKind::Curve(curve) = entry.kind() else {
                unreachable!()
            };
            let identity = Some((instance, entry.revision()));
            let preview = &mut workspace.tracks[i];
            if preview.synced != identity {
                *preview = PreviewCurveTrack::default();
                preview.prewarm(curve.times.len());
                preview.capture(*track, curve);
                preview.staged.extend(preview.keys.iter().map(|k| k.begin));
                if !curve.pre_values.is_empty() {
                    preview
                        .local
                        .pre_indices
                        .resize(curve.times.len(), usize::MAX);
                    for (index, &(id, _)) in curve.pre_values.iter().enumerate() {
                        preview.local.pre_indices
                            [curve.dense_index(id).expect("live incoming key")] = index;
                    }
                }
                preview.synced = identity;
            }
            if intent.recalculate_tangents {
                preview.tangent_recalc.reserve(curve.times.len());
            } else if preview.local.auto {
                preview.tangent_recalc = TangentRecalc::default();
            }
            preview.local.capture(
                curve,
                selected,
                intent.recalculate_tangents,
                limits.auto_tangent_local_limit,
                self.warp_dependents.contains_key(track),
            );
            preview.track_preview_rev = seq;
        }
        let lease = LeaseId {
            instance_id: instance,
            doc_id: self.doc_id,
            owner,
            lease_seq: seq,
            base_head: self.history_head,
        };
        workspace.active = Some(ActivePreview {
            multi: None,
            lease,
            tracks: targets.len(),
            policy: intent.collision_policy,
        });
        workspace.scope = Some(PreviewChangeScope {
            stamp: PreviewStamp {
                lease,
                preview_seq: seq,
            },
            dirty_tracks: Vec::with_capacity(targets.len()),
        });
        self.preview_seq = seq;
        Ok(lease)
    }

    /// Transform selected keys only, in target and then dense Begin order.
    pub fn update_local_lease(
        &mut self,
        lease: LeaseId,
        mut transform: impl FnMut(TrackId, PreviewKey) -> Result<CurveKey>,
    ) -> Result<()> {
        self.update_local(lease, false, |track, key, _| transform(track, key))
    }

    pub fn scale_local_lease(&mut self, lease: LeaseId, pivot: Tick, factor: f64) -> Result<()> {
        if !factor.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("gesture scale"));
        }
        self.update_local(lease, factor < 0.0, |_, key, previous| {
            scale_curve_key(key.begin, previous, pivot, factor)
        })
    }

    fn update_local(
        &mut self,
        lease: LeaseId,
        force_full: bool,
        mut transform: impl FnMut(TrackId, PreviewKey, Option<CurveKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        self.validate_lease(lease)?;
        let seq = self.next_preview_seq()?;
        let active = self.preview.active.as_ref().expect("validated lease");
        let scope = self
            .preview
            .scope
            .as_mut()
            .ok_or(CoreError::EditRejected("expected local lease"))?;
        let tracks = &mut self.preview.tracks[..active.tracks];
        for preview in &mut *tracks {
            let id = preview.track.expect("leased track");
            let TrackKind::Curve(curve) = self.tracks.get(id).expect("leased track").kind() else {
                unreachable!()
            };
            preview.stage_local(curve, active.policy, force_full, |k, p| transform(id, k, p))?;
        }
        scope.dirty_tracks.clear();
        for preview in tracks {
            if let Some(damage) = preview.publish_local(active.policy, seq) {
                scope.dirty_tracks.push(damage);
            }
        }
        scope.stamp.preview_seq = seq;
        self.preview_seq = seq;
        Ok(())
    }

    pub(crate) fn preview_delta(&self, lease: LeaseId) -> Result<EditDelta> {
        let mut delta = self.curve_delta(lease)?;
        if let Some(multi) = self.preview.multi() {
            multi.append_delta(self, &mut delta)?;
        }
        Ok(delta)
    }

    /// End the lease and return one branch-bound delta without publishing it.
    pub fn commit_lease_delta(&mut self, lease: LeaseId) -> Result<EditDelta> {
        let delta = self.preview_delta(lease)?;
        self.invalidate_preview()?;
        Ok(delta)
    }

    fn curve_delta(&self, lease: LeaseId) -> Result<EditDelta> {
        self.validate_lease(lease)?;
        if self.preview.scope.is_none()
            || self
                .preview
                .active_tracks()
                .iter()
                .any(|p| p.local.promoted)
        {
            return crate::transaction::delta_from_commit_proposal(self, &self.proposal());
        }
        let mut delta = EditDelta::new(self, Vec::new());
        for preview in self.preview.active_tracks() {
            let track = preview.track.expect("active track");
            self.ensure_track_editable(track)?;
            let changes: Vec<_> = preview
                .local
                .windows
                .iter()
                .flat_map(|w| &preview.keys[w.clone()])
                .filter(|k| !same_key(k.begin, k.current))
                .map(|k| (k.id, k.current))
                .collect();
            if !changes.is_empty() {
                delta.dirty_tracks.push(track);
                delta
                    .forward_ops
                    .push(EditOp::UpdateCurveKeys { track, changes });
            }
        }
        Ok(delta)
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
        let mut slots = BTreeMap::new();
        for (index, &track) in tracks.iter().enumerate() {
            if slots.insert(track, index).is_some() {
                return Err(CoreError::EditRejected("duplicate preview track"));
            }
            self.ensure_track_editable(track)?;
        }
        let seq = self.next_preview_seq()?;
        self.prewarm_preview(tracks)?;
        self.preview.mirror_slots = slots;
        for (i, &track) in tracks.iter().enumerate() {
            let Some(TrackKind::Curve(curve)) = self.tracks.get(track).map(super::TrackEntry::kind)
            else {
                return Err(CoreError::TrackKindMismatch { track });
            };
            self.preview.tracks[i].capture(track, curve);
            self.preview.tracks[i].track_preview_rev = seq;
        }
        let lease = LeaseId {
            instance_id: self.instance_id(),
            doc_id: self.doc_id,
            owner,
            lease_seq: seq,
            base_head: self.history_head,
        };
        self.preview.active = Some(ActivePreview {
            multi: None,
            lease,
            tracks: tracks.len(),
            policy,
        });
        self.preview_seq = seq;
        Ok(lease)
    }

    /// Begins a tween scrub at a tick with both a strictly earlier and a strictly later
    /// key on each track. A blank tick gains a preview-only key on the first update.
    pub fn begin_breakdown_lease(
        &mut self,
        owner: SessionId,
        tracks: &[TrackId],
        at_tick: Tick,
        tangent_mode: Option<TangentMode>,
    ) -> Result<LeaseId> {
        if self.preview.active.is_some() {
            return Err(CoreError::LeaseAlreadyActive);
        }
        if tracks.is_empty() {
            return Err(CoreError::EditRejected("breakdown needs a curve track"));
        }
        for &track in tracks {
            self.ensure_track_editable(track)?;
        }
        let breakdowns = tracks
            .iter()
            .map(|&track| BreakdownKnot::new(self.curve_track(track)?, at_tick, tangent_mode))
            .collect::<Result<Vec<_>>>()?;
        let lease = self.begin_lease(owner, tracks, KeyCollisionPolicy::Reject)?;
        for (preview, breakdown) in self.preview.tracks.iter_mut().zip(breakdowns) {
            let capacity = preview.keys.len() + usize::from(breakdown.insert);
            preview.prewarm(capacity);
            preview.tangent_recalc.reserve(capacity);
            preview.breakdown = Some(breakdown);
        }
        Ok(lease)
    }

    /// Recomputes all leased tween keys and affected tangents from Begin. Returns whether the
    /// projection differs from committed keys. Both successful and rejected updates reuse scratch.
    pub fn update_lease_breakdown(&mut self, lease: LeaseId, factor: f64) -> Result<bool> {
        self.validate_lease(lease)?;
        validate_breakdown_factor(factor)?;
        let seq = self.next_preview_seq()?;
        let active = self
            .preview
            .active
            .as_ref()
            .expect("validated active preview");
        let tracks = &mut self.preview.tracks[..active.tracks];
        if tracks.is_empty() {
            return Err(CoreError::EditRejected("lease is not a breakdown scrub"));
        }
        for preview in &mut *tracks {
            preview.stage_breakdown(factor)?;
        }
        let mut changed = false;
        for preview in tracks {
            preview.publish(active.policy);
            preview.track_preview_rev = seq;
            changed |= preview
                .keys
                .iter()
                .any(|key| key.id == EPHEMERAL_KEY || !same_key(key.begin, key.current));
        }
        self.preview_seq = seq;
        Ok(changed)
    }

    pub fn validate_lease(&self, lease: LeaseId) -> Result<()> {
        if lease.instance_id != self.instance_id()
            || lease.doc_id != self.doc_id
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
            scale_curve_key(key.begin, previous, pivot, factor)
        })
    }

    /// Ends a lease and returns a proposal tied to its Begin history head.
    pub fn commit_lease(&mut self, lease: LeaseId) -> Result<CommitProposal> {
        self.validate_lease(lease)?;
        let mut proposal = self.proposal();
        if let Some(multi) = self.preview.multi() {
            let mut delta = EditDelta::new(self, Vec::new());
            multi.append_delta(self, &mut delta)?;
            proposal.additional = Some(Box::new(delta));
        }
        self.invalidate_preview()?;
        Ok(proposal)
    }

    fn proposal(&self) -> CommitProposal {
        let curves = self
            .preview
            .active_tracks()
            .iter()
            .map(|preview| {
                let projected = preview.projected();
                let mut keys = Vec::with_capacity(projected.times.len());
                let mut inserted_keys = Vec::new();
                for (i, &id) in projected.dense_to_key().iter().enumerate() {
                    let key = CurveKey {
                        tick: projected.times[i],
                        value: projected.values[i],
                        tangent: projected.tangents[i],
                        pre_value: projected.samples().pre_values().by_key(id),
                    };
                    if id == EPHEMERAL_KEY {
                        inserted_keys.push(key);
                    } else {
                        keys.push((id, key));
                    }
                }
                ProposedCurveEdit {
                    track: preview.track.expect("active preview track"),
                    keys,
                    inserted_keys,
                    survivor_map: projected.survivor_map.clone(),
                }
            })
            .collect();
        CommitProposal {
            stamp: self.stamp(),
            curves,
            additional: None,
        }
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
            let entry = self
                .tracks
                .get(track)
                .ok_or(CoreError::InvalidHandle("track"))?;
            let TrackKind::Curve(curve) = &entry.kind else {
                return Err(CoreError::TrackKindMismatch { track });
            };
            let preview = &mut self.preview.tracks[index];
            return Ok(preview.projected.query_modified_bounds(
                curve,
                preview.default_value,
                min,
                max,
            ));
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
            ResolvedCurveTrack::Preview(preview) => {
                let curve = self.curve_track(track)?;
                let samples = preview.projected.samples();
                let query = |lo, hi| {
                    preview
                        .projected
                        .envelope
                        .query_range_bounds_cached(samples, lo, hi)
                };
                if curve.modifiers().is_empty() {
                    return Ok(query(min, max));
                }
                Ok(range_bounds_with_modifiers(
                    samples,
                    preview.default_value,
                    curve.modifiers(),
                    min,
                    max,
                    |lo, hi| {
                        base_bounds_with_extrapolation(
                            samples,
                            preview.default_value,
                            [curve.pre_extrapolation, curve.post_extrapolation],
                            lo,
                            hi,
                            query,
                        )
                    },
                ))
            }
            ResolvedCurveTrack::Committed(curve) => Ok(curve.query_range_bounds_cached(min, max)),
        }
    }

    fn update_preview(
        &mut self,
        lease: LeaseId,
        track: TrackId,
        transform: impl FnMut(PreviewKey, Option<CurveKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        self.validate_lease(lease)?;
        if self.preview.multi().is_some() {
            return Err(CoreError::EditRejected("expected scalar lease"));
        }
        let index = self
            .preview
            .track_index(track)
            .ok_or(CoreError::InvalidHandle("track in preview"))?;
        let seq = self.next_preview_seq()?;
        let policy = self
            .preview
            .active
            .as_ref()
            .expect("validated active preview")
            .policy;
        let preview = &mut self.preview.tracks[index];
        preview.stage(policy, transform)?;
        preview.publish(policy);
        preview.track_preview_rev = seq;
        self.preview.require_full();
        self.preview_seq = seq;
        Ok(())
    }

    /// Stages all participating curves before replacing any part of the active projection.
    pub(crate) fn update_lease_curves(
        &mut self,
        lease: LeaseId,
        mut transform: impl FnMut(TrackId, PreviewKey, Option<CurveKey>) -> Result<CurveKey>,
    ) -> Result<()> {
        self.validate_lease(lease)?;
        let seq = self.next_preview_seq()?;
        let active = self
            .preview
            .active
            .as_ref()
            .expect("validated active preview");
        let tracks = &mut self.preview.tracks[..active.tracks];
        for preview in &mut *tracks {
            let id = preview.track.expect("active preview track");
            preview.stage(active.policy, |key, previous| transform(id, key, previous))?;
        }
        if tracks.iter().any(PreviewCurveTrack::staged_changed) {
            for preview in tracks {
                preview.publish(active.policy);
                preview.track_preview_rev = seq;
            }
            self.preview.require_full();
            self.preview_seq = seq;
        }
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

pub(crate) fn scale_curve_key(
    key: CurveKey,
    previous: Option<CurveKey>,
    pivot: Tick,
    factor: f64,
) -> Result<CurveKey> {
    let mut scaled = if factor < 0.0 {
        reverse_curve_key(key, previous)
    } else {
        key
    };
    let tick = scale_offset(i128::from(pivot.0), key.tick.diff_i128(pivot), factor)?;
    scaled.tick = Tick(i64::try_from(tick).map_err(|_| CoreError::ArithmeticOverflow)?);
    scaled.tangent.in_dt *= factor.abs();
    scaled.tangent.out_dt *= factor.abs();
    Ok(scaled)
}

pub(crate) fn reverse_curve_key(mut key: CurveKey, previous: Option<CurveKey>) -> CurveKey {
    let original = key.tangent;
    let interpolation = previous.map_or(original.interpolation, |key| key.tangent.interpolation);
    let incoming = previous
        .filter(|key| key.tangent.interpolation == Interpolation::Constant)
        .map_or(key.pre_value.unwrap_or(key.value), |key| key.value);
    key.pre_value = Some(key.value);
    key.value = incoming;
    key.tangent = KeyTangent {
        in_dt: -original.out_dt,
        in_dv: original.out_dv,
        out_dt: -original.in_dt,
        out_dv: original.in_dv,
        interpolation: reverse_interpolation(interpolation),
        tangent_mode: original.tangent_mode,
        flags: original.flags,
    };
    key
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

#[derive(Clone, Copy, Debug)]
pub(crate) struct BreakdownKnot {
    index: usize,
    insert: bool,
    left: f64,
    right: f64,
    key: CurveKey,
    smooth_mode: CurveSmoothMode,
    cyclic_handles: bool,
}

impl BreakdownKnot {
    pub(crate) fn new(
        curve: &CurveTrack,
        at_tick: Tick,
        tangent_mode: Option<TangentMode>,
    ) -> Result<Self> {
        let (index, insert) = match curve.times().binary_search(&at_tick) {
            Ok(index) => (index, false),
            Err(index) => (index, true),
        };
        let right = index + usize::from(!insert);
        if index == 0 || right >= curve.times().len() {
            return Err(CoreError::EditRejected(
                "breakdown needs keys on both sides of the target tick",
            ));
        }
        let mut key = if insert {
            CurveKey::new(at_tick, 0.0, KeyTangent::default())
        } else {
            curve.key_at(index)
        };
        if let Some(mode) = tangent_mode {
            key.tangent.tangent_mode = mode;
        }
        Ok(Self {
            index,
            insert,
            left: curve.values()[index - 1],
            right: curve.values()[right],
            key,
            smooth_mode: curve.smooth_mode,
            cyclic_handles: curve.cyclic_handles,
        })
    }

    pub(crate) fn inserted_index(self) -> Option<usize> {
        self.insert.then_some(self.index)
    }

    pub(crate) fn apply(
        self,
        keys: &mut Vec<CurveKey>,
        factor: f64,
        recalc: &mut TangentRecalc,
    ) -> Result<()> {
        let mut key = self.key;
        key.value = lerp(self.left, self.right, factor);
        if !key.value.is_finite() {
            // The fused evaluation can retain a representable overshoot after cancellation.
            key.value = libm::fma(factor, self.right - self.left, self.left);
        }
        if self.insert {
            keys.insert(self.index, key);
        } else {
            keys[self.index] = key;
        }
        recalc.run(keys, [self.index], self.smooth_mode, self.cyclic_handles)
    }
}

pub(crate) fn validate_breakdown_factor(factor: f64) -> Result<()> {
    if !factor.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("breakdown factor"));
    }
    Ok(())
}

/// Shared tangent staging for authored changes and live tween scrubs.
#[derive(Debug, Default)]
pub(crate) struct TangentRecalc {
    times: Vec<Tick>,
    values: Vec<f64>,
    tangents: Vec<KeyTangent>,
    affected: Vec<RecalcSides>,
    pending: Vec<usize>,
    scratch: TangentScratch,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RecalcSides {
    #[default]
    None,
    In,
    Out,
    Both,
}

impl TangentRecalc {
    fn reserve(&mut self, capacity: usize) {
        reserve(&mut self.times, capacity);
        reserve(&mut self.values, capacity);
        reserve(&mut self.tangents, capacity);
        reserve(&mut self.affected, capacity);
        reserve(&mut self.pending, capacity);
        self.scratch.reserve(capacity);
    }

    pub(crate) fn run(
        &mut self,
        keys: &mut [CurveKey],
        edited: impl IntoIterator<Item = usize>,
        smooth_mode: CurveSmoothMode,
        cyclic_handles: bool,
    ) -> Result<()> {
        let Some(last) = keys.len().checked_sub(1) else {
            return Ok(());
        };
        let cyclic =
            cyclic_handles && last >= 2 && auto_continuous(keys[0]) && auto_continuous(keys[last]);
        self.affected.clear();
        self.affected.resize(keys.len(), RecalcSides::None);
        self.pending.clear();
        for index in edited {
            self.mark(index, RecalcSides::Both);
            if index > 0 {
                self.mark(index - 1, RecalcSides::Out);
            }
            if index < last {
                self.mark(index + 1, RecalcSides::In);
            }
            // Changing an endpoint's mode or continuity can open or close the seam.
            if cyclic_handles && last >= 2 && (index == 0 || index == last) {
                self.mark(0, RecalcSides::Both);
                self.mark(last, RecalcSides::Both);
                self.mark(1, RecalcSides::In);
                self.mark(last - 1, RecalcSides::Out);
            }
        }
        if cyclic && self.touches_seam(last) {
            self.mark(0, RecalcSides::Both);
            self.mark(last, RecalcSides::Both);
        }
        if smooth_mode == CurveSmoothMode::ContinuousAccel {
            while let Some(index) = self.pending.pop() {
                if !auto_continuous(keys[index]) {
                    continue;
                }
                if cyclic && (index == 0 || index == last) {
                    self.mark(0, RecalcSides::Both);
                    self.mark(last, RecalcSides::Both);
                }
                for neighbor in [index.checked_sub(1), (index < last).then_some(index + 1)]
                    .into_iter()
                    .flatten()
                {
                    if auto_continuous(keys[neighbor]) {
                        self.mark(neighbor, RecalcSides::Both);
                    }
                }
            }
        }
        self.times.clear();
        self.values.clear();
        self.tangents.clear();
        for key in &*keys {
            self.times.push(key.tick);
            self.values.push(key.value);
        }
        for (i, key) in keys.iter().copied().enumerate() {
            let sides = self.affected[i];
            let tangent = match sides {
                RecalcSides::None => KeyTangent {
                    tangent_mode: TangentMode::Free,
                    flags: TangentFlags::WEIGHTED,
                    ..key.tangent
                },
                RecalcSides::In | RecalcSides::Out
                    if i > 0 && i < last && fixed_auto_boundary(key) =>
                {
                    self.stage_boundary_handle(keys, i, sides)?
                }
                _ => key.tangent,
            };
            self.tangents.push(tangent);
        }
        let cyclic = cyclic && self.touches_seam(last);
        recalc_tangents_with_scratch(
            &self.times,
            &self.values,
            |i| keys[i].pre_value,
            &mut self.tangents,
            smooth_mode,
            cyclic,
            &mut self.scratch,
        )?;
        for (i, key) in keys.iter_mut().enumerate() {
            match self.affected[i] {
                RecalcSides::None => {}
                RecalcSides::In
                    if matches!(
                        key.tangent.tangent_mode,
                        TangentMode::Aligned | TangentMode::Free
                    ) =>
                {
                    key.tangent.in_dt = self.tangents[i].in_dt;
                    key.tangent.in_dv = self.tangents[i].in_dv;
                }
                RecalcSides::Out
                    if matches!(
                        key.tangent.tangent_mode,
                        TangentMode::Aligned | TangentMode::Free
                    ) =>
                {
                    key.tangent.out_dt = self.tangents[i].out_dt;
                    key.tangent.out_dv = self.tangents[i].out_dv;
                }
                _ => {
                    key.tangent = KeyTangent {
                        tangent_mode: key.tangent.tangent_mode,
                        flags: key.tangent.flags,
                        ..self.tangents[i]
                    };
                }
            }
            key.validate()?;
        }
        Ok(())
    }

    // Discontinuous and vector knots decouple neighboring chains. Recompute just the
    // affected handle and make it a fixed boundary for the continuous solve.
    fn stage_boundary_handle(
        &mut self,
        keys: &[CurveKey],
        index: usize,
        side: RecalcSides,
    ) -> Result<KeyTangent> {
        let incoming = side == RecalcSides::In;
        let from = index - usize::from(incoming);
        let local = usize::from(incoming);
        let mut handles = [keys[from].tangent, keys[from + 1].tangent];
        handles[1 - local].tangent_mode = TangentMode::Free;
        handles[1 - local].flags |= TangentFlags::WEIGHTED;
        recalc_tangents_with_scratch(
            &self.times[from..=from + 1],
            &self.values[from..=from + 1],
            |i| keys[from + i].pre_value,
            &mut handles,
            CurveSmoothMode::LocalAuto,
            false,
            &mut self.scratch,
        )?;
        let mut tangent = keys[index].tangent;
        if incoming {
            tangent.in_dt = handles[local].in_dt;
            tangent.in_dv = handles[local].in_dv;
        } else {
            tangent.out_dt = handles[local].out_dt;
            tangent.out_dv = handles[local].out_dv;
        }
        tangent.tangent_mode = TangentMode::Free;
        tangent.flags |= TangentFlags::WEIGHTED;
        Ok(tangent)
    }

    fn touches_seam(&self, last: usize) -> bool {
        self.affected[0] != RecalcSides::None || self.affected[last] != RecalcSides::None
    }

    fn mark(&mut self, index: usize, sides: RecalcSides) {
        let affected = &mut self.affected[index];
        if *affected == RecalcSides::None {
            *affected = sides;
            self.pending.push(index);
        } else if *affected != sides {
            *affected = RecalcSides::Both;
        }
    }
}

fn fixed_auto_boundary(key: CurveKey) -> bool {
    matches!(
        key.tangent.tangent_mode,
        TangentMode::Vector | TangentMode::Auto | TangentMode::AutoClamped
    ) && !auto_continuous(key)
}

#[allow(clippy::float_cmp)] // Exact branch equality is the tangent solver's continuity rule.
fn auto_continuous(key: CurveKey) -> bool {
    matches!(
        key.tangent.tangent_mode,
        TangentMode::Auto | TangentMode::AutoClamped
    ) && key.pre_value.is_none_or(|value| value == key.value)
}

pub(crate) fn validate_curve_key(key: CurveKey) -> Result<()> {
    key.validate()
}

fn reserve<T>(items: &mut Vec<T>, capacity: usize) {
    if items.capacity() < capacity {
        items.reserve(capacity - items.len());
    }
}

// Conservative per-key reservation includes both dense views, sorted indices,
// sparse incoming values and envelope levels. Automatic edits also reserve
// the full solver workspace for zero-allocation promotion.
fn mirror_budget(keys: usize, auto: bool) -> usize {
    let bytes = size_of::<PreviewKey>()
        + size_of::<CurveKey>()
        + size_of::<KeyTangent>()
        + size_of::<(KeyId, usize)>()
        + size_of::<(Tick, f64, KeyId, (KeyId, f64), (KeyId, KeyId), usize)>()
        + 64
        + if auto { size_of::<CurveKey>() + 256 } else { 0 };
    2048usize.saturating_add(keys.saturating_mul(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocId;
    use alloc::vec;

    fn add_curve(doc: &mut TimelineDoc) -> (TrackId, KeyId) {
        let mut curve = CurveTrack::default();
        let [id, ..] = [0, 10, 20].map(|t| {
            curve
                .insert_key(CurveKey::new(Tick(t), t as f64, KeyTangent::default()))
                .unwrap()
        });
        (doc.add_track(None, TrackKind::Curve(curve)).unwrap(), id)
    }

    #[test]
    fn failed_second_track_does_not_publish_first_collision() {
        let mut doc = TimelineDoc::new(DocId(920));
        let [(a, x), (b, y)] = core::array::from_fn(|_| add_curve(&mut doc));
        let lease = doc
            .begin_local_lease(
                SessionId(1),
                &[(a, vec![x]), (b, vec![y])],
                LocalEditIntent {
                    recalculate_tangents: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let stamp = doc.active_preview_stamp();
        let collide = |k: PreviewKey| CurveKey {
            tick: Tick(10),
            ..k.begin
        };
        assert!(
            doc.update_local_lease(lease, |t, k| if t == a {
                Ok(collide(k))
            } else {
                Err(CoreError::ArithmeticOverflow)
            })
            .is_err()
        );
        assert_eq!(doc.active_preview_stamp(), stamp);
        assert!(!doc.preview.tracks[0].projected.has_collisions());
        doc.update_local_lease(lease, |t, k| Ok(if t == a { collide(k) } else { k.begin }))
            .unwrap();
        assert!(doc.preview.tracks[0].projected.has_collisions());
    }

    #[test]
    fn full_and_breakdown_leases_index_every_preview_source() {
        use crate::eval::{
            BlendMode, CompiledCurvePlan, CurveEvalRequest, EvalReadView, PlaybackParams,
            PlaybackScratch,
        };
        let mut doc = TimelineDoc::new(DocId(921));
        let mut ids = (0..128).map(|_| add_curve(&mut doc)).collect::<Vec<_>>();
        ids.reverse();
        let tracks = ids.iter().map(|p| p.0).collect::<Vec<_>>();
        let requests = tracks
            .iter()
            .enumerate()
            .map(|(slot, &track)| CurveEvalRequest {
                track,
                slot,
                weight: 1.,
                blend: BlendMode::Override,
            })
            .collect::<Vec<_>>();
        let plan = CompiledCurvePlan::compile(&doc, &requests, 128).unwrap();
        let mut scratch = PlaybackScratch::new();
        scratch.prepare(&plan.requirements()).unwrap();
        for breakdown in [false, true] {
            let lease = if breakdown {
                let lease = doc
                    .begin_breakdown_lease(SessionId(1), &tracks, Tick(10), None)
                    .unwrap();
                doc.update_lease_breakdown(lease, 0.25).unwrap();
                lease
            } else {
                doc.begin_lease(SessionId(1), &tracks, KeyCollisionPolicy::Reject)
                    .unwrap()
            };
            for (j, id) in tracks.iter().enumerate() {
                assert_eq!(doc.preview.mirror_slots.get(id), Some(&j));
            }
            let params = PlaybackParams::new(Tick(10).into())
                .with_view(EvalReadView::from_view(&doc, ReadView::Preview(lease)).unwrap());
            let mut out = [0.; 128];
            let alloc = allocation_counter::measure(|| {
                plan.evaluate(&doc, params, &mut scratch, &[0.; 128], &mut out)
                    .unwrap();
            });
            assert_eq!(alloc.bytes_total, 0);
            assert_eq!(
                out.map(f64::to_bits),
                [if breakdown { 5_f64 } else { 10. }; 128].map(f64::to_bits)
            );
            doc.cancel_lease(lease).unwrap();
        }
        doc.begin_local_lease(
            SessionId(1),
            &[(ids[0].0, vec![ids[0].1])],
            LocalEditIntent::default(),
        )
        .unwrap();
        assert_eq!(doc.preview.track_index(tracks[1]), None);
    }

    #[test]
    fn begin_lease_and_begin_breakdown_lease_reject_locked_tracks() {
        use crate::model::{TrackFlags, TrackProperties};

        let mut doc = TimelineDoc::new(DocId(922));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(20), 20.0, KeyTangent::default()))
            .unwrap();
        let track = doc.add_track(Some(group), TrackKind::Curve(curve)).unwrap();

        // Direct lock on track rejects both begin_lease and begin_breakdown_lease.
        doc.set_track_properties(
            track,
            TrackProperties {
                flags: TrackFlags::LOCKED,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            doc.begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject),
            Err(CoreError::LockedTrack(track))
        );
        assert_eq!(
            doc.begin_breakdown_lease(SessionId(1), &[track], Tick(10), None),
            Err(CoreError::LockedTrack(track))
        );
        assert_eq!(doc.preview().active_lease(), None);

        // Unlock track, lock ancestor group -> still rejected with LockedTrack(group).
        doc.set_track_properties(track, TrackProperties::default())
            .unwrap();
        doc.set_track_properties(
            group,
            TrackProperties {
                flags: TrackFlags::LOCKED,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            doc.begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject),
            Err(CoreError::LockedTrack(group))
        );
        assert_eq!(
            doc.begin_breakdown_lease(SessionId(1), &[track], Tick(10), None),
            Err(CoreError::LockedTrack(group))
        );
        assert_eq!(doc.preview().active_lease(), None);
    }
}
