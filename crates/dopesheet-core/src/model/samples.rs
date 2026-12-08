use crate::curve::{
    Interpolation, KeyTangent, SpanValueBounds, correct_bezpart_span, eval_span_at_real,
    span_value_bounds,
};
use crate::id::KeyId;
use crate::time::{Tick, TickReal};

/// Sparse incoming values indexed by the stable key IDs of a dense curve view.
#[derive(Clone, Copy, Debug, Default)]
pub struct PreValues<'a> {
    dense_to_key: &'a [KeyId],
    entries: &'a [(KeyId, f64)],
}

impl<'a> PreValues<'a> {
    /// `entries` must be sorted by unique key ID. Use the default for a continuous curve.
    pub const fn new(dense_to_key: &'a [KeyId], entries: &'a [(KeyId, f64)]) -> Self {
        Self {
            dense_to_key,
            entries,
        }
    }

    pub const fn entries(self) -> &'a [(KeyId, f64)] {
        self.entries
    }

    pub fn by_key(self, key: KeyId) -> Option<f64> {
        let index = self
            .entries
            .binary_search_by_key(&key, |&(id, _)| id)
            .ok()?;
        Some(self.entries[index].1)
    }

    fn at(self, index: usize) -> Option<f64> {
        self.by_key(*self.dense_to_key.get(index)?)
    }
}

/// Shared, strictly ordered scalar samples for committed and projected evaluation.
#[derive(Clone, Copy, Debug)]
pub struct CurveSamples<'a> {
    times: &'a [Tick],
    values: &'a [f64],
    pre_values: PreValues<'a>,
    tangents: &'a [KeyTangent],
}

impl<'a> CurveSamples<'a> {
    pub(super) const fn new(
        times: &'a [Tick],
        values: &'a [f64],
        pre_values: PreValues<'a>,
        tangents: &'a [KeyTangent],
    ) -> Self {
        Self {
            times,
            values,
            pre_values,
            tangents,
        }
    }

    pub const fn times(self) -> &'a [Tick] {
        self.times
    }

    pub const fn values(self) -> &'a [f64] {
        self.values
    }

    pub const fn pre_values(self) -> PreValues<'a> {
        self.pre_values
    }

    pub const fn tangents(self) -> &'a [KeyTangent] {
        self.tangents
    }

    pub fn left_out_value(self, index: usize) -> Option<f64> {
        self.values.get(index).copied()
    }

    pub fn exact_value(self, index: usize) -> Option<f64> {
        self.left_out_value(index)
    }

    pub fn right_in_value(self, index: usize) -> Option<f64> {
        self.pre_values
            .at(index)
            .or_else(|| self.exact_value(index))
    }

    /// Samples with held endpoints. Empty tracks use `default_value` and single keys hold their exact value.
    pub fn held_value_at(self, time: TickReal, default_value: f64) -> f64 {
        if self.times.len() <= 1 {
            return self.values.first().copied().unwrap_or(default_value);
        }
        let upper = self
            .times
            .partition_point(|&tick| TickReal::from_tick(tick) <= time);
        if upper == 0 {
            return self.incoming(0);
        }
        let left = upper - 1;
        if upper == self.times.len() || TickReal::from_tick(self.times[left]) == time {
            return self.values[left];
        }
        self.span(left).value_at(time)
    }

    /// Bounds of a held curve over a closed time window, including interior extrema and jumps.
    pub fn held_range_bounds(
        self,
        min: TickReal,
        max: TickReal,
        default_value: f64,
    ) -> Option<SpanValueBounds> {
        if min > max {
            return None;
        }
        let mut bounds = bounds_of(
            self.held_value_at(min, default_value),
            self.held_value_at(max, default_value),
        );
        if min == max {
            return Some(bounds);
        }
        let first = self
            .times
            .partition_point(|&tick| TickReal::from_tick(tick) <= min)
            .saturating_sub(1);
        let end = self
            .times
            .partition_point(|&tick| TickReal::from_tick(tick) < max)
            .min(self.times.len().saturating_sub(1));
        for index in first..end {
            bounds = union(bounds, self.span_bounds(index, min, max));
        }
        Some(bounds)
    }

    pub(super) fn span_bounds(self, index: usize, min: TickReal, max: TickReal) -> SpanValueBounds {
        let span = self.span(index);
        let mut bounds = span.clipped_bounds(min, max);
        if max >= TickReal::from_tick(span.right_tick) {
            bounds = union(
                bounds,
                bounds_of(self.values[index + 1], self.values[index + 1]),
            );
        }
        bounds
    }

    fn incoming(self, index: usize) -> f64 {
        self.pre_values.at(index).unwrap_or(self.values[index])
    }

    fn span(self, index: usize) -> Span<'a> {
        Span {
            left_tick: self.times[index],
            right_tick: self.times[index + 1],
            left: self.values[index],
            right: self.incoming(index + 1),
            left_tangent: &self.tangents[index],
            right_tangent: &self.tangents[index + 1],
        }
    }
}

