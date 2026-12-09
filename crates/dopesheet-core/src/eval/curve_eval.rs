use alloc::vec::Vec;

use crate::curve::{
    CubicValue, CurveModifier, Extrapolation, Interpolation, eval_modifier_time,
    eval_modifier_value, eval_span_at_real, extrapolation_endpoint_slope, lerp, map_extrapolation,
};
use crate::error::{CoreError, Result};
use crate::id::{DocId, HistoryHeadId, InstanceId, TrackId};
#[cfg(feature = "edit")]
use crate::model::preview::{ReadView, ResolvedCurveTrack};
use crate::model::{CurveSamples, CurveTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::{Tick, TickReal};

use super::cursor::{CursorBinding, EvalCursor, find_span, find_span_cached};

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

/// Samples the scalar curve selected by the document's read-view rules.
#[cfg(feature = "edit")]
pub fn evaluate_curve_at_view(
    doc: &TimelineDoc,
    track_id: TrackId,
    view: ReadView,
    time: TickReal,
    cursor: Option<&mut EvalCursor>,
) -> Result<f64> {
    let (entry, curve) = scalar_entry(doc, track_id)?;
    let mut read = ScalarRead::new(doc, track_id, entry, curve);
    if let ResolvedCurveTrack::Preview(preview) = doc.resolve_curve_track(track_id, view)? {
        read.samples = preview.projected().samples();
        read.default_value = preview.default_value();
        read.binding.preview_seq = doc.preview_seq();
    }
    Ok(read.sample(time, cursor))
}

fn scalar_entry(doc: &TimelineDoc, track: TrackId) -> Result<(&TrackEntry, &CurveTrack)> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Curve(curve) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    Ok((entry, curve))
}

