//! Vertical graph coordinates and allocation-free numeric grid ticks.
use super::{TimelineViewSnapshot, Viewport2D, YAxisMode, snapshot::finite_pixel};
use crate::{CoreError, Result, TrackId};
use alloc::vec::Vec;

/// Linear graph transform with the largest value at the top of the pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueAxis {
    top_px: f64,
    bottom_px: f64,
    min_value: f64,
    max_value: f64,
}

impl ValueAxis {
    pub fn new(top_px: f32, bottom_px: f32, min_value: f64, max_value: f64) -> Result<Self> {
        if !top_px.is_finite()
            || !bottom_px.is_finite()
            || bottom_px <= top_px
            || !min_value.is_finite()
            || !max_value.is_finite()
            || min_value > max_value
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("ValueAxis"));
        }
        Ok(Self {
            top_px: top_px.into(),
            bottom_px: bottom_px.into(),
            min_value,
            max_value,
        })
    }

    pub fn from_viewport(viewport: &Viewport2D) -> Result<Self> {
        let (top, bottom) = viewport
            .pane_y_ranges()
            .graph
            .ok_or(CoreError::NonFiniteOrOutOfDomain("graph pane"))?;
        Self::new(top, bottom, viewport.value_min, viewport.value_max)
    }

    pub fn from_snapshot(viewport: &Viewport2D, snapshot: &TimelineViewSnapshot) -> Result<Self> {
        let info = &snapshot.y_axis_info;
        let (top, bottom) = viewport
            .pane_y_ranges()
            .graph
            .ok_or(CoreError::NonFiniteOrOutOfDomain("graph pane"))?;
        Self::new(top, bottom, info.min_label, info.max_label)
    }

    pub(super) fn with_range(self, [min_value, max_value]: [f64; 2]) -> Self {
        Self {
            min_value,
            max_value,
            ..self
        }
    }

    pub const fn top_px(self) -> f64 {
        self.top_px
    }
    pub const fn bottom_px(self) -> f64 {
        self.bottom_px
    }
    pub fn height_px(self) -> f64 {
        self.bottom_px - self.top_px
    }
    pub const fn min_value(self) -> f64 {
        self.min_value
    }
    pub const fn max_value(self) -> f64 {
        self.max_value
    }
    pub fn contains_y(self, y_px: f64) -> bool {
        (self.top_px..=self.bottom_px).contains(&y_px)
    }

    fn fraction_from_top(self, value: f64, offset: f64) -> f64 {
        // TwoSum keeps the residuals of both subtractions when a large
        // base value cancels either the axis maximum or the handle offset.
        fn two_sum(a: f64, b: f64) -> (f64, f64) {
            let sum = a + b;
            let z = sum - a;
            (sum, (a - (sum - z)) + (b - z))
        }
        fn difference(a: f64, b: f64, c: f64) -> f64 {
            let (ab, low) = two_sum(a, -b);
            let (result, tail) = two_sum(ab, -c);
            result + (low + tail)
        }
        let (min, max) = (self.min_value, self.max_value);
        if min >= max {
            return 0.5;
        }
        let delta = difference(max, value, offset);
        let span = max - min;
        if delta.is_finite() && span.is_finite() {
            delta / span
        } else {
            difference(max * 0.25, value * 0.25, offset * 0.25) / (max * 0.25 - min * 0.25)
        }
    }

    pub fn value_to_y(self, value: f64) -> f64 {
        self.value_to_y_offset(value, 0.0)
    }
    pub fn value_to_y_f32(self, value: f64) -> f32 {
        finite_pixel(self.value_to_y(value))
    }
    /// Project a relative handle without rounding its offset into the base value.
    pub fn value_to_y_offset(self, value: f64, offset: f64) -> f64 {
        if self.min_value >= self.max_value {
            return self.top_px.midpoint(self.bottom_px);
        }
        (self.top_px + self.fraction_from_top(value, offset) * self.height_px())
            .clamp(-f64::MAX, f64::MAX)
    }
    pub fn y_to_value(self, y_px: f64) -> f64 {
        let t = (y_px - self.top_px) / self.height_px();
        let (min, max) = (self.min_value, self.max_value);
        let span = max - min;
        if !span.is_finite() {
            (1.0 - t) * max + t * min
        } else if t <= 0.5 {
            max - t * span
        } else {
            min + (1.0 - t) * span
        }
    }
    pub fn delta_value(self, dy_px: f64) -> f64 {
        let fraction = -dy_px / self.height_px();
        let span = self.max_value - self.min_value;
        if span.is_finite() {
            fraction * span
        } else {
            fraction * self.max_value - fraction * self.min_value
        }
    }
    pub fn zero_y_px(self) -> Option<f64> {
        (self.min_value < 0.0 && self.max_value > 0.0).then(|| self.value_to_y(0.0))
    }
    pub fn ticks_iter(self, target_spacing_px: f32) -> ValueTickIter {
        ValueTickSolver.ticks_iter(self, target_spacing_px)
    }
    pub fn solve_ticks(self, target_spacing_px: f32, out: &mut Vec<ValueTick>) {
        ValueTickSolver.solve(self, target_spacing_px, out);
    }
}

