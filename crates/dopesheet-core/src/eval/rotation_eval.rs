use alloc::vec::Vec;

use crate::curve::{QuatInterp, euler_to_quat, eval_quat_hermite_span, quat_slerp};
use crate::error::{CoreError, Result};
use crate::id::{ChannelGroupId, TrackId};
use crate::model::{ChannelGroup, QuatTrack, TimelineDoc, TrackEntry, TrackKind};
use crate::time::{Tick, TickReal};

use super::cursor::{CursorBinding, EvalCursor, find_span, find_span_cached};
use super::curve_eval::WriteLayout;
use super::playback::{PlanMeta, check_capacity, plan_accessors};
use super::{
    BatchTracks, EvalPolicy, PlaybackParams, PlaybackRequirements, PlaybackScratch,
    evaluate_curve_at,
};

const IDENTITY_QUAT: [f64; 4] = [0.0, 0.0, 0.0, 1.0];

/// Edge storage shared with the quaternion math kernel in `curve/rotation.rs`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct PreparedQuatEdge {
    pub(crate) t0: Tick,
    pub(crate) t1: Tick,
    pub(crate) inv_span: f64,
    pub(crate) dt_ticks: f64,
    pub(crate) q0: [f64; 4],
    pub(crate) q1: [f64; 4],
    pub(crate) c0: [f64; 4],
    pub(crate) c1: [f64; 4],
    pub(crate) edge_dot: f64,
    pub(crate) control_dot: f64,
    pub(crate) interpolation: QuatInterp,
}

impl PreparedQuatEdge {
    const EMPTY: Self = Self {
        t0: Tick::ZERO,
        t1: Tick::ZERO,
        inv_span: 0.0,
        dt_ticks: 0.0,
        q0: IDENTITY_QUAT,
        q1: IDENTITY_QUAT,
        c0: [0.0; 4],
        c1: [0.0; 4],
        edge_dot: 0.0,
        control_dot: 0.0,
        interpolation: QuatInterp::Constant,
    };
}

/// Samples a committed quaternion track. An empty track returns the identity rotation.
pub fn evaluate_quat_at(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    cursor: Option<&mut EvalCursor>,
) -> Result<[f64; 4]> {
    evaluate_quat_at_view(doc, track_id, time, crate::ReadView::Committed, cursor)
}

/// Sample a rotation through the requested projection with an explicitly bound cursor.
pub fn evaluate_quat_at_view(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    view: crate::ReadView,
    cursor: Option<&mut EvalCursor>,
) -> Result<[f64; 4]> {
    let (entry, committed) = quat_entry(doc, track_id)?;
    let track = doc.resolve_quat_track(track_id, view)?;
    let mut binding = CursorBinding::new(doc, track_id, entry);
    if !core::ptr::eq(track, committed) {
        binding.preview_seq = doc.preview_seq();
    }
    let times = track.times();
    let quats = track.quats();
    let held = match times {
        [] => Some(IDENTITY_QUAT),
        [first, ..] if time <= (*first).into() => Some(quats[0]),
        [.., last] if time >= (*last).into() => quats.last().copied(),
        _ => None,
    };
    if let Some(value) = held {
        if let Some(cursor) = cursor {
            cursor.record_sample(binding, time);
        }
        return Ok(value);
    }
    let index = find_span(times, time, time, binding, cursor);
    Ok(sample_quat_span(track, index, time))
}

#[inline]
fn sample_quat_span(track: &QuatTrack, index: usize, time: TickReal) -> [f64; 4] {
    if track.interps()[index] == QuatInterp::CubicHermite {
        let times = track.times();
        let quats = track.quats();
        let next = index + 1;
        return eval_quat_hermite_span(
            (times[index], quats[index]),
            track.out_tangents()[index],
            (times[next], quats[next]),
            track.in_tangents()[next],
            time,
        );
    }
    prepare_track_edge(track, index).sample(time)
}

#[cfg(feature = "edit")]
#[inline]
fn sample_quat_track_direct(track: &QuatTrack, time: TickReal, floor: Tick) -> [f64; 4] {
    let times = track.times();
    let quats = track.quats();
    match times {
        [] => IDENTITY_QUAT,
        [_] => quats[0],
        [first, ..] if floor < *first => quats[0],
        [.., last] if floor >= *last => quats[times.len() - 1],
        _ => {
            let mut seg_idx = EvalCursor::NO_SPAN;
            let index = find_span_cached(times, floor, &mut seg_idx);
            sample_quat_span(track, index, time)
        }
    }
}

