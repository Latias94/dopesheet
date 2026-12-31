//! Stateless range controls on a local pixel axis increasing from minimum to maximum.
//! Hosts can reverse the pixel axis for a bottom-up graph. Drag updates always use
//! the original domain and pointer, even when the host reprojects between events.

use crate::{CoreError, Result, TickReal, TimeBounds};

/// Hit-test region along a [`RangeBarGeometry`] track.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RangeBarHit {
    LeftHandle,
    RightHandle,
    Body,
    Before,
    After,
}

/// Pixel-space layout parameters for projecting a [`TimeRangeBar`] or [`ValueRangeBar`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeBarConfig {
    pub track_px: f32,
    pub min_thumb_px: f32,
    pub handle_hit_px: f32,
}

impl RangeBarConfig {
    pub fn validate(self) -> Result<()> {
        if [self.track_px, self.min_thumb_px, self.handle_hit_px]
            .iter()
            .all(|&p| p.is_finite() && p > 0.)
        {
            Ok(())
        } else {
            Err(CoreError::NonFiniteOrOutOfDomain("range bar pixels"))
        }
    }
}

/// Projected pixel intervals for a range-bar thumb and its draggable hit regions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeBarGeometry {
    pub thumb_start_px: f32,
    pub thumb_end_px: f32,
    pub left_hit: (f32, f32),
    pub right_hit: (f32, f32),
    pub body_hit: (f32, f32),
}

impl RangeBarGeometry {
    fn project(start: f64, end: f64, config: RangeBarConfig) -> Result<Self> {
        config.validate()?;
        let track = f64::from(config.track_px);
        let width = ((end - start) * track).clamp(f64::from(config.min_thumb_px).min(track), track);
        let x = (start.midpoint(end) * track - width * 0.5).clamp(0., track - width);
        let left = x as f32;
        let right = (x + width) as f32;
        // Keep the center draggable even when the minimum thumb is very narrow.
        let hit = config.handle_hit_px.min((right - left) * 0.25);
        Ok(Self {
            thumb_start_px: left,
            thumb_end_px: right,
            left_hit: ((left - config.handle_hit_px).max(0.), left + hit),
            right_hit: (
                right - hit,
                (right + config.handle_hit_px).min(config.track_px),
            ),
            body_hit: (left + hit, right - hit),
        })
    }

    pub fn hit_test(&self, px: f32) -> RangeBarHit {
        if px < self.left_hit.0 {
            RangeBarHit::Before
        } else if px <= self.left_hit.1 {
            RangeBarHit::LeftHandle
        } else if px < self.right_hit.0 {
            RangeBarHit::Body
        } else if px <= self.right_hit.1 {
            RangeBarHit::RightHandle
        } else {
            RangeBarHit::After
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PointerDrag {
    start: f32,
    track: f32,
    hit: RangeBarHit,
}

impl PointerDrag {
    fn begin(geom: RangeBarGeometry, config: RangeBarConfig, start: f32) -> Result<Option<Self>> {
        if !start.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("range bar pointer"));
        }
        let hit = geom.hit_test(start);
        if matches!(hit, RangeBarHit::Before | RangeBarHit::After) {
            return Ok(None);
        }
        Ok(Some(Self {
            start,
            track: config.track_px,
            hit,
        }))
    }

    fn delta(self, px: f32) -> Result<f64> {
        if !px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("range bar pointer"));
        }
        let track = f64::from(self.track);
        Ok((f64::from(px) - f64::from(self.start)).clamp(-track, track))
    }
}