struct ScalarRead<'a> {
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
    fn sample(&self, time: TickReal, cursor: Option<&mut EvalCursor>) -> f64 {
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
struct CachedSpan {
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
    const EMPTY: Self = Self {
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

    #[inline]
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
    let entry = doc
        .track_by_slot(track_slot as usize)
        .expect("validated compiled track");
    let TrackKind::Curve(curve) = entry.kind() else {
        unreachable!("validated compiled curve track");
    };
    if !curve.modifiers().is_empty() {
        // Modifier stacks may change the sampled span or the value at any raw tick.
        // Use the reference path until a modifier-aware compiled descriptor exists.
        *cached = CachedSpan::EMPTY;
        return ScalarRead::from_curve(curve, CursorBinding::UNBOUND).sample(time, None);
    }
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
/// Building the plan runs a single `O(R + ceil(M / 1024))` counting pass that groups request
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
    pub fn build(&mut self, requests: &[CurveEvalRequest], output_len: usize) -> Result<()> {
        let blocks = output_len.div_ceil(BATCH_BLOCK);
        self.block_ends.clear();
        self.block_ends.resize(blocks, 0);
        for request in requests {
            if request.slot >= output_len {
                return Err(CoreError::InvalidHandle("curve output slot"));
            }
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

    fn block_indices(&self, block: usize) -> &[usize] {
        let start = block.checked_sub(1).map_or(0, |prev| self.block_ends[prev]);
        let end = self.block_ends[block];
        &self.order[start..end]
    }
}

const MAX_COMPILED_SLOTS: usize = 1 << 30;
const OP_SHIFT: u32 = 30;
const SLOT_MASK: u32 = (1 << OP_SHIFT) - 1;
const OP_FULL_OVERRIDE: u32 = 0 << OP_SHIFT;
const OP_OVERRIDE_BLEND: u32 = 1 << OP_SHIFT;
const OP_ADDITIVE: u32 = 2 << OP_SHIFT;

/// Compact 16-byte compiled blend instruction: four entries per 64-byte cache line.
#[derive(Clone, Copy, Debug)]
struct CompiledWrite {
    slot_op: u32,
    track_idx: u32,
    weight: f64,
}

/// Ownership-first, pre-validated batch evaluator for committed scalar curves.
///
/// [`Self::compile`] performs handle, kind, slot, weight, `MUTE`, and `SOLO`
/// validation once against a [`TimelineDoc`] snapshot, deduplicates shared active
/// tracks, packs active blend instructions into 16-byte L1-tiled entries, and owns
/// contiguous 64-byte cache-line-aligned active-span descriptors (`CachedSpan`)
/// so steady-state playback evaluates without chasing `TimelineDoc` track arenas.
///
/// Every [`Self::evaluate`] call verifies `(instance_id, doc_id, history_head, publish_rev)` in
/// `O(1)` and then executes with `0 B` heap allocation:
/// - **Direct 1:1 full-override rigs**: skips the `base -> out` copy, intermediate
///   buffer, and slot indirection, writing directly to sequential output slots.
/// - **Shared-track / multi-writer rigs**: evaluates each unique active curve at most
///   once per frame into a compact L1-resident scratch slice and scatters tiled blends.
///
/// Any committed document mutation invalidates the batch cleanly with
/// [`CoreError::HistoryHeadMismatch`]. Re-calling [`Self::compile`] reuses all
/// internal buffers (`0 B` warm recompile), or [`Self::evaluate_sync`] rebinds
/// automatically when the document advances.
#[derive(Clone, Debug, Default)]
pub struct CompiledCurveBatch {
    instance_id: Option<InstanceId>,
    doc_id: DocId,
    history_head: HistoryHeadId,
    publish_rev: u64,
    output_len: usize,
    active_writes: usize,
    compiled: bool,
    direct_override: bool,
    direct_identity_slots: bool,
    all_slots_overridden: bool,
    all_writes_full_override: bool,
    unique_track_slots: Vec<u32>,
    spans: Vec<CachedSpan>,
    track_values: Vec<f64>,
    writes: Vec<CompiledWrite>,
    direct_slots: Vec<u32>,
    // Reusable compile-time scratch storage for 0 B warm recompiles.
    slot_to_unique: Vec<u32>,
    block_counts: Vec<usize>,
    slot_init_state: Vec<u8>,
    staged_writes: Vec<CompiledWrite>,
}

impl CompiledCurveBatch {
    /// Creates an empty, uncompiled batch evaluator that can be populated and reused via [`Self::compile`].
    pub const fn new() -> Self {
        Self {
            instance_id: None,
            doc_id: DocId(0),
            history_head: HistoryHeadId(0),
            publish_rev: 0,
            output_len: 0,
            active_writes: 0,
            compiled: false,
            direct_override: false,
            direct_identity_slots: false,
            all_slots_overridden: false,
            all_writes_full_override: false,
            unique_track_slots: Vec::new(),
            spans: Vec::new(),
            track_values: Vec::new(),
            writes: Vec::new(),
            direct_slots: Vec::new(),
            slot_to_unique: Vec::new(),
            block_counts: Vec::new(),
            slot_init_state: Vec::new(),
            staged_writes: Vec::new(),
        }
    }

    /// Returns `true` if this batch is compiled for `doc`'s current committed state.
    #[inline]
    pub const fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
        self.compiled
            && matches!(self.instance_id, Some(id) if id.as_u64() == doc.instance_id().as_u64())
            && self.doc_id.0 == doc.doc_id().0
            && self.history_head.0 == doc.history_head().0
            && self.publish_rev == doc.publish_rev()
    }

    /// Output slice length this batch was compiled for.
    #[inline]
    pub const fn output_len(&self) -> usize {
        self.output_len
    }

    /// Number of distinct active scalar curve tracks evaluated per frame.
    #[inline]
    pub fn unique_track_count(&self) -> usize {
        self.unique_track_slots.len()
    }

    /// Number of active weighted writes after `MUTE` / `SOLO` / zero-weight filtering.
    #[inline]
    pub const fn active_write_count(&self) -> usize {
        self.active_writes
    }

    /// Compiles `requests` against `doc`'s current committed state for `output_len` output slots.
    ///
    /// Reuses existing internal buffers so recompiling a same-size or smaller batch
    /// allocates `0 B` on the Rust heap.
    #[allow(clippy::float_cmp)]
    pub fn compile(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        output_len: usize,
    ) -> Result<()> {
        self.compiled = false;
        if output_len > MAX_COMPILED_SLOTS {
            return Err(CoreError::CapacityExceeded {
                required: output_len,
                available: MAX_COMPILED_SLOTS,
            });
        }
        self.unique_track_slots.clear();
        self.spans.clear();
        self.track_values.clear();
        self.writes.clear();
        self.direct_slots.clear();
        self.staged_writes.clear();
        self.active_writes = 0;

        let track_slots = doc.track_slot_count();
        if self.slot_to_unique.len() < track_slots {
            self.slot_to_unique.resize(track_slots, u32::MAX);
        }
        self.slot_init_state.clear();
        self.slot_init_state.resize(output_len, 0);

        let doc_has_solo = doc.has_solo_track();
        let mut solo = false;
        if doc_has_solo {
            for request in requests {
                if request.slot >= output_len {
                    return Err(CoreError::InvalidHandle("curve output slot"));
                }
                if !request.weight.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("curve blend weight"));
                }
                let (entry, _) = scalar_entry(doc, request.track)?;
                let flags = entry.properties().flags;
                solo |= request.weight != 0.0
                    && flags.contains(TrackFlags::SOLO)
                    && !flags.contains(TrackFlags::MUTE);
            }
        }

        let mut all_writes_full_override = true;
        let mut overridden_first_count = 0_usize;
        let stage_result: Result<()> = (|| {
            for request in requests {
                let entry = if doc_has_solo {
                    doc.track(request.track).expect("validated track")
                } else {
                    if request.slot >= output_len {
                        return Err(CoreError::InvalidHandle("curve output slot"));
                    }
                    if !request.weight.is_finite() {
                        return Err(CoreError::NonFiniteOrOutOfDomain("curve blend weight"));
                    }
                    scalar_entry(doc, request.track)?.0
                };
                if request.weight == 0.0 {
                    continue;
                }
                let flags = entry.properties().flags;
                if flags.contains(TrackFlags::MUTE) || (solo && !flags.contains(TrackFlags::SOLO)) {
                    continue;
                }
                let track_slot = request.track.index();
                let ts = track_slot as usize;
                let unique_idx = if self.slot_to_unique[ts] == u32::MAX {
                    let idx = u32::try_from(self.unique_track_slots.len())
                        .map_err(|_| CoreError::ArithmeticOverflow)?;
                    self.slot_to_unique[ts] = idx;
                    self.unique_track_slots.push(track_slot);
                    idx
                } else {
                    self.slot_to_unique[ts]
                };
                let op = match request.blend {
                    BlendMode::Override if request.weight == 1.0 => OP_FULL_OVERRIDE,
                    BlendMode::Override => OP_OVERRIDE_BLEND,
                    BlendMode::Additive => OP_ADDITIVE,
                };
                all_writes_full_override &= op == OP_FULL_OVERRIDE;
                let state = &mut self.slot_init_state[request.slot];
                if *state == 0 {
                    if op == OP_FULL_OVERRIDE {
                        *state = 1;
                        overridden_first_count += 1;
                    } else {
                        *state = 2;
                    }
                }
                self.staged_writes.push(CompiledWrite {
                    slot_op: (request.slot as u32) | op,
                    track_idx: unique_idx,
                    weight: request.weight,
                });
            }
            Ok(())
        })();

        for &ts in &self.unique_track_slots {
            self.slot_to_unique[ts as usize] = u32::MAX;
        }
        stage_result?;

        let active_count = self.staged_writes.len();
        let unique_count = self.unique_track_slots.len();
        let all_slots_overridden = overridden_first_count == output_len;

        if all_writes_full_override
            && all_slots_overridden
            && active_count == output_len
            && unique_count == output_len
        {
            // Every output slot 0..output_len is written once by a unique active track with
            // Override(1.0). Bucket-place track slots by output slot for direct sequential writes.
            self.direct_slots.resize(output_len, 0);
            for w in &self.staged_writes {
                let slot = (w.slot_op & SLOT_MASK) as usize;
                self.direct_slots[slot] = self.unique_track_slots[w.track_idx as usize];
            }
            core::mem::swap(&mut self.unique_track_slots, &mut self.direct_slots);
            self.direct_slots.clear();
            self.spans.resize(output_len, CachedSpan::EMPTY);
            self.direct_override = true;
            self.direct_identity_slots = true;
        } else if all_writes_full_override && active_count == unique_count {
            // Every active track contributes once with Override(1.0); keep writes tile-local
            // and write straight to out[slot] without an intermediate value buffer.
            tile_order_writes(
                &self.staged_writes,
                output_len,
                &mut self.block_counts,
                &mut self.writes,
            );
            for w in &mut self.writes {
                w.track_idx = self.unique_track_slots[w.track_idx as usize];
            }
            self.unique_track_slots.clear();
            self.unique_track_slots.reserve(active_count);
            self.direct_slots.clear();
            self.direct_slots.reserve(active_count);
            for w in &self.writes {
                self.unique_track_slots.push(w.track_idx);
                self.direct_slots.push(w.slot_op & SLOT_MASK);
            }
            self.writes.clear();
            self.spans.resize(active_count, CachedSpan::EMPTY);
            self.direct_override = true;
            self.direct_identity_slots = false;
        } else {
            tile_order_writes(
                &self.staged_writes,
                output_len,
                &mut self.block_counts,
                &mut self.writes,
            );
            self.spans.resize(unique_count, CachedSpan::EMPTY);
            self.track_values.resize(unique_count, 0.0);
            self.direct_override = false;
            self.direct_identity_slots = false;
        }

        self.instance_id = Some(doc.instance_id());
        self.doc_id = doc.doc_id();
        self.history_head = doc.history_head();
        self.publish_rev = doc.publish_rev();
        self.output_len = output_len;
        self.active_writes = active_count;
        self.all_slots_overridden = all_slots_overridden;
        self.all_writes_full_override = all_writes_full_override;
        self.compiled = true;
        Ok(())
    }

    /// Evaluates the pre-compiled batch against `doc` at `time` with `0 B` heap allocation.
    ///
    /// Requires the same document instance and publication used by [`Self::compile`].
    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        base_values: &[f64],
        out_values: &mut [f64],
    ) -> Result<()> {
        if !self.compiled {
            return Err(CoreError::InvariantViolation(
                "compiled curve batch has not been compiled",
            ));
        }
        if self.doc_id != doc.doc_id() {
            return Err(CoreError::DocumentMismatch {
                expected: self.doc_id,
                actual: doc.doc_id(),
            });
        }
        if self.instance_id != Some(doc.instance_id()) {
            return Err(CoreError::InstanceMismatch {
                expected: self.instance_id.expect("compiled instance identity"),
                actual: doc.instance_id(),
            });
        }
        if self.history_head != doc.history_head() || self.publish_rev != doc.publish_rev() {
            return Err(CoreError::HistoryHeadMismatch {
                expected: self.history_head,
                actual: doc.history_head(),
            });
        }
        if base_values.len() != out_values.len() || out_values.len() != self.output_len {
            return Err(CoreError::InvariantViolation(
                "curve base and output lengths differ from compiled batch",
            ));
        }

        let floor = time.floor_tick().0;
        let is_exact_tick = (time.0 as u64) == 0;

        if self.direct_identity_slots {
            for ((&track_slot, span), dst) in self
                .unique_track_slots
                .iter()
                .zip(self.spans.iter_mut())
                .zip(out_values.iter_mut())
            {
                *dst = if let Some(val) = span.try_sample(time, floor, is_exact_tick) {
                    val
                } else {
                    refill_and_sample_slot(doc, track_slot, time, span)
                };
            }
            return Ok(());
        }

        if self.direct_override {
            if !self.all_slots_overridden {
                out_values.copy_from_slice(base_values);
            }
            for ((&track_slot, span), &dst_slot) in self
                .unique_track_slots
                .iter()
                .zip(self.spans.iter_mut())
                .zip(self.direct_slots.iter())
            {
                out_values[dst_slot as usize] =
                    if let Some(val) = span.try_sample(time, floor, is_exact_tick) {
                        val
                    } else {
                        refill_and_sample_slot(doc, track_slot, time, span)
                    };
            }
            return Ok(());
        }

        // Stage 1: sample every unique active curve track at most once.
        for ((&track_slot, span), value_out) in self
            .unique_track_slots
            .iter()
            .zip(self.spans.iter_mut())
            .zip(self.track_values.iter_mut())
        {
            *value_out = if let Some(val) = span.try_sample(time, floor, is_exact_tick) {
                val
            } else {
                refill_and_sample_slot(doc, track_slot, time, span)
            };
        }

        // Stage 2: seed output from base only when at least one slot reads base.
        if !self.all_slots_overridden {
            out_values.copy_from_slice(base_values);
        }

        // Stage 3: scatter compact L1-tiled blends from unique track values.
        let track_values = &self.track_values;
        if self.all_writes_full_override {
            for w in &self.writes {
                out_values[(w.slot_op & SLOT_MASK) as usize] = track_values[w.track_idx as usize];
            }
        } else {
            for w in &self.writes {
                let slot = (w.slot_op & SLOT_MASK) as usize;
                let op = w.slot_op & !SLOT_MASK;
                let value = track_values[w.track_idx as usize];
                let acc = &mut out_values[slot];
                match op {
                    OP_FULL_OVERRIDE => *acc = value,
                    OP_OVERRIDE_BLEND => *acc += (value - *acc) * w.weight,
                    _ => *acc += value * w.weight,
                }
            }
        }
        Ok(())
    }

    /// Evaluates the batch, automatically recompiling against `doc` and `requests` if
    /// the document has advanced or the output length changed.
    ///
    /// If you modify `requests` without mutating `doc`, call [`Self::compile`] explicitly.
    pub fn evaluate_sync(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        time: TickReal,
        base_values: &[f64],
        out_values: &mut [f64],
    ) -> Result<()> {
        if !self.is_valid_for(doc) || self.output_len != out_values.len() {
            self.compile(doc, requests, out_values.len())?;
        }
        self.evaluate(doc, time, base_values, out_values)
    }
}