#[inline]
fn sample_quat_source(
    doc: &TimelineDoc,
    track: TrackId,
    span: &mut CachedQuatSpan,
    time: TickReal,
    floor: Tick,
    view: super::EvalReadView,
) -> [f64; 4] {
    #[cfg(feature = "edit")]
    if matches!(view, super::EvalReadView::Preview(_)) {
        // Preview samples never enter the committed span cache.
        let (_, committed) = quat_entry(doc, track).expect("validated compiled quaternion track");
        let resolved = doc
            .resolve_quat_track(track, crate::ReadView::ActivePreview)
            .expect("validated compiled quaternion track");
        if !core::ptr::eq(resolved, committed) {
            return sample_quat_track_direct(resolved, time, floor);
        }
    }
    #[cfg(not(feature = "edit"))]
    let _ = view;
    span.sample(doc, track, time, floor)
}

fn quat_entry(doc: &TimelineDoc, track: TrackId) -> Result<(&TrackEntry, &QuatTrack)> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Quat(quats) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    Ok((entry, quats))
}

fn prepare_track_edge(track: &QuatTrack, index: usize) -> PreparedQuatEdge {
    let times = track.times();
    let quats = track.quats();
    let key = |index: usize| (times[index], quats[index]);
    let interpolation = track.interps()[index];
    let (previous, next) = if interpolation == QuatInterp::Squad {
        (
            index.checked_sub(1).map(key),
            (index + 2 < times.len()).then(|| key(index + 2)),
        )
    } else {
        (None, None)
    };
    let derivatives = if interpolation == QuatInterp::CubicHermite {
        [track.out_tangents()[index], track.in_tangents()[index + 1]]
    } else {
        [[0.0; 4]; 2]
    };
    PreparedQuatEdge::prepare(
        previous,
        key(index),
        key(index + 1),
        next,
        interpolation,
        derivatives,
    )
}

/// Samples the three scalar axes of a committed Euler group and composes its rotation.
pub fn evaluate_euler_group_to_quat(
    doc: &TimelineDoc,
    group_id: ChannelGroupId,
    time: TickReal,
    mut cursors: Option<&mut [EvalCursor; 3]>,
) -> Result<[f64; 4]> {
    let &ChannelGroup::Euler {
        tracks,
        order,
        unit,
    } = doc
        .channel_group(group_id)
        .ok_or(CoreError::InvalidHandle("channel group"))?
    else {
        return Err(CoreError::EditRejected("expected an Euler channel group"));
    };
    let mut angles = [0.0; 3];
    for (axis, track) in tracks.into_iter().enumerate() {
        let cursor = cursors.as_deref_mut().map(|cursors| &mut cursors[axis]);
        angles[axis] = evaluate_curve_at(doc, track, time, cursor)?;
    }
    Ok(euler_to_quat(angles, order, unit))
}

/// How a quaternion sample contributes to an output slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuatBlendMode {
    /// Assign the sampled quaternion at full weight. Use shortest-arc slerp at partial weight.
    Override,
    /// Use shortest-arc slerp, keeping the sample's sign aligned to the current slot at full weight.
    Slerp,
}

/// A weighted quaternion write. Requests that share a slot run in slice order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuatEvalRequest {
    pub track: TrackId,
    pub slot: usize,
    /// Finite blend factor, clamped to `[0, 1]`. Zero skips the write.
    pub weight: f64,
    pub blend: QuatBlendMode,
}

#[derive(Clone, Copy, Debug)]
enum QuatSpanKind {
    Empty,
    Edge,
    Before,
    After,
    Held,
}

/// One prepared span per unique quaternion track. Held spans use `edge.t0` as
/// the boundary and `edge.q0` as the held value.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
pub(super) struct CachedQuatSpan {
    edge: PreparedQuatEdge,
    seg_idx: u32,
    kind: QuatSpanKind,
}

const _: () = assert!(core::mem::size_of::<CachedQuatSpan>() <= 192);
const _: () = assert!(core::mem::align_of::<CachedQuatSpan>() == 64);

impl CachedQuatSpan {
    pub(super) const EMPTY: Self = Self {
        edge: PreparedQuatEdge::EMPTY,
        seg_idx: EvalCursor::NO_SPAN,
        kind: QuatSpanKind::Empty,
    };