// Clamp one moving edge against its anchor, or pan both edges together. If the
// initial window is too narrow, move the anchor only as far as necessary to fit.
fn drag_window<T>(
    hit: RangeBarHit,
    [min, max]: [T; 2],
    [lo, hi]: [T; 2],
    min_span: T,
    moved: impl Fn(T) -> T,
) -> [T; 2]
where
    T: Copy + PartialOrd + core::ops::Add<Output = T> + core::ops::Sub<Output = T>,
{
    let clamp = |value: T, low: T, high: T| {
        if value < low {
            low
        } else if value > high {
            high
        } else {
            value
        }
    };
    match hit {
        RangeBarHit::LeftHandle => {
            let right = clamp(hi, min + min_span, max);
            [clamp(moved(lo), min, right - min_span), right]
        }
        RangeBarHit::RightHandle => {
            let left = clamp(lo, min, max - min_span);
            [left, clamp(moved(hi), left + min_span, max)]
        }
        RangeBarHit::Body => {
            let width = clamp(hi - lo, min_span, max - min);
            let left = clamp(moved(lo), min, max - width);
            [left, clamp(left + width, min, max)]
        }
        _ => unreachable!("validated thumb hit"),
    }
}

/// Round span * pixels / track in unsigned Q64.64 units. The two normalized
/// significands fit in 53 bits. Dividing first keeps both products within u128.
fn scale_span(span: u128, pixels: f64, track: f64) -> u128 {
    if pixels == 0. {
        return 0;
    }
    // All nonzero pixel distances from binary32 inputs are normal in binary64.
    let parts = |v: f64| {
        let bits = v.to_bits();
        let top = 1_u64 << 52;
        (u128::from((bits & (top - 1)) | top), (bits >> 52) as u32)
    };
    let (num, e) = parts(pixels);
    let (mut den, t) = parts(track);
    let mut shift = t - e;
    if num > den {
        den *= 2;
        shift -= 1;
    }
    let rem = (span % den) * num;
    let whole = (span / den) * num + rem / den;
    if shift == 0 {
        return whole + u128::from(rem % den * 2 >= den);
    }
    let half_units = whole.checked_shr(shift - 1).unwrap_or(0);
    (half_units >> 1) + (half_units & 1)
}

/// Captured horizontal range-bar drag state anchored to its initial domain and pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeRangeDrag {
    initial_domain: TimeBounds,
    window: TimeBounds,
    pointer: PointerDrag,
}

/// Stateless horizontal time range-bar projector and Q64.64 drag solver.
#[derive(Debug)]
pub struct TimeRangeBar;

impl TimeRangeDrag {
    pub const fn domain(&self) -> TimeBounds {
        self.initial_domain
    }

    /// Which thumb region initiated this drag (`LeftHandle`, `Body`, or `RightHandle`).
    pub const fn hit(&self) -> RangeBarHit {
        self.pointer.hit
    }
}

