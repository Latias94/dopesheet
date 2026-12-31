//! Clips curve primitives while their coordinates are still in local `f64` pixels.

use alloc::vec::Vec;
use core::ops::Range;

use crate::curve::{EasingSpec, cubic_inflections, de_casteljau_split_at_u, eval_easing};
use crate::id::TrackId;

use super::snapshot::finite_pixel;
use super::{
    SegmentEndpointFlags as End, SegmentEndpoints, SegmentOriginFlags as Origin,
    VisibleCurveSegment,
};

pub(super) type Point = [f64; 2];
pub(super) type Cubic = [Point; 4];

#[derive(Clone, Copy)]
pub(super) struct CurveStyle {
    pub track_id: TrackId,
    pub color_token: u32,
    pub endpoints: SegmentEndpoints,
    pub origin: Origin,
}
impl CurveStyle {
    pub fn authored(track_id: TrackId) -> Self {
        Self {
            track_id,
            color_token: track_id.index(),
            endpoints: SegmentEndpoints {
                start: End::AUTHORED_KNOT,
                end: End::AUTHORED_KNOT,
            },
            origin: Origin::default(),
        }
    }
    pub fn trimmed(mut self, left: bool, right: bool) -> Self {
        if left {
            self.endpoints.start = clip(0);
        }
        if right {
            self.endpoints.end = clip(0);
        }
        self
    }
    pub fn exterior(mut self, start_knot: bool, end_knot: bool) -> Self {
        self.origin |= Origin::EXTRAPOLATED;
        self.trimmed(!start_knot, !end_knot)
    }
    pub fn jump(mut self, at: End) -> Self {
        self.origin |= Origin::JUMP_CONNECTOR;
        let edge = at | End::DISCONTINUITY;
        self.endpoints = SegmentEndpoints {
            start: edge,
            end: edge,
        };
        self
    }
}
fn clip(axis: usize) -> End {
    End::CONTINUES
        | if axis == 0 {
            End::CLIPPED_X
        } else {
            End::CLIPPED_Y
        }
}
impl SegmentEndpoints {
    fn reverse(&mut self) {
        core::mem::swap(&mut self.start, &mut self.end);
    }
}

#[derive(Clone, Copy)]
pub(super) struct PixelRect {
    pub width: f64,
    pub top: f64,
    pub bottom: f64,
}

impl PixelRect {
    pub fn contains(self, [x, y]: Point) -> bool {
        (0.0..=self.width).contains(&x) && (self.top..=self.bottom).contains(&y)
    }

    #[allow(clippy::float_cmp)]
    fn clip_line(self, mut points: [Point; 2], ends: &mut SegmentEndpoints) -> Option<[Point; 2]> {
        if !finite(&points) {
            return None;
        }
        for (axis, (low, high)) in [(0.0, self.width), (self.top, self.bottom)]
            .into_iter()
            .enumerate()
        {
            let reversed = points[0][axis] > points[1][axis];
            if reversed {
                points.reverse();
                ends.reverse();
            }
            if points[1][axis] < low || points[0][axis] > high {
                return None;
            }
            if points[0][axis] < low {
                ends.start = clip(axis);
                points[0] = line_at_axis(points, axis, low);
            }
            if points[1][axis] > high {
                ends.end = clip(axis);
                points[1] = line_at_axis(points, axis, high);
            }
            if reversed {
                points.reverse();
                ends.reverse();
            }
        }
        (points[0] != points[1]).then_some(points)
    }
}

fn line_at_axis([a, b]: [Point; 2], axis: usize, edge: f64) -> Point {
    let other = 1 - axis;
    let delta = b[axis] - a[axis];
    let u = if delta.is_finite() {
        (edge - a[axis]) / delta
    } else {
        (edge * 0.5 - a[axis] * 0.5) / (b[axis] * 0.5 - a[axis] * 0.5)
    };
    let mut point = a;
    point[axis] = edge;
    point[other] = mix(a[other], b[other], u);
    point
}

#[allow(clippy::float_cmp)]
fn mix(a: f64, b: f64, u: f64) -> f64 {
    if a == b || u == 0.0 {
        return a;
    }
    if u == 1.0 {
        return b;
    }
    let delta = b - a;
    if !delta.is_finite() {
        (1.0 - u) * a + u * b
    } else if u <= 0.5 {
        a + u * delta
    } else {
        b - (1.0 - u) * delta
    }
}

