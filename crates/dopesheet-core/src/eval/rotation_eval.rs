use alloc::vec::Vec;

use crate::curve::{QuatInterp, euler_to_quat, eval_quat_hermite_span, quat_slerp};
use crate::error::{CoreError, Result};
use crate::id::{ChannelGroupId, TrackId};
use crate::model::{ChannelGroup, QuatTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::{Tick, TickReal};

use super::cursor::{CursorBinding, EvalCursor, find_span, find_span_cached};
use super::{BatchBinding, BatchTracks, evaluate_curve_at};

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
    let (entry, track) = quat_entry(doc, track_id)?;
    let binding = CursorBinding::new(doc, track_id, entry);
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
    if track.interps()[index] == QuatInterp::CubicHermite {
        let next = index + 1;
        return Ok(eval_quat_hermite_span(
            (times[index], quats[index]),
            track.out_tangents()[index],
            (times[next], quats[next]),
            track.in_tangents()[next],
            time,
        ));
    }
    Ok(prepare_track_edge(track, index).sample(time))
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
struct CachedQuatSpan {
    edge: PreparedQuatEdge,
    seg_idx: u32,
    kind: QuatSpanKind,
}

const _: () = assert!(core::mem::size_of::<CachedQuatSpan>() <= 192);
const _: () = assert!(core::mem::align_of::<CachedQuatSpan>() == 64);

impl CachedQuatSpan {
    const EMPTY: Self = Self {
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
enum QuatWriteBlend {
    Replace,
    Slerp(f64),
}

#[derive(Clone, Copy, Debug)]
struct QuatWrite {
    track_index: usize,
    slot: usize,
    blend: QuatWriteBlend,
}

/// Compiled batch for committed quaternion tracks. Each active track is sampled
/// once per call, with Squad controls prepared when its active span changes.
///
/// Evaluation allocates `0 B`. Recompilation reuses storage for the unique tracks
/// and active writes, including when switching between direct writes and blends.
#[derive(Clone, Debug, Default)]
pub struct CompiledQuatBatch {
    binding: Option<BatchBinding>,
    output_len: usize,
    direct: bool,
    tracks: BatchTracks,
    spans: Vec<CachedQuatSpan>,
    values: Vec<[f64; 4]>,
    writes: Vec<QuatWrite>,
}

impl CompiledQuatBatch {
    pub const fn new() -> Self {
        Self {
            binding: None,
            output_len: 0,
            direct: false,
            tracks: BatchTracks::new(),
            spans: Vec::new(),
            values: Vec::new(),
            writes: Vec::new(),
        }
    }

    /// Checks the document instance and committed publication in constant time.
    pub fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
        self.binding == Some(BatchBinding::new(doc))
    }

    /// Minimum output length, including slots of inactive requests.
    pub const fn output_len(&self) -> usize {
        self.output_len
    }

    /// Number of distinct active tracks evaluated per frame.
    pub fn unique_track_count(&self) -> usize {
        self.spans.len()
    }

    /// Validates and compiles writes for the current committed publication.
    ///
    /// `MUTE` on a track or ancestor suppresses its writes. If any track in the
    /// document has `SOLO`, a writing track or one of its ancestors must have `SOLO`.
    /// A failed compilation leaves the batch uncompiled.
    #[allow(clippy::float_cmp)] // Only full-weight Override writes preserve the sampled sign.
    pub fn compile_into(&mut self, doc: &TimelineDoc, requests: &[QuatEvalRequest]) -> Result<()> {
        self.binding = None;
        self.output_len = 0;
        self.tracks.clear();
        self.spans.clear();
        self.writes.clear();

        let mut output_len = 0;
        let has_solo = doc.has_solo_track();
        let mut all_replace = true;
        for &request in requests {
            let end = request
                .slot
                .checked_add(1)
                .ok_or(CoreError::ArithmeticOverflow)?;
            output_len = output_len.max(end);
            if !request.weight.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("quaternion blend weight"));
            }
            let (entry, _) = quat_entry(doc, request.track)?;
            let weight = request.weight.clamp(0.0, 1.0);
            if weight == 0.0 || !quat_track_is_active(doc, entry, has_solo) {
                continue;
            }
            let blend = if request.blend == QuatBlendMode::Override && weight == 1.0 {
                QuatWriteBlend::Replace
            } else {
                all_replace = false;
                QuatWriteBlend::Slerp(weight)
            };
            self.writes.push(QuatWrite {
                track_index: self.tracks.intern(request.track),
                slot: request.slot,
                blend,
            });
        }

        let count = self.tracks.tracks.len();
        self.direct = all_replace && count == self.writes.len();
        self.spans.resize(count, CachedQuatSpan::EMPTY);
        self.values.resize(count, IDENTITY_QUAT);
        self.output_len = output_len;
        self.binding = Some(BatchBinding::new(doc));
        Ok(())
    }

    /// Samples at `time` and applies writes to `out` in place.
    ///
    /// Slots read by slerp must contain unit quaternions provided by the caller
    /// or an earlier write. Unwritten slots retain their values. Seed the slots
    /// before each call when blending against a fixed base pose.
    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        out: &mut [[f64; 4]],
    ) -> Result<()> {
        BatchBinding::validate(self.binding, doc)?;
        if out.len() < self.output_len {
            return Err(CoreError::CapacityExceeded {
                required: self.output_len,
                available: out.len(),
            });
        }

        let floor = time.floor_tick();
        let tracks = self.tracks.tracks.iter().zip(&mut self.spans);
        if self.direct {
            // With one write per track, the interning and write order coincide.
            for ((&track, span), write) in tracks.zip(&self.writes) {
                out[write.slot] = span.sample(doc, track, time, floor);
            }
        } else {
            for ((&track, span), value) in tracks.zip(&mut self.values) {
                *value = span.sample(doc, track, time, floor);
            }
            for write in &self.writes {
                let value = self.values[write.track_index];
                let slot = &mut out[write.slot];
                *slot = match write.blend {
                    QuatWriteBlend::Replace => value,
                    QuatWriteBlend::Slerp(weight) => quat_slerp(*slot, value, weight),
                };
            }
        }
        Ok(())
    }
}

fn quat_track_is_active(doc: &TimelineDoc, entry: &TrackEntry, has_solo: bool) -> bool {
    let mut solo = false;
    let mut current = Some(entry);
    while let Some(entry) = current {
        let flags = entry.properties().flags;
        if flags.contains(TrackFlags::MUTE) {
            return false;
        }
        solo |= flags.contains(TrackFlags::SOLO);
        current = entry.parent().and_then(|parent| doc.track(parent));
    }
    !has_solo || solo
}

#[cfg(test)]
#[path = "tests/rotation_group_batch.rs"]
mod tests;