impl TimeRangeBar {
    pub fn project(
        domain: TimeBounds,
        window: TimeBounds,
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        if domain.min >= domain.max
            || !window.is_valid()
            || !domain.contains(window.min)
            || !domain.contains(window.max)
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("time range bar bounds"));
        }
        let span = domain.max.0.abs_diff(domain.min.0) as f64;
        let ratio = |t: TickReal| t.0.abs_diff(domain.min.0) as f64 / span;
        RangeBarGeometry::project(ratio(window.min), ratio(window.max), config)
    }

    pub fn hit_test(geom: &RangeBarGeometry, px: f32) -> RangeBarHit {
        geom.hit_test(px)
    }

    /// Starts a thumb or edge-handle drag, returning `Ok(None)` when `pointer_px` falls
    /// in the empty trough (`Before` / `After`). Invalid bounds, config, or non-finite
    /// coordinates return `Err`.
    pub fn begin_drag(
        domain: TimeBounds,
        window: TimeBounds,
        config: RangeBarConfig,
        pointer_px: f32,
    ) -> Result<Option<TimeRangeDrag>> {
        let Some(pointer) =
            PointerDrag::begin(Self::project(domain, window, config)?, config, pointer_px)?
        else {
            return Ok(None);
        };
        Ok(Some(TimeRangeDrag {
            initial_domain: domain,
            window,
            pointer,
        }))
    }

    /// Centers `window` around the track position `pointer_px`, clamped inside `domain`.
    pub fn jump_to(
        domain: TimeBounds,
        window: TimeBounds,
        config: RangeBarConfig,
        pointer_px: f32,
    ) -> Result<TimeBounds> {
        Self::project(domain, window, config)?;
        if !pointer_px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("range bar pointer"));
        }
        let track = f64::from(config.track_px);
        let clamped_px = f64::from(pointer_px).clamp(0.0, track);
        let span = domain.max.0.abs_diff(domain.min.0);
        let width = window.max.0.abs_diff(window.min.0);
        let center = scale_span(span, clamped_px, track);
        let left = center.saturating_sub(width / 2).min(span - width);
        let right = left + width;
        let at = |offset| TickReal(domain.min.0.wrapping_add_unsigned(offset));
        Ok(TimeBounds::new(at(left), at(right)))
    }

    pub fn drag_to(
        drag: &TimeRangeDrag,
        pointer_px: f32,
        min_span: TickReal,
    ) -> Result<TimeBounds> {
        let domain = drag.initial_domain;
        let span = domain.max.0.abs_diff(domain.min.0);
        let lo = drag.window.min.0.abs_diff(domain.min.0);
        let hi = drag.window.max.0.abs_diff(domain.min.0);
        let delta = drag.pointer.delta(pointer_px)?;
        let shift = scale_span(span, delta.abs(), f64::from(drag.pointer.track));
        let moved = |x: u128| {
            if delta < 0. {
                x.saturating_sub(shift)
            } else {
                x.saturating_add(shift).min(span)
            }
        };
        let min = min_span.0 as u128;
        if min_span.0 <= 0 || min > span {
            return Err(CoreError::NonFiniteOrOutOfDomain("minimum time span"));
        }
        let [left, right] = drag_window(drag.pointer.hit, [0, span], [lo, hi], min, moved);
        // Each offset is bounded by the unsigned domain width. The sum is representable.
        let at = |offset| TickReal(domain.min.0.wrapping_add_unsigned(offset));
        Ok(TimeBounds::new(at(left), at(right)))
    }

    pub const fn cancel_drag(drag: &TimeRangeDrag) -> TimeBounds {
        drag.window
    }
}

/// Captured vertical Graph Editor value range-bar drag state anchored to its initial domain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueRangeDrag {
    initial_domain: [f64; 2],
    window: [f64; 2],
    pointer: PointerDrag,
}

/// Stateless vertical Graph Editor value range-bar projector and drag solver.
#[derive(Debug)]
pub struct ValueRangeBar;

impl ValueRangeDrag {
    pub const fn domain(&self) -> [f64; 2] {
        self.initial_domain
    }

    /// Which thumb region initiated this drag (`LeftHandle`, `Body`, or `RightHandle`).
    pub const fn hit(&self) -> RangeBarHit {
        self.pointer.hit
    }
}

impl ValueRangeBar {
    pub fn project(
        domain: [f64; 2],
        window: [f64; 2],
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        let [min, max] = domain;
        let [lo, hi] = window;
        let span = max - min;
        if !span.is_finite() || span <= 0. || !(min <= lo && lo <= hi && hi <= max) {
            return Err(CoreError::NonFiniteOrOutOfDomain("value range bar bounds"));
        }
        RangeBarGeometry::project((lo - min) / span, (hi - min) / span, config)
    }

    pub fn hit_test(geom: &RangeBarGeometry, px: f32) -> RangeBarHit {
        geom.hit_test(px)
    }

    /// Starts a thumb or edge-handle drag, returning `Ok(None)` when `pointer_px` falls
    /// in the empty trough (`Before` / `After`). Invalid bounds, config, or non-finite
    /// coordinates return `Err`.
    pub fn begin_drag(
        domain: [f64; 2],
        window: [f64; 2],
        config: RangeBarConfig,
        pointer_px: f32,
    ) -> Result<Option<ValueRangeDrag>> {
        let Some(pointer) =
            PointerDrag::begin(Self::project(domain, window, config)?, config, pointer_px)?
        else {
            return Ok(None);
        };
        Ok(Some(ValueRangeDrag {
            initial_domain: domain,
            window,
            pointer,
        }))
    }

