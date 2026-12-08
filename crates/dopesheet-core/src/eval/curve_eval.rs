use alloc::vec::Vec;

use crate::curve::{
    Extrapolation, eval_span_at_real, extrapolation_endpoint_slope, map_extrapolation,
};
use crate::error::{CoreError, Result};
use crate::id::TrackId;
#[cfg(feature = "edit")]
use crate::model::preview::{ReadView, ResolvedCurveTrack};
use crate::model::{CurveSamples, CurveTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::TickReal;

use super::cursor::{CursorBinding, EvalCursor, find_span};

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
    binding: CursorBinding,
}

impl<'a> ScalarRead<'a> {
    fn new(doc: &TimelineDoc, track: TrackId, entry: &TrackEntry, curve: &'a CurveTrack) -> Self {
        Self {
            samples: curve.samples(),
            default_value: curve.default_value(),
            extrapolation: [curve.pre_extrapolation, curve.post_extrapolation],
            binding: CursorBinding {
                doc_id: doc.doc_id(),
                track_id: track,
                track_rev: entry.revision(),
                preview_seq: 0,
            },
        }
    }

    fn sample(&self, time: TickReal, cursor: Option<&mut EvalCursor>) -> f64 {
        let times = self.samples.times();
        let (mapped, offset) = match times {
            [] => return self.without_span(self.default_value, time, cursor),
            [_] => return self.without_span(self.exact(0), time, cursor),
            [first, .., last] if time < (*first).into() || time > (*last).into() => {
                let before = time < (*first).into();
                let [pre, post] = self.extrapolation;
                let mode = if before { pre } else { post };
                let last_index = times.len() - 1;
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
                let map = map_extrapolation(time, *first, *last, pre, post, delta, slopes);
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
                (map.mapped_time, map.value_offset)
            }
            _ => (time, 0.0),
        };

        let last = times.len() - 1;
        let value = if mapped == times[last].into() {
            self.without_span(self.exact(last), time, cursor)
        } else {
            let left = find_span(times, mapped, time, self.binding, cursor);
            let value = self.exact(left);
            let tangents = self.samples.tangents();
            if mapped == times[left].into() {
                value
            } else {
                eval_span_at_real(
                    times[left],
                    value,
                    &tangents[left],
                    times[left + 1],
                    self.incoming(left + 1),
                    &tangents[left + 1],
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
        |track, cursor| evaluate_curve_at(doc, track, time, cursor),
    )
}

/// Evaluates committed curves using a pre-indexed [`CurveBatchPlan`], avoiding
/// per-block full-request rescans when unsorted batches span multiple 1024-slot blocks.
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
        |track, cursor| evaluate_curve_at(doc, track, time, cursor),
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
    evaluate_batch(
        doc,
        requests,
        None,
        base_values,
        cursors,
        out_values,
        |track, cursor| evaluate_curve_at_view(doc, track, view, time, cursor),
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
    evaluate_batch(
        doc,
        requests,
        Some(plan),
        base_values,
        cursors,
        out_values,
        |track, cursor| evaluate_curve_at_view(doc, track, view, time, cursor),
    )
}

#[allow(clippy::float_cmp)] // Only an exact, full override qualifies for the shortcut.
fn evaluate_batch(
    doc: &TimelineDoc,
    requests: &[CurveEvalRequest],
    plan: Option<&CurveBatchPlan>,
    base: &[f64],
    mut cursors: Option<&mut [EvalCursor]>,
    out: &mut [f64],
    mut sample: impl FnMut(TrackId, Option<&mut EvalCursor>) -> Result<f64>,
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

    // Count writers in bounded stack storage, including arbitrarily interleaved slots.
    // Planned or sorted requests narrow directly to the current block without rescanning.
    let sorted = plan.is_none() && requests.is_sorted_by_key(|request| request.slot);
    for (block, out) in out.chunks_mut(BATCH_BLOCK).enumerate() {
        let first = block * BATCH_BLOCK;
        let slots = first..first + out.len();
        let is_active = |index: usize| {
            let request = &requests[index];
            if !slots.contains(&request.slot) || request.weight == 0.0 {
                return false;
            }
            let flags = doc
                .track(request.track)
                .expect("validated track")
                .properties()
                .flags;
            !flags.contains(TrackFlags::MUTE) && (!solo || flags.contains(TrackFlags::SOLO))
        };
        let mut writers = [0_u8; BATCH_BLOCK];
        let mut count_writer = |index: usize| {
            let count = &mut writers[requests[index].slot - first];
            *count = (*count + 1).min(2);
        };
        if let Some(plan) = plan {
            for &index in plan.block_indices(block) {
                if is_active(index) {
                    count_writer(index);
                }
            }
            for &index in plan.block_indices(block) {
                if !is_active(index) {
                    continue;
                }
                apply_request(
                    requests[index],
                    first,
                    &writers,
                    cursors.as_deref_mut().map(|cursors| &mut cursors[index]),
                    out,
                    &mut sample,
                )?;
            }
        } else {
            let indices = if sorted {
                requests.partition_point(|request| request.slot < slots.start)
                    ..requests.partition_point(|request| request.slot < slots.end)
            } else {
                0..requests.len()
            };
            for index in indices.clone() {
                if is_active(index) {
                    count_writer(index);
                }
            }
            for index in indices {
                if !is_active(index) {
                    continue;
                }
                apply_request(
                    requests[index],
                    first,
                    &writers,
                    cursors.as_deref_mut().map(|cursors| &mut cursors[index]),
                    out,
                    &mut sample,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::float_cmp)]
fn apply_request(
    request: CurveEvalRequest,
    first: usize,
    writers: &[u8; BATCH_BLOCK],
    cursor: Option<&mut EvalCursor>,
    out: &mut [f64],
    sample: &mut impl FnMut(TrackId, Option<&mut EvalCursor>) -> Result<f64>,
) -> Result<()> {
    let CurveEvalRequest {
        track,
        slot,
        weight,
        blend,
    } = request;
    let lane = slot - first;
    let value = sample(track, cursor)?;
    if writers[lane] == 1 && weight == 1.0 && blend == BlendMode::Override {
        out[lane] = value;
    } else {
        let acc = &mut out[lane];
        match blend {
            BlendMode::Override if weight == 1.0 => *acc = value,
            BlendMode::Override => *acc += (value - *acc) * weight,
            BlendMode::Additive => *acc += value * weight,
        }
    }
    Ok(())
}