/// A raw track transform. Normalization over the full displayed [-1, 1]
/// cancels algebraically, so the same raw transform projects graph primitives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackValueAxis {
    axis: ValueAxis,
    normalized_range: Option<[f64; 2]>,
}
impl TrackValueAxis {
    pub fn from_snapshot(
        viewport: &Viewport2D,
        snapshot: &TimelineViewSnapshot,
        track: TrackId,
    ) -> Result<Self> {
        let axis = snapshot.value_axis(viewport)?;
        let info = &snapshot.y_axis_info;
        let normalized_range = if info.effective_mode == YAxisMode::Normalized {
            let r = info
                .normalization_ranges
                .get(
                    snapshot
                        .curve_by_slot
                        .get(track.index() as usize)
                        .copied()
                        .unwrap_or(usize::MAX),
                )
                .filter(|r| r.track_id == track)
                .ok_or(CoreError::InvalidHandle("normalized track"))?;
            Some([r.min, r.max])
        } else {
            None
        };
        Ok(Self {
            axis,
            normalized_range,
        })
    }
    fn raw(self) -> ValueAxis {
        self.normalized_range
            .map_or(self.axis, |r| self.axis.with_range(r))
    }
    pub fn value_to_y(self, raw_value: f64) -> f64 {
        self.raw().value_to_y(raw_value)
    }
    pub fn y_to_value(self, y_px: f64) -> f64 {
        self.raw().y_to_value(y_px)
    }
    pub fn delta_value(self, dy_px: f64) -> f64 {
        self.raw().delta_value(dy_px)
    }
}
impl TimelineViewSnapshot {
    pub fn value_axis(&self, viewport: &Viewport2D) -> Result<ValueAxis> {
        ValueAxis::from_snapshot(viewport, self)
    }
    pub fn track_value_axis(
        &self,
        viewport: &Viewport2D,
        track: TrackId,
    ) -> Result<TrackValueAxis> {
        TrackValueAxis::from_snapshot(viewport, self, track)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueTick {
    pub value: f64,
    pub y_px: f32,
    /// Fraction of the value interval, increasing from the minimum to the maximum.
    pub fraction: f64,
    pub is_zero: bool,
}

/// A decimal 1-2-5 grid. Invalid spacing produces no ticks. Extremely dense
/// requests are capped at 4096 intervals to bound work on untrusted viewports.
#[derive(Clone, Copy, Debug, Default)]
pub struct ValueTickSolver;

#[derive(Clone, Debug)]
pub struct ValueTickIter {
    axis: ValueAxis,
    next: Option<f64>,
    multiple: f64,
    step: f64,
    remaining: usize,
}
impl ValueTickSolver {
    pub fn solve(self, axis: ValueAxis, target_spacing_px: f32, out: &mut Vec<ValueTick>) {
        out.clear();
        out.extend(self.ticks_iter(axis, target_spacing_px));
    }
    pub fn ticks_iter(self, axis: ValueAxis, target_spacing_px: f32) -> ValueTickIter {
        let mut iter = ValueTickIter {
            axis,
            next: None,
            multiple: 0.0,
            step: 0.0,
            remaining: 4097,
        };
        if !target_spacing_px.is_finite() || target_spacing_px <= 0.0 {
            return iter;
        }
        let (min, max) = (axis.min_value, axis.max_value);
        iter.next = Some(min.midpoint(max));
        if min >= max {
            return iter;
        }
        let count = (axis.height_px() / f64::from(target_spacing_px)).clamp(1.0, 4096.0);
        let magnitude = min.abs().max(max.abs());
        let ulp = if magnitude.next_up().is_infinite() {
            magnitude - magnitude.next_down()
        } else {
            magnitude.next_up() - magnitude
        };
        let raw = axis
            .delta_value(-axis.height_px() / count)
            .clamp(ulp, f64::MAX);
        let base = libm::pow(10.0, libm::floor(libm::log10(raw))).max(f64::from_bits(1));
        let step = [1.0, 2.0, 5.0, 10.0]
            .into_iter()
            .map(|k| k * base)
            .find(|&s| s >= raw)
            .unwrap_or(raw);
        if !step.is_finite() {
            if min <= 0.0 && max >= 0.0 {
                iter.next = Some(0.0);
            }
            return iter;
        }
        let mut multiple = libm::ceil(min / step);
        if multiple * step < min {
            multiple += 1.0;
        }
        let first = multiple * step;
        if (min..=max).contains(&first) {
            iter.next = Some(first);
            iter.multiple = multiple;
            iter.step = step;
        }
        iter
    }
}
impl Iterator for ValueTickIter {
    type Item = ValueTick;
    fn next(&mut self) -> Option<ValueTick> {
        let value = self.next.take()? + 0.0;
        self.remaining -= 1;
        self.multiple += 1.0;
        let next = self.multiple * self.step;
        // At large offsets adjacent grid multiples can round to the same float.
        if self.remaining > 0 && self.step > 0.0 && next > value && next <= self.axis.max_value {
            self.next = Some(next);
        }
        Some(ValueTick {
            value,
            y_px: self.axis.value_to_y_f32(value),
            fraction: 1.0 - self.axis.fraction_from_top(value, 0.0),
            is_zero: value == 0.0,
        })
    }
}