fn tile_order_writes(
    staged: &[CompiledWrite],
    output_len: usize,
    block_counts: &mut Vec<usize>,
    out: &mut Vec<CompiledWrite>,
) {
    let blocks = output_len.div_ceil(BATCH_BLOCK);
    if blocks <= 1 || staged.is_empty() {
        out.clear();
        out.extend_from_slice(staged);
        return;
    }
    block_counts.clear();
    block_counts.resize(blocks, 0);
    for w in staged {
        let block = ((w.slot_op & SLOT_MASK) as usize) / BATCH_BLOCK;
        block_counts[block] += 1;
    }
    let mut prefix = 0;
    for count in block_counts.iter_mut() {
        let c = *count;
        *count = prefix;
        prefix += c;
    }
    out.resize(
        staged.len(),
        CompiledWrite {
            slot_op: 0,
            track_idx: 0,
            weight: 0.0,
        },
    );
    for &w in staged {
        let block = ((w.slot_op & SLOT_MASK) as usize) / BATCH_BLOCK;
        let dst = &mut block_counts[block];
        out[*dst] = w;
        *dst += 1;
    }
}

/// Evaluates committed curves against fresh base values on every call.
///
/// Base and output slices have the same length. Optional cursors are indexed by
/// request. Muted and zero-weight requests are inactive. If any active request is
/// soloed, only soloed requests contribute. Finite weights may extrapolate a blend.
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
            Ok(ScalarRead::new(doc, track, entry, curve).sample(time, cursor))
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
            Ok(ScalarRead::new(doc, track, entry, curve).sample(time, cursor))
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
    if let ReadView::Preview(lease) = view {
        doc.validate_lease(lease)?;
    }
    let has_preview = !matches!(view, ReadView::Committed);
    evaluate_batch(
        doc,
        requests,
        None,
        base_values,
        cursors,
        out_values,
        |track, entry, curve, cursor| {
            let mut read = ScalarRead::new(doc, track, entry, curve);
            if has_preview
                && let ResolvedCurveTrack::Preview(preview) =
                    doc.resolve_curve_track(track, view)?
            {
                read.samples = preview.projected().samples();
                read.default_value = preview.default_value();
                read.binding.preview_seq = doc.preview_seq();
            }
            Ok(read.sample(time, cursor))
        },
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
    if let ReadView::Preview(lease) = view {
        doc.validate_lease(lease)?;
    }
    let has_preview = !matches!(view, ReadView::Committed);
    evaluate_batch(
        doc,
        requests,
        Some(plan),
        base_values,
        cursors,
        out_values,
        |track, entry, curve, cursor| {
            let mut read = ScalarRead::new(doc, track, entry, curve);
            if has_preview
                && let ResolvedCurveTrack::Preview(preview) =
                    doc.resolve_curve_track(track, view)?
            {
                read.samples = preview.projected().samples();
                read.default_value = preview.default_value();
                read.binding.preview_seq = doc.preview_seq();
            }
            Ok(read.sample(time, cursor))
        },
    )
}

