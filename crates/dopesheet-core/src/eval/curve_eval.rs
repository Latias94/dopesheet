use alloc::vec::Vec;

use crate::curve::{
    CubicValue, CurveModifier, Extrapolation, Interpolation, eval_modifier_time,
    eval_modifier_value, eval_span_at_real, extrapolation_endpoint_slope, lerp, map_extrapolation,
};
use crate::error::{CoreError, Result};
use crate::id::TrackId;
#[cfg(feature = "edit")]
use crate::model::preview::{ReadView, ResolvedCurveTrack};
use crate::model::{CurveSamples, CurveTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::{Tick, TickReal};

#[cfg(feature = "edit")]
use super::EvalReadView;
use super::cursor::{CursorBinding, EvalCursor, find_span, find_span_cached};
use super::playback::{PlanMeta, plan_accessors};
use super::policy::Eligibility;
use super::{
    BatchTracks, EvalPolicy, PlaybackParams, PlaybackRequirements, PlaybackScratch, SoloScope,
};

/// Samples a committed scalar curve independently of mixer track flags.
pub fn evaluate_curve_at(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    cursor: Option<&mut EvalCursor>,
) -> Result<f64> {
    let (entry, curve) = scalar_entry(doc, track_id)?;
    Ok(ScalarRead::new(doc, track_id, entry, curve).sample(time, cursor))
}

/// Samples a committed scalar curve's authored base spline without applying curve modifiers.
#[cfg(feature = "edit")]
pub(crate) fn evaluate_authored_curve_at(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
) -> Result<f64> {
    let (entry, curve) = scalar_entry(doc, track_id)?;
    Ok(ScalarRead::new(doc, track_id, entry, curve).sample_base(time, None))
}

/// Samples the scalar curve selected by the document's read-view rules.
#[cfg(feature = "edit")]
pub fn evaluate_curve_at_view(
    doc: &TimelineDoc,
    track_id: TrackId,
    view: ReadView,
    time: TickReal,
    cursor: Option<&mut EvalCursor>,
) -> Result<f64> {
    Ok(resolved_sampler(doc, track_id, view)?.sample(time, cursor))
}
#[cfg(feature = "edit")]
pub(crate) fn resolved_sampler(
    doc: &TimelineDoc,
    track_id: TrackId,
    view: ReadView,
) -> Result<ScalarRead<'_>> {
    let (entry, curve) = scalar_entry(doc, track_id)?;
    let read = ScalarRead::new(doc, track_id, entry, curve);
    Ok(match doc.resolve_curve_track(track_id, view)? {
        ResolvedCurveTrack::Preview(preview) => read.with_preview(preview, doc.preview_seq()),
        ResolvedCurveTrack::Committed(_) => read,
    })
}

fn scalar_entry(doc: &TimelineDoc, track: TrackId) -> Result<(&TrackEntry, &CurveTrack)> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Curve(curve) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    Ok((entry, curve))
}

pub(crate) struct ScalarRead<'a> {
    samples: CurveSamples<'a>,
    default_value: f64,
    extrapolation: [Extrapolation; 2],
    modifiers: &'a [CurveModifier],
    binding: CursorBinding,
}

impl<'a> ScalarRead<'a> {
    fn new(doc: &TimelineDoc, track: TrackId, entry: &TrackEntry, curve: &'a CurveTrack) -> Self {
        Self::from_curve(curve, CursorBinding::new(doc, track, entry))
    }

    #[cfg(feature = "edit")]
    fn with_preview(
        mut self,
        preview: &'a crate::model::preview::PreviewCurveTrack,
        seq: u64,
    ) -> Self {
        self.samples = preview.projected().samples();
        self.default_value = preview.default_value();
        self.binding.preview_seq = seq;
        self
    }

    fn from_curve(curve: &'a CurveTrack, binding: CursorBinding) -> Self {
        Self {
            samples: curve.samples(),
            default_value: curve.default_value(),
            extrapolation: [curve.pre_extrapolation, curve.post_extrapolation],
            modifiers: curve.modifiers(),
            binding,
        }
    }

    #[inline]
    pub(crate) fn sample(&self, time: TickReal, cursor: Option<&mut EvalCursor>) -> f64 {
        if self.modifiers.is_empty() {
            return self.sample_base(time, cursor);
        }
        let mapped = eval_modifier_time(self.modifiers, time);
        let mut cursor = cursor;
        let base = self.sample_base(mapped, cursor.as_deref_mut());
        if let Some(cursor) = cursor {
            cursor.record_time(time);
        }
        eval_modifier_value(self.modifiers, time, base)
    }

    #[inline]
    fn sample_base(&self, time: TickReal, cursor: Option<&mut EvalCursor>) -> f64 {
        let times = self.samples.times();
        let len = times.len();
        if len <= 1 {
            let value = if len == 0 {
                self.default_value
            } else {
                self.samples.values()[0]
            };
            return self.without_span(value, time, cursor);
        }
        let first = times[0];
        let last_idx = len - 1;
        let last = times[last_idx];
        if time < TickReal::from_tick(first) || time > TickReal::from_tick(last) {
            return self.sample_extrapolated(time, cursor);
        }
        let values = self.samples.values();
        if time == TickReal::from_tick(last) {
            return self.without_span(values[last_idx], time, cursor);
        }
        let left = find_span(times, time, time, self.binding, cursor);
        let right = left + 1;
        let t1 = times[right];
        let t0 = times[left];
        let v0 = values[left];
        if time == TickReal::from_tick(t0) {
            return v0;
        }
        let v1 = if self.samples.pre_values().entries().is_empty() {
            values[right]
        } else {
            self.incoming(right)
        };
        let tangents = self.samples.tangents();
        let right_tan = &tangents[right];
        let left_tan = &tangents[left];
        eval_span_at_real(t0, v0, left_tan, t1, v1, right_tan, time)
    }

