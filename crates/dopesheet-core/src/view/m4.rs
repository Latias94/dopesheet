//! Octave-locked M4 downsampling for dense scalar curves.

use core::ops::Range;

use crate::curve::{
    Interpolation, SpanValueBounds, bezier_parameter_at_real, eval_span_at_real,
    span_value_bounds_subinterval,
};
use crate::error::Result;
use crate::model::{TimelineDoc, envelope::LEAF_SPAN_COUNT, preview::ReadView};
use crate::time::{Tick, TickReal};

use super::bezier_clip::{PolylineWriter, cubic_at, cubic_turns};
use super::graph::{CurveSpan, GraphCurve, span_indices};
use super::snapshot::TimeWindow;
use super::{TimelineViewSnapshot, VisibleM4Strip};

/// Above this visible span density, draw M4 strips instead of individual segments.
pub const DENSE_SPANS_PER_PX: f64 = 2.0;

pub(super) fn bin_ticks(px_per_tick: f64) -> i128 {
    let exponent = libm::floor(libm::log2(0.5 / px_per_tick)).clamp(0.0, 62.0) as u32;
    1_i128 << exponent
}

pub(super) fn project(
    doc: &mut TimelineDoc,
    graph: GraphCurve<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    let id = graph.style.track_id;
    let view = graph.input.read_view;
    let window = graph.input.window;
    let (start, end) = {
        let curve = doc.resolve_curve_track(id, view)?;
        let times = curve.samples().times();
        (
            window.min.max(times[0].into()),
            window.max.min(times[times.len() - 1].into()),
        )
    };
    let size = bin_ticks(window.px_per_tick);
    let mut edge = (i128::from(start.floor_tick().0).div_euclid(size) + 1) * size;
    let mut lo = start;
    let mut writer = PolylineWriter::new(&mut out.m4_points, graph.axis.rect);
    let mut emit = |range: Range<usize>| {
        out.m4_strips.push(VisibleM4Strip {
            track_id: id,
            color_token: graph.style.color_token,
            point_start: range.start,
            point_len: range.len(),
        });
    };
    while lo < end {
        let hi = i64::try_from(edge).map_or(end, |edge| end.min(TickReal::from_tick(Tick(edge))));
        let points = bin_points(doc, id, view, window, lo, hi)?;
        for pair in points.windows(2) {
            let [a, b] = [pair[0], pair[1]].map(|p| [p.x, graph.axis.y(p.value)]);
            if let Some(range) = writer.line(a, b) {
                emit(range);
            }
        }
        lo = hi;
        edge += size;
    }
    if let Some(range) = writer.finish() {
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

fn bin_points(
    doc: &mut TimelineDoc,
    id: crate::id::TrackId,
    view: ReadView,
    window: TimeWindow,
    lo: TickReal,
    hi: TickReal,
) -> Result<[Sample; 4]> {
    let curve = doc.resolve_curve_track(id, view)?;
    let samples = curve.samples();
    let first = Sample {
        x: window.x(lo),
        value: samples.held_value_at(lo, curve.default_value()),
        outgoing: true,
    };
    let last = Sample {
        x: window.x(hi),
        value: samples.held_value_at(hi, curve.default_value()),
        outgoing: true,
    };
    let mut extrema = Extrema {
        min: first,
        max: first,
    };
    extrema.include(last);
    let mut spans = span_indices(samples.times(), lo, hi);
    let starts_at_knot = TickReal::from_tick(samples.times()[spans.start + 1]) == lo;
    if starts_at_knot {
        spans.start += 1;
    }
    let query_start = if starts_at_knot {
        TickReal(lo.0 + 1)
    } else {
        lo
    };
    if spans.len() <= 2 * LEAF_SPAN_COUNT {
        for i in spans {
            span_extrema(CurveSpan::new(samples, i), window, lo, hi, &mut extrema);
        }
    } else if let Some(bounds) = doc.query_curve_range_bounds(id, view, query_start, hi)? {
        let mut find = |extremum, minimum| -> Result<Sample> {
            let i = extremum_span(doc, id, view, spans.clone(), query_start, extremum, minimum)?;
            let samples = doc.resolve_curve_track(id, view)?.samples();
            let mut local = Extrema {
                min: last,
                max: last,
            };
            span_extrema(CurveSpan::new(samples, i), window, lo, hi, &mut local);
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

fn span_extrema(
    span: CurveSpan,
    window: TimeWindow,
    min: TickReal,
    max: TickReal,
    out: &mut Extrema,
) {
    let [t0, t1] = span.times;
    let [left, right] = span.values;
    let [left_tangent, right_tangent] = span.tangents;
    let lo = min.max(t0.into());
    let hi = max.min(t1.into());
    let position = |time| window.x(time);
    let evaluate = |time| {
        if left_tangent.interpolation == Interpolation::Constant {
            left
        } else {
            eval_span_at_real(t0, left, &left_tangent, t1, right, &right_tangent, time)
        }
    };
    out.include(Sample {
        x: position(lo),
        value: evaluate(lo),
        outgoing: lo < t1.into(),
    });
    out.include(Sample {
        x: position(hi),
        value: evaluate(hi),
        outgoing: hi < t1.into(),
    });
    if hi == t1.into() {
        out.include(Sample {
            x: position(hi),
            value: span.exact_right,
            outgoing: true,
        });
    }
    if lo >= hi {
        return;
    }
    let bounds = |a, b| {
        span_value_bounds_subinterval(t0, left, &left_tangent, t1, right, &right_tangent, a, b)
    };
    let x0 = position(t0.into());
    let x1 = position(t1.into());
    match left_tangent.interpolation {
        Interpolation::CubicBezier => {
            let u0 = bezier_parameter_at_real(t0, &left_tangent, t1, &right_tangent, lo);
            let u1 = bezier_parameter_at_real(t0, &left_tangent, t1, &right_tangent, hi);
            let ((dt0, dv0), (dt1, dv1)) = span.corrected_handles();
            let ys = [
                left * 0.5,
                left * 0.5 + dv0 * 0.5,
                right * 0.5 + dv1 * 0.5,
                right * 0.5,
            ];
            let xs = [
                x0,
                (TickReal::from_tick(t0).diff_f64(window.min) + dt0) * window.px_per_tick,
                (TickReal::from_tick(t1).diff_f64(window.min) + dt1) * window.px_per_tick,
                x1,
            ];
            for u in cubic_turns(ys)
                .into_iter()
                .flatten()
                .filter(|&u| u0 < u && u < u1)
            {
                out.include(Sample {
                    x: cubic_at(xs, u).clamp(position(lo), position(hi)),
                    value: bounds(u, u).min_v,
                    outgoing: true,
                });
            }
        }
        Interpolation::Easing(_) => {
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
                    let x = position(lo) + (position(hi) - position(lo)) * fraction;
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
