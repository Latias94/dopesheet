use alloc::vec::Vec;
use core::ops::ControlFlow;

use crate::curve::{
    CubicValue, Interpolation, KeyTangent, bezier_parameter_at_real, eval_easing,
    monotone_span_handles, span_value_bounds_subinterval,
};
use crate::error::{CoreError, Result};
use crate::id::{ClipId, TrackId};
use crate::model::{
    Clip, ClipLoopMode, ClipTimeWarp, CurveSamples, FoldedMediaSample, TimelineDoc, fold_media_tick,
};
use crate::time::{Tick, TickRange, TickReal};

use super::super::clip_eval::saturating_lap;
use super::{
    DEFAULT_MAX_EVENT_LAPS, DirectedRange, EvalInterval, EventHit, EventTracks, JumpEventPolicy,
    LapBudget, Traversal, TraversalMode, TraversalPart, VisitResult, shift_time,
};

mod turns;

/// Replaces the output with events crossed by a clip's source map. The step and any
/// loop window are clip-local. Uses a budget of 4,096 laps. The output contains the
/// visited prefix if traversal runs out of budget.
pub fn sample_warped_clip_events(
    doc: &TimelineDoc,
    clip_id: ClipId,
    clip_local_interval: EvalInterval,
    source_tracks: &[TrackId],
    out: &mut Vec<EventHit>,
) -> Result<()> {
    out.clear();
    visit_warped_clip_events(
        doc,
        clip_id,
        clip_local_interval,
        source_tracks,
        DEFAULT_MAX_EVENT_LAPS,
        |hit| {
            out.push(hit);
            ControlFlow::Continue(())
        },
    )
    .map(|_| ())
}

/// Visits warped clip events in travel order without allocating. Return `Break(())` to stop.
///
/// The interval is clip-local and hit times are unfolded timeline coordinates. Each
/// warp turn is visited once and jumps follow `jump_policy`. A repeating media seam
/// belongs to the lap that starts there in unfolded source time, in either direction.
/// `max_laps` bounds entries into playback laps and media laps, counted together.
/// Consecutive pieces on the same media lap within one playback part share one entry.
pub fn visit_warped_clip_events(
    doc: &TimelineDoc,
    clip_id: ClipId,
    clip_local_interval: EvalInterval,
    source_tracks: &[TrackId],
    max_laps: usize,
    mut visit: impl FnMut(EventHit) -> ControlFlow<()>,
) -> Result<ControlFlow<()>> {
    let clip = doc.clip(clip_id).ok_or(CoreError::InvalidHandle("clip"))?;
    let traversal = Traversal::new(clip_local_interval)?;
    let (lo, hi) = traversal.window.map_or_else(
        || {
            let (a, b) = (traversal.start.time, traversal.end.time);
            (a.min(b), a.max(b))
        },
        |window| (window.start().into(), window.end().into()),
    );
    if lo < TickReal::ZERO || hi > clip.duration.into() {
        return Err(CoreError::EditRejected(
            "event interval outside clip placement",
        ));
    }
    let events = EventTracks::new(doc, source_tracks)?;
    if events.is_empty() {
        return Ok(ControlFlow::Continue(()));
    }
    let map = ClipSourceMap::new(doc, clip)?;
    let mut budget = LapBudget::new(max_laps);
    let mut visit_part = |part: TraversalPart, mode, budget: &mut LapBudget| {
        map.visit(
            part,
            mode,
            clip_local_interval.jump_policy,
            budget,
            &mut |piece, time_at, _| {
                let lap = piece.lap.map_or(part.lap, saturating_lap);
                let mut time_at =
                    |source| shift_time(time_at(source)?, traversal.lap_offset(part.lap));
                if piece.mode == TraversalMode::Seek {
                    let target = piece.range.end;
                    Ok(events.seek(target, time_at(target)?, lap, &mut visit))
                } else {
                    events.advance(piece.range, lap, |tick| time_at(tick.into()), &mut visit)
                }
            },
        )
    };
    if clip_local_interval.mode == TraversalMode::Seek {
        return visit_part(traversal.seek_part(), TraversalMode::Seek, &mut budget);
    }
    for part in traversal.parts() {
        if traversal.window.is_some() {
            budget.enter_lap()?;
        }
        if visit_part(part, TraversalMode::Advance, &mut budget)?.is_break() {
            return Ok(ControlFlow::Break(()));
        }
    }
    Ok(ControlFlow::Continue(()))
}