    #[cold]
    #[inline(never)]
    fn sample_extrapolated(&self, time: TickReal, cursor: Option<&mut EvalCursor>) -> f64 {
        let times = self.samples.times();
        let last_index = times.len() - 1;
        let first = times[0];
        let last = times[last_index];
        let before = time < TickReal::from_tick(first);
        let [pre, post] = self.extrapolation;
        let mode = if before { pre } else { post };
        let delta = if mode == Extrapolation::CycleWithOffset {
            self.exact(last_index) - self.exact(0)
        } else {
            0.0
        };
        let slopes = if mode == Extrapolation::Linear {
            if before {
                [self.endpoint_slope(0, true), 0.0]
            } else {
                [0.0, self.endpoint_slope(last_index, false)]
            }
        } else {
            [0.0; 2]
        };
        let map = map_extrapolation(time, first, last, pre, post, delta, slopes);
        if matches!(mode, Extrapolation::Hold | Extrapolation::Linear) {
            let endpoint = if before {
                self.incoming(0)
            } else {
                self.exact(last_index)
            };
            let value = map.linear_slope.map_or(endpoint, |slope| {
                endpoint + slope * time.diff_f64(map.mapped_time)
            });
            return self.without_span(value, time, cursor);
        }
        let mapped = map.mapped_time;
        let offset = map.value_offset;
        let values = self.samples.values();
        let value = if mapped == TickReal::from_tick(last) {
            self.without_span(values[last_index], time, cursor)
        } else {
            let left = find_span(times, mapped, time, self.binding, cursor);
            let right = left + 1;
            let v0 = values[left];
            if mapped == TickReal::from_tick(times[left]) {
                v0
            } else {
                let tangents = self.samples.tangents();
                let v1 = if self.samples.pre_values().entries().is_empty() {
                    values[right]
                } else {
                    self.incoming(right)
                };
                eval_span_at_real(
                    times[left],
                    v0,
                    &tangents[left],
                    times[right],
                    v1,
                    &tangents[right],
                    mapped,
                )
            }
        };
        // Preserve exact knots, including negative zero, when there is no value offset.
        if offset == 0.0 { value } else { value + offset }
    }

    fn exact(&self, index: usize) -> f64 {
        self.samples.exact_value(index).expect("curve knot index")
    }

    fn incoming(&self, index: usize) -> f64 {
        self.samples
            .right_in_value(index)
            .expect("curve knot index")
    }

    fn without_span(&self, value: f64, time: TickReal, cursor: Option<&mut EvalCursor>) -> f64 {
        if let Some(cursor) = cursor {
            cursor.record_sample(self.binding, time);
        }
        value
    }

    fn endpoint_slope(&self, index: usize, before: bool) -> f64 {
        let times = self.samples.times();
        let tangent = self.samples.tangents()[index];
        let (left, handle) = if before {
            (0, (tangent.in_dt, tangent.in_dv))
        } else {
            (index - 1, (tangent.out_dt, tangent.out_dv))
        };
        extrapolation_endpoint_slope(
            Some(handle),
            (times[left], self.exact(left)),
            (times[left + 1], self.incoming(left + 1)),
        )
    }
}

const SPAN_EMPTY: u8 = 0;
const SPAN_CONST: u8 = 1;
const SPAN_LINEAR: u8 = 2;
const SPAN_STD_CUBIC: u8 = 3;

/// Cache-line-aligned (64-byte) active span descriptor owned per unique track inside
/// [`CompiledCurveBatch`].
///
/// While playback stays inside `[t0, t1)` of a constant, linear, held, or standard-1/3
/// cubic span, [`Self::try_sample`] evaluates directly from this contiguous L2-resident
/// record with zero pointer chases into `TimelineDoc`, zero `TrackEntry`/`Vec` touches,
/// and bit-for-bit identical precision to [`eval_span_at_real`].
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
pub(super) struct CachedSpan {
    t0: i64,
    t1: i64,
    span: f64,
    v0: f64,
    v1: f64,
    out_dv: f64,
    in_dv: f64,
    seg_idx: u32,
    kind: u8,
}

const _: () = assert!(core::mem::size_of::<CachedSpan>() == 64);

impl CachedSpan {
    pub(super) const EMPTY: Self = Self {
        t0: i64::MAX,
        t1: i64::MIN,
        span: 0.0,
        v0: 0.0,
        v1: 0.0,
        out_dv: 0.0,
        in_dv: 0.0,
        seg_idx: EvalCursor::NO_SPAN,
        kind: SPAN_EMPTY,
    };

    #[allow(clippy::inline_always)] // Keep span sampling in the batch loops.
    #[inline(always)]
    fn try_sample(&self, time: TickReal, floor: i64, is_exact_tick: bool) -> Option<f64> {
        if self.kind == SPAN_EMPTY || floor < self.t0 || floor >= self.t1 {
            return None;
        }
        if self.kind == SPAN_CONST || (floor == self.t0 && is_exact_tick) {
            return Some(self.v0);
        }
        let from_start = time.diff_f64(TickReal::from_tick(Tick(self.t0)));
        let to_end = TickReal::from_tick(Tick(self.t1)).diff_f64(time);
        if self.kind == SPAN_STD_CUBIC {
            let uv = if from_start <= to_end {
                let u = from_start / self.span;
                [u, 1.0 - u]
            } else {
                let v = to_end / self.span;
                [1.0 - v, v]
            };
            Some(CubicValue::new(self.v0, self.v1, self.out_dv, self.in_dv).at_parameter(uv))
        } else if from_start <= to_end {
            Some(lerp(self.v0, self.v1, from_start / self.span))
        } else {
            Some(lerp(self.v1, self.v0, to_end / self.span))
        }
    }
}