    #[inline]
    fn sample(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        time: TickReal,
        floor: Tick,
    ) -> [f64; 4] {
        match self.kind {
            QuatSpanKind::Edge if self.edge.t0 <= floor && floor < self.edge.t1 => {
                self.edge.sample(time)
            }
            QuatSpanKind::Before if floor < self.edge.t0 => self.edge.q0,
            QuatSpanKind::After if floor >= self.edge.t0 => self.edge.q0,
            QuatSpanKind::Held => self.edge.q0,
            _ => self.refill(doc, track, time, floor),
        }
    }

    #[cold]
    #[inline(never)]
    fn refill(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        time: TickReal,
        floor: Tick,
    ) -> [f64; 4] {
        let (_, track) = quat_entry(doc, track).expect("validated compiled quaternion track");
        let times = track.times();
        let quats = track.quats();
        let (kind, boundary, value) = match times {
            [] => (QuatSpanKind::Held, Tick::ZERO, IDENTITY_QUAT),
            [_] => (QuatSpanKind::Held, Tick::ZERO, quats[0]),
            [first, ..] if floor < *first => (QuatSpanKind::Before, *first, quats[0]),
            [.., last] if floor >= *last => (QuatSpanKind::After, *last, quats[times.len() - 1]),
            _ => {
                let index = find_span_cached(times, floor, &mut self.seg_idx);
                self.edge = prepare_track_edge(track, index);
                self.kind = QuatSpanKind::Edge;
                return self.edge.sample(time);
            }
        };
        self.kind = kind;
        self.edge.t0 = boundary;
        self.edge.q0 = value;
        value
    }
}

#[derive(Clone, Copy, Debug)]
struct QuatWrite {
    request: usize,
    source: usize,
    slot: usize,
    weight: f64,
    blend: QuatBlendMode,
    solo: bool,
}

/// Immutable quaternion topology shared across concurrent readers.
/// Committed samples use per-reader span caches; active preview tracks are
/// resolved directly from the preview lease without polluting committed caches.
#[derive(Clone, Debug)]
pub struct CompiledQuatPlan {
    meta: Option<PlanMeta>,
    output_len: usize,
    tracks: Vec<TrackId>,
    writes: Vec<QuatWrite>,
    layout: WriteLayout,
    active_sources: usize,
}

impl CompiledQuatPlan {
    plan_accessors!();

    const fn empty() -> Self {
        Self {
            meta: None,
            output_len: 0,
            tracks: Vec::new(),
            writes: Vec::new(),
            layout: WriteLayout::Blend,
            active_sources: 0,
        }
    }

