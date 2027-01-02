//! Offline scalar curve processing and branch-bound authoring plans (ADR-0005).

use alloc::{vec, vec::Vec};
use core::ops::Range;

use crate::error::{CoreError, Result};
use crate::eval::{EvalCursor, evaluate_curve_at, evaluate_curve_at_view};
use crate::id::{KeyId, TrackId};
use crate::model::preview::{ReadView, ResolvedCurveTrack};
use crate::model::{CurveKey, CurveTrack, TimelineDoc};
use crate::time::{FrameRate, TempoMap, Tick, TickReal};
use crate::transaction::{EditDelta, EditOp, EditOutcome};

use super::{
    CubicValue, CurveSmoothMode, Interpolation, KeyTangent, TangentMode, TangentScratch,
    bezier_parameter_at_real, correct_bezpart_span, de_casteljau_split_at_u, eval_span_at_real,
    lerp, monotone_span_handles, recalc_tangents_with_scratch, span_value_bounds_subinterval,
};

const MAX_MONOTONE_HANDLE_RATIO: f64 = 4.0 / 3.0;

/// Reusable result and scratch buffers for offline scalar processing. Each operation
/// replaces the previous result. Repeat calls reuse the retained storage.
#[derive(Debug, Default)]
pub struct CurveProcessingWorkspace {
    output: Vec<CurveKey>,
    pinned: Vec<bool>,
    stack: Vec<(usize, usize, bool)>,
    values: Vec<f64>,
    tangents: Vec<KeyTangent>,
    affected: Vec<[bool; 2]>,
    pending: Vec<usize>,
    solver: TangentScratch,
}

impl CurveProcessingWorkspace {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Sampling grid for an offline bake or resample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BakeStep {
    /// Absolute frame indices on the specified rational frame grid.
    FrameRate(FrameRate),
    /// Positive step in ticks, measured from the start of the bake.
    FixedTickStep(Tick),
    /// Quarter-note subdivisions on the document tempo map, anchored at beat zero.
    MusicalSubdivision { beats_per_step: f64 },
}

/// Track-wide modifiers cannot be removed only inside a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ModifierBakePolicy {
    /// Reject a bake that would leave committed keys outside its bounds.
    #[default]
    RejectPartialRangeWithModifiers,
    /// Explicitly clear the entire stack, including its effect outside the sampled interval.
    ClearTrackModifiers,
}

/// Selects the sampling grid, interval and key identity policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BakeOptions {
    pub step: BakeStep,
    /// Inclusive tick bounds, or the first and last keys of the resolved track.
    pub range: Option<(Tick, Tick)>,
    /// Retain the existing key ID at each exact tick match, including both boundaries.
    pub preserve_key_ids: bool,
    /// Maximum emitted keys including endpoints. None explicitly opts out.
    pub max_output_keys: Option<usize>,
    pub modifier_policy: ModifierBakePolicy,
}

impl BakeOptions {
    /// Samples the resolved track extent and retains exact tick matches when planning an edit.
    pub const fn new(step: BakeStep) -> Self {
        Self {
            step,
            range: None,
            preserve_key_ids: true,
            max_output_keys: Some(1_000_000),
            modifier_policy: ModifierBakePolicy::RejectPartialRangeWithModifiers,
        }
    }
}

/// Samples the specified read view, producing linear keys at the grid and interval endpoints.
///
/// An empty track supplies its default value over explicit bounds and has an empty inferred
/// extent. Samples that round to the same tick are coalesced. Musical indices must fit within
/// the exact integer precision of the tempo map's beat coordinates.
pub fn bake_curve(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<Vec<CurveKey>> {
    let mut workspace = CurveProcessingWorkspace::default();
    bake_curve_into(doc, track, view, options, &mut workspace)?;
    Ok(workspace.output)
}

/// Reuses the workspace for [`bake_curve`] and borrows its output.
pub fn bake_curve_into<'a>(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
    workspace: &'a mut CurveProcessingWorkspace,
) -> Result<&'a [CurveKey]> {
    let keys = &mut workspace.output;
    keys.clear();
    let Some((start, end, grid)) = bake_grid(doc, track, view, options)? else {
        return Ok(keys);
    };
    let source = doc.resolve_curve_track(track, view)?;
    let count = grid.estimate(start, end)?;
    let limit = options.max_output_keys.unwrap_or(usize::MAX);
    if count > limit && !matches!(grid, SampleGrid::Musical { .. }) {
        return Err(CoreError::CapacityExceeded {
            required: count,
            available: limit,
        });
    }
    let mut cursor = EvalCursor::default();
    keys.try_reserve_exact(count.min(limit))
        .map_err(|_| CoreError::ArithmeticOverflow)?;
    let mut sample = |keys: &mut Vec<CurveKey>, tick: Tick| {
        if keys.last().is_some_and(|key| key.tick >= tick) {
            return Ok(());
        }
        if keys.len() >= limit {
            return Err(CoreError::CapacityExceeded {
                required: keys.len().saturating_add(1),
                available: limit,
            });
        }
        let value = if matches!(source, ResolvedCurveTrack::Committed(_)) {
            evaluate_curve_at(doc, track, tick.into(), Some(&mut cursor))?
        } else {
            evaluate_curve_at_view(doc, track, view, tick.into(), Some(&mut cursor))?
        };
        if !value.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("baked curve value"));
        }
        keys.push(CurveKey::new(
            tick,
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            },
        ));
        Ok(())
    };

    sample(keys, start)?;
    if end > start {
        match grid {
            SampleGrid::Ticks(step) => {
                for index in 1..count - 1 {
                    let raw = i128::from(start.0) + index as i128 * i128::from(step.0);
                    sample(
                        keys,
                        Tick(i64::try_from(raw).map_err(|_| CoreError::ArithmeticOverflow)?),
                    )?;
                }
            }
            SampleGrid::Frames { rate, first, stop } => {
                for frame in first..stop {
                    sample(
                        keys,
                        rate.frame_to_tick(frame, doc.timebase().ticks_per_second)?,
                    )?;
                }
            }
            SampleGrid::Musical { step, first, last } => sample_musical_grid(
                &doc.timebase().tempo_map,
                (start, end),
                step,
                (first, last),
                keys,
                &mut sample,
            )?,
        }
        sample(keys, end)?;
    }
    Ok(keys)
}

/// Resamples a whole resolved track or an explicitly bounded subrange on a new grid.
pub fn resample_curve(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<Vec<CurveKey>> {
    let mut workspace = CurveProcessingWorkspace::default();
    resample_curve_into(doc, track, view, options, &mut workspace)?;
    Ok(workspace.output)
}

/// Reuses the workspace for [`resample_curve`] and borrows its output.
pub fn resample_curve_into<'a>(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
    workspace: &'a mut CurveProcessingWorkspace,
) -> Result<&'a [CurveKey]> {
    bake_curve_into(doc, track, view, options, workspace)
}