/// Refills `cached` from `doc` on a span boundary crossing or non-cached span kind,
/// returning the exact sampled value. Outlined to keep hot batch loops tiny in I-cache.
#[allow(clippy::float_cmp)]
#[inline(never)]
fn refill_and_sample_slot(
    doc: &TimelineDoc,
    track_slot: u32,
    time: TickReal,
    cached: &mut CachedSpan,
) -> f64 {
    let curve = compiled_curve(doc, track_slot);
    let times = curve.times();
    let len = times.len();
    if len <= 1 {
        let val = if len == 0 {
            curve.default_value()
        } else {
            curve.values()[0]
        };
        cached.t0 = i64::MIN;
        cached.t1 = i64::MAX;
        cached.v0 = val;
        cached.seg_idx = EvalCursor::NO_SPAN;
        cached.kind = SPAN_CONST;
        return val;
    }
    let first = times[0];
    let last_idx = len - 1;
    let last = times[last_idx];
    if time < TickReal::from_tick(first) {
        if curve.pre_extrapolation == Extrapolation::Hold {
            let val = if curve.pre_values().entries().is_empty() {
                curve.values()[0]
            } else {
                curve.right_in_value(0).expect("curve knot index")
            };
            cached.t0 = i64::MIN;
            cached.t1 = first.0;
            cached.v0 = val;
            cached.seg_idx = EvalCursor::NO_SPAN;
            cached.kind = SPAN_CONST;
            return val;
        }
        cached.kind = SPAN_EMPTY;
        return sample_curve_extrapolated(curve, time, &mut cached.seg_idx);
    }
    if time >= TickReal::from_tick(last) {
        if time == TickReal::from_tick(last) || curve.post_extrapolation == Extrapolation::Hold {
            let val = curve.values()[last_idx];
            cached.seg_idx = EvalCursor::NO_SPAN;
            if curve.post_extrapolation == Extrapolation::Hold {
                cached.t0 = last.0;
                cached.t1 = i64::MAX;
                cached.v0 = val;
                cached.kind = SPAN_CONST;
            } else {
                cached.kind = SPAN_EMPTY;
            }
            return val;
        }
        cached.kind = SPAN_EMPTY;
        return sample_curve_extrapolated(curve, time, &mut cached.seg_idx);
    }

    let left = find_span_cached(times, time.floor_tick(), &mut cached.seg_idx);
    let right = left + 1;
    let t1 = times[right];
    let t0 = times[left];
    let values = curve.values();
    let v0 = values[left];
    let v1 = if curve.pre_values().entries().is_empty() {
        values[right]
    } else {
        curve.right_in_value(right).expect("curve knot index")
    };
    let tangents = curve.tangents();
    let right_tan = &tangents[right];
    let left_tan = &tangents[left];
    let span_f =
        t1.0.checked_sub(t0.0)
            .map_or_else(|| t1.diff_i128(t0) as f64, |d| d as f64);

    match left_tan.interpolation {
        Interpolation::Constant => {
            cached.t0 = t0.0;
            cached.t1 = t1.0;
            cached.v0 = v0;
            cached.kind = SPAN_CONST;
            v0
        }
        Interpolation::Linear => {
            cached.t0 = t0.0;
            cached.t1 = t1.0;
            cached.span = span_f;
            cached.v0 = v0;
            cached.v1 = v1;
            cached.kind = SPAN_LINEAR;
            cached
                .try_sample(time, time.floor_tick().0, (time.0 as u64) == 0)
                .expect("populated linear span")
        }
        Interpolation::CubicBezier => {
            let third_tol = 3e-12 * span_f;
            if (left_tan.out_dt * 3.0 - span_f).abs() < third_tol
                && (-right_tan.in_dt * 3.0 - span_f).abs() < third_tol
            {
                cached.t0 = t0.0;
                cached.t1 = t1.0;
                cached.v0 = v0;
                if v0 == v1 && left_tan.out_dv == 0.0 && right_tan.in_dv == 0.0 {
                    cached.kind = SPAN_CONST;
                    return v0;
                }
                cached.span = span_f;
                cached.v1 = v1;
                cached.out_dv = left_tan.out_dv;
                cached.in_dv = right_tan.in_dv;
                cached.kind = SPAN_STD_CUBIC;
                cached
                    .try_sample(time, time.floor_tick().0, (time.0 as u64) == 0)
                    .expect("populated cubic span")
            } else {
                cached.kind = SPAN_EMPTY;
                if time == TickReal::from_tick(t0) {
                    v0
                } else {
                    eval_span_at_real(t0, v0, left_tan, t1, v1, right_tan, time)
                }
            }
        }
        Interpolation::Easing(_) => {
            cached.kind = SPAN_EMPTY;
            if time == TickReal::from_tick(t0) {
                v0
            } else {
                eval_span_at_real(t0, v0, left_tan, t1, v1, right_tan, time)
            }
        }
    }
}

#[inline]
fn compiled_curve(doc: &TimelineDoc, track_slot: u32) -> &CurveTrack {
    let entry = doc
        .track_by_slot(track_slot as usize)
        .expect("validated compiled track");
    let TrackKind::Curve(curve) = entry.kind() else {
        unreachable!("validated compiled curve track");
    };
    curve
}

#[cold]
#[inline(never)]
fn sample_curve_extrapolated(curve: &CurveTrack, time: TickReal, seg_idx: &mut u32) -> f64 {
    let times = curve.times();
    let values = curve.values();
    let last_index = times.len() - 1;
    let first = times[0];
    let last = times[last_index];
    let before = time < TickReal::from_tick(first);
    let pre = curve.pre_extrapolation;
    let post = curve.post_extrapolation;
    let mode = if before { pre } else { post };
    let delta = if mode == Extrapolation::CycleWithOffset {
        values[last_index] - values[0]
    } else {
        0.0
    };
    let incoming = |idx: usize| -> f64 {
        if curve.pre_values().entries().is_empty() {
            values[idx]
        } else {
            curve.right_in_value(idx).expect("curve knot index")
        }
    };
    let slopes = if mode == Extrapolation::Linear {
        let tangents = curve.tangents();
        if before {
            let tan = tangents[0];
            [
                extrapolation_endpoint_slope(
                    Some((tan.in_dt, tan.in_dv)),
                    (times[0], values[0]),
                    (times[1], incoming(1)),
                ),
                0.0,
            ]
        } else {
            let tan = tangents[last_index];
            [
                0.0,
                extrapolation_endpoint_slope(
                    Some((tan.out_dt, tan.out_dv)),
                    (times[last_index - 1], values[last_index - 1]),
                    (times[last_index], incoming(last_index)),
                ),
            ]
        }
    } else {
        [0.0; 2]
    };
    let map = map_extrapolation(time, first, last, pre, post, delta, slopes);
    if matches!(mode, Extrapolation::Hold | Extrapolation::Linear) {
        *seg_idx = EvalCursor::NO_SPAN;
        let endpoint = if before {
            incoming(0)
        } else {
            values[last_index]
        };
        return map.linear_slope.map_or(endpoint, |slope| {
            endpoint + slope * time.diff_f64(map.mapped_time)
        });
    }
    let mapped = map.mapped_time;
    let offset = map.value_offset;
    let value = if mapped == TickReal::from_tick(last) {
        *seg_idx = EvalCursor::NO_SPAN;
        values[last_index]
    } else {
        let left = find_span_cached(times, mapped.floor_tick(), seg_idx);
        let right = left + 1;
        let v0 = values[left];
        if mapped == TickReal::from_tick(times[left]) {
            v0
        } else {
            let tangents = curve.tangents();
            eval_span_at_real(
                times[left],
                v0,
                &tangents[left],
                times[right],
                incoming(right),
                &tangents[right],
                mapped,
            )
        }
    };
    if offset == 0.0 { value } else { value + offset }
}

/// How a scalar sample contributes to its destination channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlendMode {
    Override,
    Additive,
}

#[inline]
#[allow(clippy::float_cmp)] // Exact endpoints preserve the source bits, including signed zero.
pub(super) fn blend_override(acc: f64, value: f64, weight: f64) -> f64 {
    if weight == 0.0 {
        return acc;
    }
    if weight == 1.0 {
        return value;
    }
    let diff = value - acc;
    if diff.is_finite() {
        acc + diff * weight
    } else {
        acc * (1.0 - weight) + value * weight
    }
}

/// A weighted scalar writer. Requests for a slot blend in slice order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveEvalRequest {
    pub track: TrackId,
    pub slot: usize,
    pub weight: f64,
    pub blend: BlendMode,
}

/// A scalar layer with an optional independently sampled weight curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerCurveRequest {
    pub track: TrackId,
    pub slot: usize,
    pub weight: f64,
    pub weight_track: Option<TrackId>,
    pub blend: BlendMode,
}

