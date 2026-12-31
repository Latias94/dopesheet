//! Octave-locked M4 downsampling for dense scalar curves.

use core::ops::Range;

use crate::curve::{
    Interpolation, KeyTangent, SpanValueBounds, bezier_parameter_at_real, eval_span_at_real,
    monotone_span_handles, span_value_bounds_subinterval,
};
use crate::error::Result;
use crate::model::{CurveSamples, TimelineDoc, envelope::LEAF_SPAN_COUNT, preview::ReadView};
use crate::time::{Tick, TickReal};

use super::bezier_clip::{PolylineWriter, cubic_at, cubic_turns};
use super::graph::{CurveSpan, GraphCurve};
use super::snapshot::TimeWindow;
use super::{TimelineViewSnapshot, VisibleM4Strip};

/// Above this visible span density, draw M4 strips instead of individual segments.
pub const DENSE_SPANS_PER_PX: f64 = 2.0;

pub(super) fn bin_ticks(px_per_tick: f64) -> i128 {
    let exponent = libm::floor(libm::log2(0.5 / px_per_tick)).clamp(0.0, 62.0) as u32;
    1_i128 << exponent
}

#[inline]
fn tick_lt_real(tick: Tick, floor: Tick, is_frac: bool) -> bool {
    if is_frac { tick <= floor } else { tick < floor }
}

#[inline]
fn eval_at_span(samples: CurveSamples<'_>, span_idx: usize, time: TickReal) -> f64 {
    let times = samples.times();
    let t0 = times[span_idx];
    if TickReal::from_tick(t0) == time {
        return samples.values()[span_idx];
    }
    let t1 = times[span_idx + 1];
    let left = samples.values()[span_idx];
    let right = samples
        .right_in_value(span_idx + 1)
        .unwrap_or(samples.values()[span_idx + 1]);
    let tangents = samples.tangents();
    eval_span_at_real(
        t0,
        left,
        &tangents[span_idx],
        t1,
        right,
        &tangents[span_idx + 1],
        time,
    )
}