/// Allocation-free upper bound including endpoints, independent of the configured cap.
/// Musical subdivisions that round to the same tick can reduce the actual output.
pub fn estimate_bake_samples(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<usize> {
    bake_grid(doc, track, view, options)?
        .map_or(Ok(0), |(start, end, grid)| grid.estimate(start, end))
}

#[derive(Clone, Copy)]
enum SampleGrid {
    Ticks(Tick),
    Frames {
        rate: FrameRate,
        first: i64,
        stop: i64,
    },
    Musical {
        step: f64,
        first: i64,
        last: i64,
    },
}

impl SampleGrid {
    fn estimate(self, start: Tick, end: Tick) -> Result<usize> {
        if start == end {
            return Ok(1);
        }
        let interior = end.diff_i128(start) - 1;
        let count = match self {
            Self::Ticks(step) => interior / i128::from(step.0),
            Self::Frames { first, stop, .. } => i128::from(stop) - i128::from(first),
            Self::Musical { first, last, .. } => {
                (i128::from(last) - i128::from(first) + 1).min(interior)
            }
        };
        usize::try_from(count.max(0) + 2).map_err(|_| CoreError::ArithmeticOverflow)
    }
}

fn bake_grid(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<Option<(Tick, Tick, SampleGrid)>> {
    match options.step {
        BakeStep::FixedTickStep(step) if step <= Tick::ZERO => {
            return Err(CoreError::NonFiniteOrOutOfDomain("bake tick step"));
        }
        BakeStep::MusicalSubdivision { beats_per_step } => {
            positive_finite(beats_per_step, "bake beat step")?;
        }
        _ => {}
    }
    let source = doc.resolve_curve_track(track, view)?;
    let times = source.samples().times();
    let bounds = options
        .range
        .or_else(|| times.first().copied().zip(times.last().copied()));
    let Some((start, end)) = bounds else {
        return Ok(None);
    };
    check_bounds(start, end)?;

    let timebase = doc.timebase();
    let tps = timebase.ticks_per_second;
    let grid = match options.step {
        _ if start == end => SampleGrid::Ticks(Tick(1)),
        BakeStep::FixedTickStep(step) => SampleGrid::Ticks(step),
        BakeStep::FrameRate(rate) => {
            if i128::from(tps) * i128::from(rate.den()) <= i128::from(rate.num()) {
                SampleGrid::Ticks(Tick(1))
            } else {
                let mut first = rate
                    .tick_to_frame_floor(start, tps)?
                    .checked_add(1)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                let mut stop = rate.tick_to_frame_ceil(end, tps)?;
                if first < stop && rate.frame_to_tick(first, tps)? <= start {
                    first += 1;
                }
                if first < stop && rate.frame_to_tick(stop - 1, tps)? >= end {
                    stop -= 1;
                }
                SampleGrid::Frames { rate, first, stop }
            }
        }
        BakeStep::MusicalSubdivision {
            beats_per_step: step,
        } => {
            let map = &timebase.tempo_map;
            let slowest = map
                .points()
                .iter()
                .map(|p| p.bpm)
                .fold(f64::INFINITY, f64::min);
            if step * (60.0 * tps as f64 / slowest) < 1.0 {
                SampleGrid::Ticks(Tick(1))
            } else {
                const MAX_EXACT_INDEX: f64 = (1_u64 << 53) as f64;
                let first = libm::ceil(map.tick_real_to_beat(start.into())? / step);
                let last = libm::floor(map.tick_real_to_beat(end.into())? / step);
                if !(first.abs() <= MAX_EXACT_INDEX && last.abs() <= MAX_EXACT_INDEX) {
                    return Err(CoreError::ArithmeticOverflow);
                }
                SampleGrid::Musical {
                    step,
                    first: first as i64,
                    last: last as i64,
                }
            }
        }
    };
    Ok(Some((start, end, grid)))
}

fn sample_musical_grid(
    map: &TempoMap,
    (start, end): (Tick, Tick),
    step: f64,
    (mut index, last): (i64, i64),
    keys: &mut Vec<CurveKey>,
    sample: &mut impl FnMut(&mut Vec<CurveKey>, Tick) -> Result<()>,
) -> Result<()> {
    let tick_at = |index: i64| -> Result<Option<Tick>> {
        Ok(map.beat_to_tick_real(index as f64 * step)?.round_tick())
    };
    let mut previous = start;
    while index <= last {
        let Some(tick) = tick_at(index)? else {
            break;
        };
        if tick >= end {
            break;
        }
        if tick > previous {
            sample(keys, tick)?;
            previous = tick;
            index += 1;
        } else {
            // Skip the entire run of grid indices rounding to the same tick.
            let (mut lo, mut hi) = (index + 1, last + 1);
            while lo < hi {
                let mid = lo.midpoint(hi);
                if tick_at(mid)?.is_some_and(|tick| tick <= previous) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            index = lo;
        }
    }
    Ok(())
}

/// Plans one inclusive range replacement using the selected read view as the sample source.
/// Exact boundary matches retain the outward handles of the committed curve.
pub fn plan_bake_curve(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    if !doc.curve_track(track)?.modifiers().is_empty() {
        return plan_bake_modifiers(doc, track, view, options);
    }
    let mut keys = bake_curve(doc, track, view, options)?;
    let curve = doc.curve_track(track)?;
    let Some((first, last)) = keys.first().zip(keys.last()) else {
        return Ok(EditOutcome::NoChange);
    };
    let bounds = (first.tick, last.tick);
    let range = key_range(curve, bounds);
    if let Some(old) = matching_key(curve, range.start, bounds.0) {
        keys[0].tangent.in_dt = old.tangent.in_dt;
        keys[0].tangent.in_dv = old.tangent.in_dv;
        keys[0].pre_value = if same_value(old.value, keys[0].value) {
            old.pre_value
        } else {
            Some(incoming(&old))
        };
        if keys.len() == 1 {
            keys[0].tangent.tangent_mode = old.tangent.tangent_mode;
            keys[0].tangent.flags = old.tangent.flags;
        } else if old.tangent.is_weighted() {
            keys[0]
                .tangent
                .flags
                .set(crate::curve::TangentFlags::WEIGHTED, true);
        }
    }
    if let Some(old) = range
        .end
        .checked_sub(1)
        .and_then(|i| matching_key(curve, i, bounds.1))
    {
        let last = keys.last_mut().expect("bake contains its endpoints");
        last.tangent.out_dt = old.tangent.out_dt;
        last.tangent.out_dv = old.tangent.out_dv;
        last.tangent.interpolation = old.tangent.interpolation;
        if old.tangent.is_weighted() {
            last.tangent
                .flags
                .set(crate::curve::TangentFlags::WEIGHTED, true);
        }
    }
    validate_keys(&keys)?;
    let replacement = match_ids(curve, range, keys, options.preserve_key_ids);
    Ok(replacement_plan(doc, track, curve, bounds, replacement))
}

/// Bakes the modified samples over the requested interval and clears the entire
/// modifier stack in one atomic transaction. An empty modified curve requires
/// explicit sampling bounds. Exact tick matches can retain their key IDs.
pub fn plan_bake_modifiers(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    if curve.modifiers().is_empty() {
        return plan_bake_curve(doc, track, view, options);
    }
    if options.modifier_policy == ModifierBakePolicy::RejectPartialRangeWithModifiers {
        let samples = doc.resolve_curve_track(track, view)?.samples();
        let range = options.range.or_else(|| {
            samples
                .times()
                .first()
                .copied()
                .zip(samples.times().last().copied())
        });
        if let Some((lo, hi)) = range
            && (curve.times().first().is_some_and(|&t| t < lo)
                || curve.times().last().is_some_and(|&t| t > hi))
        {
            return Err(CoreError::EditRejected(
                "partial bake would clear track modifiers",
            ));
        }
    }
    let keys = bake_curve(doc, track, view, options)?;
    let Some((first, last)) = keys.first().zip(keys.last()) else {
        return Err(CoreError::EditRejected(
            "baking an empty modified curve needs a range",
        ));
    };
    let bounds = (first.tick, last.tick);
    let keys = match_ids(
        curve,
        key_range(curve, bounds),
        keys,
        options.preserve_key_ids,
    );
    Ok(EditOutcome::Changed(EditDelta::new(
        doc,
        vec![
            EditOp::ReplaceCurveRange {
                track,
                min_tick: bounds.0,
                max_tick: bounds.1,
                keys,
            },
            EditOp::SetCurveModifiers {
                track,
                modifiers: Vec::new(),
            },
        ],
    )))
}

/// Plans a whole-track or subrange resample as one undoable edit.
pub fn plan_resample_curve(
    doc: &TimelineDoc,
    track: TrackId,
    view: ReadView,
    options: BakeOptions,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    plan_bake_curve(doc, track, view, options)
}

/// Horizontal handle constraint used for simplification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SimplifyMode {
    /// Uniform time parameter, with both horizontal handle lengths set to a third of the span.
    #[default]
    StandardThird,
    /// Fit with monotone weighted time handles using the curve evaluator's time inversion.
    FreeWeighted,
}

/// Accuracy and work limits for simplifying a sampled curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimplifyOptions {
    pub max_error: f64,
    pub mode: SimplifyMode,
    /// Also retain the original spans immediately approaching and departing jumps.
    /// Step segments and dual-valued knots are retained in either setting.
    pub preserve_discontinuities: bool,
    /// Optional limit on error-driven subdivision. Unresolved spans retain their input keys.
    pub max_split_budget: Option<usize>,
}

impl Default for SimplifyOptions {
    fn default() -> Self {
        Self {
            max_error: 1e-3,
            mode: SimplifyMode::StandardThird,
            preserve_discontinuities: true,
            max_split_budget: None,
        }
    }
}

/// Simplifies ordered key samples with a maximum value error at each original key time.
///
/// Pinned dense indices, constant spans and dual-valued knots partition the fit. Both outward
/// endpoint handles are retained. New cubic spans carry the exact manual handles that passed
/// evaluation, and intervals that exhaust the split budget retain their original geometry.
pub fn simplify_curve_bezier(
    keys: &[CurveKey],
    pinned_indices: &[usize],
    options: SimplifyOptions,
) -> Result<Vec<CurveKey>> {
    let mut workspace = CurveProcessingWorkspace::default();
    simplify_curve_bezier_into(keys, pinned_indices, options, &mut workspace)?;
    Ok(workspace.output)
}

/// Reuses the workspace for [`simplify_curve_bezier`] and borrows its output.
pub fn simplify_curve_bezier_into<'a>(
    keys: &[CurveKey],
    pinned_indices: &[usize],
    options: SimplifyOptions,
    workspace: &'a mut CurveProcessingWorkspace,
) -> Result<&'a [CurveKey]> {
    positive_finite(options.max_error, "simplification max error")?;
    validate_keys(keys)?;
    let pinned = &mut workspace.pinned;
    pinned.clear();
    pinned.resize(keys.len(), false);
    workspace.output.clear();
    for &index in pinned_indices {
        *pinned
            .get_mut(index)
            .ok_or(CoreError::InvalidHandle("pinned key index"))? = true;
    }
    if keys.is_empty() {
        return Ok(&workspace.output);
    }

    let mut simplifier =
        Simplifier::new(keys, options, &mut workspace.stack, &mut workspace.output);
    let mut start = 0;
    for right in 1..keys.len() {
        let left = right - 1;
        if keys[left].tangent.interpolation == Interpolation::Constant
            || (options.preserve_discontinuities && (has_jump(keys, left) || has_jump(keys, right)))
        {
            simplifier.fit_run(start, left);
            simplifier.output.push(keys[right]);
            start = right;
        } else if pinned[right] || keys[right].pre_value.is_some() {
            simplifier.fit_run(start, right);
            start = right;
        }
    }
    simplifier.fit_run(start, keys.len() - 1);
    Ok(&workspace.output)
}

fn has_jump(keys: &[CurveKey], index: usize) -> bool {
    keys[index].pre_value.is_some()
        || (index > 0
            && keys[index - 1].tangent.interpolation == Interpolation::Constant
            && !same_value(keys[index - 1].value, keys[index].value))
}

struct Simplifier<'a> {
    keys: &'a [CurveKey],
    options: SimplifyOptions,
    remaining_splits: usize,
    stack: &'a mut Vec<(usize, usize, bool)>,
    output: &'a mut Vec<CurveKey>,
    #[cfg(test)]
    fitted_samples: usize,
}

impl<'a> Simplifier<'a> {
    fn new(
        keys: &'a [CurveKey],
        options: SimplifyOptions,
        stack: &'a mut Vec<(usize, usize, bool)>,
        output: &'a mut Vec<CurveKey>,
    ) -> Self {
        stack.clear();
        output.push(keys[0]);
        Self {
            keys,
            options,
            remaining_splits: options.max_split_budget.unwrap_or(usize::MAX),
            stack,
            output,
            #[cfg(test)]
            fitted_samples: 0,
        }
    }