    pub fn compile(doc: &TimelineDoc, requests: &[QuatEvalRequest]) -> Result<Self> {
        Self::compile_with_policy(doc, requests, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut plan = Self::empty();
        plan.build(doc, requests, policy, &mut BatchTracks::new())?;
        Ok(plan)
    }

    #[allow(clippy::float_cmp)] // Full-weight override copies the sampled sign.
    fn build(
        &mut self,
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        policy: EvalPolicy,
        tracks: &mut BatchTracks,
    ) -> Result<()> {
        self.meta = None;
        self.output_len = 0;
        self.writes.clear();
        self.active_sources = 0;
        self.tracks.clear();
        let mut output_len = 0;
        for request in requests {
            let end = request
                .slot
                .checked_add(1)
                .ok_or(CoreError::ArithmeticOverflow)?;
            output_len = output_len.max(end);
            if !request.weight.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("quaternion blend weight"));
            }
            quat_entry(doc, request.track)?;
        }
        let static_solo = policy.static_solo(doc, requests.iter().map(|r| r.track), tracks);
        tracks.clear();
        let mut solo = static_solo;
        let mut direct = true;
        for (index, request) in requests.iter().enumerate() {
            let eligibility = policy.eligibility(doc, request.track);
            if !eligibility.contributes(static_solo) {
                continue;
            }
            let weight = request.weight.clamp(0.0, 1.0);
            solo |= eligibility.solo_eligible && weight != 0.0;
            direct &= request.blend == QuatBlendMode::Override && weight == 1.0;
            self.writes.push(QuatWrite {
                request: index,
                source: tracks.intern(request.track),
                slot: request.slot,
                blend: request.blend,
                weight,
                solo: eligibility.solo_eligible,
            });
        }
        self.tracks.extend_from_slice(&tracks.tracks);
        self.layout = if direct
            && self.tracks.len() == self.writes.len()
            && (!solo || self.writes.iter().all(|write| write.solo))
        {
            WriteLayout::Direct
        } else {
            WriteLayout::Blend
        };
        tracks.clear();
        for write in &self.writes {
            if write.weight != 0.0 && (!solo || write.solo) {
                tracks.intern(self.tracks[write.source]);
            }
        }
        self.active_sources = tracks.tracks.len();
        self.output_len = output_len;
        let req = PlaybackRequirements::quaternion(self.tracks.len(), requests.len(), output_len);
        self.meta = Some(PlanMeta::new(doc, policy, req, static_solo)?);
        Ok(())
    }

    /// Request indices that contribute at the compiled weights, in blend order.
    /// Resolve solo before partitioning these writes into independent output shards.
    pub fn active_request_indices(&self) -> impl Iterator<Item = usize> + '_ {
        let solo = self
            .writes
            .iter()
            .any(|write| write.solo && write.weight != 0.0);
        self.writes
            .iter()
            .filter(move |write| write.weight != 0.0 && (!solo || write.solo))
            .map(|write| write.request)
    }

    /// Applies writes in place. Slerp reads unit quaternions from the destination.
    #[allow(clippy::float_cmp)]
    pub fn evaluate(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        scratch: &mut PlaybackScratch,
        out: &mut [[f64; 4]],
    ) -> Result<()> {
        let meta = self.metadata()?;
        meta.validate(doc)?;
        check_capacity(self.output_len, out.len())?;
        meta.bind(doc, params, scratch)?;
        let floor = params.time.floor_tick();
        let tracks = self.tracks.iter().zip(&mut scratch.quat_spans);
        if self.layout == WriteLayout::Direct && params.weights.is_none() && !params.sequence_solo {
            for ((&track, span), write) in tracks.zip(&self.writes) {
                out[write.slot] =
                    sample_quat_source(doc, track, span, params.time, floor, params.view);
            }
            return Ok(());
        }
        for write in &self.writes {
            let weight = params.weight(write.request, write.weight).clamp(0.0, 1.0);
            scratch.weights[write.request] = weight;
            scratch.solo |= write.solo && weight != 0.0;
        }
        for ((&track, span), value) in tracks.zip(&mut scratch.rotations) {
            *value = sample_quat_source(doc, track, span, params.time, floor, params.view);
        }
        for write in &self.writes {
            let weight = scratch.weights[write.request];
            if weight == 0.0 || (scratch.solo && !write.solo) {
                continue;
            }
            let value = scratch.rotations[write.source];
            let slot = &mut out[write.slot];
            *slot = if write.blend == QuatBlendMode::Override && weight == 1.0 {
                value
            } else {
                quat_slerp(*slot, value, weight)
            };
        }
        Ok(())
    }
}

/// Single-owner rotation player using the playback policy by default.
#[derive(Clone, Debug)]
pub struct CompiledQuatBatch {
    plan: CompiledQuatPlan,
    builder: BatchTracks,
    scratch: PlaybackScratch,
}

impl Default for CompiledQuatBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl CompiledQuatBatch {
    pub const fn new() -> Self {
        Self {
            plan: CompiledQuatPlan::empty(),
            builder: BatchTracks::new(),
            scratch: PlaybackScratch::new(),
        }
    }

    /// Borrows the current immutable plan after a successful compilation.
    pub fn plan(&self) -> Option<&CompiledQuatPlan> {
        self.plan.meta.map(|_| &self.plan)
    }

    pub fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
        self.plan.is_valid_for(doc)
    }

    pub const fn output_len(&self) -> usize {
        self.plan.output_len
    }

    pub fn unique_track_count(&self) -> usize {
        self.plan.active_sources
    }

    /// Uses the playback policy. A failed
    /// compilation leaves the player uncompiled.
    pub fn compile_into(&mut self, doc: &TimelineDoc, requests: &[QuatEvalRequest]) -> Result<()> {
        self.compile_with_policy(doc, requests, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        policy: EvalPolicy,
    ) -> Result<()> {
        self.plan.build(doc, requests, policy, &mut self.builder)?;
        self.scratch
            .prepare(&self.plan.requirements())
            .inspect_err(|_| self.plan.meta = None)
    }

    /// Applies writes in place. Slots read by slerp must contain unit
    /// quaternions supplied by the caller or an earlier write.
    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        out: &mut [[f64; 4]],
    ) -> Result<()> {
        self.plan
            .evaluate(doc, PlaybackParams::new(time), &mut self.scratch, out)
    }
}

#[cfg(test)]
#[path = "tests/rotation_group_batch.rs"]
mod tests;
