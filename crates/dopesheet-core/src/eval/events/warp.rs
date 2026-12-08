use alloc::vec::Vec;
use core::ops::ControlFlow;

use crate::curve::{
    Interpolation, KeyTangent, correct_bezpart_span, span_value_bounds_subinterval,
};
use crate::error::{CoreError, Result};
use crate::id::{ClipId, TrackId};
use crate::model::{Clip, ClipTimeWarp, CurveSamples, TimelineDoc};
use crate::time::{Tick, TickReal};

use super::{
    DirectedRange, EvalInterval, EventHit, EventTracks, JumpEventPolicy, Traversal, TraversalMode,
    TraversalPart, VisitResult, shift_time,
};

mod turns;

/// Replaces the output with events crossed by a clip's source map. The step and any
/// loop window are clip-local. Hit times are translated to the unfolded timeline.
///
/// Each monotone piece opens its source departure and closes its arrival. A turning
/// point is visited once and a plateau emits nothing after entry. A key can have
/// distinct incoming, exact, and outgoing values. Jumps to and from the exact value
/// follow `jump_policy` and are stamped at that key's timeline position.
pub fn sample_warped_clip_events(
    doc: &TimelineDoc,
    clip_id: ClipId,
    clip_local_interval: EvalInterval,
    source_tracks: &[TrackId],
    out: &mut Vec<EventHit>,
) -> Result<()> {
    out.clear();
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
    let mut visit = |hit| {
        out.push(hit);
        ControlFlow::Continue(())
    };
    if clip_local_interval.mode == TraversalMode::Seek {
        let target = doc.clip_source_tick_at(clip_id, traversal.end.time)?;
        let time = shift_time(traversal.unfolded_end, i128::from(clip.start.0))?;
        let _ = events.seek(target, time, traversal.end.lap, &mut visit);
        return Ok(());
    }
    if events.is_empty() {
        return Ok(());
    }

    let samples = match clip.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(curve) => Some(doc.curve_track(curve.track_id())?.samples()),
    }
    .filter(|samples| samples.times().len() > 1);
    // A keyed curve is traversed in phase coordinates. Linear and segmentless
    // warps can stay in local coordinates and use the source map directly.
    let phase = samples.map_or(0, |_| i128::from(clip.warp_phase_offset.0));
    for part in traversal.parts() {
        let pass = WarpPass {
            events: &events,
            clip,
            phase,
            timeline_offset: i128::from(clip.start.0) + traversal.lap_offset(part.lap) - phase,
            lap: part.lap,
            jump_policy: clip_local_interval.jump_policy,
        };
        if pass.advance(part, samples, &mut visit)?.is_break() {
            break;
        }
    }
    Ok(())
}

struct WarpPass<'a, 'doc> {
    events: &'a EventTracks<'doc>,
    clip: &'doc Clip,
    phase: i128,
    timeline_offset: i128,
    lap: i64,
    jump_policy: JumpEventPolicy,
}

impl WarpPass<'_, '_> {
    fn source_at(&self, time: TickReal) -> Result<TickReal> {
        let local = shift_time(time, -self.phase)?;
        self.events.doc.clip_source_tick_at(self.clip.id, local)
    }

    fn timeline_at(&self, time: TickReal) -> Result<TickReal> {
        shift_time(time, self.timeline_offset)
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
        samples: Option<CurveSamples<'_>>,
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
    ) -> VisitResult {
        let range = DirectedRange {
            start: shift_time(part.range.start, self.phase)?,
            end: shift_time(part.range.end, self.phase)?,
            ..part.range
        };
        let start = self.source_at(range.start)?;
        if range.start_closed && (range.start != range.end || range.end_closed) {
            let point = DirectedRange {
                start,
                end: start,
                start_closed: true,
                end_closed: true,
            };
            if self
                .events
                .advance(point, self.lap, |_| self.timeline_at(range.start), visit)?
                .is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
        }
        if range.start == range.end {
            return Ok(ControlFlow::Continue(()));
        }
        if let Some(samples) = samples {
            self.advance_curve(range, samples, start, part.from_exclusive_loop_end, visit)
        } else {
            self.continuous(
                range.start,
                range.end,
                start,
                self.source_at(range.end)?,
                range.end_closed,
                visit,
            )
        }
    }

    fn advance_curve(
        &self,
        range: DirectedRange,
        samples: CurveSamples<'_>,
        mut exact: TickReal,
        mut skip_departure_jump: bool,
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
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

            if !skip_departure_jump && self.jump(from, exact, start, visit)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
            let (mut time, mut source) = (from, start);
            if let Some(span) = span {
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
                        .continuous(time, phase, source, value, true, visit)?
                        .is_break()
                    {
                        return Ok(ControlFlow::Break(()));
                    }
                    (time, source) = (phase, value);
                }
            }
            if self
                .continuous(time, to, source, end, end_closed, visit)?
                .is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
            if end_closed {
                exact = self.source_at(to)?;
                if self.jump(to, end, exact, visit)?.is_break() {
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
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
    ) -> VisitResult {
        if start == end {
            return Ok(ControlFlow::Continue(()));
        }
        let timeline = self.timeline_at(time)?;
        match self.jump_policy {
            JumpEventPolicy::Seek => Ok(self.events.seek(end, timeline, self.lap, visit)),
            JumpEventPolicy::Cross => {
                let range = DirectedRange {
                    start,
                    end,
                    start_closed: false,
                    end_closed: true,
                };
                self.events
                    .advance(range, self.lap, |_| Ok(timeline), visit)
            }
        }
    }

    fn continuous(
        &self,
        start: TickReal,
        end: TickReal,
        source_start: TickReal,
        source_end: TickReal,
        end_closed: bool,
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
    ) -> VisitResult {
        if source_start == source_end {
            return Ok(ControlFlow::Continue(()));
        }
        let range = DirectedRange {
            start: source_start,
            end: source_end,
            start_closed: false,
            end_closed,
        };
        let time_at = |tick: Tick| {
            let target = tick.into();
            if target == source_end {
                return self.timeline_at(end);
            }
            // Bracket the first crossing in travel order on the fixed-point lattice.
            let increasing = source_start < source_end;
            let (mut before, mut after) = (start, end);
            while before.0.abs_diff(after.0) > 1 {
                let mid = TickReal(before.0.midpoint(after.0));
                let source = self.source_at(mid)?;
                if (increasing && source < target) || (!increasing && source > target) {
                    before = mid;
                } else {
                    after = mid;
                }
            }
            self.timeline_at(after)
        };
        self.events.advance(range, self.lap, time_at, visit)
    }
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
        correct_bezpart_span(
            self.right_tick.diff_i128(self.left_tick) as f64,
            (self.left_tangent.out_dt, self.left_tangent.out_dv),
            (self.right_tangent.in_dt, self.right_tangent.in_dv),
        )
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
        let (from_left, from_right) =
            if self.left_tangent.interpolation == Interpolation::CubicBezier {
                let (out, incoming) = self.handles();
                let (a, b) = (out.0 / ticks as f64, -incoming.0 / ticks as f64);
                let cubic = |u: f64, a, b| {
                    let v = 1.0 - u;
                    u * (u * u + 3.0 * v * (a * v + (1.0 - b) * u))
                };
                if (a - 1.0 / 3.0).abs() < 1e-12 && (b - 1.0 / 3.0).abs() < 1e-12 {
                    (u, 1.0 - u)
                } else {
                    (cubic(u, a, b), cubic(1.0 - u, b, a))
                }
            } else {
                (u, 1.0 - u)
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