pub(super) fn project(
    doc: &mut TimelineDoc,
    graph: GraphCurve<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    let id = graph.style.track_id;
    let view = graph.input.read_view;
    let window = graph.input.window;
    if graph.input.dense_output != super::DenseCurveOutput::Polyline {
        envelope(doc, graph, out)?;
        if graph.input.dense_output == super::DenseCurveOutput::Envelope {
            return Ok(());
        }
    }
    let (start, end, mut cursor, mut prev_val) = {
        let curve = doc.resolve_curve_track(id, view)?;
        let samples = curve.samples();
        let times = samples.times();
        let start = window.min.max(times[0].into());
        let end = window.max.min(times[times.len() - 1].into());
        if start >= end {
            return Ok(());
        }
        let last_span = times.len() - 2;
        let start_floor = start.floor_tick();
        let cursor = times
            .partition_point(|&t| t <= start_floor)
            .saturating_sub(1)
            .min(last_span);
        let prev_val = eval_at_span(samples, cursor, start);
        (start, end, cursor, prev_val)
    };

    let size = bin_ticks(window.px_per_tick);
    let mut edge = (i128::from(start.floor_tick().0).div_euclid(size) + 1) * size;
    let mut lo = start;
    let mut prev_x = window.x(lo);
    let mut writer = PolylineWriter::new(
        &mut out.m4_points,
        graph.rect(),
        super::SegmentEndpoints::default(),
    );
    let mut emit = |range: Range<usize>| {
        out.m4_strips.push(VisibleM4Strip {
            track_id: id,
            color_token: graph.style.color_token,
            point_start: range.start,
            point_len: range.len(),
        });
    };

    while lo < end {
        // Hold one immutable track borrow across all consecutive direct-scan bins (<= 128 spans/bin),
        // dropping it only if a bin exceeds 2 * LEAF_SPAN_COUNT spans and needs the envelope pyramid.
        let mut pyramid_bin: Option<(TickReal, f64, Sample, Sample, Range<usize>, usize)> = None;
        {
            let curve = doc.resolve_curve_track(id, view)?;
            let samples = curve.samples();
            let times = samples.times();
            let values = samples.values();
            let tangents = samples.tangents();
            let has_pre = !samples.pre_values().entries().is_empty();
            let last_key = times.len() - 1;

            while lo < end {
                let hi = i64::try_from(edge)
                    .map_or(end, |edge| end.min(TickReal::from_tick(Tick(edge))));
                let hi_x = window.x(hi);
                let hi_floor = hi.floor_tick();
                let hi_is_frac = (hi.raw_q64_64() as u64) != 0;

                let probe = (cursor + 2 * LEAF_SPAN_COUNT).min(last_key);
                if probe == last_key || !tick_lt_real(times[probe], hi_floor, hi_is_frac) {
                    let mut span_end = cursor + 1;
                    while span_end < last_key && tick_lt_real(times[span_end], hi_floor, hi_is_frac)
                    {
                        span_end += 1;
                    }
                    let last_span = span_end - 1;
                    let (last_val, next_cursor, hi_on_knot) =
                        if !hi_is_frac && times[span_end] == hi_floor {
                            (values[span_end], span_end.min(last_key - 1), true)
                        } else {
                            (eval_at_span(samples, last_span, hi), last_span, false)
                        };

                    let first = Sample {
                        x: prev_x,
                        value: prev_val,
                        outgoing: true,
                    };
                    let last = Sample {
                        x: hi_x,
                        value: last_val,
                        outgoing: true,
                    };
                    let points = direct_bin_points(
                        samples,
                        times,
                        values,
                        tangents,
                        has_pre,
                        window,
                        lo,
                        hi,
                        first,
                        last,
                        hi_on_knot,
                        cursor..span_end,
                    );
                    for pair in points.windows(2) {
                        let [a, b] =
                            [pair[0], pair[1]].map(|p| [p.x, graph.axis.value_to_y(p.value)]);
                        if let Some((range, _)) = writer.line(a, b) {
                            emit(range);
                        }
                    }
                    lo = hi;
                    edge += size;
                    cursor = next_cursor;
                    prev_val = last_val;
                    prev_x = hi_x;
                } else {
                    let span_end = (probe
                        + times[probe..]
                            .partition_point(|&t| tick_lt_real(t, hi_floor, hi_is_frac)))
                    .min(last_key);
                    let last_span = span_end - 1;
                    let (last_val, next_cursor) = if !hi_is_frac && times[span_end] == hi_floor {
                        (values[span_end], span_end.min(last_key - 1))
                    } else {
                        (eval_at_span(samples, last_span, hi), last_span)
                    };
                    let first = Sample {
                        x: prev_x,
                        value: prev_val,
                        outgoing: true,
                    };
                    let last = Sample {
                        x: hi_x,
                        value: last_val,
                        outgoing: true,
                    };
                    pyramid_bin = Some((hi, hi_x, first, last, cursor..span_end, next_cursor));
                    break;
                }
            }
        }

        if let Some((hi, hi_x, first, last, spans, next_cursor)) = pyramid_bin {
            let points = pyramid_bin_points(doc, id, view, window, lo, hi, first, last, spans)?;
            for pair in points.windows(2) {
                let [a, b] = [pair[0], pair[1]].map(|p| [p.x, graph.axis.value_to_y(p.value)]);
                if let Some((range, _)) = writer.line(a, b) {
                    emit(range);
                }
            }
            lo = hi;
            edge += size;
            cursor = next_cursor;
            prev_val = last.value;
            prev_x = hi_x;
        }
    }
    if let Some((range, _)) = writer.finish() {
        emit(range);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Sample {
    x: f64,
    value: f64,
    outgoing: bool,
}

impl Sample {
    fn precedes(self, other: Self) -> bool {
        self.x
            .total_cmp(&other.x)
            .then(self.outgoing.cmp(&other.outgoing))
            .is_lt()
    }
}

#[derive(Clone, Copy)]
struct Extrema {
    min: Sample,
    max: Sample,
}

impl Extrema {
    #[inline]
    fn include(&mut self, p: Sample) {
        if p.value.total_cmp(&self.min.value).is_lt()
            || p.value.to_bits() == self.min.value.to_bits() && p.precedes(self.min)
        {
            self.min = p;
        }
        if p.value.total_cmp(&self.max.value).is_gt()
            || p.value.to_bits() == self.max.value.to_bits() && p.precedes(self.max)
        {
            self.max = p;
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::float_cmp)]
fn direct_bin_points(
    samples: CurveSamples<'_>,
    times: &[Tick],
    values: &[f64],
    tangents: &[KeyTangent],
    has_pre: bool,
    window: TimeWindow,
    lo: TickReal,
    hi: TickReal,
    first: Sample,
    last: Sample,
    hi_on_knot: bool,
    spans: Range<usize>,
) -> [Sample; 4] {
    let mut extrema = Extrema {
        min: first,
        max: first,
    };
    extrema.include(last);

    let first_span = spans.start;
    let last_span = spans.end - 1;
    let known_hi = (!hi_on_knot).then_some(last.value);

    if first_span == last_span {
        span_extrema(
            &CurveSpan::new(samples, first_span),
            window,
            lo,
            hi,
            Some(first.value),
            known_hi,
            &mut extrema,
        );
    } else {
        span_extrema(
            &CurveSpan::new(samples, first_span),
            window,
            lo,
            hi,
            Some(first.value),
            None,
            &mut extrema,
        );
        for i in (first_span + 1)..last_span {
            interior_span_extrema(
                samples,
                times,
                values,
                tangents,
                has_pre,
                i,
                window,
                &mut extrema,
            );
        }
        span_extrema(
            &CurveSpan::new(samples, last_span),
            window,
            lo,
            hi,
            None,
            known_hi,
            &mut extrema,
        );
    }

    let (mut min, mut max) = (extrema.min, extrema.max);
    if max.precedes(min) {
        core::mem::swap(&mut min, &mut max);
    }
    [first, min, max, last]
}

/// Fast path for a span strictly inside `[lo, hi]` (`t0 >= lo` and `t1 <= hi`):
/// avoids `window.x` until a knot actually challenges current extrema, and rejects
/// interior turning points via convex hull bounds in four comparisons.
#[allow(clippy::too_many_arguments, clippy::float_cmp)]
#[inline]
fn interior_span_extrema(
    samples: CurveSamples<'_>,
    times: &[Tick],
    values: &[f64],
    tangents: &[KeyTangent],
    has_pre: bool,
    i: usize,
    window: TimeWindow,
    out: &mut Extrema,
) {
    let left = values[i];
    let exact_right = values[i + 1];
    let right = if has_pre {
        samples.right_in_value(i + 1).unwrap_or(exact_right)
    } else {
        exact_right
    };
    let lt = &tangents[i];
    let rt = &tangents[i + 1];

    if left <= out.min.value || left >= out.max.value {
        out.include(Sample {
            x: window.x(TickReal::from_tick(times[i])),
            value: left,
            outgoing: true,
        });
    }
    let right_in = if lt.interpolation == Interpolation::Constant {
        left
    } else {
        right
    };
    if right_in <= out.min.value || right_in >= out.max.value {
        out.include(Sample {
            x: window.x(TickReal::from_tick(times[i + 1])),
            value: right_in,
            outgoing: false,
        });
    }
    if exact_right != right_in && (exact_right <= out.min.value || exact_right >= out.max.value) {
        out.include(Sample {
            x: window.x(TickReal::from_tick(times[i + 1])),
            value: exact_right,
            outgoing: true,
        });
    }

    match lt.interpolation {
        Interpolation::CubicBezier => {
            let c1 = left + lt.out_dv;
            let c2 = right + rt.in_dv;
            let hull_min = left.min(right).min(c1).min(c2);
            let hull_max = left.max(right).max(c1).max(c2);
            if hull_min > out.min.value && hull_max < out.max.value {
                return;
            }
            let t0 = times[i];
            let t1 = times[i + 1];
            let t0_real = TickReal::from_tick(t0);
            let t1_real = TickReal::from_tick(t1);
            let x0 = window.x(t0_real);
            let min_settled = hull_min > out.min.value
                || (hull_min == out.min.value
                    && (out.min.x < x0 || (hull_min == left.min(right) && left != right)));
            let max_settled = hull_max < out.max.value
                || (hull_max == out.max.value
                    && (out.max.x < x0 || (hull_max == left.max(right) && left != right)));
            if min_settled && max_settled {
                return;
            }
            let span_len = t1.diff_i128(t0) as f64;
            let ((dt0, dv0), (dt1, dv1)) = monotone_span_handles(span_len, lt, rt);
            let ys = [
                left * 0.5,
                left * 0.5 + dv0 * 0.5,
                right * 0.5 + dv1 * 0.5,
                right * 0.5,
            ];
            let x1 = window.x(t1_real);
            let xs = [
                x0,
                (t0_real.diff_f64(window.min) + dt0) * window.px_per_tick,
                (t1_real.diff_f64(window.min) + dt1) * window.px_per_tick,
                x1,
            ];
            for u in cubic_turns(ys).into_iter().flatten() {
                let value = cubic_at(ys, u) * 2.0;
                out.include(Sample {
                    x: cubic_at(xs, u).clamp(x0, x1),
                    value,
                    outgoing: true,
                });
            }
        }
        Interpolation::Easing(_) => {
            let t0 = times[i];
            let t1 = times[i + 1];
            let x0 = window.x(TickReal::from_tick(t0));
            let x1 = window.x(TickReal::from_tick(t1));
            let bounds = |a, b| span_value_bounds_subinterval(t0, left, lt, t1, right, rt, a, b);
            let range = bounds(0.0, 1.0);
            for (value, minimum) in [(range.min_v, true), (range.max_v, false)] {
                if (minimum && value < out.min.value) || (!minimum && value > out.max.value) {
                    let u = easing_extremum(0.0, 1.0, value, minimum, bounds);
                    out.include(Sample {
                        x: x0 + (x1 - x0) * u,
                        value,
                        outgoing: true,
                    });
                }
            }
        }
        Interpolation::Constant | Interpolation::Linear => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn pyramid_bin_points(
    doc: &mut TimelineDoc,
    id: crate::id::TrackId,
    view: ReadView,
    window: TimeWindow,
    lo: TickReal,
    hi: TickReal,
    first: Sample,
    last: Sample,
    spans: Range<usize>,
) -> Result<[Sample; 4]> {
    let mut extrema = Extrema {
        min: first,
        max: first,
    };
    extrema.include(last);
    let starts_at_knot = {
        let times = doc.resolve_curve_track(id, view)?.samples().times();
        TickReal::from_tick(times[spans.start]) == lo
    };
    let query_start = if starts_at_knot {
        TickReal(lo.0 + 1)
    } else {
        lo
    };
    if let Some(bounds) = doc.query_curve_range_bounds(id, view, query_start, hi)? {
        let mut find = |extremum, minimum| -> Result<Sample> {
            let i = extremum_span(doc, id, view, spans.clone(), query_start, extremum, minimum)?;
            let samples = doc.resolve_curve_track(id, view)?.samples();
            let mut local = Extrema {
                min: last,
                max: last,
            };
            span_extrema(
                &CurveSpan::new(samples, i),
                window,
                lo,
                hi,
                None,
                None,
                &mut local,
            );
            Ok(if minimum { local.min } else { local.max })
        };
        if bounds.min_v < extrema.min.value {
            extrema.min = find(bounds.min_v, true)?;
        }
        if bounds.max_v > extrema.max.value {
            extrema.max = find(bounds.max_v, false)?;
        }
    }
    let (mut min, mut max) = (extrema.min, extrema.max);
    if max.precedes(min) {
        core::mem::swap(&mut min, &mut max);
    }
    Ok([first, min, max, last])
}

/// Locates the first span attaining an envelope bound using tree prefix queries.
fn extremum_span(
    doc: &mut TimelineDoc,
    id: crate::id::TrackId,
    view: ReadView,
    mut spans: Range<usize>,
    lo: TickReal,
    value: f64,
    minimum: bool,
) -> Result<usize> {
    while spans.len() > 1 {
        let mid = spans.start.midpoint(spans.end);
        let at = doc.resolve_curve_track(id, view)?.samples().times()[mid];
        let left = doc.query_curve_range_bounds(id, view, lo, at.into())?;
        if left.is_some_and(|bounds| includes_extremum(bounds, value, minimum)) {
            spans.end = mid;
        } else {
            spans.start = mid;
        }
    }
    Ok(spans.start)
}

fn includes_extremum(bounds: SpanValueBounds, target: f64, minimum: bool) -> bool {
    if minimum {
        bounds.min_v <= target
    } else {
        bounds.max_v >= target
    }
}

#[allow(clippy::float_cmp)] // Exact endpoint & convex-hull bound comparisons.
fn span_extrema(
    span: &CurveSpan,
    window: TimeWindow,
    min: TickReal,
    max: TickReal,
    known_lo_val: Option<f64>,
    known_hi_val: Option<f64>,
    out: &mut Extrema,
) {
    let [t0, t1] = span.times;
    let [left, right] = span.values;
    let [left_tangent, right_tangent] = span.tangents;
    let t0_real = TickReal::from_tick(t0);
    let t1_real = TickReal::from_tick(t1);
    let lo = min.max(t0_real);
    let hi = max.min(t1_real);
    let position = |time| window.x(time);
    let evaluate = |time: TickReal| {
        if time == t0_real || left_tangent.interpolation == Interpolation::Constant {
            left
        } else if time == t1_real {
            right
        } else {
            eval_span_at_real(t0, left, &left_tangent, t1, right, &right_tangent, time)
        }
    };
    let lo_x = position(lo);
    let hi_x = position(hi);
    let lo_val = if lo == min {
        known_lo_val.unwrap_or_else(|| evaluate(lo))
    } else {
        evaluate(lo)
    };
    let hi_val = if hi == max && hi < t1_real {
        known_hi_val.unwrap_or_else(|| evaluate(hi))
    } else {
        evaluate(hi)
    };
    out.include(Sample {
        x: lo_x,
        value: lo_val,
        outgoing: lo < t1_real,
    });
    out.include(Sample {
        x: hi_x,
        value: hi_val,
        outgoing: hi < t1_real,
    });
    if hi == t1_real {
        out.include(Sample {
            x: hi_x,
            value: span.exact_right,
            outgoing: true,
        });
    }
    if lo >= hi {
        return;
    }
    match left_tangent.interpolation {
        Interpolation::CubicBezier => {
            // Convex-hull rejection: monotone handle clamping only scales (out_dv, in_dv)
            // within [0, 1], so the unclamped control hull always encloses the true cubic.
            // Whenever the hull cannot improve out.min or out.max (including all monotone
            // AutoClamped spans), skip RTSAFE inversion and turning-point solves entirely.
            let c1 = left + left_tangent.out_dv;
            let c2 = right + right_tangent.in_dv;
            let hull_min = left.min(right).min(c1).min(c2);
            let hull_max = left.max(right).max(c1).max(c2);
            let min_settled = hull_min > out.min.value
                || (hull_min == out.min.value
                    && (out.min.x < lo_x || (hull_min == left.min(right) && left != right)));
            let max_settled = hull_max < out.max.value
                || (hull_max == out.max.value
                    && (out.max.x < lo_x || (hull_max == left.max(right) && left != right)));
            if min_settled && max_settled {
                return;
            }
            let u0 = if lo == t0_real {
                0.0
            } else {
                bezier_parameter_at_real(t0, &left_tangent, t1, &right_tangent, lo)
            };
            let u1 = if hi == t1_real {
                1.0
            } else {
                bezier_parameter_at_real(t0, &left_tangent, t1, &right_tangent, hi)
            };
            let ((dt0, dv0), (dt1, dv1)) = span.corrected_handles();
            let ys = [
                left * 0.5,
                left * 0.5 + dv0 * 0.5,
                right * 0.5 + dv1 * 0.5,
                right * 0.5,
            ];
            let x0 = position(t0_real);
            let x1 = position(t1_real);
            let xs = [
                x0,
                (t0_real.diff_f64(window.min) + dt0) * window.px_per_tick,
                (t1_real.diff_f64(window.min) + dt1) * window.px_per_tick,
                x1,
            ];
            for u in cubic_turns(ys)
                .into_iter()
                .flatten()
                .filter(|&u| u0 < u && u < u1)
            {
                let value = cubic_at(ys, u) * 2.0;
                out.include(Sample {
                    x: cubic_at(xs, u).clamp(lo_x, hi_x),
                    value,
                    outgoing: true,
                });
            }
        }
        Interpolation::Easing(_) => {
            let bounds = |a, b| {
                span_value_bounds_subinterval(
                    t0,
                    left,
                    &left_tangent,
                    t1,
                    right,
                    &right_tangent,
                    a,
                    b,
                )
            };
            let start = lo.ratio_in_span(t0, t1);
            let end = hi.ratio_in_span(t0, t1);
            let range = bounds(start, end);
            for (value, minimum) in [(range.min_v, true), (range.max_v, false)] {
                if (minimum && value < out.min.value) || (!minimum && value > out.max.value) {
                    let u = easing_extremum(start, end, value, minimum, bounds);
                    let fraction = if start < end {
                        (u - start) / (end - start)
                    } else {
                        0.0
                    };
                    let x = lo_x + (hi_x - lo_x) * fraction;
                    out.include(Sample {
                        x,
                        value,
                        outgoing: true,
                    });
                }
            }
        }
        Interpolation::Constant | Interpolation::Linear => {}
    }
}

/// Recovers an extremum's parameter from the analytical easing range solver.
fn easing_extremum(
    mut lo: f64,
    mut hi: f64,
    target: f64,
    minimum: bool,
    bounds: impl Fn(f64, f64) -> SpanValueBounds,
) -> f64 {
    for _ in 0..48 {
        let mid = lo.midpoint(hi);
        if includes_extremum(bounds(lo, mid), target, minimum) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    lo.midpoint(hi)
}

/// Closed pixel columns preserve both limits at a discontinuous boundary.
fn envelope(
    doc: &mut TimelineDoc,
    graph: GraphCurve<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    let id = graph.style.track_id;
    let view = graph.input.read_view;
    let window = graph.input.window;
    let rect = graph.rect();
    let first = out.m4_spans.len();
    let times = doc.resolve_curve_track(id, view)?.samples().times();
    let start = window.min.max(times[0].into());
    let end = window.max.min(times[times.len() - 1].into());
    if start >= end {
        return Ok(());
    }
    let mut left = libm::floor(window.x(start)) as usize;
    let mut right = libm::ceil(window.x(end)) as usize;
    let columns = libm::ceil(rect.width) as usize;
    // A nonempty interval can round onto a column boundary from either side.
    if left >= right {
        left = left.saturating_sub(1);
        right = right.saturating_add(1);
    }
    let mut lo = window.x_to_tick_real(left as f64)?;
    for c in left..right.min(columns) {
        let x0 = c as f64;
        let x1 = (x0 + 1.).min(rect.width);
        let hi = window.x_to_tick_real(x1)?;
        if hi < start || lo > end {
            lo = hi;
            continue;
        }
        let samples = doc.resolve_curve_track(id, view)?.samples();
        let bounds =
            if super::graph::span_indices(samples.times(), lo, hi).len() <= 2 * LEAF_SPAN_COUNT {
                samples.span_range_bounds(lo, hi)
            } else {
                doc.query_curve_range_bounds(id, view, lo, hi)?
            };
        lo = hi;
        let Some(bounds) = bounds else {
            continue;
        };
        let top = graph.axis.value_to_y(bounds.max_v).max(rect.top);
        let bottom = graph.axis.value_to_y(bounds.min_v).min(rect.bottom);
        if top > bottom {
            continue;
        }
        let span = super::VisibleM4Span {
            x0: x0 as f32,
            x1: x1 as f32,
            min_y: top as f32,
            max_y: bottom as f32,
        };
        if let Some(last) = out.m4_spans[first..].last_mut()
            && last.x1.to_bits() == span.x0.to_bits()
            && last.min_y.to_bits() == span.min_y.to_bits()
            && last.max_y.to_bits() == span.max_y.to_bits()
        {
            last.x1 = span.x1;
        } else {
            out.m4_spans.push(span);
        }
    }
    Ok(())
}