    fn fit_run(&mut self, start: usize, end: usize) {
        self.stack.push((start, end, false));
        while let Some((left, right, parent_skewed)) = self.stack.pop() {
            if right - left < 2 {
                self.output.extend_from_slice(&self.keys[left + 1..=right]);
                continue;
            }
            let samples = &self.keys[left..=right];
            #[cfg(test)]
            {
                self.fitted_samples += samples.len();
            }
            let fit = best_fit(samples, self.options);
            if fit.error <= self.options.max_error {
                fit.span
                    .write_left(self.output.last_mut().expect("span start was emitted"));
                self.output.push(fit.span.right);
            } else if self.remaining_splits == 0 {
                self.output.extend_from_slice(&samples[1..]);
            } else {
                self.remaining_splits -= 1;
                let width = right - left;
                let skewed = fit.worst.min(width - fit.worst) < width.div_ceil(10);
                // Two successive splits shrink a branch by a constant factor even when
                // the worst sample keeps landing next to the same endpoint.
                let fallback = parent_skewed && skewed;
                let split = left + if fallback { width / 2 } else { fit.worst };
                self.stack.push((split, right, skewed && !fallback));
                self.stack.push((left, split, skewed && !fallback));
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Span {
    left: CurveKey,
    right: CurveKey,
}

impl Span {
    fn width(&self) -> f64 {
        self.right.tick.diff_i128(self.left.tick) as f64
    }

    fn at(&self, time: TickReal) -> f64 {
        eval_span_at_real(
            self.left.tick,
            self.left.value,
            &self.left.tangent,
            self.right.tick,
            incoming(&self.right),
            &self.right.tangent,
            time,
        )
    }

    fn cubic_handles(&mut self, (out_dt, out_dv): (f64, f64), (in_dt, in_dv): (f64, f64)) {
        self.left.tangent.out_dt = out_dt;
        self.left.tangent.out_dv = out_dv;
        self.left.tangent.interpolation = Interpolation::CubicBezier;
        self.left.tangent.tangent_mode = TangentMode::Free;
        self.right.tangent.in_dt = in_dt;
        self.right.tangent.in_dv = in_dv;
        self.right.tangent.tangent_mode = TangentMode::Free;
        self.left
            .tangent
            .flags
            .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
        self.right
            .tangent
            .flags
            .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
        if !self.uniform_time() {
            self.left
                .tangent
                .flags
                .set(crate::curve::TangentFlags::WEIGHTED, true);
            self.right
                .tangent
                .flags
                .set(crate::curve::TangentFlags::WEIGHTED, true);
        }
    }

    fn correct_candidate_handles(&mut self) {
        let width = self.width();
        let out = (self.left.tangent.out_dt, self.left.tangent.out_dv);
        let incoming = (self.right.tangent.in_dt, self.right.tangent.in_dv);
        // Past 4/3 of the span the time cubic cannot be monotone. Check this bound
        // before the shared criterion multiplies the two normalized lengths.
        let (out, incoming) = if out.0.max(-incoming.0) > MAX_MONOTONE_HANDLE_RATIO * width {
            correct_bezpart_span(width, out, incoming)
        } else {
            monotone_span_handles(width, &self.left.tangent, &self.right.tangent)
        };
        self.cubic_handles(out, incoming);
    }

    fn write_left(&self, left: &mut CurveKey) {
        left.tangent.out_dt = self.left.tangent.out_dt;
        left.tangent.out_dv = self.left.tangent.out_dv;
        left.tangent.interpolation = self.left.tangent.interpolation;
        left.tangent.tangent_mode = self.left.tangent.tangent_mode;
        left.tangent
            .flags
            .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
        if self.left.tangent.is_weighted() {
            left.tangent
                .flags
                .set(crate::curve::TangentFlags::WEIGHTED, true);
        }
    }

    fn parameter(&self, time: TickReal) -> f64 {
        bezier_parameter_at_real(
            self.left.tick,
            &self.left.tangent,
            self.right.tick,
            &self.right.tangent,
            time,
        )
    }

    fn uniform_time(&self) -> bool {
        let width = self.width();
        let tolerance = 3e-12 * width;
        (self.left.tangent.out_dt * 3.0 - width).abs() < tolerance
            && (-self.right.tangent.in_dt * 3.0 - width).abs() < tolerance
    }
}

struct Fit {
    span: Span,
    error: f64,
    worst: usize,
}

fn best_fit(samples: &[CurveKey], options: SimplifyOptions) -> Fit {
    let span = Span {
        left: samples[0],
        right: samples[samples.len() - 1],
    };
    let third = span.width() / 3.0;
    if options.mode == SimplifyMode::StandardThird {
        return fit_offsets(span, samples, [third, -third]);
    }

    let mut best = fit_offsets(
        span,
        samples,
        [span.left.tangent.out_dt, span.right.tangent.in_dt],
    );
    if best.error <= options.max_error {
        return best;
    }
    let try_fit = |best: &mut Fit, dt| {
        let candidate = fit_offsets(span, samples, dt);
        if candidate.error < best.error {
            *best = candidate;
        }
        best.error <= options.max_error
    };
    if try_fit(&mut best, [third, -third]) {
        return best;
    }
    // Search both time weights independently. Each probe solves the vertical fit anew
    // at the actual parameters for its corrected horizontal controls.
    for fraction in [0.5, 0.25, 0.125, 0.0625, 0.03125] {
        let out = best.span.left.tangent.out_dt;
        let incoming = best.span.right.tangent.in_dt;
        let step = fraction * span.width();
        for dt in [
            [out + step, incoming],
            [(out - step).max(0.0), incoming],
            [out, incoming - step],
            [out, (incoming + step).min(0.0)],
        ] {
            if try_fit(&mut best, dt) {
                return best;
            }
        }
    }
    best
}

fn fit_offsets(mut span: Span, samples: &[CurveKey], [out_dt, in_dt]: [f64; 2]) -> Fit {
    span.cubic_handles((out_dt, 0.0), (in_dt, 0.0));
    span.correct_candidate_handles();

    let interior = &samples[1..samples.len() - 1];
    let end_value = incoming(&span.right);
    let scale = interior
        .iter()
        .map(|sample| sample.value.abs())
        .fold(span.left.value.abs().max(end_value.abs()), f64::max)
        .max(f64::MIN_POSITIVE);
    let base = CubicValue::new(span.left.value, end_value, 0.0, 0.0);
    let width = span.width();
    let uniform = span.uniform_time();
    let (mut aa, mut ab, mut bb, mut ay, mut by) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for sample in interior {
        let [u, v] = if uniform {
            let from_start = sample.tick.diff_i128(span.left.tick);
            let to_end = span.right.tick.diff_i128(sample.tick);
            if from_start <= to_end {
                let u = from_start as f64 / width;
                [u, 1.0 - u]
            } else {
                let v = to_end as f64 / width;
                [1.0 - v, v]
            }
        } else {
            let u = span.parameter(sample.tick.into());
            [u, 1.0 - u]
        };
        let out_weight = 3.0 * u * v * v;
        let in_weight = 3.0 * u * u * v;
        let chord = base.at_parameter([u, v]);
        let difference = sample.value - chord;
        let residual = if difference.is_finite() {
            difference / scale
        } else {
            sample.value / scale - chord / scale
        };
        aa += out_weight * out_weight;
        ab += out_weight * in_weight;
        bb += in_weight * in_weight;
        ay += out_weight * residual;
        by += in_weight * residual;
    }

    let determinant = libm::fma(aa, bb, -(ab * ab));
    let (out_dv, in_dv) = if determinant > f64::EPSILON * aa * bb {
        (
            (ay * bb - by * ab) / determinant,
            (by * aa - ay * ab) / determinant,
        )
    } else {
        // The rank-one system (for example a single interior sample) has a
        // minimum-norm solution along its one constraint direction.
        let trace = aa + bb;
        (ay / trace, by / trace)
    };
    span.cubic_handles(
        (span.left.tangent.out_dt, out_dv * scale),
        (span.right.tangent.in_dt, in_dv * scale),
    );
    let mut fit = Fit {
        span,
        error: f64::INFINITY,
        worst: samples.len() / 2,
    };
    if valid_key(&span.left) && valid_key(&span.right) {
        // Endpoints are retained, including the right knot's distinct incoming value.
        // The same evaluator measures the actual handles stored in the replacement.
        fit.error = error_at(span.at(span.left.tick.into()), span.left.value)
            .max(error_at(span.at(span.right.tick.into()), end_value));
        for (index, sample) in interior.iter().enumerate() {
            let error = error_at(span.at(sample.tick.into()), sample.value);
            if error > fit.error {
                fit.error = error;
                fit.worst = index + 1;
            }
        }
    }
    fit
}

pub use plan_simplify_curve as plan_simplify_curve_bezier;

/// Fits the selected committed keys and plans a single replacement. Bounds are inclusive.
/// Every retained key keeps its ID. Pins outside the interval are already retained.
pub fn plan_simplify_curve(
    doc: &TimelineDoc,
    track: TrackId,
    bounds: Option<(Tick, Tick)>,
    pinned: &[KeyId],
    options: SimplifyOptions,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    let range = selected_keys(curve, bounds)?;
    let mut indices = Vec::new();
    for &id in pinned {
        let index = curve
            .dense_index(id)
            .ok_or(CoreError::InvalidHandle("pinned key"))?;
        if range.contains(&index) {
            indices.push(index - range.start);
        }
    }
    let original = read_keys(curve, range.clone());
    let keys = simplify_curve_bezier(&original, &indices, options)?;
    Ok(plan_existing_keys(doc, track, curve, range, keys))
}

/// A value filter over neighboring keys in a continuous portion of a curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SmoothFilter {
    Gaussian {
        sigma_ticks: f64,
        radius_keys: usize,
    },
    /// A time-weighted mean over a window extending up to `window_radius` keys on each side.
    MovingAverage { window_radius: usize },
}

/// Filter and endpoint policy for curve denoising.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmoothOptions {
    pub filter: SmoothFilter,
    /// Keep the values of the first and last selected keys.
    pub pin_endpoints: bool,
}

/// Filters values inside inclusive bounds and returns the full curve in tick order.
/// Neighboring keys supply context within each continuous run. Tangent updates can extend
/// beyond the selection through automatic chains. Dual-valued knots retain both values.
pub fn smooth_curve(
    curve: &CurveTrack,
    bounds: Option<(Tick, Tick)>,
    options: SmoothOptions,
) -> Result<Vec<CurveKey>> {
    let mut workspace = CurveProcessingWorkspace::default();
    smooth_curve_into(curve, bounds, options, &mut workspace)?;
    Ok(workspace.output)
}

/// Reuses the workspace for [`smooth_curve`] and borrows its output.
pub fn smooth_curve_into<'a>(
    curve: &CurveTrack,
    bounds: Option<(Tick, Tick)>,
    options: SmoothOptions,
    workspace: &'a mut CurveProcessingWorkspace,
) -> Result<&'a [CurveKey]> {
    if let SmoothFilter::Gaussian { sigma_ticks, .. } = options.filter {
        positive_finite(sigma_ticks, "Gaussian sigma in ticks")?;
    }
    let mut selected = selected_keys(curve, bounds)?;
    let keys = &mut workspace.output;
    keys.clear();
    keys.extend(
        curve
            .dense_to_key()
            .iter()
            .map(|&id| curve.key(id).expect("valid dense key id")),
    );
    if options.pin_endpoints && selected.len() >= 2 {
        selected.start += 1;
        selected.end -= 1;
    } else if options.pin_endpoints {
        return Ok(keys);
    }
    if selected.is_empty() {
        return Ok(keys);
    }

    let original = curve.values();
    let values = &mut workspace.values;
    values.clear();
    values.extend_from_slice(original);
    let mut start = 0;
    for i in 1..keys.len() {
        if keys[i - 1].tangent.interpolation == Interpolation::Constant {
            filter_values(keys, values, start..i, &selected, options.filter);
            start = i;
        } else if keys[i].pre_value.is_some() {
            filter_values(keys, values, start..i + 1, &selected, options.filter);
            start = i;
        }
    }
    filter_values(keys, values, start..keys.len(), &selected, options.filter);
    if values.as_slice() == original {
        return Ok(keys);
    }