const BATCH_BLOCK: usize = 1024;

/// Reusable block-indexed execution plan for repeated [`evaluate_curves_batch_with_plan`] calls
/// over large or unsorted request slices spanning multiple 1024-slot output blocks.
///
/// Building the plan validates slots and takes `O(R + ceil(M / 1024))` time to group request
/// indices by output block while strictly preserving request order within each slot.
/// Evaluating with a built plan allocates `0 B` on the Rust heap and runs in `O(R + M)`.
#[derive(Clone, Debug, Default)]
pub struct CurveBatchPlan {
    order: Vec<usize>,
    block_ends: Vec<usize>,
    request_count: usize,
    output_len: usize,
}

impl CurveBatchPlan {
    /// Creates an empty plan that can be populated and reused via [`Self::build`].
    pub const fn new() -> Self {
        Self {
            order: Vec::new(),
            block_ends: Vec::new(),
            request_count: 0,
            output_len: 0,
        }
    }

    /// Rebuilds the block index in place for `requests` targeting `output_len` output slots.
    /// Invalid slots leave the previous plan intact. A later change in block membership
    /// falls back to request order until the plan is rebuilt.
    pub fn build(&mut self, requests: &[CurveEvalRequest], output_len: usize) -> Result<()> {
        if requests.iter().any(|request| request.slot >= output_len) {
            return Err(CoreError::InvalidHandle("curve output slot"));
        }
        let blocks = output_len.div_ceil(BATCH_BLOCK);
        self.block_ends.clear();
        self.block_ends.resize(blocks, 0);
        for request in requests {
            self.block_ends[request.slot / BATCH_BLOCK] += 1;
        }
        let mut prefix = 0;
        for end in &mut self.block_ends {
            let count = *end;
            *end = prefix;
            prefix += count;
        }
        self.order.resize(requests.len(), 0);
        for (index, request) in requests.iter().enumerate() {
            let block = request.slot / BATCH_BLOCK;
            let cursor = &mut self.block_ends[block];
            self.order[*cursor] = index;
            *cursor += 1;
        }
        self.request_count = requests.len();
        self.output_len = output_len;
        Ok(())
    }

    // Within a block, even newly coincident slots retain request order.
    fn matches_blocks(&self, requests: &[CurveEvalRequest]) -> bool {
        self.block_ends.len() <= 1
            || (0..self.block_ends.len()).all(|block| {
                self.block_indices(block)
                    .iter()
                    .all(|&index| requests[index].slot / BATCH_BLOCK == block)
            })
    }

    fn block_indices(&self, block: usize) -> &[usize] {
        let start = block.checked_sub(1).map_or(0, |prev| self.block_ends[prev]);
        let end = self.block_ends[block];
        &self.order[start..end]
    }
}

const _: () = assert!(core::mem::size_of::<CurveWrite>() <= 40);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<CurveWrite>() == 40);
#[cfg(target_arch = "wasm32")]
const _: () = assert!(core::mem::size_of::<CurveWrite>() == 24);
const MAX_COMPILED_SLOTS: usize = 1 << 30;
#[derive(Clone, Copy, Debug)]
struct CurveWrite {
    slot: usize,
    source: usize,
    control: Option<core::num::NonZeroUsize>,
    weight: f64,
    blend: BlendMode,
    eligibility: Eligibility,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum WriteLayout {
    Identity,
    Direct,
    Gather,
    Overwrite,
    #[default]
    Blend,
    Layers,
}

/// Unique source order, shared by scalar curves and packed group axes.
#[derive(Clone, Debug, Default)]
pub(super) struct CurveSources {
    pub tracks: Vec<TrackId>,
    modified: Vec<usize>,
}

impl CurveSources {
    pub const fn new() -> Self {
        Self {
            tracks: Vec::new(),
            modified: Vec::new(),
        }
    }

    pub fn compile(&mut self, doc: &TimelineDoc, tracks: &[TrackId]) {
        self.tracks.clear();
        self.tracks.extend_from_slice(tracks);
        self.modified.clear();
        for (index, track) in tracks.iter().enumerate() {
            if !compiled_curve(doc, track.index()).modifiers().is_empty() {
                self.modified.push(index);
            }
        }
    }

    pub fn sample(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        spans: &mut [CachedSpan],
        values: &mut [f64],
    ) {
        let time = params.time;
        #[cfg(feature = "edit")]
        if matches!(params.view, EvalReadView::Preview(_)) {
            // Preview samples never enter the committed span cache.
            for ((&track, span), value) in self.tracks.iter().zip(spans).zip(values) {
                if let ResolvedCurveTrack::Preview(preview) = doc
                    .resolve_curve_track(track, ReadView::ActivePreview)
                    .expect("validated scalar source")
                {
                    let (entry, curve) = scalar_entry(doc, track).expect("validated scalar source");
                    *value = ScalarRead::new(doc, track, entry, curve)
                        .with_preview(preview, doc.preview_seq())
                        .sample(time, None);
                } else {
                    let modifiers = compiled_curve(doc, track.index()).modifiers();
                    let mapped = eval_modifier_time(modifiers, time);
                    let base = span
                        .try_sample(mapped, mapped.floor_tick().0, (mapped.0 as u64) == 0)
                        .unwrap_or_else(|| {
                            refill_and_sample_slot(doc, track.index(), mapped, span)
                        });
                    *value = eval_modifier_value(modifiers, time, base);
                }
            }
            return;
        }
        let mut start = 0;
        for &index in &self.modified {
            sample_cached_tracks(
                doc,
                time,
                &self.tracks[start..index],
                &mut spans[start..index],
                &mut values[start..index],
            );
            let track = self.tracks[index].index();
            let modifiers = compiled_curve(doc, track).modifiers();
            let mapped = eval_modifier_time(modifiers, time);
            let span = &mut spans[index];
            let base = span
                .try_sample(mapped, mapped.floor_tick().0, (mapped.0 as u64) == 0)
                .unwrap_or_else(|| refill_and_sample_slot(doc, track, mapped, span));
            values[index] = eval_modifier_value(modifiers, time, base);
            start = index + 1;
        }
        sample_cached_tracks(
            doc,
            time,
            &self.tracks[start..],
            &mut spans[start..],
            &mut values[start..],
        );
    }
}

/// Static request topology. Plans and their clones can be shared by independent players.
/// Recompile when a source, control, destination, blend mode or policy changes.
#[derive(Clone, Debug)]
pub struct CompiledCurvePlan {
    meta: Option<PlanMeta>,
    sources: CurveSources,
    writes: Vec<CurveWrite>,
    // Stable per-slot order for parallel range dispatch and dense gathers.
    order: Vec<usize>,
    offsets: Vec<usize>,
    layout: WriteLayout,
    copy_base: bool,
    output_len: usize,
    fixed_output_len: bool,
    active_writes: usize,
    active_sources: usize,
}

#[derive(Clone, Debug, Default)]
struct CurveBuilder {
    tracks: BatchTracks,
    marks: Vec<u8>,
}

fn as_layer(request: &CurveEvalRequest) -> LayerCurveRequest {
    LayerCurveRequest {
        track: request.track,
        slot: request.slot,
        weight: request.weight,
        weight_track: None,
        blend: request.blend,
    }
}

impl CompiledCurvePlan {
    plan_accessors!();