pub(super) fn pixel(point: Point) -> [f32; 2] {
    point.map(finite_pixel)
}

fn finite(points: &[Point]) -> bool {
    points.iter().flatten().all(|v| v.is_finite())
}

/// The interior turning parameters of one cubic coordinate, sorted and deduplicated.
pub(super) fn cubic_turns([p0, p1, p2, p3]: [f64; 4]) -> [Option<f64>; 2] {
    let mut derivative = [p1 - p0, p2 - p1, p3 - p2];
    if derivative.iter().any(|v| !v.is_finite()) {
        derivative = [
            p1 * 0.5 - p0 * 0.5,
            p2 * 0.5 - p1 * 0.5,
            p3 * 0.5 - p2 * 0.5,
        ];
    }
    let scale = derivative.iter().fold(0.0_f64, |acc, v| acc.max(v.abs()));
    if scale == 0.0 {
        return [None; 2];
    }
    let [d0, d1, d2] = derivative.map(|v| v / scale);
    let quadratic = (d0 - d1) + (d2 - d1);
    let linear = 2.0 * (d1 - d0);
    let constant = d0;
    let roots = if quadratic == 0.0 {
        [-constant / linear, f64::NAN]
    } else {
        let discriminant = libm::fma(linear, linear, -4.0 * quadratic * constant);
        if discriminant < 0.0 {
            return [None; 2];
        }
        let root_product = -0.5 * (linear + libm::copysign(libm::sqrt(discriminant), linear));
        [root_product / quadratic, constant / root_product]
    };
    let [first, second] = if roots[0] > roots[1] {
        [roots[1], roots[0]]
    } else {
        roots
    };
    let interior = |u: f64| (0.0 < u && u < 1.0).then_some(u);
    [
        interior(first),
        interior(second).filter(|&u| u.to_bits() != first.to_bits()),
    ]
}

pub(super) fn cubic_at([p0, p1, p2, p3]: [f64; 4], u: f64) -> f64 {
    let (p01, p12, p23) = (mix(p0, p1, u), mix(p1, p2, u), mix(p2, p3, u));
    mix(mix(p01, p12, u), mix(p12, p23, u), u)
}

pub(super) fn emit_cubic(
    points: Cubic,
    rect: PixelRect,
    mut style: CurveStyle,
    out: &mut Vec<VisibleCurveSegment>,
) {
    if !finite(&points) {
        return;
    }
    let Some(points) = clip_coordinate(points, 0, 0.0, rect.width, &mut style.endpoints) else {
        return;
    };
    let ys = points.map(|p| p[1]);
    if ys.iter().all(|&y| y < rect.top) || ys.iter().all(|&y| y > rect.bottom) {
        return;
    }

    if ys.iter().all(|y| (rect.top..=rect.bottom).contains(y)) {
        emit_inflection_free(points, style, out);
        return;
    }
    let turns = cubic_turns(ys);
    if [ys[0], ys[3]]
        .into_iter()
        .chain(turns.into_iter().flatten().map(|u| cubic_at(ys, u)))
        .all(|y| (rect.top..=rect.bottom).contains(&y))
    {
        emit_inflection_free(points, style, out);
        return;
    }
    for_pieces(
        points,
        turns,
        style,
        End::MONOTONIC_SPLIT,
        |arc, mut style| {
            if let Some(clipped) =
                clip_coordinate(arc, 1, rect.top, rect.bottom, &mut style.endpoints)
            {
                emit_inflection_free(clipped, style, out);
            }
        },
    );
}

fn for_pieces(
    mut rest: Cubic,
    cuts: [Option<f64>; 2],
    mut style: CurveStyle,
    split: End,
    mut visit: impl FnMut(Cubic, CurveStyle),
) {
    let mut start = 0.0;
    for cut in cuts.into_iter().flatten() {
        if cut <= start || cut >= 1.0 {
            continue;
        }
        let (head, tail) = de_casteljau_split_at_u(rest, (cut - start) / (1.0 - start));
        let mut head_style = style;
        head_style.endpoints.end = split | End::CONTINUES;
        style.endpoints.start = head_style.endpoints.end;
        visit(head, head_style);
        rest = tail;
        start = cut;
    }
    visit(rest, style);
}