#[allow(clippy::float_cmp)] // Only an exact, full override qualifies for direct assignment.
fn evaluate_batch<'a>(
    doc: &'a TimelineDoc,
    requests: &[CurveEvalRequest],
    plan: Option<&CurveBatchPlan>,
    base: &[f64],
    mut cursors: Option<&mut [EvalCursor]>,
    out: &mut [f64],
    mut sample: impl FnMut(
        TrackId,
        &'a TrackEntry,
        &'a CurveTrack,
        Option<&mut EvalCursor>,
    ) -> Result<f64>,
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
    if !doc.has_solo_track() {
        out.copy_from_slice(base);
        let mut apply_no_solo =
            |index: usize, cursors: &mut Option<&mut [EvalCursor]>| -> Result<()> {
                let request = requests[index];
                if request.slot >= out.len() {
                    return Err(CoreError::InvalidHandle("curve output slot"));
                }
                if !request.weight.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("curve blend weight"));
                }
                let (entry, curve) = scalar_entry(doc, request.track)?;
                if request.weight == 0.0 || entry.properties().flags.contains(TrackFlags::MUTE) {
                    return Ok(());
                }
                let cursor = cursors.as_deref_mut().map(|slice| &mut slice[index]);
                let value = sample(request.track, entry, curve, cursor)?;
                let acc = &mut out[request.slot];
                match request.blend {
                    BlendMode::Override if request.weight == 1.0 => *acc = value,
                    BlendMode::Override => *acc += (value - *acc) * request.weight,
                    BlendMode::Additive => *acc += value * request.weight,
                }
                Ok(())
            };
        let result = if let Some(plan) = plan {
            'blocks: {
                for block in 0..plan.block_ends.len() {
                    for &index in plan.block_indices(block) {
                        if let Err(err) = apply_no_solo(index, &mut cursors) {
                            break 'blocks Err(err);
                        }
                    }
                }
                Ok(())
            }
        } else {
            'reqs: {
                for index in 0..requests.len() {
                    if let Err(err) = apply_no_solo(index, &mut cursors) {
                        break 'reqs Err(err);
                    }
                }
                Ok(())
            }
        };
        if let Err(err) = result {
            out.copy_from_slice(base);
            return Err(err);
        }
        return Ok(());
    }

    let mut solo = false;
    for request in requests {
        if request.slot >= out.len() {
            return Err(CoreError::InvalidHandle("curve output slot"));
        }
        if !request.weight.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve blend weight"));
        }
        let (entry, _) = scalar_entry(doc, request.track)?;
        let flags = entry.properties().flags;
        solo |= request.weight != 0.0
            && flags.contains(TrackFlags::SOLO)
            && !flags.contains(TrackFlags::MUTE);
    }
    out.copy_from_slice(base);

    let mut apply = |index: usize, cursors: &mut Option<&mut [EvalCursor]>| -> Result<()> {
        let request = requests[index];
        if request.weight == 0.0 {
            return Ok(());
        }
        let entry = doc.track(request.track).expect("validated track");
        let flags = entry.properties().flags;
        if flags.contains(TrackFlags::MUTE) || (solo && !flags.contains(TrackFlags::SOLO)) {
            return Ok(());
        }
        let TrackKind::Curve(curve) = entry.kind() else {
            unreachable!("validated scalar curve track");
        };
        let cursor = cursors.as_deref_mut().map(|slice| &mut slice[index]);
        let value = sample(request.track, entry, curve, cursor)?;
        let acc = &mut out[request.slot];
        match request.blend {
            BlendMode::Override if request.weight == 1.0 => *acc = value,
            BlendMode::Override => *acc += (value - *acc) * request.weight,
            BlendMode::Additive => *acc += value * request.weight,
        }
        Ok(())
    };

    if let Some(plan) = plan {
        for block in 0..plan.block_ends.len() {
            for &index in plan.block_indices(block) {
                apply(index, &mut cursors)?;
            }
        }
    } else {
        for index in 0..requests.len() {
            apply(index, &mut cursors)?;
        }
    }
    Ok(())
}