    const fn empty() -> Self {
        Self {
            meta: None,
            sources: CurveSources::new(),
            writes: Vec::new(),
            order: Vec::new(),
            offsets: Vec::new(),
            layout: WriteLayout::Blend,
            copy_base: true,
            output_len: 0,
            fixed_output_len: false,
            active_writes: 0,
            active_sources: 0,
        }
    }

    pub fn compile(
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        output_len: usize,
    ) -> Result<Self> {
        Self::compile_with_policy(doc, requests, output_len, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        output_len: usize,
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut plan = Self::empty();
        plan.build(
            doc,
            requests.iter().map(as_layer),
            output_len,
            true,
            policy,
            &mut CurveBuilder::default(),
        )?;
        Ok(plan)
    }

    pub fn compile_layers(doc: &TimelineDoc, requests: &[LayerCurveRequest]) -> Result<Self> {
        Self::compile_layers_with_policy(doc, requests, EvalPolicy::playback())
    }

    pub fn compile_layers_with_policy(
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut plan = Self::empty();
        let len = inferred_output_len(requests.iter().map(|r| r.slot))?;
        plan.build(
            doc,
            requests.iter().copied(),
            len,
            false,
            policy,
            &mut CurveBuilder::default(),
        )?;
        Ok(plan)
    }

    #[allow(clippy::float_cmp)] // Only an exact unit weight permits a full override.
    fn build(
        &mut self,
        doc: &TimelineDoc,
        requests: impl Iterator<Item = LayerCurveRequest> + Clone,
        output_len: usize,
        fixed: bool,
        policy: EvalPolicy,
        builder: &mut CurveBuilder,
    ) -> Result<()> {
        self.meta = None;
        if output_len > MAX_COMPILED_SLOTS {
            return Err(CoreError::CapacityExceeded {
                required: output_len,
                available: MAX_COMPILED_SLOTS,
            });
        }
        for r in requests.clone() {
            if r.slot >= output_len {
                return Err(CoreError::InvalidHandle("curve output slot"));
            }
            validate_blend_weight(r.weight)?;
            scalar_entry(doc, r.track)?;
            if let Some(control) = r.weight_track {
                scalar_entry(doc, control)?;
            }
        }
        let tracks = &mut builder.tracks;
        let static_solo = policy.static_solo(doc, requests.clone().map(|r| r.track), tracks);
        tracks.clear();
        self.writes.clear();
        self.offsets.clear();
        self.offsets.resize(output_len + 1, 0);
        let mut default_solo = static_solo;
        let mut full = true;
        let mut identity = true;
        let mut animated = false;
        for r in requests {
            let eligibility = policy.eligibility(doc, r.track);
            let control = r.weight_track.map(|id| tracks.intern(id));
            animated |= control.is_some();
            let source = if eligibility.blocked {
                0
            } else {
                tracks.intern(r.track)
            };
            default_solo |= eligibility.solo_eligible && !eligibility.blocked && r.weight != 0.0;
            full &= !eligibility.blocked && r.blend == BlendMode::Override && r.weight == 1.0;
            identity &= source == r.slot;
            self.offsets[r.slot] += 1;
            self.writes.push(CurveWrite {
                slot: r.slot,
                source,
                control: control.and_then(|index| core::num::NonZeroUsize::new(index + 1)),
                weight: r.weight,
                blend: r.blend,
                eligibility,
            });
        }
        self.sources.compile(doc, &tracks.tracks);
        let source_count = self.sources.tracks.len();
        builder.marks.clear();
        builder.marks.resize(source_count, 0);
        self.active_writes = 0;
        for write in &self.writes {
            if let Some(index) = write.control {
                builder.marks[index.get() - 1] |= 2;
            }
            if write.weight != 0.0 && write.eligibility.contributes(!animated && default_solo) {
                builder.marks[write.source] |= 1;
                self.active_writes += 1;
            }
        }
        self.active_sources = builder.marks.iter().filter(|&&mark| mark != 0).count();
        let controls = builder.marks.iter().filter(|&&mark| mark & 2 != 0).count();
        let dense = !self.offsets[..output_len].contains(&0);
        let distinct = self.writes.len() == source_count;
        full &= self.active_writes == self.writes.len();
        self.layout = if animated {
            WriteLayout::Layers
        } else if !full {
            WriteLayout::Blend
        } else if identity && distinct && dense {
            WriteLayout::Identity
        } else if distinct && self.writes.len() <= output_len {
            WriteLayout::Direct
        } else if dense {
            WriteLayout::Gather
        } else {
            WriteLayout::Overwrite
        };
        self.copy_base = !dense || !full || animated;

        // Backwards counting sort retains request order within every destination.
        let mut end = 0;
        for offset in &mut self.offsets {
            end += *offset;
            *offset = end;
        }
        self.order.resize(self.writes.len(), 0);
        for (index, write) in self.writes.iter().enumerate().rev() {
            self.offsets[write.slot] -= 1;
            self.order[self.offsets[write.slot]] = index;
        }
        self.output_len = output_len;
        self.fixed_output_len = fixed;
        let requirements =
            PlaybackRequirements::scalar(source_count, self.writes.len(), controls, output_len);
        self.meta = Some(PlanMeta::new(doc, policy, requirements, static_solo)?);
        Ok(())
    }

    fn validate_buffers(&self, doc: &TimelineDoc, base: usize, out: usize) -> Result<()> {
        self.metadata()?.validate(doc)?;
        if base != out || out < self.output_len || (self.fixed_output_len && out != self.output_len)
        {
            return Err(CoreError::InvariantViolation(
                "curve base and output lengths differ from compiled batch",
            ));
        }
        Ok(())
    }

    /// Samples every distinct source and control once and reduces solo across the whole plan.
    pub fn sample<'a>(
        &'a self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        scratch: &'a mut PlaybackScratch,
    ) -> Result<CurveFrame<'a>> {
        let meta = self.metadata()?;
        meta.validate(doc)?;
        meta.bind(doc, params, scratch)?;
        self.sample_bound(doc, params, scratch)
    }

    fn layout_for(&self, params: PlaybackParams<'_>) -> WriteLayout {
        if params.weights.is_some()
            || (params.sequence_solo && self.policy().solo_scope == SoloScope::Sequence)
        {
            WriteLayout::Layers
        } else {
            self.layout
        }
    }