pub(in crate::eval) type SourceTime<'a> = dyn FnMut(TickReal) -> Result<TickReal> + 'a;
type SourceVisitor<'a> =
    dyn FnMut(SourcePiece, &mut SourceTime<'_>, &mut LapBudget) -> VisitResult + 'a;

pub(in crate::eval) struct SourcePiece {
    pub range: DirectedRange,
    pub lap: Option<i128>,
    pub mode: TraversalMode,
    pub from_exclusive_end: bool,
    #[cfg(feature = "edit")]
    held_timeline_end: Option<TickReal>,
}

pub(in crate::eval) struct ClipSourceMap<'a> {
    clip: &'a Clip,
    warp: Option<(CurveSamples<'a>, f64)>,
    samples: Option<CurveSamples<'a>>,
    phase: i128,
    media: Option<MediaLoop>,
}

#[derive(Clone, Copy)]
struct MediaLoop {
    range: TickRange,
    mode: ClipLoopMode,
}

impl MediaLoop {
    fn fold(self, time: TickReal) -> Result<FoldedMediaSample> {
        fold_media_tick(time, self.range.start(), self.range.end(), self.mode)
    }

    fn reversed(self, lap: i128) -> bool {
        self.mode == ClipLoopMode::PingPong && lap & 1 != 0
    }

    fn unfold(self, time: TickReal, lap: i128) -> Result<TickReal> {
        let lo = self.range.start();
        let offset = if self.reversed(lap) {
            TickReal::from_tick(self.range.end()).0 - time.0
        } else {
            time.0 - TickReal::from_tick(lo).0
        };
        shift_time(
            TickReal(offset),
            i128::from(lo.0) + lap * i128::from(self.range.duration().0),
        )
    }
}

struct SourceProjection<'a, 'visitor> {
    media: Option<MediaLoop>,
    last_lap: Option<i128>,
    exclusive_departure: Option<TickReal>,
    budget: &'a mut LapBudget,
    visit: &'a mut SourceVisitor<'visitor>,
    // Drawing needs held spans and the two continuous sides of a discontinuity.
    jump_policy: Option<JumpEventPolicy>,
}

impl SourceProjection<'_, '_> {
    fn enter_lap(&mut self, lap: i128) -> Result<()> {
        if self.last_lap != Some(lap) {
            self.budget.enter_lap()?;
            self.last_lap = Some(lap);
        }
        Ok(())
    }

    fn point(
        &mut self,
        mut source: TickReal,
        timeline: [TickReal; 2],
        mode: TraversalMode,
    ) -> VisitResult {
        let mut lap = None;
        if let Some(media) = self.media {
            let sample = media.fold(source)?;
            self.enter_lap(sample.lap)?;
            source = sample.folded;
            lap = Some(sample.lap);
        }
        (self.visit)(
            SourcePiece {
                range: DirectedRange::point(source),
                lap,
                mode,
                from_exclusive_end: false,
                #[cfg(feature = "edit")]
                held_timeline_end: (timeline[0] != timeline[1]).then_some(timeline[1]),
            },
            &mut |_| Ok(timeline[0]),
            self.budget,
        )
    }

    fn advance(
        &mut self,
        range: DirectedRange,
        from_exclusive_end: bool,
        mut time_at: impl FnMut(TickReal) -> Result<TickReal>,
    ) -> VisitResult {
        let Some(media) = self.media else {
            return (self.visit)(
                SourcePiece {
                    range,
                    lap: None,
                    mode: TraversalMode::Advance,
                    from_exclusive_end,
                    #[cfg(feature = "edit")]
                    held_timeline_end: None,
                },
                &mut time_at,
                self.budget,
            );
        };

        // Compare the unfolded laps before using the folded endpoints. Each lap owns
        // its lower unfolded edge, even when traversing the span in reverse.
        let start = media.fold(range.start)?;
        let end = media.fold(range.end)?;
        let reverse = range.reverse();
        let mut lap = start.lap;
        loop {
            let first = lap == start.lap;
            let last = lap == end.lap;
            let (lo, hi) = (media.range.start().into(), media.range.end().into());
            let (departure, arrival) = if reverse == media.reversed(lap) {
                (lo, hi)
            } else {
                (hi, lo)
            };
            let part = DirectedRange {
                start: if first { start.folded } else { departure },
                end: if last { end.folded } else { arrival },
                start_closed: if first { range.start_closed } else { !reverse },
                end_closed: if last { range.end_closed } else { reverse },
            };
            if !part.is_empty() {
                self.enter_lap(lap)?;
                let from_exclusive_end = (reverse && !first && media.mode == ClipLoopMode::Loop)
                    || (from_exclusive_end
                        && (first || media.unfold(part.start, lap)? == range.start));
                let piece = SourcePiece {
                    range: part,
                    lap: Some(lap),
                    mode: TraversalMode::Advance,
                    from_exclusive_end,
                    #[cfg(feature = "edit")]
                    held_timeline_end: None,
                };
                let mut unfolded_time_at = |target| time_at(media.unfold(target, lap)?);
                if (self.visit)(piece, &mut unfolded_time_at, self.budget)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            }
            if last {
                return Ok(ControlFlow::Continue(()));
            }
            lap += if reverse { -1 } else { 1 };
        }
    }
}

impl<'a> ClipSourceMap<'a> {
    pub(in crate::eval) fn new(doc: &'a TimelineDoc, clip: &'a Clip) -> Result<Self> {
        let warp = match clip.time_warp {
            ClipTimeWarp::Linear(_) => None,
            ClipTimeWarp::Curve(curve) => {
                let track = doc.curve_track(curve.track_id())?;
                Some((track.samples(), track.default_value()))
            }
        };
        Self::from_samples(clip, warp)
    }

    fn from_samples(clip: &'a Clip, warp: Option<(CurveSamples<'a>, f64)>) -> Result<Self> {
        let samples = warp
            .map(|(samples, _)| samples)
            .filter(|samples| samples.times().len() > 1);
        // Only keyed curve spans need phase coordinates for traversal.
        let phase = samples.map_or(0, |_| i128::from(clip.warp_phase_offset.0));
        let media = clip.loop_range()?.map(|range| MediaLoop {
            range,
            mode: clip.loop_mode,
        });
        Ok(Self {
            clip,
            warp,
            samples,
            phase,
            media,
        })
    }

    pub(in crate::eval) fn visit(
        &self,
        part: TraversalPart,
        mode: TraversalMode,
        jump_policy: JumpEventPolicy,
        budget: &mut LapBudget,
        visit: &mut SourceVisitor<'_>,
    ) -> VisitResult {
        let mut projection = SourceProjection {
            media: self.media,
            last_lap: None,
            exclusive_departure: None,
            budget,
            visit,
            jump_policy: Some(jump_policy),
        };
        if mode == TraversalMode::Seek {
            let source = self
                .clip
                .source_tick_at_samples(part.range.end, self.warp)?;
            let timeline = shift_time(part.range.end, i128::from(self.clip.start.0))?;
            return projection.point(source, [timeline; 2], TraversalMode::Seek);
        }
        self.advance(part, &mut projection)
    }

    fn source_at(&self, time: TickReal) -> Result<TickReal> {
        let local = shift_time(time, -self.phase)?;
        self.clip.source_tick_at_samples(local, self.warp)
    }

    fn timeline_at(&self, time: TickReal) -> Result<TickReal> {
        shift_time(time, i128::from(self.clip.start.0) - self.phase)
    }

    fn source_with_offset(&self, offset: f64) -> Result<TickReal> {
        // Evaluate a one-sided value or an analytic extremum through the same
        // origin-plus-offset arithmetic as the clip source map.
        let map = Clip {
            time_warp: ClipTimeWarp::Linear(offset),
            warp_phase_offset: Tick::ZERO,
            ..self.clip.clone()
        };
        map.source_tick_at(Tick(1).into(), None)
    }

    fn advance(
        &self,
        part: TraversalPart,
        projection: &mut SourceProjection<'_, '_>,
    ) -> VisitResult {
        if part.range.is_empty() {
            return Ok(ControlFlow::Continue(()));
        }
        let range = DirectedRange {
            start: shift_time(part.range.start, self.phase)?,
            end: shift_time(part.range.end, self.phase)?,
            ..part.range
        };
        let start = self.source_at(range.start)?;
        projection.exclusive_departure = part.from_exclusive_end.then_some(range.start);
        if range.start_closed
            && projection
                .advance(DirectedRange::point(start), false, |_| {
                    self.timeline_at(range.start)
                })?
                .is_break()
        {
            return Ok(ControlFlow::Break(()));
        }
        if range.start == range.end {
            return Ok(ControlFlow::Continue(()));
        }
        if let Some(samples) = self.samples {
            self.advance_curve(range, samples, start, part.from_exclusive_end, projection)
        } else {
            self.continuous_linear(
                range.start,
                range.end,
                start,
                self.source_at(range.end)?,
                range.end_closed,
                projection,
            )
        }
    }

    fn advance_curve(
        &self,
        range: DirectedRange,
        samples: CurveSamples<'_>,
        mut exact: TickReal,
        mut skip_departure_jump: bool,
        projection: &mut SourceProjection<'_, '_>,
    ) -> VisitResult {
        let reverse = range.reverse();
        let times = samples.times();
        let mut from = range.start;
        let mut upper = times.partition_point(|&tick| {
            let time = TickReal::from_tick(tick);
            time < from || (!reverse && time == from)
        });
        loop {
            let left = upper.checked_sub(1);
            let boundary = if reverse {
                left.and_then(|i| times.get(i))
            } else {
                times.get(upper)
            };
            let to = boundary.map_or(range.end, |&tick| {
                if reverse {
                    range.end.max(tick.into())
                } else {
                    range.end.min(tick.into())
                }
            });
            let final_piece = to == range.end;
            let end_closed = !final_piece || range.end_closed;
            let span = left
                .filter(|_| upper < times.len())
                .map(|i| WarpSpan::new(samples, i));
            let (start, end) = if let Some(span) = span {
                (self.limit(span, from)?, self.limit(span, to)?)
            } else {
                let held = if upper == 0 {
                    samples.right_in_value(0).expect("first warp key")
                } else {
                    samples.values()[times.len() - 1]
                };
                let value = self.source_with_offset(held)?;
                (value, value)
            };

            if !skip_departure_jump && self.jump(from, exact, start, projection)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
            let (mut time, mut source) = (from, start);
            if let Some(span) = span {
                let mut u_cur = span.parameter_at(from);
                let u_to = span.parameter_at(to);
                let turns = turns::parameters(span);
                for index in 0..turns.len() {
                    let u = if reverse {
                        turns.get(turns.len() - 1 - index)
                    } else {
                        turns.get(index)
                    };
                    let phase = span.time_at(u);
                    if phase <= from.min(to) || phase >= from.max(to) || phase == time {
                        continue;
                    }
                    let value = self.source_with_offset(span.value_at_parameter(u))?;
                    if self
                        .continuous_span(
                            span, u_cur, u, time, phase, source, value, true, projection,
                        )?
                        .is_break()
                    {
                        return Ok(ControlFlow::Break(()));
                    }
                    (time, source, u_cur) = (phase, value, u);
                }
                if self
                    .continuous_span(
                        span, u_cur, u_to, time, to, source, end, end_closed, projection,
                    )?
                    .is_break()
                {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.hold(from, to, start, projection)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
            if end_closed {
                exact = self.source_at(to)?;
                if self.jump(to, end, exact, projection)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            }
            if final_piece {
                return Ok(ControlFlow::Continue(()));
            }
            skip_departure_jump = false;
            from = to;
            if reverse {
                upper -= 1;
            } else {
                upper += 1;
            }
        }
    }

    fn limit(&self, span: WarpSpan<'_>, time: TickReal) -> Result<TickReal> {
        if time == span.left_tick.into() {
            self.source_with_offset(span.limit(false))
        } else if time == span.right_tick.into() {
            self.source_with_offset(span.limit(true))
        } else {
            self.source_at(time)
        }
    }

    fn jump(
        &self,
        time: TickReal,
        start: TickReal,
        end: TickReal,
        projection: &mut SourceProjection<'_, '_>,
    ) -> VisitResult {
        if start == end || projection.jump_policy.is_none() {
            return Ok(ControlFlow::Continue(()));
        }
        let timeline = self.timeline_at(time)?;
        match projection.jump_policy {
            Some(JumpEventPolicy::Seek) => {
                projection.point(end, [timeline; 2], TraversalMode::Seek)
            }
            Some(JumpEventPolicy::Cross) => {
                let range = DirectedRange {
                    start,
                    end,
                    start_closed: false,
                    end_closed: true,
                };
                projection.advance(range, false, |_| Ok(timeline))
            }
            None => Ok(ControlFlow::Continue(())),
        }
    }

    fn hold(
        &self,
        start: TickReal,
        end: TickReal,
        source: TickReal,
        projection: &mut SourceProjection<'_, '_>,
    ) -> VisitResult {
        if start != end && projection.jump_policy.is_none() {
            projection.point(
                source,
                [self.timeline_at(start)?, self.timeline_at(end)?],
                TraversalMode::Advance,
            )
        } else {
            Ok(ControlFlow::Continue(()))
        }
    }

    /// Exact Q64.64 first-crossing solver for linear (non-curve) warps, warm-started
    /// with an analytical `f64` estimate and a shrinking monotone departure cursor.
    fn continuous_linear(
        &self,
        start: TickReal,
        end: TickReal,
        source_start: TickReal,
        source_end: TickReal,
        end_closed: bool,
        projection: &mut SourceProjection<'_, '_>,
    ) -> VisitResult {
        if source_start == source_end {
            return self.hold(start, end, source_start, projection);
        }
        let range = DirectedRange {
            start: source_start,
            end: source_end,
            start_closed: false,
            end_closed,
        };
        let increasing = source_start < source_end;
        let forward = end >= start;
        let total_src = source_end.diff_f64(source_start);
        let mut cur_before = start;
        let mut previous_target = source_start;
        let time_at = |target| {
            if target == source_start {
                return self.timeline_at(start);
            }
            if target == source_end {
                return self.timeline_at(end);
            }
            if (increasing && target < previous_target) || (!increasing && target > previous_target)
            {
                cur_before = start;
            }
            previous_target = target;
            let is_before =
                |src: TickReal| (increasing && src < target) || (!increasing && src > target);

            let (mut before, mut after) = if total_src.is_finite() && total_src != 0.0 {
                let frac = (target.diff_f64(source_start) / total_src).clamp(0.0, 1.0);
                let est = interpolate_tick_real(start, end, frac);
                let est = if forward {
                    est.clamp(cur_before, end)
                } else {
                    est.clamp(end, cur_before)
                };
                let est_src = self.source_at(est)?;
                if is_before(est_src) {
                    let mut lo = est;
                    let mut step: u128 = 1;
                    let hi = loop {
                        let cand = step_toward(est, end, step);
                        if cand == end {
                            break end;
                        }
                        let src = self.source_at(cand)?;
                        if is_before(src) {
                            lo = cand;
                        } else {
                            break cand;
                        }
                        step = step.saturating_mul(2);
                    };
                    (lo, hi)
                } else {
                    let mut hi = est;
                    let mut step: u128 = 1;
                    let lo = loop {
                        let cand = step_toward(est, cur_before, step);
                        if cand == cur_before {
                            break cur_before;
                        }
                        let src = self.source_at(cand)?;
                        if is_before(src) {
                            break cand;
                        }
                        hi = cand;
                        step = step.saturating_mul(2);
                    };
                    (lo, hi)
                }
            } else {
                (cur_before, end)
            };

            while before.0.abs_diff(after.0) > 1 {
                let mid = TickReal(before.0.midpoint(after.0));
                let source = self.source_at(mid)?;
                if is_before(source) {
                    before = mid;
                } else {
                    after = mid;
                }
            }
            cur_before = before;
            self.timeline_at(after)
        };
        projection.advance(
            range,
            projection.exclusive_departure == Some(start),
            time_at,
        )
    }

    /// Direct parameter-space inversion for a strictly monotone sub-piece `[u_start, u_end]`
    /// of a single curve warp span. Avoids nested RTSAFE inside 95-step Q64.64 bisection
    /// by inverting `y(u) = target_offset` directly in `u` and mapping `u -> x(u)` once.
    #[allow(clippy::too_many_arguments, clippy::float_cmp)]
    fn continuous_span(
        &self,
        span: WarpSpan<'_>,
        u_start: f64,
        u_end: f64,
        start: TickReal,
        end: TickReal,
        source_start: TickReal,
        source_end: TickReal,
        end_closed: bool,
        projection: &mut SourceProjection<'_, '_>,
    ) -> VisitResult {
        if source_start == source_end {
            return self.hold(start, end, source_start, projection);
        }
        let range = DirectedRange {
            start: source_start,
            end: source_end,
            start_closed: false,
            end_closed,
        };
        let forward_time = end >= start;
        let u_forward = u_end >= u_start;
        let source_increasing = source_start < source_end;
        // Whether increasing parameter `u` increases the curve value `y(u)`.
        let val_increases_with_u = u_forward == source_increasing;

        let ticks = span.right_tick.diff_i128(span.left_tick);
        let ticks_f64 = ticks as f64;
        let (cubic_value, time_a, time_b, linear_time) =
            if span.left_tangent.interpolation == Interpolation::CubicBezier {
                let (out, incoming) = span.handles();
                let a = out.0 / ticks_f64;
                let b = -incoming.0 / ticks_f64;
                let linear = (a - 1.0 / 3.0).abs() < 1e-12 && (b - 1.0 / 3.0).abs() < 1e-12;
                (
                    CubicValue::new(span.left, span.right, out.1, incoming.1),
                    a,
                    b,
                    linear,
                )
            } else {
                (
                    CubicValue::new(span.left, span.right, 0.0, 0.0),
                    0.0,
                    0.0,
                    true,
                )
            };

        let mut u_cursor = u_start;
        let mut prev_phase = start;
        let source_in = TickReal::from_tick(self.clip.source_in);
        let mut previous_target = source_start;
        let time_at = |target: TickReal| {
            if target == source_start {
                return self.timeline_at(start);
            }
            if target == source_end {
                return self.timeline_at(end);
            }
            if (source_increasing && target < previous_target)
                || (!source_increasing && target > previous_target)
            {
                u_cursor = u_start;
                prev_phase = start;
            }
            previous_target = target;
            let target_offset = target.diff_f64(source_in);
            let (lo, hi) = if u_forward {
                (u_cursor, u_end)
            } else {
                (u_end, u_cursor)
            };

            let u_sol = match span.left_tangent.interpolation {
                Interpolation::Constant => u_end,
                Interpolation::Linear => {
                    let delta = span.right - span.left;
                    if delta.is_finite() && delta != 0.0 {
                        ((target_offset - span.left) / delta).clamp(lo, hi)
                    } else {
                        bisect_u(lo, hi, val_increases_with_u, |u| {
                            (1.0 - u) * span.left + u * span.right - target_offset
                        })
                    }
                }
                Interpolation::CubicBezier => {
                    solve_cubic_u(cubic_value, target_offset, lo, hi, val_increases_with_u)
                }
                Interpolation::Easing(spec) => {
                    let delta = span.right - span.left;
                    if delta.is_finite() && delta != 0.0 {
                        let target_factor = (target_offset - span.left) / delta;
                        let factor_increases_with_u = val_increases_with_u == (delta > 0.0);
                        secant_bisect_u(lo, hi, factor_increases_with_u, |u| {
                            eval_easing(spec, u) - target_factor
                        })
                    } else {
                        bisect_u(lo, hi, val_increases_with_u, |u| {
                            let f = eval_easing(spec, u);
                            (1.0 - f) * span.left + f * span.right - target_offset
                        })
                    }
                }
            };

            u_cursor = u_sol;
            let raw_phase = span.time_at_cached(ticks, time_a, time_b, linear_time, u_sol);
            let phase = if forward_time {
                raw_phase.clamp(prev_phase, end)
            } else {
                raw_phase.clamp(end, prev_phase)
            };
            prev_phase = phase;
            self.timeline_at(phase)
        };
        projection.advance(
            range,
            projection.exclusive_departure == Some(start),
            time_at,
        )
    }
}

/// Visits visible continuous spans in timeline order, with media seams and warp turns resolved
/// by the same source traversal used for playback events.
#[cfg(feature = "edit")]
pub(crate) fn visit_clip_media_spans(
    clip: &Clip,
    warp: Option<(CurveSamples<'_>, f64)>,
    [start, end]: [TickReal; 2],
    mut visit: impl FnMut([TickReal; 2], [TickReal; 2], i64) -> ControlFlow<()>,
) -> Result<()> {
    let map = ClipSourceMap::from_samples(clip, warp)?;
    let mut budget = LapBudget::new(usize::MAX);
    let mut emit = |piece: SourcePiece, time_at: &mut SourceTime<'_>, _: &mut LapBudget| {
        let source = [piece.range.start, piece.range.end];
        let start = time_at(source[0])?;
        let end = match piece.held_timeline_end {
            Some(end) => end,
            None => time_at(source[1])?,
        };
        Ok(if start < end {
            visit([start, end], source, piece.lap.map_or(0, saturating_lap))
        } else {
            ControlFlow::Continue(())
        })
    };
    let mut projection = SourceProjection {
        media: map.media,
        last_lap: None,
        exclusive_departure: None,
        budget: &mut budget,
        visit: &mut emit,
        jump_policy: None,
    };
    let part = TraversalPart {
        range: DirectedRange {
            start,
            end,
            start_closed: false,
            end_closed: false,
        },
        lap: 0,
        from_exclusive_end: false,
    };
    map.advance(part, &mut projection).map(|_| ())
}

/// Safeguarded 1D Newton-Bisection for `cubic.at(u) = target` on a monotone `[lo, hi]`.
fn solve_cubic_u(
    cubic: CubicValue,
    target: f64,
    mut lo: f64,
    mut hi: f64,
    val_increases_with_u: bool,
) -> f64 {
    let tol = 1e-14_f64.max(4.0 * f64::EPSILON * hi.abs());
    if hi - lo <= tol {
        return lo.midpoint(hi);
    }
    let f_lo = cubic.at(lo) - target;
    let f_hi = cubic.at(hi) - target;
    let df_span = f_hi - f_lo;
    let mut u = if df_span.is_finite() && df_span != 0.0 {
        let frac = (-f_lo / df_span).clamp(0.05, 0.95);
        lo + frac * (hi - lo)
    } else {
        lo.midpoint(hi)
    };
    let mut prev_step = hi - lo;
    let mut newton_budget = 16_u32;

    for _ in 0..56 {
        if hi - lo <= tol {
            break;
        }
        let v = 1.0 - u;
        let f = cubic.at_parameter([u, v]) - target;
        if f == 0.0 {
            return u;
        }
        if (val_increases_with_u && f < 0.0) || (!val_increases_with_u && f > 0.0) {
            lo = u;
        } else {
            hi = u;
        }
        let deriv = 3.0 * cubic.derivative_third([u, v]);
        let step = if deriv.abs() >= 1e-18 && deriv.is_finite() {
            f / deriv
        } else {
            f64::INFINITY
        };
        let cand = u - step;
        if newton_budget > 0 && cand > lo && cand < hi && step.abs() <= 0.5 * prev_step {
            newton_budget -= 1;
            prev_step = step.abs();
            u = cand;
        } else {
            prev_step = (hi - lo) * 0.5;
            u = lo + prev_step;
        }
    }
    lo.midpoint(hi)
}

/// Safeguarded secant-bisection solver for monotone analytical easing functions.
fn secant_bisect_u(
    mut lo: f64,
    mut hi: f64,
    increases: bool,
    mut residual: impl FnMut(f64) -> f64,
) -> f64 {
    let tol = 1e-14_f64.max(4.0 * f64::EPSILON * hi.abs());
    let mut f_lo = residual(lo);
    let mut f_hi = residual(hi);
    for iter in 0..56 {
        let width = hi - lo;
        if width <= tol {
            break;
        }
        let df = f_hi - f_lo;
        let u = if iter % 2 == 0 && df.is_finite() && df != 0.0 {
            let frac = (-f_lo / df).clamp(0.05, 0.95);
            lo + frac * width
        } else {
            lo.midpoint(hi)
        };
        let f = residual(u);
        if f == 0.0 {
            return u;
        }
        if (increases && f < 0.0) || (!increases && f > 0.0) {
            lo = u;
            f_lo = f;
        } else {
            hi = u;
            f_hi = f;
        }
    }
    lo.midpoint(hi)
}

fn bisect_u(
    mut lo: f64,
    mut hi: f64,
    increases: bool,
    mut residual: impl FnMut(f64) -> f64,
) -> f64 {
    let tol = 1e-14_f64.max(4.0 * f64::EPSILON * hi.abs());
    for _ in 0..56 {
        if hi - lo <= tol {
            break;
        }
        let mid = lo.midpoint(hi);
        let f = residual(mid);
        if (increases && f < 0.0) || (!increases && f > 0.0) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo.midpoint(hi)
}

fn interpolate_tick_real(start: TickReal, end: TickReal, frac: f64) -> TickReal {
    let dist = start.0.abs_diff(end.0);
    let forward = end.0 >= start.0;
    let delta = if frac <= 0.5 {
        let scaled = (dist as f64 * frac) as u128;
        scaled.min(dist)
    } else {
        let rem = ((dist as f64) * (1.0 - frac)) as u128;
        dist.saturating_sub(rem.min(dist))
    };
    if forward {
        TickReal(start.0.wrapping_add(delta as i128))
    } else {
        TickReal(start.0.wrapping_sub(delta as i128))
    }
}

fn step_toward(origin: TickReal, target: TickReal, step: u128) -> TickReal {
    let dist = origin.0.abs_diff(target.0);
    let delta = step.min(dist);
    if target.0 >= origin.0 {
        TickReal(origin.0.wrapping_add(delta as i128))
    } else {
        TickReal(origin.0.wrapping_sub(delta as i128))
    }
}

pub(in crate::eval) fn span_turning_times(
    samples: CurveSamples<'_>,
    index: usize,
) -> ([TickReal; 12], usize) {
    let span = WarpSpan::new(samples, index);
    let turns = turns::parameters(span);
    let mut out = [TickReal::ZERO; 12];
    let mut len = 0;
    let left = TickReal::from_tick(span.left_tick);
    let right = TickReal::from_tick(span.right_tick);
    for i in 0..turns.len() {
        let t = span.time_at(turns.get(i));
        if t > left && t < right && (len == 0 || t != out[len - 1]) {
            out[len] = t;
            len += 1;
        }
    }
    (out, len)
}

#[derive(Clone, Copy)]
struct WarpSpan<'a> {
    left_tick: Tick,
    right_tick: Tick,
    left: f64,
    right: f64,
    left_tangent: &'a KeyTangent,
    right_tangent: &'a KeyTangent,
}

impl<'a> WarpSpan<'a> {
    fn new(curve: CurveSamples<'a>, i: usize) -> Self {
        Self {
            left_tick: curve.times()[i],
            right_tick: curve.times()[i + 1],
            left: curve.values()[i],
            right: curve.right_in_value(i + 1).expect("right warp key"),
            left_tangent: &curve.tangents()[i],
            right_tangent: &curve.tangents()[i + 1],
        }
    }

    fn handles(self) -> ((f64, f64), (f64, f64)) {
        monotone_span_handles(
            self.right_tick.diff_i128(self.left_tick) as f64,
            self.left_tangent,
            self.right_tangent,
        )
    }

    fn parameter_at(self, time: TickReal) -> f64 {
        let left_real = TickReal::from_tick(self.left_tick);
        let right_real = TickReal::from_tick(self.right_tick);
        if time <= left_real {
            0.0
        } else if time >= right_real {
            1.0
        } else if self.left_tangent.interpolation == Interpolation::CubicBezier {
            bezier_parameter_at_real(
                self.left_tick,
                self.left_tangent,
                self.right_tick,
                self.right_tangent,
                time,
            )
        } else {
            time.ratio_in_span(self.left_tick, self.right_tick)
        }
    }

    fn value_at_parameter(self, u: f64) -> f64 {
        span_value_bounds_subinterval(
            self.left_tick,
            self.left,
            self.left_tangent,
            self.right_tick,
            self.right,
            self.right_tangent,
            u,
            u,
        )
        .min_v
    }

    #[allow(clippy::float_cmp)] // Keep the exact endpoint values at weights zero and one.
    fn limit(self, right: bool) -> f64 {
        match self.left_tangent.interpolation {
            Interpolation::Constant => self.left,
            Interpolation::Easing(spec) => {
                let u = turns::easing_limit(spec, right);
                let delta = self.right - self.left;
                if u == 0.0 || delta == 0.0 {
                    self.left
                } else if u == 1.0 {
                    self.right
                } else if !delta.is_finite() {
                    (1.0 - u) * self.left + u * self.right
                } else if u <= 0.5 {
                    self.left + u * delta
                } else {
                    self.right - (1.0 - u) * delta
                }
            }
            _ => {
                if right {
                    self.right
                } else {
                    self.left
                }
            }
        }
    }

    fn time_at(self, u: f64) -> TickReal {
        let ticks = self.right_tick.diff_i128(self.left_tick);
        let (a, b, linear_time) = if self.left_tangent.interpolation == Interpolation::CubicBezier {
            let (out, incoming) = self.handles();
            let a = out.0 / ticks as f64;
            let b = -incoming.0 / ticks as f64;
            let linear = (a - 1.0 / 3.0).abs() < 1e-12 && (b - 1.0 / 3.0).abs() < 1e-12;
            (a, b, linear)
        } else {
            (0.0, 0.0, true)
        };
        self.time_at_cached(ticks, a, b, linear_time, u)
    }

    #[inline]
    fn time_at_cached(self, ticks: i128, a: f64, b: f64, linear_time: bool, u: f64) -> TickReal {
        let (from_left, from_right) = if linear_time {
            (u, 1.0 - u)
        } else {
            let cubic = |u: f64, a, b| {
                let v = 1.0 - u;
                u * (u * u + 3.0 * v * (a * v + (1.0 - b) * u))
            };
            (cubic(u, a, b), cubic(1.0 - u, b, a))
        };
        // Anchor to the nearer knot. Half the widest possible span fits in Q64.64.
        let half_span = TickReal(ticks << (TickReal::FRAC_BITS - 1));
        let distance = |fraction: f64| {
            half_span
                .checked_mul_f64(2.0 * fraction.min(0.5))
                .expect("bounded span offset")
        };
        if from_left <= from_right {
            TickReal(TickReal::from_tick(self.left_tick).0 + distance(from_left).0)
        } else {
            TickReal(TickReal::from_tick(self.right_tick).0 - distance(from_right).0)
        }
    }
}