pub(super) fn bounds_of(a: f64, b: f64) -> SpanValueBounds {
    SpanValueBounds {
        min_v: a.min(b),
        max_v: a.max(b),
    }
}

pub(super) fn union(a: SpanValueBounds, b: SpanValueBounds) -> SpanValueBounds {
    SpanValueBounds {
        min_v: a.min_v.min(b.min_v),
        max_v: a.max_v.max(b.max_v),
    }
}

struct Span<'a> {
    left_tick: Tick,
    right_tick: Tick,
    left: f64,
    right: f64,
    left_tangent: &'a KeyTangent,
    right_tangent: &'a KeyTangent,
}

impl Span<'_> {
    fn value_at(&self, time: TickReal) -> f64 {
        match self.left_tangent.interpolation {
            Interpolation::Constant => self.left,
            Interpolation::Linear => lerp(self.left, self.right, self.ratio(time)),
            Interpolation::CubicBezier => {
                let (x, y) = self.bezier();
                cubic(y, parameter_at(x, self.ratio(time)))
            }
            Interpolation::Easing(_) => eval_span_at_real(
                self.left_tick,
                self.left,
                self.left_tangent,
                self.right_tick,
                self.right,
                self.right_tangent,
                time,
            ),
        }
    }

    fn clipped_bounds(&self, min: TickReal, max: TickReal) -> SpanValueBounds {
        match self.left_tangent.interpolation {
            Interpolation::Constant => bounds_of(self.left, self.left),
            Interpolation::Linear => bounds_of(self.value_at(min), self.value_at(max)),
            Interpolation::CubicBezier => {
                let (x, y) = self.bezier();
                let lo = parameter_at(x, self.ratio(min));
                let hi = parameter_at(x, self.ratio(max));
                let mut bounds = bounds_of(cubic(y, lo), cubic(y, hi));
                for root in extrema(y).into_iter().flatten() {
                    if root > lo && root < hi {
                        let value = cubic(y, root);
                        bounds = union(bounds, bounds_of(value, value));
                    }
                }
                bounds
            }
            Interpolation::Easing(_) => {
                // The public curve API provides whole-span easing bounds.
                span_value_bounds(
                    self.left_tick,
                    self.left,
                    self.left_tangent,
                    self.right_tick,
                    self.right,
                    self.right_tangent,
                )
            }
        }
    }

    fn ratio(&self, time: TickReal) -> f64 {
        let duration = self.right_tick.diff_i128(self.left_tick) as f64;
        (time.diff_f64(TickReal::from_tick(self.left_tick)) / duration).clamp(0.0, 1.0)
    }

    fn bezier(&self) -> ([f64; 4], [f64; 4]) {
        let duration = self.right_tick.diff_i128(self.left_tick) as f64;
        let (out, incoming) = correct_bezpart_span(
            duration,
            (self.left_tangent.out_dt, self.left_tangent.out_dv),
            (self.right_tangent.in_dt, self.right_tangent.in_dv),
        );
        (
            [0.0, out.0 / duration, 1.0 + incoming.0 / duration, 1.0],
            [
                self.left,
                self.left + out.1,
                self.right + incoming.1,
                self.right,
            ],
        )
    }
}

fn lerp(start: f64, end: f64, u: f64) -> f64 {
    if start.to_bits() == end.to_bits() {
        start
    } else {
        start * (1.0 - u) + end * u
    }
}

fn cubic([p0, p1, p2, p3]: [f64; 4], u: f64) -> f64 {
    let ab = lerp(p0, p1, u);
    let bc = lerp(p1, p2, u);
    let cd = lerp(p2, p3, u);
    lerp(lerp(ab, bc, u), lerp(bc, cd, u), u)
}

fn parameter_at(x: [f64; 4], target: f64) -> f64 {
    if target <= 0.0 {
        return 0.0;
    }
    if target >= 1.0 {
        return 1.0;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..42 {
        let mid = f64::midpoint(lo, hi);
        if cubic(x, mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    f64::midpoint(lo, hi)
}

/// Roots of the derivative, with normalization before differencing.
fn extrema(y: [f64; 4]) -> [Option<f64>; 2] {
    let scale = y.iter().map(|value| value.abs()).fold(0.0, f64::max);
    if scale == 0.0 {
        return [None, None];
    }
    let [p0, p1, p2, p3] = y.map(|value| value / scale);
    let (d0, d1, d2) = (p1 - p0, p2 - p1, p3 - p2);
    let a = d0 - 2.0 * d1 + d2;
    let b = 2.0 * (d1 - d0);
    if a == 0.0 {
        return [(b != 0.0).then(|| -d0 / b), None];
    }
    let discriminant = b * b - 4.0 * a * d0;
    if discriminant < 0.0 {
        return [None, None];
    }
    let q = -0.5 * (b + libm::sqrt(discriminant).copysign(b));
    if q == 0.0 {
        [Some(-b / (2.0 * a)), None]
    } else {
        [Some(q / a), Some(d0 / q)]
    }
}