    fn sample_bound<'a>(
        &'a self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        scratch: &'a mut PlaybackScratch,
    ) -> Result<CurveFrame<'a>> {
        self.sources
            .sample(doc, params, &mut scratch.spans, &mut scratch.values);
        let layout = self.layout_for(params);
        if matches!(layout, WriteLayout::Blend | WriteLayout::Layers) {
            for (index, write) in self.writes.iter().enumerate() {
                let mut weight = params.weight(index, write.weight);
                if let Some(control) = write.control {
                    let gain = scratch.values[control.get() - 1];
                    if !gain.is_finite() {
                        return Err(CoreError::NonFiniteOrOutOfDomain("animated layer weight"));
                    }
                    weight *= gain;
                    if !weight.is_finite() {
                        return Err(CoreError::NonFiniteOrOutOfDomain("effective layer weight"));
                    }
                }
                if write.eligibility.blocked {
                    weight = 0.0;
                }
                scratch.weights[index] = weight;
                scratch.solo |= write.eligibility.solo_eligible && weight != 0.0;
            }
        }
        Ok(CurveFrame {
            plan: self,
            scratch,
            layout,
        })
    }

    /// Evaluates using only caller-prepared storage. Extra inferred slots retain the base.
    pub fn evaluate(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        scratch: &mut PlaybackScratch,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        self.validate_buffers(doc, base.len(), out.len())?;
        self.metadata()?.bind(doc, params, scratch)?;
        let layout = self.layout_for(params);
        if self.copy_base || layout == WriteLayout::Layers {
            out.copy_from_slice(base);
        } else {
            out[self.output_len..].copy_from_slice(&base[self.output_len..]);
        }
        let out = &mut out[..self.output_len];
        if layout == WriteLayout::Identity {
            self.sources.sample(doc, params, &mut scratch.spans, out);
            return Ok(());
        }
        if layout == WriteLayout::Direct
            && params.view == super::EvalReadView::Committed
            && self.sources.modified.is_empty()
        {
            let time = params.time;
            let floor = time.floor_tick().0;
            let exact = (time.0 as u64) == 0;
            for ((track, span), write) in self
                .sources
                .tracks
                .iter()
                .zip(&mut scratch.spans)
                .zip(&self.writes)
            {
                out[write.slot] = span
                    .try_sample(time, floor, exact)
                    .unwrap_or_else(|| refill_and_sample_slot(doc, track.index(), time, span));
            }
            return Ok(());
        }
        let frame = self.sample_bound(doc, params, scratch)?;
        frame.apply(0, out);
        Ok(())
    }
}

/// A read-only sampled frame. Multiple workers may write disjoint slot ranges
/// while the player retains exclusive ownership of its scratch.
#[derive(Debug)]
pub struct CurveFrame<'a> {
    plan: &'a CompiledCurvePlan,
    scratch: &'a PlaybackScratch,
    layout: WriteLayout,
}

impl CurveFrame<'_> {
    /// Writes the range starting at `start` from equally sized local base and
    /// output slices. Duplicate writes to each slot retain original request order.
    pub fn write_range(&self, start: usize, base: &[f64], out: &mut [f64]) -> Result<()> {
        if base.len() != out.len()
            || start > self.plan.output_len
            || out.len() > self.plan.output_len - start
        {
            return Err(CoreError::InvariantViolation("invalid curve output range"));
        }
        if self.plan.copy_base || self.layout == WriteLayout::Layers {
            out.copy_from_slice(base);
        }
        self.apply(start, out);
        Ok(())
    }

    fn apply(&self, start: usize, out: &mut [f64]) {
        let plan = self.plan;
        let values = &self.scratch.values;
        let end = start + out.len();
        let order = &plan.order[plan.offsets[start]..plan.offsets[end]];
        match self.layout {
            WriteLayout::Identity => out.copy_from_slice(&values[start..end]),
            WriteLayout::Gather => {
                for (dst, &offset) in out.iter_mut().zip(&plan.offsets[start + 1..]) {
                    let write = &plan.writes[plan.order[offset - 1]];
                    *dst = values[write.source];
                }
            }
            WriteLayout::Direct | WriteLayout::Overwrite => {
                for &index in order {
                    let write = &plan.writes[index];
                    out[write.slot - start] = values[write.source];
                }
            }
            WriteLayout::Blend | WriteLayout::Layers => {
                for &index in order {
                    let write = &plan.writes[index];
                    let weight = self.scratch.weights[index];
                    if weight == 0.0 || !write.eligibility.contributes(self.scratch.solo) {
                        continue;
                    }
                    let value = values[write.source];
                    let dst = &mut out[write.slot - start];
                    match write.blend {
                        BlendMode::Override => *dst = blend_override(*dst, value, weight),
                        BlendMode::Additive => *dst += value * weight,
                    }
                }
            }
        }
    }
}

/// Compatibility player owning one plan, reusable compiler buffers and playback scratch.
#[derive(Clone, Debug)]
pub struct CompiledCurveBatch {
    plan: CompiledCurvePlan,
    builder: CurveBuilder,
    scratch: PlaybackScratch,
}

impl Default for CompiledCurveBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl CompiledCurveBatch {
    pub const fn new() -> Self {
        Self {
            plan: CompiledCurvePlan::empty(),
            builder: CurveBuilder {
                tracks: BatchTracks::new(),
                marks: Vec::new(),
            },
            scratch: PlaybackScratch::new(),
        }
    }

    /// Reserves storage for recompilation with the playback policy. Count all
    /// distinct source and control tracks, output slots and requests.
    pub fn prewarm(&mut self, unique_tracks: usize, slots: usize, writes: usize) {
        reserve_to(&mut self.builder.tracks.tracks, unique_tracks);
        let buckets = unique_tracks.max(4).next_power_of_two().saturating_mul(2);
        reserve_to(&mut self.builder.tracks.buckets, buckets);
        reserve_to(&mut self.builder.marks, unique_tracks);
        reserve_to(&mut self.plan.sources.tracks, unique_tracks);
        reserve_to(&mut self.plan.sources.modified, unique_tracks);
        reserve_to(&mut self.plan.writes, writes);
        reserve_to(&mut self.plan.order, writes);
        reserve_to(&mut self.plan.offsets, slots.saturating_add(1));
        self.scratch
            .prepare(&PlaybackRequirements::scalar(
                unique_tracks,
                writes,
                0,
                slots,
            ))
            .expect("prewarm capacity");
    }