#[allow(clippy::float_cmp)]
fn emit_inflection_free(points: Cubic, style: CurveStyle, out: &mut Vec<VisibleCurveSegment>) {
    for_pieces(
        points,
        cubic_inflections(points),
        style,
        End::INFLECTION_SPLIT,
        |piece, style| {
            if !finite(&piece) {
                return;
            }
            let [p0, p1, p2, p3] = piece.map(pixel);
            if p0 == p1 && p0 == p2 && p0 == p3 {
                return;
            }
            out.push(VisibleCurveSegment::CubicBezier {
                track_id: style.track_id,
                color_token: style.color_token,
                p0,
                p1,
                p2,
                p3,
                endpoints: style.endpoints,
                origin: style.origin,
            });
        },
    );
}

/// Clips a cubic monotone in the chosen coordinate. Trim the second edge on
/// the first subdivision so even a narrow window has local parameter precision.
fn clip_coordinate(
    mut p: Cubic,
    axis: usize,
    min: f64,
    max: f64,
    ends: &mut SegmentEndpoints,
) -> Option<Cubic> {
    let reversed = p[0][axis] > p[3][axis];
    if reversed {
        p.reverse();
        ends.reverse();
    }
    if p[3][axis] < min || p[0][axis] > max {
        return None;
    }
    if p[0][axis] < min {
        ends.start = clip(axis);
        p = cut_at(p, axis, min, true);
    }
    if p[3][axis] > max {
        ends.end = clip(axis);
        p = cut_at(p, axis, max, false);
    }
    if reversed {
        p.reverse();
        ends.reverse();
    }
    Some(p)
}

/// Finds the cut from the nearest endpoint, with bisection bounded by binary64 precision.
fn cut_at(mut p: Cubic, axis: usize, edge: f64, mut keep_tail: bool) -> Cubic {
    let reversed = edge > cubic_at(p.map(|point| point[axis]), 0.5);
    if reversed {
        p.reverse();
        keep_tail = !keep_tail;
    }
    let values = p.map(|point| point[axis]);
    let ascending = values[0] <= values[3];
    let (mut lo, mut hi) = (0.0_f64, 0.5_f64);
    let u = loop {
        let u = lo.midpoint(hi);
        if u <= lo || u >= hi {
            break u;
        }
        let value = cubic_at(values, u);
        if value < edge && ascending || value > edge && !ascending {
            lo = u;
        } else if value > edge && ascending || value < edge && !ascending {
            hi = u;
        } else {
            break u;
        }
    };
    let (head, tail) = de_casteljau_split_at_u(p, u);
    let mut kept = if keep_tail { tail } else { head };
    kept[if keep_tail { 0 } else { 3 }][axis] = edge;
    if reversed {
        kept.reverse();
    }
    kept
}

pub(super) fn emit_line(
    points: [Point; 2],
    rect: PixelRect,
    mut style: CurveStyle,
    out: &mut Vec<VisibleCurveSegment>,
) {
    if let Some([p0, p1]) = rect.clip_line(points, &mut style.endpoints) {
        out.push(VisibleCurveSegment::Line {
            track_id: style.track_id,
            color_token: style.color_token,
            p0: pixel(p0),
            p1: pixel(p1),
            endpoints: style.endpoints,
            origin: style.origin,
        });
    }
}

pub(super) fn emit_step(
    p0: Point,
    p2: Point,
    rect: PixelRect,
    mut style: CurveStyle,
    out: &mut Vec<VisibleCurveSegment>,
) {
    let corner = [p2[0], p0[1]];
    let mut hold = style.endpoints;
    let mut jump = style.endpoints;
    if p0[1].to_bits() != p2[1].to_bits() {
        hold.end |= End::DISCONTINUITY;
        jump.start = hold.end;
        jump.end = hold.end;
    }
    let a = rect.clip_line([p0, corner], &mut hold);
    let b = rect.clip_line([corner, p2], &mut jump);
    style.endpoints.start = if a.is_some() { hold.start } else { jump.start };
    style.endpoints.end = if b.is_some() { jump.end } else { hold.end };
    let [p0, p1, p2] = match (a, b) {
        (Some([a, b]), Some([_, c])) => [a, b, c],
        (Some([a, b]), None) => [a, b, b],
        (None, Some([b, c])) => [b, b, c],
        (None, None) => return,
    }
    .map(pixel);
    out.push(VisibleCurveSegment::Step {
        track_id: style.track_id,
        color_token: style.color_token,
        p0,
        p1,
        p2,
        endpoints: style.endpoints,
        origin: style.origin,
    });
}

