use crate::curve::{
    Interpolation, KeyTangent, SpanValueBounds, bezier_parameter_at_real, eval_span_at_real,
    span_value_bounds, span_value_bounds_subinterval,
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
        if self.entries.is_empty() {
            return None;
        }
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
        let floor = time.floor_tick();
        let upper = self.times.partition_point(|&tick| tick <= floor);
        if upper == 0 {
            return self.incoming(0);
        }
        let left = upper - 1;
        if upper == self.times.len() || TickReal::from_tick(self.times[left]) == time {
            return self.values[left];
        }
        self.span(left).value_at(time)
    }

    /// Bounds over authored spans intersecting the closed window `[min, max]`, including
    /// interior extrema and left-limit jumps at either window boundary.
    ///
    /// Matches `CurveEnvelopeTree::query_range` exactly so rendering and hit-testing
    /// agree on dual-valued knots at window edges.
    pub fn span_range_bounds(self, min: TickReal, max: TickReal) -> Option<SpanValueBounds> {
        if min > max || self.times.len() < 2 {
            return None;
        }
        let first = self
            .times
            .partition_point(|&tick| TickReal::from_tick(tick) < min)
            .saturating_sub(1);
        let end = self
            .times
            .partition_point(|&tick| TickReal::from_tick(tick) <= max)
            .min(self.times.len() - 1);
        if first >= end {
            return None;
        }
        let mut bounds = self.span_bounds(first, min, max);
        if end > first + 2 {
            bounds = union(bounds, self.unclipped_range_bounds(first + 1, end - 1));
        }
        if end > first + 1 {
            bounds = union(bounds, self.span_bounds(end - 1, min, max));
        }
        Some(bounds)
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
        if let Some(spans) = self.span_range_bounds(min, max) {
            bounds = union(bounds, spans);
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

    /// Computes exact unclipped bounds across `[start, end)` spans without per-span
    /// parameter clipping, matching `span_bounds(i, times[i], times[i + 1])` bit-for-bit.
    #[inline]
    pub(super) fn unclipped_range_bounds(self, start: usize, end: usize) -> SpanValueBounds {
        let times = self.times;
        let values = self.values;
        let tangents = self.tangents;
        let has_pre = !self.pre_values.entries().is_empty();
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for i in start..end {
            let right = i + 1;
            let v0 = values[i];
            let v1_out = values[right];
            let left_tan = &tangents[i];
            let b = if left_tan.interpolation == Interpolation::Constant {
                bounds_of(v0, v1_out)
            } else {
                let v1_in = if has_pre {
                    self.pre_values.at(right).unwrap_or(v1_out)
                } else {
                    v1_out
                };
                let mut b = span_value_bounds(
                    times[i],
                    v0,
                    left_tan,
                    times[right],
                    v1_in,
                    &tangents[right],
                );
                if has_pre {
                    b.min_v = b.min_v.min(v1_out);
                    b.max_v = b.max_v.max(v1_out);
                }
                b
            };
            min_v = min_v.min(b.min_v);
            max_v = max_v.max(b.max_v);
        }
        SpanValueBounds { min_v, max_v }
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
        eval_span_at_real(
            self.left_tick,
            self.left,
            self.left_tangent,
            self.right_tick,
            self.right,
            self.right_tangent,
            time,
        )
    }

    fn clipped_bounds(&self, min: TickReal, max: TickReal) -> SpanValueBounds {
        match self.left_tangent.interpolation {
            Interpolation::Constant => bounds_of(self.left, self.left),
            Interpolation::CubicBezier => {
                let lo = bezier_parameter_at_real(
                    self.left_tick,
                    self.left_tangent,
                    self.right_tick,
                    self.right_tangent,
                    min,
                );
                let hi = bezier_parameter_at_real(
                    self.left_tick,
                    self.left_tangent,
                    self.right_tick,
                    self.right_tangent,
                    max,
                );
                span_value_bounds_subinterval(
                    self.left_tick,
                    self.left,
                    self.left_tangent,
                    self.right_tick,
                    self.right,
                    self.right_tangent,
                    lo,
                    hi,
                )
            }
            Interpolation::Linear => bounds_of(self.value_at(min), self.value_at(max)),
            Interpolation::Easing(_) => {
                let lo = min
                    .ratio_in_span(self.left_tick, self.right_tick)
                    .clamp(0.0, 1.0);
                let hi = max
                    .ratio_in_span(self.left_tick, self.right_tick)
                    .clamp(0.0, 1.0);
                span_value_bounds_subinterval(
                    self.left_tick,
                    self.left,
                    self.left_tangent,
                    self.right_tick,
                    self.right,
                    self.right_tangent,
                    lo,
                    hi,
                )
            }
        }
    }
}