    pub const fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
        self.plan.is_valid_for(doc)
    }

    pub const fn output_len(&self) -> usize {
        self.plan.output_len
    }

    /// Distinct sources and controls active with the compiled default weights.
    pub fn unique_track_count(&self) -> usize {
        self.plan.active_sources
    }

    /// Potential writes before applying animated gains and their solo selection.
    pub const fn active_write_count(&self) -> usize {
        self.plan.active_writes
    }

    /// Borrows the current immutable plan after a successful compilation.
    pub fn plan(&self) -> Option<&CompiledCurvePlan> {
        self.plan.meta.map(|_| &self.plan)
    }

    pub fn compile(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        output_len: usize,
    ) -> Result<()> {
        self.compile_with_policy(doc, requests, output_len, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        output_len: usize,
        policy: EvalPolicy,
    ) -> Result<()> {
        self.plan.build(
            doc,
            requests.iter().map(as_layer),
            output_len,
            true,
            policy,
            &mut self.builder,
        )?;
        self.prepare()
    }

    /// Infers the minimum output length. Extra output slots retain their base values.
    pub fn compile_into(&mut self, doc: &TimelineDoc, requests: &[CurveEvalRequest]) -> Result<()> {
        self.plan.meta = None;
        let len = inferred_output_len(requests.iter().map(|r| r.slot))?;
        self.plan.build(
            doc,
            requests.iter().map(as_layer),
            len,
            false,
            EvalPolicy::playback(),
            &mut self.builder,
        )?;
        self.prepare()
    }

    pub fn compile_layers(doc: &TimelineDoc, requests: &[LayerCurveRequest]) -> Result<Self> {
        let mut batch = Self::new();
        batch.compile_layers_into(doc, requests)?;
        Ok(batch)
    }

    /// Uses the playback policy. Control curves are independent of mixer flags.
    /// A failed compilation leaves the player uncompiled.
    pub fn compile_layers_into(
        &mut self,
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
    ) -> Result<()> {
        self.compile_layers_with_policy(doc, requests, EvalPolicy::playback())
    }

    pub fn compile_layers_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        policy: EvalPolicy,
    ) -> Result<()> {
        self.plan.meta = None;
        let len = inferred_output_len(requests.iter().map(|r| r.slot))?;
        self.plan.build(
            doc,
            requests.iter().copied(),
            len,
            false,
            policy,
            &mut self.builder,
        )?;
        self.prepare()
    }

    fn prepare(&mut self) -> Result<()> {
        self.scratch
            .prepare(&self.plan.requirements())
            .inspect_err(|_| self.plan.meta = None)
    }

    /// Samples once for disjoint calls to [`CurveFrame::write_range`]. Validation
    /// failures leave the output untouched. Invalid animated gains restore the
    /// base just as they do in [`Self::evaluate`].
    pub fn sample_for_output(
        &mut self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<CurveFrame<'_>> {
        self.plan.validate_buffers(doc, base.len(), out.len())?;
        self.plan.metadata()?.bind(doc, params, &mut self.scratch)?;
        self.plan
            .sample_bound(doc, params, &mut self.scratch)
            .inspect_err(|_| out.copy_from_slice(base))
    }

    /// Evaluates the committed publication with the compiled default weights.
    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        self.plan
            .evaluate(doc, PlaybackParams::new(time), &mut self.scratch, base, out)
    }

    #[cfg(feature = "edit")]
    pub fn evaluate_view(
        &mut self,
        doc: &TimelineDoc,
        view: ReadView,
        time: TickReal,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        self.plan.validate_buffers(doc, base.len(), out.len())?;
        let view = EvalReadView::from_view(doc, view)?;
        self.plan.evaluate(
            doc,
            PlaybackParams::new(time).with_view(view),
            &mut self.scratch,
            base,
            out,
        )
    }

    /// Recompiles on every call so even same-length topology changes take effect.
    #[deprecated(
        since = "0.4.0",
        note = "Use CompiledCurvePlan::evaluate and explicitly recompile when requests change"
    )]
    pub fn evaluate_sync(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        time: TickReal,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        self.compile(doc, requests, out.len())?;
        self.evaluate(doc, time, base, out)
    }
}

#[inline(never)]
fn sample_cached_tracks(
    doc: &TimelineDoc,
    time: TickReal,
    track_slots: &[TrackId],
    spans: &mut [CachedSpan],
    values: &mut [f64],
) {
    let floor = time.floor_tick().0;
    let is_exact_tick = (time.0 as u64) == 0;
    for ((&track_slot, span), value_out) in track_slots.iter().zip(spans).zip(values) {
        *value_out = if let Some(val) = span.try_sample(time, floor, is_exact_tick) {
            val
        } else {
            refill_and_sample_slot(doc, track_slot.index(), time, span)
        };
    }
}

fn reserve_to<T>(buffer: &mut Vec<T>, capacity: usize) {
    buffer.reserve(capacity.saturating_sub(buffer.len()));
}

fn inferred_output_len(slots: impl Iterator<Item = usize>) -> Result<usize> {
    slots.max().map_or(Ok(0), |slot| {
        slot.checked_add(1).ok_or(CoreError::ArithmeticOverflow)
    })
}

fn validate_blend_weight(weight: f64) -> Result<()> {
    if !weight.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("curve blend weight"));
    }
    Ok(())
}

#[inline]
fn validate_curve_request(
    doc: &TimelineDoc,
    request: CurveEvalRequest,
    output_len: usize,
) -> Result<TrackFlags> {
    if request.slot >= output_len {
        return Err(CoreError::InvalidHandle("curve output slot"));
    }
    validate_blend_weight(request.weight)?;
    let (entry, _) = scalar_entry(doc, request.track)?;
    Ok(entry.properties().flags)
}

/// Evaluates committed curves against fresh base values on every call.
///
/// Base and output slices have the same length. Optional cursors are indexed by
/// request. Muted and zero-weight requests are inactive. If any active request is
/// soloed, only soloed requests contribute. Finite weights may extrapolate a blend.
/// All batch variants validate requests in slice order and leave output untouched on error.
pub fn evaluate_curves_batch(
    doc: &TimelineDoc,
    requests: &[CurveEvalRequest],
    time: TickReal,
    base_values: &[f64],
    cursors: Option<&mut [EvalCursor]>,
    out_values: &mut [f64],
) -> Result<()> {
    evaluate_batch(
        doc,
        requests,
        None,
        base_values,
        cursors,
        out_values,
        |track, entry, curve, cursor| {
            ScalarRead::new(doc, track, entry, curve).sample(time, cursor)
        },
    )
}

/// Evaluates committed curves using a pre-indexed [`CurveBatchPlan`] to keep writes
/// tile-local inside 1024-slot L1-sized output blocks when request slots are unsorted.
pub fn evaluate_curves_batch_with_plan(
    doc: &TimelineDoc,
    requests: &[CurveEvalRequest],
    plan: &CurveBatchPlan,
    time: TickReal,
    base_values: &[f64],
    cursors: Option<&mut [EvalCursor]>,
    out_values: &mut [f64],
) -> Result<()> {
    evaluate_batch(
        doc,
        requests,
        Some(plan),
        base_values,
        cursors,
        out_values,
        |track, entry, curve, cursor| {
            ScalarRead::new(doc, track, entry, curve).sample(time, cursor)
        },
    )
}