    let affected = &mut workspace.affected;
    affected_handles(
        keys,
        original,
        values,
        curve,
        affected,
        &mut workspace.pending,
    );
    let tangents = &mut workspace.tangents;
    tangents.clear();
    tangents.extend_from_slice(curve.tangents());
    // Unaffected knots have no solver dependency on the edited values.
    for (tangent, &sides) in tangents.iter_mut().zip(affected.iter()) {
        if sides == [false; 2] {
            tangent.tangent_mode = TangentMode::Free;
        }
    }
    recalc_tangents_with_scratch(
        curve.times(),
        values,
        |i| smoothing_pre_value(keys, values, i),
        tangents,
        curve.smooth_mode,
        curve.cyclic_handles,
        &mut workspace.solver,
    )?;
    for (((key, value), tangent), [incoming, outgoing]) in keys
        .iter_mut()
        .zip(values.iter().copied())
        .zip(tangents)
        .zip(affected.iter().copied())
    {
        key.value = value;
        if incoming {
            key.tangent.in_dt = tangent.in_dt;
            key.tangent.in_dv = tangent.in_dv;
        }
        if outgoing {
            key.tangent.out_dt = tangent.out_dt;
            key.tangent.out_dv = tangent.out_dv;
        }
    }
    validate_keys(keys)?;
    Ok(keys)
}

fn filter_values(
    keys: &[CurveKey],
    values: &mut [f64],
    run: Range<usize>,
    selected: &Range<usize>,
    filter: SmoothFilter,
) {
    let radius = match filter {
        SmoothFilter::Gaussian { radius_keys, .. } => radius_keys,
        SmoothFilter::MovingAverage { window_radius } => window_radius,
    };
    for i in run.start.max(selected.start)..run.end.min(selected.end) {
        if keys[i].pre_value.is_some() {
            continue;
        }
        let first = i.saturating_sub(radius).max(run.start);
        let last = i.saturating_add(radius).min(run.end - 1);
        if first == last {
            continue;
        }
        let mut average = keys[i].value;
        let mut total = 0.0;
        for j in first..=last {
            let value = if j + 1 == run.end {
                incoming(&keys[j])
            } else {
                keys[j].value
            };
            let weight = match filter {
                SmoothFilter::Gaussian { sigma_ticks, .. } => {
                    let distance = keys[j].tick.diff_i128(keys[i].tick) as f64 / sigma_ticks;
                    libm::exp(-0.5 * distance * distance)
                }
                SmoothFilter::MovingAverage { .. } => {
                    // The integral of the piecewise-linear samples gives each knot half
                    // the time on either side within the window.
                    let previous = j.saturating_sub(1).max(first);
                    let next = (j + 1).min(last);
                    0.5 * keys[next].tick.diff_i128(keys[previous].tick) as f64
                }
            };
            if weight > 0.0 {
                total += weight;
                average = lerp(average, value, weight / total);
            }
        }
        values[i] = average;
    }
}

fn smoothing_pre_value(keys: &[CurveKey], values: &[f64], i: usize) -> Option<f64> {
    if i > 0 && keys[i - 1].tangent.interpolation == Interpolation::Constant {
        // The left limit of a constant segment is the held value, even at a dual knot.
        Some(values[i - 1])
    } else {
        keys[i].pre_value
    }
}

fn affected_handles(
    keys: &[CurveKey],
    original: &[f64],
    values: &[f64],
    curve: &CurveTrack,
    affected: &mut Vec<[bool; 2]>,
    pending: &mut Vec<usize>,
) {
    affected.clear();
    affected.resize(keys.len(), [false; 2]);
    let last = keys.len() - 1;
    let jump = |i, samples: &[f64]| {
        smoothing_pre_value(keys, samples, i).is_some_and(|v| !same_value(v, samples[i]))
    };
    let automatic = |i: usize| {
        matches!(
            keys[i].tangent.tangent_mode,
            TangentMode::Auto | TangentMode::AutoClamped
        )
    };
    let cyclic = |samples| {
        curve.cyclic_handles
            && last >= 2
            && automatic(0)
            && automatic(last)
            && !jump(0, samples)
            && !jump(last, samples)
    };
    for i in 0..last {
        if keys[i].tangent.interpolation != Interpolation::Constant
            && (!same_value(original[i], values[i])
                || (keys[i + 1].pre_value.is_none() && !same_value(original[i + 1], values[i + 1])))
        {
            affected[i][1] = true;
            affected[i + 1][0] = true;
        }
    }
    let continuous = curve.smooth_mode == CurveSmoothMode::ContinuousAccel;
    for i in 0..=last {
        if jump(i, original) != jump(i, values) {
            affected[i] = [true; 2];
            // A newly fixed or freed boundary can change the neighboring chain's
            // solution even when the secant or value on that side did not change.
            if continuous && automatic(i) {
                if i > 0 {
                    affected[i - 1][1] = true;
                }
                if i < last {
                    affected[i + 1][0] = true;
                }
            }
        }
    }
    let crosses_seam = cyclic(values);
    if cyclic(original) != crosses_seam {
        affected[0] = [true; 2];
        affected[last] = [true; 2];
    }
    pending.clear();
    let coupled = |i| automatic(i) && !jump(i, values);
    for (i, sides) in affected.iter_mut().enumerate() {
        if sides[0] || sides[1] {
            if coupled(i) {
                *sides = [true; 2];
                pending.push(i);
            } else if (i == 0 || i == last) && !jump(i, values) {
                *sides = [true; 2];
            }
        }
    }
    // Walk the affected automatic chains in both directions. A manual or jump knot fixes
    // the boundary slope, and a cyclic seam can connect the two ends of the track.
    while let Some(i) = pending.pop() {
        let previous = if i == 0 && crosses_seam {
            Some(last)
        } else {
            i.checked_sub(1).filter(|_| continuous)
        };
        let next = if i == last && crosses_seam {
            Some(0)
        } else {
            (continuous && i < last).then_some(i + 1)
        };
        for (side, neighbor) in [previous, next].into_iter().enumerate() {
            let Some(neighbor) = neighbor else { continue };
            if coupled(neighbor) && affected[neighbor] != [true; 2] {
                affected[neighbor] = [true; 2];
                pending.push(neighbor);
            } else if continuous {
                // The fixed handle facing this chain is part of the solved boundary condition.
                affected[neighbor][1 - side] = true;
            }
        }
    }
}

/// Plans an inclusive value filter and the resulting tangent updates as one undoable edit.
/// The replacement retains all key IDs and extends to any updated boundary tangents.
pub fn plan_smooth_curve(
    doc: &TimelineDoc,
    track: TrackId,
    bounds: Option<(Tick, Tick)>,
    options: SmoothOptions,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    let mut keys = smooth_curve(curve, bounds, options)?;
    let mut differences = keys
        .iter()
        .zip(curve.dense_to_key())
        .enumerate()
        .filter(|(_, (key, id))| curve.key(**id).as_ref() != Some(*key));
    let Some((first, _)) = differences.next() else {
        return Ok(EditOutcome::NoChange);
    };
    let last = differences.next_back().map_or(first, |(index, _)| index);
    let replacement = keys.drain(first..=last).collect();
    Ok(plan_existing_keys(
        doc,
        track,
        curve,
        first..last + 1,
        replacement,
    ))
}

/// Removes provably redundant interior keys within a finite, nonnegative tolerance.
///
/// Endpoints, dual-valued knots and the location and values of constant jumps are retained.
/// Bounds on successive merges accumulate against the original spans.
pub fn clean_redundant_keys(keys: &[CurveKey], epsilon: f64) -> Result<Vec<CurveKey>> {
    let mut workspace = CurveProcessingWorkspace::default();
    clean_redundant_keys_into(keys, epsilon, &mut workspace)?;
    Ok(workspace.output)
}

/// Reuses the workspace for [`clean_redundant_keys`] and borrows its output.
pub fn clean_redundant_keys_into<'a>(
    keys: &[CurveKey],
    epsilon: f64,
    workspace: &'a mut CurveProcessingWorkspace,
) -> Result<&'a [CurveKey]> {
    if !epsilon.is_finite() || epsilon < 0.0 {
        return Err(CoreError::NonFiniteOrOutOfDomain("key cleanup epsilon"));
    }
    validate_keys(keys)?;
    let output = &mut workspace.output;
    output.clear();
    let [first, middle, tail @ ..] = keys else {
        output.extend_from_slice(keys);
        return Ok(output);
    };
    output.push(*first);
    let mut middle = *middle;
    let mut prior_error = 0.0;
    for &right in tail {
        let left = output.last_mut().expect("initial cleanup key");
        let before = Span {
            left: *left,
            right: middle,
        };
        let after = Span {
            left: middle,
            right,
        };
        if let Some((merged, error)) = redundant_merge(before, after, prior_error, epsilon) {
            merged.write_left(left);
            middle = merged.right;
            prior_error = error;
        } else {
            output.push(middle);
            middle = right;
            prior_error = 0.0;
        }
    }
    output.push(middle);
    Ok(output)
}

fn redundant_merge(
    before: Span,
    after: Span,
    prior_error: f64,
    epsilon: f64,
) -> Option<(Span, f64)> {
    if before.right.pre_value.is_some() {
        return None;
    }
    let mut merged = Span {
        left: before.left,
        right: after.right,
    };
    let constant = before.interpolation() == Interpolation::Constant
        || after.interpolation() == Interpolation::Constant;
    if same_value(before.left.value, after.left.value) && before.is_flat() && after.is_flat() {
        merged.left.tangent.interpolation = if constant {
            Interpolation::Constant
        } else {
            Interpolation::Linear
        };
        return Some((merged, prior_error));
    }
    if constant {
        return None;
    }
    if before.interpolation() == Interpolation::Linear
        && after.interpolation() == Interpolation::Linear
    {
        // The difference of two linear pieces reaches its extremum at a knot.
        let error = prior_error + error_at(merged.at(before.right.tick.into()), before.right.value);
        return (error <= epsilon).then_some((merged, error));
    }

    let [out, middle_in] = before.bezier_handles()?;
    let [middle_out, incoming] = after.bezier_handles()?;
    let width = merged.width();
    let uniform = before.is_uniform() && after.is_uniform();
    let mut ratios = [before.width() / width, after.width() / width];
    if !uniform && middle_in.0 < 0.0 && middle_out.0 > 0.0 {
        // For a subdivided cubic the shared knot's handles are proportional to the
        // parent parameter on each side. This recovers the original controls as a candidate.
        let total = middle_out.0 - middle_in.0;
        ratios = [-middle_in.0 / total, middle_out.0 / total];
    }
    let [u, v] = ratios;
    let (out_dt, in_dt) = if uniform {
        (width / 3.0, -width / 3.0)
    } else {
        (out.0 / u, incoming.0 / v)
    };
    merged.cubic_handles((out_dt, out.1 / u), (in_dt, incoming.1 / v));
    merged.correct_candidate_handles();
    if !valid_key(&merged.left) || !valid_key(&merged.right) {
        return None;
    }

    let polygon = merged.control_polygon(merged.left.tick)?;
    let split = if merged.is_uniform() {
        before.width() / width
    } else {
        merged.parameter(before.right.tick.into())
    };
    let (left, right) = de_casteljau_split_at_u(polygon, split);
    let left_error = certify_deviation(&before, &merged, left, epsilon - prior_error)?;
    let right_error = certify_deviation(&after, &merged, right, epsilon)?;
    let error = (prior_error + left_error).max(right_error);
    (error <= epsilon).then_some((merged, error))
}