/// Writes consecutive clipped edges into flat, independent paths.
pub(super) struct PolylineWriter<'a> {
    points: &'a mut Vec<[f32; 2]>,
    start: usize,
    rect: PixelRect,
    edges: SegmentEndpoints,
    current: SegmentEndpoints,
}

impl<'a> PolylineWriter<'a> {
    pub fn new(points: &'a mut Vec<[f32; 2]>, rect: PixelRect, edges: SegmentEndpoints) -> Self {
        Self {
            start: points.len(),
            edges,
            current: edges,
            points,
            rect,
        }
    }

    #[allow(clippy::float_cmp)]
    pub fn line(&mut self, a: Point, b: Point) -> Option<(Range<usize>, SegmentEndpoints)> {
        if a == b && self.rect.contains(a) {
            return None;
        }
        let mut edges = SegmentEndpoints {
            start: self.edges.start,
            end: End::CONTINUES,
        };
        self.edges.start = End::CONTINUES;
        let Some(line) = self.rect.clip_line([a, b], &mut edges) else {
            // A crossing exactly at a vertex clips to a point. Carry the
            // boundary flag onto the adjacent non-degenerate edge.
            if self.rect.contains(a) && edges.end.is_clipped() {
                self.current.end = edges.end;
            }
            if self.rect.contains(b) && edges.start.is_clipped() {
                self.edges.start = edges.start;
            }
            return self.flush();
        };
        let [a, b] = line.map(pixel);
        let completed = if self.points[self.start..].last() == Some(&a) {
            None
        } else {
            let completed = self.flush();
            self.current.start = edges.start;
            self.points.push(a);
            completed
        };
        self.current.end = edges.end;
        self.points.push(b);
        completed
    }

    pub fn finish(&mut self) -> Option<(Range<usize>, SegmentEndpoints)> {
        if self.current.end == End::CONTINUES {
            self.current.end = self.edges.end;
        }
        self.flush()
    }

    fn flush(&mut self) -> Option<(Range<usize>, SegmentEndpoints)> {
        let end = self.points.len();
        let range = self.start..end;
        self.start = end;
        (!range.is_empty()).then_some((range, self.current))
    }
}

/// Seeds oscillating easing families before subdividing against a pixel error target.
pub(super) fn easing_polyline(
    spec: EasingSpec,
    interval: [f64; 2],
    point_at: impl Fn(f64, f64) -> Point,
    mut line: impl FnMut(Point, Point),
) {
    let [start, end] = interval;
    if end <= start {
        return;
    }
    let steps = (libm::ceil((end - start) * 16.0) as u32).max(1);
    let at = |u| point_at(u, eval_easing(spec, u));
    let mut a = (start, at(start));
    for i in 1..=steps {
        let u = mix(start, end, f64::from(i) / f64::from(steps));
        let b = (u, at(u));
        subdivide_easing(a, b, &at, &mut line, 6);
        a = b;
    }
}

fn subdivide_easing(
    (u0, a): (f64, Point),
    (u1, b): (f64, Point),
    at: &impl Fn(f64) -> Point,
    line: &mut impl FnMut(Point, Point),
    depth: u8,
) {
    if depth == 0 {
        line(a, b);
        return;
    }
    let mid = u0.midpoint(u1);
    let m = at(mid);
    let curved = (m[1] - a[1].midpoint(b[1])).abs() > 0.25
        || [0.25, 0.75]
            .into_iter()
            .any(|s| (at(mix(u0, u1, s))[1] - mix(a[1], b[1], s)).abs() > 0.25);
    if curved {
        subdivide_easing((u0, a), (mid, m), at, line, depth - 1);
        subdivide_easing((mid, m), (u1, b), at, line, depth - 1);
    } else {
        line(a, b);
    }
}