/// Evaluates a batch using the curves selected by the document's read view.
#[cfg(feature = "edit")]
pub fn evaluate_curves_batch_view(
    doc: &TimelineDoc,
    requests: &[CurveEvalRequest],
    view: ReadView,
    time: TickReal,
    base_values: &[f64],
    cursors: Option<&mut [EvalCursor]>,
    out_values: &mut [f64],
) -> Result<()> {
    evaluate_batch(
        doc,
        requests,
        None,
        base_values,
        cursors,
        out_values,
        batch_view_sampler(doc, view, time)?,
    )
}

/// Evaluates a read-view batch using a pre-indexed [`CurveBatchPlan`].
#[cfg(feature = "edit")]
#[allow(clippy::too_many_arguments)]
pub fn evaluate_curves_batch_view_with_plan(
    doc: &TimelineDoc,
    requests: &[CurveEvalRequest],
    plan: &CurveBatchPlan,
    view: ReadView,
    time: TickReal,
    base_values: &[f64],
    cursors: Option<&mut [EvalCursor]>,
    out_values: &mut [f64],
) -> Result<()> {
    evaluate_batch(
        doc,
        requests,
        Some(plan),
        base_values,
        cursors,
        out_values,
        batch_view_sampler(doc, view, time)?,
    )
}

#[cfg(feature = "edit")]
fn batch_view_sampler(
    doc: &TimelineDoc,
    view: ReadView,
    time: TickReal,
) -> Result<impl Fn(TrackId, &TrackEntry, &CurveTrack, Option<&mut EvalCursor>) -> f64> {
    if let ReadView::Preview(lease) = view {
        doc.validate_lease(lease)?;
    }
    let has_preview =
        !matches!(view, ReadView::Committed) && doc.preview().active_lease().is_some();
    Ok(
        move |track: TrackId,
              entry: &TrackEntry,
              curve: &CurveTrack,
              cursor: Option<&mut EvalCursor>| {
            let mut read = ScalarRead::new(doc, track, entry, curve);
            // The shared document borrow keeps the validated lease and curve handles live.
            if has_preview
                && let ResolvedCurveTrack::Preview(preview) = doc
                    .resolve_curve_track(track, ReadView::ActivePreview)
                    .expect("validated scalar curve")
            {
                read.samples = preview.projected().samples();
                read.default_value = preview.default_value();
                read.binding.preview_seq = doc.preview_seq();
            }
            read.sample(time, cursor)
        },
    )
}

fn evaluate_batch(
    doc: &TimelineDoc,
    requests: &[CurveEvalRequest],
    plan: Option<&CurveBatchPlan>,
    base: &[f64],
    mut cursors: Option<&mut [EvalCursor]>,
    out: &mut [f64],
    sample: impl Fn(TrackId, &TrackEntry, &CurveTrack, Option<&mut EvalCursor>) -> f64,
) -> Result<()> {
    if base.len() != out.len() {
        return Err(CoreError::InvariantViolation(
            "curve base and output lengths differ",
        ));
    }
    if let Some(plan) = plan
        && (plan.request_count != requests.len()
            || plan.output_len != out.len()
            || plan.block_ends.len() != out.len().div_ceil(BATCH_BLOCK))
    {
        return Err(CoreError::InvariantViolation(
            "curve batch plan does not match request or output dimensions",
        ));
    }
    if let Some(cursors) = &cursors
        && cursors.len() < requests.len()
    {
        return Err(CoreError::CapacityExceeded {
            required: requests.len(),
            available: cursors.len(),
        });
    }
    // Validate even inactive writers before block ordering can change error precedence.
    let mut solo = false;
    for &request in requests {
        let flags = validate_curve_request(doc, request, out.len())?;
        solo |= request.weight != 0.0
            && flags.contains(TrackFlags::SOLO)
            && !flags.contains(TrackFlags::MUTE);
    }

    out.copy_from_slice(base);
    let mut apply = |index: usize| {
        let request = requests[index];
        if request.weight == 0.0 {
            return;
        }
        let (entry, curve) = scalar_entry(doc, request.track).expect("validated scalar curve");
        let flags = entry.properties().flags;
        if flags.contains(TrackFlags::MUTE) || (solo && !flags.contains(TrackFlags::SOLO)) {
            return;
        }
        let cursor = cursors.as_deref_mut().map(|slice| &mut slice[index]);
        let value = sample(request.track, entry, curve, cursor);
        let acc = &mut out[request.slot];
        match request.blend {
            BlendMode::Override => *acc = blend_override(*acc, value, request.weight),
            BlendMode::Additive => *acc += value * request.weight,
        }
    };

    if let Some(plan) = plan.filter(|plan| plan.matches_blocks(requests)) {
        for &index in &plan.order {
            apply(index);
        }
    } else {
        for index in 0..requests.len() {
            apply(index);
        }
    }
    Ok(())
}

#[cfg(all(test, feature = "edit"))]
#[test]
fn preview_populates_committed_cache_only_for_untouched_tracks() {
    use crate::curve::KeyTangent;
    use crate::model::{CurveKey, preview::KeyCollisionPolicy};
    let mut doc = TimelineDoc::new(crate::DocId(84));
    let tracks = [(); 2].map(|()| {
        let mut curve = CurveTrack::default();
        for t in [0, 10] {
            curve
                .insert_key(CurveKey::new(
                    Tick(t),
                    1.,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        ..Default::default()
                    },
                ))
                .unwrap();
        }
        doc.add_track(None, TrackKind::Curve(curve)).unwrap()
    });
    let mut sources = CurveSources::new();
    sources.compile(&doc, &tracks);
    let lease = doc
        .begin_lease(
            crate::SessionId(1),
            &tracks[..1],
            KeyCollisionPolicy::KeepExisting,
        )
        .unwrap();
    doc.update_lease_curve(lease, tracks[0], |k| {
        Ok(CurveKey {
            value: 2.,
            ..k.begin
        })
    })
    .unwrap();
    let mut cache = [CachedSpan::EMPTY; 2];
    let mut values = [0.; 2];
    let params = PlaybackParams::new(Tick(5).into())
        .with_view(EvalReadView::from_view(&doc, ReadView::ActivePreview).unwrap());
    sources.sample(&doc, params, &mut cache, &mut values);
    assert_eq!(values, [2., 1.]);
    assert_eq!(cache[0].kind, SPAN_EMPTY);
    assert_ne!(cache[1].kind, SPAN_EMPTY);
}