impl Span {
    fn interpolation(&self) -> Interpolation {
        self.left.tangent.interpolation
    }

    fn is_uniform(&self) -> bool {
        self.interpolation() == Interpolation::Linear || self.uniform_time()
    }

    fn is_flat(&self) -> bool {
        self.interpolation() == Interpolation::Constant
            || (same_value(self.left.value, incoming(&self.right))
                && (self.interpolation() != Interpolation::CubicBezier
                    || (self.left.tangent.out_dv == 0.0 && self.right.tangent.in_dv == 0.0)))
    }

    fn bezier_handles(&self) -> Option<[(f64, f64); 2]> {
        match self.interpolation() {
            Interpolation::Linear => {
                let dt = self.width() / 3.0;
                let dv = incoming(&self.right) / 3.0 - self.left.value / 3.0;
                Some([(dt, dv), (-dt, -dv)])
            }
            Interpolation::CubicBezier => {
                let width = self.width();
                let (out, incoming) =
                    monotone_span_handles(width, &self.left.tangent, &self.right.tangent);
                (out.0.max(-incoming.0) <= MAX_MONOTONE_HANDLE_RATIO * width)
                    .then_some([out, incoming])
            }
            _ => None,
        }
    }

    fn control_polygon(&self, origin: Tick) -> Option<[[f64; 2]; 4]> {
        let [mut out, mut in_handle] = self.bezier_handles()?;
        if self.is_uniform() {
            out.0 = self.width() / 3.0;
            in_handle.0 = -out.0;
        }
        let left = self.left.tick.diff_i128(origin) as f64;
        let right = self.right.tick.diff_i128(origin) as f64;
        let end = incoming(&self.right);
        Some([
            [left, self.left.value],
            [left + out.0, self.left.value + out.1],
            [right + in_handle.0, end + in_handle.1],
            [right, end],
        ])
    }

    fn min_time_derivative_third(&self) -> f64 {
        let width = self.width();
        if self.is_uniform() {
            return width / 3.0;
        }
        let ((out, _), (in_dt, _)) =
            monotone_span_handles(width, &self.left.tangent, &self.right.tangent);
        let left = out / width;
        let right = -in_dt / width;
        let middle = 1.0 - left - right;
        let curvature = left - 2.0 * middle + right;
        let mut minimum = left.min(right);
        if curvature > 0.0 {
            let u = ((left - middle) / curvature).clamp(0.0, 1.0);
            let v = 1.0 - u;
            minimum = minimum.min(v * v * left + 2.0 * u * v * middle + u * u * right);
        }
        (minimum - 16.0 * f64::EPSILON) * width
    }

    fn max_value_derivative_third(&self) -> f64 {
        let Some([out, in_handle]) = self.bezier_handles() else {
            return f64::INFINITY;
        };
        let middle = (incoming(&self.right) - self.left.value) + in_handle.1 - out.1;
        middle.abs().max(out.1.abs()).max(in_handle.1.abs())
    }

    fn bounds(&self, start: TickReal, end: TickReal) -> super::SpanValueBounds {
        let parameter = |time: TickReal| {
            if self.interpolation() == Interpolation::CubicBezier {
                self.parameter(time)
            } else {
                time.ratio_in_span(self.left.tick, self.right.tick)
            }
        };
        // Expand the parameter interval to include the time inverter's stopping tolerance.
        let padding = 2e-12;
        span_value_bounds_subinterval(
            self.left.tick,
            self.left.value,
            &self.left.tangent,
            self.right.tick,
            incoming(&self.right),
            &self.right.tangent,
            parameter(start) - padding,
            parameter(end) + padding,
        )
    }
}

fn certify_deviation(
    original: &Span,
    merged: &Span,
    part: [[f64; 2]; 4],
    epsilon: f64,
) -> Option<f64> {
    const MAX_DEPTH: usize = 10;
    let start = TickReal::from_tick(original.left.tick);
    let end = TickReal::from_tick(original.right.tick);
    let deviation = |time| error_at(original.at(time), merged.at(time));
    let mid = TickReal(start.0.midpoint(end.0));
    let mut error = deviation(start).max(deviation(end)).max(deviation(mid));
    if error > epsilon {
        return None;
    }

    let min_time_rate = merged.min_time_derivative_third();
    if min_time_rate > 0.0 {
        // At the same parameter both coordinate differences lie in the control hull.
        // The maximum slope of the final curve converts that time mismatch to value error.
        let control = original.control_polygon(merged.left.tick)?;
        let mut time_gap: f64 = 0.0;
        let mut value_gap: f64 = 0.0;
        let mut value_scale: f64 = 0.0;
        for ([x, y], [px, py]) in control.into_iter().zip(part) {
            time_gap = time_gap.max(error_at(x, px));
            value_gap = value_gap.max(error_at(y, py));
            value_scale = value_scale.max(y.abs()).max(py.abs());
        }
        let max_value_rate = merged.max_value_derivative_third();
        let roundoff = 32.0 * f64::EPSILON;
        let inversion_error = 3e-12 * (max_value_rate + original.max_value_derivative_third());
        let bound = value_gap
            + ((time_gap + roundoff * merged.width()) / min_time_rate) * max_value_rate
            + roundoff * value_scale
            + inversion_error;
        if bound <= epsilon {
            return Some(bound.max(error));
        }
    }

    // For distinct time maps, certify the image of each time cell by enclosing both
    // evaluated curves. A cell unresolved at the depth limit keeps the original key.
    // Depth-first traversal retains at most one sibling per level.
    let mut pending = [(start, end, 0); MAX_DEPTH + 1];
    let mut len = 1;
    while len != 0 {
        len -= 1;
        let (lo, hi, depth) = pending[len];
        let mid = TickReal(lo.0.midpoint(hi.0));
        let observed = deviation(mid);
        if observed > epsilon {
            return None;
        }
        let a = original.bounds(lo, hi);
        let b = merged.bounds(lo, hi);
        let bound = error_at(a.max_v, b.min_v).max(error_at(b.max_v, a.min_v));
        if bound <= epsilon {
            error = error.max(bound).max(observed);
        } else if depth == MAX_DEPTH || mid == lo || mid == hi {
            return None;
        } else {
            pending[len] = (mid, hi, depth + 1);
            pending[len + 1] = (lo, mid, depth + 1);
            len += 2;
        }
    }
    Some(error)
}

/// Plans cleanup of the committed keys in inclusive bounds, keeping the IDs of every survivor.
pub fn plan_clean_redundant_keys(
    doc: &TimelineDoc,
    track: TrackId,
    bounds: Option<(Tick, Tick)>,
    epsilon: f64,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    let range = selected_keys(curve, bounds)?;
    let keys = clean_redundant_keys(&read_keys(curve, range.clone()), epsilon)?;
    Ok(plan_existing_keys(doc, track, curve, range, keys))
}

fn incoming(key: &CurveKey) -> f64 {
    key.pre_value.unwrap_or(key.value)
}

#[allow(clippy::float_cmp)] // Exact equality distinguishes holds and detects canonical no-ops.
fn same_value(a: f64, b: f64) -> bool {
    a == b
}

fn error_at(actual: f64, expected: f64) -> f64 {
    let error = (actual - expected).abs();
    if error.is_finite() {
        error
    } else {
        f64::INFINITY
    }
}

fn positive_finite(value: f64, name: &'static str) -> Result<()> {
    if !value.is_finite() || value <= 0.0 {
        return Err(CoreError::NonFiniteOrOutOfDomain(name));
    }
    Ok(())
}

fn valid_key(key: &CurveKey) -> bool {
    key.tangent.validate().is_ok()
        && key.value.is_finite()
        && incoming(key).is_finite()
        && (key.value + key.tangent.out_dv).is_finite()
        && (incoming(key) + key.tangent.in_dv).is_finite()
}

fn validate_keys(keys: &[CurveKey]) -> Result<()> {
    if keys.windows(2).any(|pair| pair[0].tick >= pair[1].tick) {
        return Err(CoreError::InvariantViolation(
            "curve key times must increase",
        ));
    }
    if keys.iter().any(|key| !valid_key(key)) {
        return Err(CoreError::NonFiniteOrOutOfDomain(
            "curve key or handle value",
        ));
    }
    Ok(())
}

fn check_bounds(start: Tick, end: Tick) -> Result<()> {
    if start > end {
        return Err(CoreError::EditRejected("curve range must be ordered"));
    }
    Ok(())
}

fn key_range(curve: &CurveTrack, (start, end): (Tick, Tick)) -> Range<usize> {
    let times = curve.times();
    times.partition_point(|&tick| tick < start)..times.partition_point(|&tick| tick <= end)
}

fn selected_keys(curve: &CurveTrack, bounds: Option<(Tick, Tick)>) -> Result<Range<usize>> {
    if let Some((start, end)) = bounds {
        check_bounds(start, end)?;
        Ok(key_range(curve, (start, end)))
    } else {
        Ok(0..curve.times().len())
    }
}

fn read_keys(curve: &CurveTrack, range: Range<usize>) -> Vec<CurveKey> {
    curve.dense_to_key()[range]
        .iter()
        .map(|&id| curve.key(id).expect("valid dense key id"))
        .collect()
}

fn matching_key(curve: &CurveTrack, index: usize, tick: Tick) -> Option<CurveKey> {
    if curve.times().get(index) == Some(&tick) {
        curve.key(curve.dense_to_key()[index])
    } else {
        None
    }
}

fn match_ids(
    curve: &CurveTrack,
    range: Range<usize>,
    keys: Vec<CurveKey>,
    preserve: bool,
) -> Vec<(Option<KeyId>, CurveKey)> {
    let mut old = range.start;
    keys.into_iter()
        .map(|key| {
            let mut id = None;
            if preserve {
                while old < range.end && curve.times()[old] < key.tick {
                    old += 1;
                }
                if old < range.end && curve.times()[old] == key.tick {
                    id = Some(curve.dense_to_key()[old]);
                }
            }
            (id, key)
        })
        .collect()
}