    /// Centers `window` around the track position `pointer_px`, clamped inside `domain`.
    pub fn jump_to(
        domain: [f64; 2],
        window: [f64; 2],
        config: RangeBarConfig,
        pointer_px: f32,
    ) -> Result<[f64; 2]> {
        Self::project(domain, window, config)?;
        if !pointer_px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("range bar pointer"));
        }
        let [min, max] = domain;
        let [lo, hi] = window;
        let span = max - min;
        let width = hi - lo;
        let track = f64::from(config.track_px);
        let ratio = f64::from(pointer_px).clamp(0.0, track) / track;
        let center = min + span * ratio;
        let max_left = (max - width).max(min);
        let mut left = (center - width * 0.5).clamp(min, max_left);
        let mut right = if left >= max_left {
            max
        } else {
            (left + width).min(max)
        };
        if width > 0.0 && right <= left {
            if right.next_up() <= max {
                right = right.next_up();
            } else {
                left = left.next_down().max(min);
            }
        }
        Ok([left, right])
    }

    pub fn drag_to(drag: &ValueRangeDrag, pointer_px: f32, min_span: f64) -> Result<[f64; 2]> {
        let [min, max] = drag.initial_domain;
        let [lo, hi] = drag.window;
        let span = max - min;
        if !min_span.is_finite() || min_span <= 0. || min_span > span {
            return Err(CoreError::NonFiniteOrOutOfDomain("minimum value span"));
        }
        let delta = drag.pointer.delta(pointer_px)? / f64::from(drag.pointer.track) * span;
        if delta == 0. && hi - lo >= min_span {
            return Ok(drag.window);
        }
        let [mut left, mut right] = drag_window(
            drag.pointer.hit,
            drag.initial_domain,
            drag.window,
            min_span,
            |v| v + delta,
        );
        if right - left < min_span {
            if drag.pointer.hit == RangeBarHit::LeftHandle || right.next_up() > max {
                left = left.next_down().max(min);
            } else {
                right = right.next_up();
            }
        }
        if !(min <= left && left < right && right <= max && right - left >= min_span) {
            return Err(CoreError::NonFiniteOrOutOfDomain("minimum value span"));
        }
        Ok([left, right])
    }

    pub const fn cancel_drag(drag: &ValueRangeDrag) -> [f64; 2] {
        drag.window
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tick;

    const CONFIG: RangeBarConfig = RangeBarConfig {
        track_px: 100.,
        min_thumb_px: 10.,
        handle_hit_px: 3.,
    };
    fn bounds(lo: i64, hi: i64) -> TimeBounds {
        TimeBounds::new(Tick(lo).into(), Tick(hi).into())
    }
    fn tick(n: i64) -> TickReal {
        Tick(n).into()
    }

    #[test]
    fn handles_clamp_against_anchors_and_pan_uses_frozen_domain() {
        let domain = bounds(-50, 50);
        let window = bounds(-30, 10);
        let g = TimeRangeBar::project(domain, window, CONFIG).unwrap();
        for (px, hit) in [
            (0., RangeBarHit::Before),
            (19., RangeBarHit::LeftHandle),
            (40., RangeBarHit::Body),
            (61., RangeBarHit::RightHandle),
            (99., RangeBarHit::After),
        ] {
            assert_eq!(TimeRangeBar::hit_test(&g, px), hit);
        }
        for (start, px, expected) in [
            (20., -500., bounds(-50, 10)),
            (20., 81., bounds(5, 10)),
            (60., -1., bounds(-30, -25)),
            (60., 501., bounds(-30, 50)),
            (40., 0., bounds(-50, -10)),
            (40., 100., bounds(10, 50)),
        ] {
            let drag = TimeRangeBar::begin_drag(domain, window, CONFIG, start)
                .unwrap()
                .unwrap();
            assert_eq!(TimeRangeBar::drag_to(&drag, px, tick(5)).unwrap(), expected);
            assert_eq!(TimeRangeBar::cancel_drag(&drag), window);
        }
        assert!(
            TimeRangeBar::begin_drag(domain, window, CONFIG, 0.)
                .unwrap()
                .is_none()
        );
        assert!(TimeRangeBar::begin_drag(domain, window, CONFIG, f32::NAN).is_err());
        let drag = TimeRangeBar::begin_drag(domain, window, CONFIG, 40.)
            .unwrap()
            .unwrap();
        assert_eq!(drag.hit(), RangeBarHit::Body);
        let first = TimeRangeBar::drag_to(&drag, 50., tick(1)).unwrap();
        TimeRangeBar::project(bounds(-200, 200), first, CONFIG).unwrap();
        assert_eq!(
            TimeRangeBar::drag_to(&drag, 60., tick(1)).unwrap(),
            bounds(-10, 30)
        );
        assert_eq!(
            TimeRangeBar::jump_to(domain, window, CONFIG, 0.).unwrap(),
            bounds(-50, -10)
        );
        assert_eq!(
            TimeRangeBar::jump_to(domain, window, CONFIG, 70.).unwrap(),
            bounds(0, 40)
        );
        assert_eq!(
            TimeRangeBar::jump_to(domain, window, CONFIG, 100.).unwrap(),
            bounds(10, 50)
        );
        assert!(TimeRangeBar::jump_to(domain, window, CONFIG, f32::NAN).is_err());
    }

    #[test]
    fn minimum_pixels_never_replace_the_logical_span() {
        let window = bounds(499, 501);
        let domain = bounds(0, 1000);
        let g = TimeRangeBar::project(domain, window, CONFIG).unwrap();
        assert_eq!(
            (g.thumb_end_px - g.thumb_start_px).to_bits(),
            10f32.to_bits()
        );
        let drag = TimeRangeBar::begin_drag(domain, window, CONFIG, 50.)
            .unwrap()
            .unwrap();
        assert_eq!(
            TimeRangeBar::drag_to(&drag, 51., tick(1)).unwrap(),
            bounds(509, 511)
        );
        let left = TimeRangeBar::begin_drag(domain, window, CONFIG, g.thumb_start_px)
            .unwrap()
            .unwrap();
        assert_eq!(left.hit(), RangeBarHit::LeftHandle);
        assert_eq!(
            TimeRangeBar::drag_to(&left, 60., tick(1)).unwrap(),
            bounds(500, 501)
        );
    }

    #[test]
    fn unsigned_span_keeps_fractional_ticks_and_exact_pixel_ratios() {
        let domain = bounds(i64::MIN, i64::MAX);
        let window = bounds(i64::MIN, i64::MIN + 1);
        let drag = TimeRangeBar::begin_drag(domain, window, CONFIG, 5.)
            .unwrap()
            .unwrap();
        let half = TimeRangeBar::drag_to(&drag, 55., tick(1)).unwrap();
        assert_eq!(
            half,
            TimeBounds::new(TickReal(-(1_i128 << 63)), TickReal(1_i128 << 63))
        );
        let fifth = TimeRangeBar::drag_to(&drag, 25., tick(1)).unwrap();
        assert_eq!(
            fifth.min.0.abs_diff(domain.min.0),
            domain.max.0.abs_diff(domain.min.0) / 5
        );
        assert_eq!(
            TimeRangeBar::drag_to(&drag, 105., tick(1)).unwrap(),
            bounds(i64::MAX - 1, i64::MAX)
        );
        assert_eq!(
            TimeRangeBar::jump_to(domain, window, CONFIG, 100.).unwrap(),
            bounds(i64::MAX - 1, i64::MAX)
        );
        let drag = TimeRangeBar::begin_drag(domain, domain, CONFIG, 100.)
            .unwrap()
            .unwrap();
        assert_eq!(
            TimeRangeBar::drag_to(&drag, 0., TickReal(1)).unwrap().max.0,
            i128::MIN + 1
        );
        let tiny = bounds(i64::MAX - 10, i64::MAX);
        let drag = TimeRangeBar::begin_drag(tiny, tiny, CONFIG, 0.)
            .unwrap()
            .unwrap();
        assert_eq!(
            TimeRangeBar::drag_to(&drag, 5., TickReal(1)).unwrap().min.0,
            tiny.min.0 + (1_i128 << 63)
        );
    }

    #[test]
    fn tiny_value_window_survives_pan_to_large_endpoint() {
        let domain = [0., 1e9];
        let drag = ValueRangeBar::begin_drag(domain, [0., 1e-8], CONFIG, 5.)
            .unwrap()
            .unwrap();
        let [lo, hi] = ValueRangeBar::drag_to(&drag, 105., 1e-8).unwrap();
        assert!(lo < hi && hi - lo >= 1e-8 && hi <= domain[1]);
        let [jlo, jhi] = ValueRangeBar::jump_to(domain, [0., 1e-8], CONFIG, 100.).unwrap();
        assert!(jlo < jhi && jhi <= domain[1]);
    }

    #[test]
    fn value_axis_and_invalid_inputs() {
        let domain = [-10., 10.];
        let window = [-6., 2.];
        let g = ValueRangeBar::project(domain, window, CONFIG).unwrap();
        assert_eq!(ValueRangeBar::hit_test(&g, 40.), RangeBarHit::Body);
        for (start, px, expected) in [
            (20., 70., [1., 2.]),
            (60., -50., [-6., -5.]),
            (40., 140., [2., 10.]),
            (40., -60., [-10., -2.]),
        ] {
            let drag = ValueRangeBar::begin_drag(domain, window, CONFIG, start)
                .unwrap()
                .unwrap();
            assert_eq!(
                ValueRangeBar::drag_to(&drag, px, 1.)
                    .unwrap()
                    .map(f64::to_bits),
                expected.map(f64::to_bits)
            );
            assert_eq!(
                ValueRangeBar::cancel_drag(&drag).map(f64::to_bits),
                window.map(f64::to_bits)
            );
            assert!(ValueRangeBar::drag_to(&drag, px, 0.).is_err());
            assert!(ValueRangeBar::drag_to(&drag, f32::NAN, 1.).is_err());
        }
        assert!(
            ValueRangeBar::begin_drag(domain, window, CONFIG, 0.)
                .unwrap()
                .is_none()
        );
        assert!(ValueRangeBar::begin_drag(domain, window, CONFIG, f32::NAN).is_err());
        assert_eq!(
            ValueRangeBar::jump_to(domain, window, CONFIG, 75.).unwrap(),
            [1., 9.]
        );
        assert_eq!(
            ValueRangeBar::jump_to(domain, window, CONFIG, 100.).unwrap(),
            [2., 10.]
        );
        assert!(ValueRangeBar::jump_to(domain, window, CONFIG, f32::NAN).is_err());
        assert!(ValueRangeBar::project(domain, [0., f64::NAN], CONFIG).is_err());
        assert!(TimeRangeBar::project(bounds(0, 0), bounds(0, 0), CONFIG).is_err());
        for bad in [0., -1., f32::INFINITY, f32::NAN] {
            assert!(
                RangeBarConfig {
                    handle_hit_px: bad,
                    ..CONFIG
                }
                .validate()
                .is_err()
            );
            assert!(
                RangeBarConfig {
                    min_thumb_px: bad,
                    ..CONFIG
                }
                .validate()
                .is_err()
            );
            assert!(
                RangeBarConfig {
                    track_px: bad,
                    ..CONFIG
                }
                .validate()
                .is_err()
            );
        }
    }
}