fn plan_existing_keys(
    doc: &TimelineDoc,
    track: TrackId,
    curve: &CurveTrack,
    range: Range<usize>,
    keys: Vec<CurveKey>,
) -> EditOutcome {
    if range.is_empty() {
        return EditOutcome::NoChange;
    }
    let bounds = (curve.times()[range.start], curve.times()[range.end - 1]);
    let replacement = match_ids(curve, range, keys, true);
    replacement_plan(doc, track, curve, bounds, replacement)
}

fn replacement_plan(
    doc: &TimelineDoc,
    track: TrackId,
    curve: &CurveTrack,
    (min_tick, max_tick): (Tick, Tick),
    keys: Vec<(Option<KeyId>, CurveKey)>,
) -> EditOutcome {
    let old = &curve.dense_to_key()[key_range(curve, (min_tick, max_tick))];
    if keys.len() == old.len()
        && keys.iter().zip(old).all(|((id, key), &old_id)| {
            *id == Some(old_id) && curve.key(old_id).as_ref() == Some(key)
        })
    {
        return EditOutcome::NoChange;
    }
    EditOutcome::Changed(EditDelta::new(
        doc,
        vec![EditOp::ReplaceCurveRange {
            track,
            min_tick,
            max_tick,
            keys,
        }],
    ))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::curve::insert_breakdown_span;
    use crate::id::{DocId, SessionId};
    use crate::model::TrackKind;
    use crate::model::preview::KeyCollisionPolicy;
    use crate::time::{TempoCurve, TempoPoint};
    use crate::transaction::{HistoryStack, apply_delta};

    fn key(tick: i64, value: f64) -> CurveKey {
        CurveKey::new(
            Tick(tick),
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            },
        )
    }

    #[test]
    fn warmed_processing_reuses_all_scratch_and_matches_one_shot_bits() {
        let mut keys: Vec<_> = (0..96)
            .map(|i| {
                let mut k = key(i * 10, f64::from((i % 7) as i32));
                k.tangent = KeyTangent::default();
                k
            })
            .collect();
        keys[0].value = -0.;
        keys[20].pre_value = Some(-0.);
        let (doc, track) = fixture(&keys);
        let curve = doc.curve_track(track).unwrap();
        let bake = BakeOptions::new(BakeStep::FixedTickStep(Tick(3)));
        let fit = SimplifyOptions::default();
        let filter = SmoothOptions {
            filter: SmoothFilter::MovingAverage { window_radius: 3 },
            pin_endpoints: true,
        };
        let view = ReadView::Committed;
        let baked = bake_curve(&doc, track, view, bake).unwrap();
        let resampled = resample_curve(&doc, track, view, bake).unwrap();
        let simplified = simplify_curve_bezier(&keys, &[10], fit).unwrap();
        let smoothed = smooth_curve(curve, None, filter).unwrap();
        let cleaned = clean_redundant_keys(&keys, 0.01).unwrap();
        let mut workspace = CurveProcessingWorkspace::new();
        let check = |a: &[CurveKey], b: &[CurveKey]| {
            assert_eq!(a.len(), b.len());
            assert!(
                a.iter()
                    .zip(b)
                    .all(|(&x, &y)| crate::transaction::same_key(x, y))
            );
        };
        let mut run = || {
            check(
                bake_curve_into(&doc, track, view, bake, &mut workspace).unwrap(),
                &baked,
            );
            check(
                resample_curve_into(&doc, track, view, bake, &mut workspace).unwrap(),
                &resampled,
            );
            check(
                simplify_curve_bezier_into(&keys, &[10], fit, &mut workspace).unwrap(),
                &simplified,
            );
            check(
                smooth_curve_into(curve, None, filter, &mut workspace).unwrap(),
                &smoothed,
            );
            check(
                clean_redundant_keys_into(&keys, 0.01, &mut workspace).unwrap(),
                &cleaned,
            );
        };
        run();
        assert_eq!(allocation_counter::measure(run).bytes_total, 0);
    }

    fn evaluate(keys: &[CurveKey], at: TickReal) -> f64 {
        let after = keys.partition_point(|key| TickReal::from_tick(key.tick) <= at);
        let left = keys[after - 1];
        keys.get(after)
            .map_or(left.value, |&right| Span { left, right }.at(at))
    }

    fn fixture(keys: &[CurveKey]) -> (TimelineDoc, TrackId) {
        let mut curve = CurveTrack::default();
        for &sample in keys {
            curve.insert_key(sample).unwrap();
        }
        let mut doc = TimelineDoc::new(DocId(5));
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        (doc, track)
    }

    fn snapshot(doc: &TimelineDoc, track: TrackId) -> Vec<(KeyId, CurveKey)> {
        let curve = doc.curve_track(track).unwrap();
        curve
            .dense_to_key()
            .iter()
            .map(|&id| (id, curve.key(id).unwrap()))
            .collect()
    }

    fn round_trip(
        doc: &mut TimelineDoc,
        track: TrackId,
        edit: EditOutcome,
    ) -> Vec<(KeyId, CurveKey)> {
        let before = snapshot(doc, track);
        let delta = edit.into_delta().expect("changed curve");
        assert!(matches!(
            delta.forward_ops.as_slice(),
            [EditOp::ReplaceCurveRange { .. }]
        ));
        let mut history = HistoryStack::default();
        history
            .record(
                apply_delta(doc, &delta).unwrap().into_inner().unwrap(),
                "Process curve",
            )
            .unwrap();
        let after = snapshot(doc, track);
        history.undo(doc).unwrap().unwrap();
        assert_eq!(snapshot(doc, track), before);
        assert!(history.undo(doc).unwrap().is_none());
        history.redo(doc).unwrap().unwrap();
        assert_eq!(snapshot(doc, track), after);
        assert!(history.redo(doc).unwrap().is_none());
        after
    }

    proptest! {
        #[test]
        fn simplification_bounds_the_actual_samples_and_preserves_jumps(
            samples in prop::collection::vec((1i64..50, -100i16..100, 0u8..15), 4..60),
            tolerance in 0.001..30.0,
            weighted in any::<bool>(),
            preserve in any::<bool>(),
            budget in prop::option::of(0usize..20),
            pinned in any::<prop::sample::Index>(),
        ) {
            let mut tick = i64::MIN;
            let keys: Vec<_> = samples.into_iter().map(|(advance, value, kind)| {
                tick += advance;
                let mut sample = key(tick, f64::from(value));
                if kind == 0 {
                    sample.tangent.interpolation = Interpolation::Constant;
                }
                if kind == 1 {
                    sample.pre_value = Some(sample.value + 2.5);
                }
                sample
            }).collect();
            let pin = pinned.index(keys.len());
            let fitted = simplify_curve_bezier(&keys, &[pin], SimplifyOptions {
                max_error: tolerance,
                mode: if weighted { SimplifyMode::FreeWeighted } else { SimplifyMode::StandardThird },
                preserve_discontinuities: preserve,
                max_split_budget: budget,
            }).unwrap();

            prop_assert!(fitted.windows(2).all(|pair| pair[0].tick < pair[1].tick));
            prop_assert!(fitted.binary_search_by_key(&keys[pin].tick, |sample| sample.tick).is_ok());
            for original in &keys {
                prop_assert!(error_at(evaluate(&fitted, original.tick.into()), original.value) <= tolerance);
                if original.pre_value.is_some() {
                    let i = fitted.binary_search_by_key(&original.tick, |sample| sample.tick).unwrap();
                    prop_assert_eq!(fitted[i].pre_value, original.pre_value);
                    if i > 0 && fitted[i - 1].tangent.interpolation != Interpolation::Constant {
                        let span = Span { left: fitted[i - 1], right: fitted[i] };
                        prop_assert!(error_at(span.at(original.tick.into()), incoming(original)) == 0.0);
                    }
                }
            }
            for pair in keys.windows(2).filter(|pair| pair[0].tangent.interpolation == Interpolation::Constant) {
                let i = fitted.binary_search_by_key(&pair[0].tick, |sample| sample.tick).unwrap();
                prop_assert_eq!(fitted[i].tangent.interpolation, Interpolation::Constant);
                prop_assert_eq!(fitted[i + 1].tick, pair[1].tick);
                let before_jump = TickReal(TickReal::from_tick(pair[1].tick).0 - 1);
                prop_assert!(error_at(evaluate(&fitted, before_jump), pair[0].value) == 0.0);
            }
            for pair in fitted.windows(2).filter(|pair| pair[0].tangent.interpolation == Interpolation::CubicBezier) {
                let width = pair[1].tick.diff_i128(pair[0].tick) as f64;
                let out = pair[0].tangent.out_dt / width;
                let incoming = -pair[1].tangent.in_dt / width;
                prop_assert!(out >= 0.0 && incoming >= 0.0);
                prop_assert!(out + incoming <= 1.0 + libm::sqrt(out * incoming) + 1e-14);
            }
        }
    }

    #[test]
    fn standard_third_fits_a_symmetric_arch_with_two_independent_offsets() {
        let keys = [
            key(0, 0.0),
            key(1, 3.0),
            key(2, 4.0),
            key(3, 3.0),
            key(4, 0.0),
        ];
        let fitted = simplify_curve_bezier(
            &keys,
            &[],
            SimplifyOptions {
                max_error: 1e-12,
                ..SimplifyOptions::default()
            },
        )
        .unwrap();
        assert_eq!(fitted.len(), 2);
        assert!(error_at(fitted[0].tangent.out_dt, 4.0 / 3.0) < 1e-14);
        assert!(error_at(fitted[1].tangent.in_dt, -4.0 / 3.0) < 1e-14);
        assert!(
            keys.iter()
                .all(|key| error_at(evaluate(&fitted, key.tick.into()), key.value) < 1e-12)
        );
    }

    #[test]
    fn weighted_fit_retains_a_monotone_control_beyond_the_span() {
        let mut source = Span {
            left: key(0, 1.0),
            right: key(32, 3.0),
        };
        source.cubic_handles((36.0, 8.0), (-20.0, -5.0));
        let mut keys = vec![source.left];
        keys.extend((1..32).map(|tick| key(tick, source.at(Tick(tick).into()))));
        keys.push(source.right);
        let fitted = simplify_curve_bezier(
            &keys,
            &[],
            SimplifyOptions {
                mode: SimplifyMode::FreeWeighted,
                max_error: 1e-10,
                ..SimplifyOptions::default()
            },
        )
        .unwrap();
        assert_eq!(fitted.len(), 2);
        assert!(fitted[0].tangent.out_dt > 32.0);
        assert!(
            keys.iter()
                .all(|key| error_at(evaluate(&fitted, key.tick.into()), key.value) <= 1e-10)
        );
    }

    #[test]
    fn weighted_fit_corrects_horizontal_handles_before_the_monotonicity_product_overflows() {
        let mut keys = [key(0, 5.0), key(1, 5.0), key(2, 5.0), key(3, 5.0)];
        keys[0].tangent.out_dt = 1e200;
        keys[3].tangent.in_dt = -1e200;
        let fitted = simplify_curve_bezier(
            &keys,
            &[],
            SimplifyOptions {
                mode: SimplifyMode::FreeWeighted,
                ..SimplifyOptions::default()
            },
        )
        .unwrap();
        assert_eq!(fitted.len(), 2);
        assert!(fitted[0].tangent.out_dt <= 4.0 && -fitted[1].tangent.in_dt <= 4.0);
    }

    #[test]
    fn oscillating_input_uses_a_bounded_split_budget_without_losing_accuracy() {
        let keys: Vec<_> = (0..2_000)
            .map(|tick| key(tick, if tick % 2 == 0 { 10.0 } else { -10.0 }))
            .collect();
        let options = SimplifyOptions {
            max_error: 1e-6,
            ..SimplifyOptions::default()
        };
        let mut stack = Vec::new();
        let mut complete = Vec::new();
        let mut full = Simplifier::new(&keys, options, &mut stack, &mut complete);
        full.fit_run(0, keys.len() - 1);
        assert!(full.fitted_samples < 32 * keys.len());
        let limited = simplify_curve_bezier(
            &keys,
            &[],
            SimplifyOptions {
                max_split_budget: Some(8),
                ..options
            },
        )
        .unwrap();
        assert!(limited.len() >= complete.len());
        assert!(limited.len() >= keys.len() - 9);
        for result in [&complete, &limited] {
            assert!(result.windows(2).all(|pair| pair[0].tick < pair[1].tick));
            assert!(
                keys.iter()
                    .all(|key| error_at(evaluate(result, key.tick.into()), key.value)
                        <= options.max_error)
            );
        }
    }

    #[test]
    fn bake_samples_a_thousand_frames_without_rounding_drift() {
        let (mut doc, track) = fixture(&[]);
        doc.edit_curve_track(track, |curve| curve.set_default_value(7.25))
            .unwrap();
        for ticks_per_second in [doc.timebase().ticks_per_second, 1_001] {
            let mut timebase = doc.timebase().clone();
            timebase.ticks_per_second = ticks_per_second;
            timebase.tempo_map =
                TempoMap::try_new(ticks_per_second, timebase.tempo_map.points().to_vec()).unwrap();
            doc.set_timebase(timebase).unwrap();
            let rounded_tick = |frame| Tick((frame * ticks_per_second + 12) / 24);
            let options = BakeOptions {
                range: Some((Tick::ZERO, rounded_tick(1_000))),
                ..BakeOptions::new(BakeStep::FrameRate(FrameRate::FPS_24))
            };
            let baked = bake_curve(&doc, track, ReadView::Committed, options).unwrap();
            assert_eq!(baked.len(), 1_001);
            for (frame, sample) in (0..).zip(baked) {
                assert_eq!(sample, key(rounded_tick(frame).0, 7.25));
            }
        }
    }

    #[test]
    fn bake_projects_musical_indices_through_tempo_ramps_and_uses_wide_tick_steps() {
        let (mut doc, track) = fixture(&[]);
        let mut timebase = doc.timebase().clone();
        timebase.tempo_map = TempoMap::try_new(
            timebase.ticks_per_second,
            vec![
                TempoPoint::try_new(0.0, 61.0, TempoCurve::LinearRamp).unwrap(),
                TempoPoint::try_new(8.0, 125.0, TempoCurve::Constant).unwrap(),
            ],
        )
        .unwrap();
        doc.set_timebase(timebase).unwrap();
        let step = 0.3;
        let tick = |index| {
            doc.timebase()
                .tempo_map
                .beat_to_tick_real(f64::from(index) * step)
                .unwrap()
                .round_tick()
                .unwrap()
        };
        let musical = bake_curve(
            &doc,
            track,
            ReadView::Committed,
            BakeOptions {
                range: Some((tick(-5), tick(32))),
                ..BakeOptions::new(BakeStep::MusicalSubdivision {
                    beats_per_step: step,
                })
            },
        )
        .unwrap();
        assert!(musical.iter().map(|key| key.tick).eq((-5..=32).map(tick)));

        let wide = bake_curve(
            &doc,
            track,
            ReadView::Committed,
            BakeOptions {
                range: Some((Tick(i64::MIN), Tick(i64::MAX))),
                ..BakeOptions::new(BakeStep::FixedTickStep(Tick(i64::MAX)))
            },
        )
        .unwrap();
        assert!(
            wide.iter()
                .map(|key| key.tick.0)
                .eq([i64::MIN, -1, i64::MAX - 1, i64::MAX])
        );
    }

    #[test]
    fn resample_reads_the_projected_preview_extent_and_values() {
        let (mut doc, track) = fixture(&[key(0, 2.0), key(10, 12.0)]);
        let lease = doc
            .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject)
            .unwrap();
        doc.update_lease_curve(lease, track, |preview| {
            Ok(CurveKey {
                tick: Tick(preview.current.tick.0 + 2),
                value: preview.current.value * 2.0,
                ..preview.current
            })
        })
        .unwrap();
        let options = BakeOptions::new(BakeStep::FixedTickStep(Tick(5)));
        let samples = resample_curve(&doc, track, ReadView::Preview(lease), options).unwrap();
        assert_eq!(samples, [key(2, 4.0), key(7, 14.0), key(12, 24.0)]);
        assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(0), Tick(10)]);
    }

    #[test]
    fn smoothing_updates_the_full_continuous_acceleration_chain() {
        let mut curve = CurveTrack::default();
        curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
        let times: Vec<_> = (0..11).map(|i| Tick(i * 10)).collect();
        let mut values = [0.0, 1.0, 3.0, 6.0, 10.0, 30.0, 21.0, 28.0, 36.0, 45.0, 55.0];
        let mut tangents = [KeyTangent {
            tangent_mode: TangentMode::Auto,
            ..KeyTangent::default()
        }; 11];
        tangents[8].tangent_mode = TangentMode::Free;
        let recalc = |values: &[f64], tangents: &mut [KeyTangent]| {
            recalc_tangents_with_scratch(
                &times,
                values,
                |_| None,
                tangents,
                CurveSmoothMode::ContinuousAccel,
                false,
                &mut TangentScratch::default(),
            )
            .unwrap();
        };
        recalc(&values, &mut tangents);
        for ((&tick, &value), &tangent) in times.iter().zip(&values).zip(&tangents) {
            curve
                .insert_key(CurveKey::new(tick, value, tangent))
                .unwrap();
        }

        let smoothed = smooth_curve(
            &curve,
            Some((Tick(50), Tick(50))),
            SmoothOptions {
                filter: SmoothFilter::MovingAverage { window_radius: 1 },
                pin_endpoints: false,
            },
        )
        .unwrap();
        values[5] = 22.75;
        let mut expected = tangents;
        recalc(&values, &mut expected);
        assert!(
            smoothed
                .iter()
                .zip(values)
                .all(|(key, expected)| error_at(key.value, expected) < 1e-14)
        );
        assert!(smoothed.iter().map(|key| key.tangent).eq(expected));
        assert_ne!(smoothed[1].tangent, tangents[1]);
        assert_ne!(smoothed[7].tangent, tangents[7]);
        assert_eq!(smoothed[9].tangent, tangents[9]);
    }

    #[test]
    fn time_weighted_smoothing_respects_nonuniform_spacing_and_dual_knots() {
        let mut jump = key(10, 300.0);
        jump.pre_value = Some(20.0);
        let (doc, track) = fixture(&[key(0, 0.0), key(1, 10.0), jump, key(12, 305.0)]);
        let smoothed = smooth_curve(
            doc.curve_track(track).unwrap(),
            None,
            SmoothOptions {
                filter: SmoothFilter::MovingAverage { window_radius: 1 },
                pin_endpoints: true,
            },
        )
        .unwrap();
        assert_eq!(smoothed[0], key(0, 0.0));
        assert!(error_at(smoothed[1].value, 14.0) < 1e-14);
        assert_eq!(smoothed[2], jump);
        assert_eq!(smoothed[3], key(12, 305.0));
    }

    #[test]
    fn smoothing_a_plateau_boundary_recalculates_both_automatic_chains() {
        let times: Vec<_> = (0..8).map(|i| Tick(i * 10)).collect();
        let mut values = [0.0, 1.0, 3.0, 12.0, 12.0, 17.0, 23.0, 30.0];
        let mut tangents = [KeyTangent {
            tangent_mode: TangentMode::Auto,
            ..KeyTangent::default()
        }; 8];
        tangents[3].interpolation = Interpolation::Constant;
        let recalc = |values: &[f64], tangents: &mut [KeyTangent]| {
            recalc_tangents_with_scratch(
                &times,
                values,
                |i| (i == 4).then_some(values[3]),
                tangents,
                CurveSmoothMode::ContinuousAccel,
                false,
                &mut TangentScratch::default(),
            )
            .unwrap();
        };
        recalc(&values, &mut tangents);
        let mut curve = CurveTrack::default();
        curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
        for ((&tick, &value), &tangent) in times.iter().zip(&values).zip(&tangents) {
            curve
                .insert_key(CurveKey::new(tick, value, tangent))
                .unwrap();
        }
        let smoothed = smooth_curve(
            &curve,
            Some((Tick(30), Tick(30))),
            SmoothOptions {
                filter: SmoothFilter::MovingAverage { window_radius: 1 },
                pin_endpoints: false,
            },
        )
        .unwrap();
        let mut expected = tangents;
        values[3] = 7.5;
        recalc(&values, &mut expected);
        assert!(error_at(smoothed[3].value, 7.5) < f64::EPSILON);
        assert_ne!(tangents[6], expected[6]);
        assert!(smoothed.iter().map(|key| key.tangent).eq(expected));
    }

    #[test]
    fn validates_processing_parameters_even_on_an_empty_curve() {
        let (doc, track) = fixture(&[]);
        for step in [
            BakeStep::FixedTickStep(Tick(0)),
            BakeStep::FixedTickStep(Tick(-1)),
            BakeStep::MusicalSubdivision {
                beats_per_step: f64::INFINITY,
            },
            BakeStep::MusicalSubdivision {
                beats_per_step: f64::NAN,
            },
            BakeStep::MusicalSubdivision {
                beats_per_step: 0.0,
            },
        ] {
            assert!(bake_curve(&doc, track, ReadView::Committed, BakeOptions::new(step)).is_err());
        }
        for value in [f64::INFINITY, f64::NAN, -1.0] {
            assert!(
                simplify_curve_bezier(
                    &[],
                    &[],
                    SimplifyOptions {
                        max_error: value,
                        ..SimplifyOptions::default()
                    }
                )
                .is_err()
            );
            assert!(
                plan_smooth_curve(
                    &doc,
                    track,
                    None,
                    SmoothOptions {
                        filter: SmoothFilter::Gaussian {
                            sigma_ticks: value,
                            radius_keys: 0
                        },
                        pin_endpoints: true,
                    }
                )
                .is_err()
            );
            assert!(clean_redundant_keys(&[], value).is_err());
        }
    }

    #[test]
    fn cleanup_preserves_steps_and_checks_curved_spans_between_keys() {
        let mut held = key(0, 2.0);
        held.tangent.interpolation = Interpolation::Constant;
        let mut held_again = held;
        held_again.tick = Tick(4);
        let mut dual = key(14, 8.0);
        dual.pre_value = Some(6.0);
        let cleaned =
            clean_redundant_keys(&[held, held_again, key(6, 6.0), dual, key(18, 8.0)], 0.0)
                .unwrap();
        assert_eq!(cleaned, [held, key(6, 6.0), dual, key(18, 8.0)]);

        let mut parent = Span {
            left: key(0, 1.0),
            right: key(32, 3.0),
        };
        parent.cubic_handles((36.0, 8.0), (-20.0, -5.0));
        let split = insert_breakdown_span(
            parent.left.tick,
            parent.left.value,
            &parent.left.tangent,
            parent.right.tick,
            parent.right.value,
            &parent.right.tangent,
            Tick(22),
        )
        .unwrap();
        let mut before = Span {
            left: parent.left,
            right: key(22, split.value),
        };
        let mut after = Span {
            left: before.right,
            right: parent.right,
        };
        before.cubic_handles(split.left_out_handle, split.in_handle);
        after.cubic_handles(split.out_handle, split.right_in_handle);
        let mut middle = before.right;
        after.write_left(&mut middle);
        let mut keys = [before.left, middle, after.right];
        let cleaned = clean_redundant_keys(&keys, 1e-10).unwrap();
        assert_eq!(cleaned.len(), 2);
        assert!((0..=128).all(|step| {
            let tick = TickReal(i128::from(step) << 62);
            error_at(evaluate(&cleaned, tick), evaluate(&keys, tick)) <= 1e-10
        }));
        // The knot still evaluates identically, while the edited handle creates an interior bump.
        keys[1].tangent.in_dv += 7.0;
        assert_eq!(clean_redundant_keys(&keys, 1e-10).unwrap(), keys);
    }

    #[test]
    fn cleanup_bounds_successive_linear_merges_against_the_original_curve() {
        let input: Vec<_> = (0..40).map(|i| key(i, (i * i) as f64 / 100.0)).collect();
        let result = clean_redundant_keys(&input, 0.11).unwrap();
        assert!(result.len() < input.len());
        for i in 0..=39 * 4 {
            let tick = TickReal(i128::from(i) << 62);
            assert!(error_at(evaluate(&result, tick), evaluate(&input, tick)) <= 0.11);
        }
    }

    #[test]
    fn bake_replaces_only_its_bounds_and_keeps_existing_boundary_handles() {
        let mut keys = [
            key(-10, -4.0),
            key(0, 0.0),
            key(10, 8.0),
            key(20, 3.0),
            key(30, 6.0),
            key(40, 9.0),
        ];
        keys[1].tangent.in_dt = -1.0;
        keys[1].tangent.in_dv = 2.0;
        keys[4].tangent.out_dt = 2.0;
        keys[4].tangent.out_dv = -3.0;
        keys[4].tangent.interpolation = Interpolation::CubicBezier;
        let (mut doc, track) = fixture(&keys);
        let before = snapshot(&doc, track);
        let options = BakeOptions {
            range: Some((Tick(0), Tick(30))),
            ..BakeOptions::new(BakeStep::FixedTickStep(Tick(15)))
        };
        let edit = plan_bake_curve(&doc, track, ReadView::Committed, options).unwrap();
        let after = round_trip(&mut doc, track, edit);
        assert_eq!(after.len(), 5);
        assert_eq!(after[0..2], before[0..2]);
        assert_eq!(after[2].1, key(15, 5.5));
        assert_eq!(after[3..], before[4..]);
        assert!(matches!(
            plan_bake_curve(&doc, track, ReadView::Committed, options).unwrap(),
            EditOutcome::NoChange
        ));
    }

    #[test]
    fn simplification_keeps_pins_boundary_ids_and_outward_handles() {
        let mut keys = [
            key(-1, 9.0),
            key(0, 0.0),
            key(1, 3.0),
            key(2, 4.0),
            key(3, 3.0),
            key(4, 0.0),
            key(5, 9.0),
        ];
        keys[1].tangent.in_dt = -0.5;
        keys[1].tangent.in_dv = 2.0;
        keys[5].tangent.out_dt = 0.75;
        keys[5].tangent.out_dv = 0.5;
        let (mut doc, track) = fixture(&keys);
        let before = snapshot(&doc, track);
        let edit = plan_simplify_curve(
            &doc,
            track,
            Some((Tick(0), Tick(4))),
            &[before[3].0],
            SimplifyOptions::default(),
        )
        .unwrap();
        let after = round_trip(&mut doc, track, edit);
        assert_eq!(after.len(), 5);
        assert_eq!(after[0], before[0]);
        assert_eq!(after[4], before[6]);
        for (new, old) in after[1..4].iter().zip([before[1], before[3], before[5]]) {
            assert_eq!(new.0, old.0);
        }
        assert_eq!(
            (after[1].1.tangent.in_dt, after[1].1.tangent.in_dv),
            (-0.5, 2.0)
        );
        assert_eq!(
            (after[3].1.tangent.out_dt, after[3].1.tangent.out_dv),
            (0.75, 0.5)
        );
    }

    #[test]
    fn cleanup_and_smoothing_keep_survivor_ids_and_undo_in_one_step() {
        let (mut doc, track) = fixture(&[
            key(0, -3.0),
            key(10, 0.0),
            key(20, 1.0),
            key(30, 2.0),
            key(40, 9.0),
        ]);
        let before = snapshot(&doc, track);
        let edit = plan_clean_redundant_keys(&doc, track, Some((Tick(10), Tick(30))), 0.0).unwrap();
        assert_eq!(
            round_trip(&mut doc, track, edit),
            [before[0], before[1], before[3], before[4]]
        );

        let before = snapshot(&doc, track);
        let edit = plan_smooth_curve(
            &doc,
            track,
            Some((Tick(10), Tick(10))),
            SmoothOptions {
                filter: SmoothFilter::Gaussian {
                    sigma_ticks: 10.0,
                    radius_keys: 1,
                },
                pin_endpoints: false,
            },
        )
        .unwrap();
        let after = round_trip(&mut doc, track, edit);
        assert!(
            after
                .iter()
                .map(|(id, _)| id)
                .eq(before.iter().map(|(id, _)| id))
        );
        assert_eq!(after[0], before[0]);
        assert_eq!(after[2..], before[2..]);
        assert_ne!(after[1].1, before[1].1);
    }

    #[test]
    fn no_change_plans_leave_redo_available() {
        let (mut doc, track) = fixture(&[key(0, 0.0), key(5, 4.0), key(10, 1.0)]);
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::SetCurveDefaultValue { track, value: 25.0 }],
        );
        let mut history = HistoryStack::default();
        history
            .record(
                apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
                "Set default value",
            )
            .unwrap();
        history.undo(&mut doc).unwrap().unwrap();
        let head = doc.history_head();
        let pin = doc.curve_track(track).unwrap().dense_to_key()[1];
        let plans = [
            plan_resample_curve(
                &doc,
                track,
                ReadView::Committed,
                BakeOptions::new(BakeStep::FixedTickStep(Tick(5))),
            ),
            plan_simplify_curve(&doc, track, None, &[pin], SimplifyOptions::default()),
            plan_smooth_curve(
                &doc,
                track,
                None,
                SmoothOptions {
                    filter: SmoothFilter::Gaussian {
                        sigma_ticks: 0.01,
                        radius_keys: 1,
                    },
                    pin_endpoints: false,
                },
            ),
            plan_clean_redundant_keys(&doc, track, None, 0.0),
        ];
        assert!(
            plans
                .into_iter()
                .all(|plan| matches!(plan.unwrap(), EditOutcome::NoChange))
        );
        assert_eq!(doc.history_head(), head);
        assert_eq!(history.redo_label(), Some("Set default value"));
        history.redo(&mut doc).unwrap().unwrap();
        assert!(error_at(doc.curve_track(track).unwrap().default_value(), 25.0) < f64::EPSILON);
    }

    #[test]
    fn plan_bake_curve_preserves_weighted_flag_on_boundary_handles() {
        let weighted_in = CurveKey::new(
            Tick(10),
            1.0,
            KeyTangent {
                in_dt: -6.0,
                in_dv: -2.0,
                out_dt: 4.0,
                out_dv: 1.5,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: crate::curve::TangentFlags::WEIGHTED
                    | crate::curve::TangentFlags::MIRRORED_WEIGHT,
            },
        );
        let weighted_out = CurveKey::new(
            Tick(30),
            5.0,
            KeyTangent {
                in_dt: -4.0,
                in_dv: -1.0,
                out_dt: 8.0,
                out_dv: 3.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                flags: crate::curve::TangentFlags::WEIGHTED,
            },
        );
        let (mut doc, track) = fixture(&[key(0, 0.0), weighted_in, weighted_out, key(50, 9.0)]);
        let mut opts = BakeOptions::new(BakeStep::FixedTickStep(Tick(10)));
        opts.range = Some((Tick(10), Tick(30)));
        let plan = plan_bake_curve(&doc, track, ReadView::Committed, opts).unwrap();
        let after = round_trip(&mut doc, track, plan);
        let left_boundary = after.iter().find(|(_, k)| k.tick == Tick(10)).unwrap().1;
        let right_boundary = after.iter().find(|(_, k)| k.tick == Tick(30)).unwrap().1;
        assert!(left_boundary.tangent.is_weighted());
        assert!(!left_boundary.tangent.is_mirrored_weight());
        assert_eq!(left_boundary.tangent.in_dt, -6.0);
        assert!(right_boundary.tangent.is_weighted());
        assert_eq!(right_boundary.tangent.out_dt, 8.0);
        assert_eq!(
            right_boundary.tangent.interpolation,
            Interpolation::CubicBezier
        );
    }
}
