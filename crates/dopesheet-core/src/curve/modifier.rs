//! Ordered, allocation-free scalar curve time and value modifiers.

use core::{cmp::Ordering, f64::consts::TAU};

use crate::error::{CoreError, Result};
use crate::model::CurveSamples;
use crate::time::{Tick, TickRange, TickReal};

use super::SpanValueBounds;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WaveShape {
    Sine,
    Triangle,
    Square,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WaveBlend {
    Additive,
    Multiplicative,
}

/// A curve modifier's optional range is always measured in the original sample time.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CurveModifier {
    Stepped {
        step_ticks: Tick,
        offset_ticks: Tick,
        range: Option<TickRange>,
    },
    Noise {
        scale_ticks: f64,
        strength: f64,
        phase_ticks: f64,
        seed: u64,
        octaves: u8,
        range: Option<TickRange>,
    },
    Wave {
        shape: WaveShape,
        blend: WaveBlend,
        period_ticks: f64,
        amplitude: f64,
        /// Phase offset in cycles (one unit is a complete period).
        phase: f64,
        offset: f64,
        range: Option<TickRange>,
    },
    Limits {
        min_v: Option<f64>,
        max_v: Option<f64>,
        range: Option<TickRange>,
    },
}

impl CurveModifier {
    pub fn validate(&self) -> Result<()> {
        let valid = match *self {
            Self::Stepped { step_ticks, .. } => step_ticks > Tick::ZERO,
            Self::Noise {
                scale_ticks,
                strength,
                phase_ticks,
                octaves,
                ..
            } => {
                scale_ticks > 0.0
                    && [scale_ticks, strength, phase_ticks]
                        .into_iter()
                        .all(f64::is_finite)
                    && (1..=6).contains(&octaves)
            }
            Self::Wave {
                period_ticks,
                amplitude,
                phase,
                offset,
                ..
            } => {
                period_ticks > 0.0
                    && [period_ticks, amplitude, phase, offset]
                        .into_iter()
                        .all(f64::is_finite)
            }
            Self::Limits { min_v, max_v, .. } => {
                min_v.into_iter().chain(max_v).all(f64::is_finite)
                    && min_v.zip(max_v).is_none_or(|(min, max)| min <= max)
            }
        };
        if !valid {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve modifier"));
        }
        if let Some(range) = self.range() {
            TickRange::try_new(range.start(), range.duration())?;
        }
        Ok(())
    }

    pub const fn range(self) -> Option<TickRange> {
        match self {
            Self::Stepped { range, .. }
            | Self::Noise { range, .. }
            | Self::Wave { range, .. }
            | Self::Limits { range, .. } => range,
        }
    }

    fn active_at(self, time: TickReal) -> bool {
        self.range().is_none_or(|range| range.contains_real(time))
    }
}

pub(crate) fn next_range_boundary(
    modifiers: &[CurveModifier],
    after: TickReal,
    end: TickReal,
) -> Option<TickReal> {
    modifiers
        .iter()
        .filter_map(|modifier| modifier.range())
        .flat_map(|range| [range.start(), range.end()])
        .map(TickReal::from_tick)
        .filter(|&t| after < t && t <= end)
        .min()
}

/// Applies active stepped modifiers in order, retaining original-time range membership.
pub fn eval_modifier_time(modifiers: &[CurveModifier], raw_t: TickReal) -> TickReal {
    map_time(modifiers, raw_t, raw_t)
}

fn map_time(modifiers: &[CurveModifier], active_at: TickReal, mut time: TickReal) -> TickReal {
    for &modifier in modifiers {
        if let CurveModifier::Stepped {
            step_ticks,
            offset_ticks,
            ..
        } = modifier
            && step_ticks > Tick::ZERO
            && modifier.active_at(active_at)
        {
            let step = i128::from(step_ticks.0);
            let offset = i128::from(offset_ticks.0);
            let snapped =
                offset + time.floor_tick().diff_i128(offset_ticks).div_euclid(step) * step;
            time = Tick(snapped.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64).into();
        }
    }
    time
}

/// Applies active value modifiers in order. Overflow saturates to finite channel values.
pub fn eval_modifier_value(modifiers: &[CurveModifier], raw_t: TickReal, base_value: f64) -> f64 {
    if modifiers.is_empty() {
        return base_value;
    }
    let mut value = finite(base_value);
    for &modifier in modifiers {
        if !modifier.active_at(raw_t) {
            continue;
        }
        value = finite(match modifier {
            CurveModifier::Stepped { .. } => value,
            CurveModifier::Noise {
                scale_ticks,
                strength,
                phase_ticks,
                seed,
                octaves,
                ..
            } => value + noise(raw_t, scale_ticks, phase_ticks, seed, octaves) * strength,
            CurveModifier::Wave {
                shape,
                blend,
                period_ticks,
                amplitude,
                phase,
                offset,
                ..
            } => {
                let gain = finite(offset + amplitude * wave(raw_t, period_ticks, phase, shape));
                match blend {
                    WaveBlend::Additive => value + gain,
                    WaveBlend::Multiplicative => value * gain,
                }
            }
            CurveModifier::Limits { min_v, max_v, .. } => limit(value, min_v, max_v),
        });
    }
    value
}

fn limit(value: f64, min_v: Option<f64>, max_v: Option<f64>) -> f64 {
    value
        .max(min_v.unwrap_or(-f64::MAX))
        .min(max_v.unwrap_or(f64::MAX))
}

pub(crate) fn finite(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-f64::MAX, f64::MAX)
    }
}

/// A nonnegative rational remainder in units of `1 / (divisor * 2^shift)`.
/// Terms from the same oscillator share the exact binary period divisor.
#[derive(Clone, Copy, Debug)]
struct PhaseRemainder {
    numerator: u128,
    shift: u32,
}

impl PhaseRemainder {
    fn cmp(self, other: Self) -> Ordering {
        if self.numerator == 0 || other.numerator == 0 {
            return self.numerator.cmp(&other.numerator);
        }
        // Compare bit lengths before aligning denominators. If they match, the
        // aligned operands fit in u128 even for a microscopic phase offset.
        let order = |r: Self| (128 - r.numerator.leading_zeros()) as i32 - r.shift as i32;
        order(self).cmp(&order(other)).then_with(|| {
            if self.shift >= other.shift {
                self.numerator
                    .cmp(&(other.numerator << (self.shift - other.shift)))
            } else {
                (self.numerator << (other.shift - self.shift)).cmp(&other.numerator)
            }
        })
    }

    fn aligned(self, shift: u32) -> Option<u128> {
        if self.numerator == 0 {
            return Some(0);
        }
        let bits = shift - self.shift;
        (bits <= self.numerator.leading_zeros()).then(|| self.numerator << bits)
    }

    // Called for a remainder at least half a period, so its complement fits.
    fn complement(self, divisor: u128) -> Self {
        let denominator = divisor.checked_shl(self.shift).unwrap_or(0);
        Self {
            numerator: denominator.wrapping_sub(self.numerator),
            ..self
        }
    }

    fn value(self, divisor: u128) -> f64 {
        libm::scalbn(self.numerator as f64 / divisor as f64, -(self.shift as i32))
    }

    fn distances(self, divisor: u128) -> (f64, f64) {
        let value = self.value(divisor).min(1.0);
        let half = Self {
            numerator: divisor,
            shift: 1,
        };
        let complement = if self.cmp(half).is_lt() {
            1.0 - value
        } else {
            self.complement(divisor).value(divisor)
        };
        (value, complement)
    }
}

/// The nearest lattice index (modulo 2^64) and a centered signed remainder in
/// [-1/2, 1/2). Centering before conversion preserves sub-tick distances to seams.
#[derive(Clone, Copy, Debug)]
struct Phase {
    cell: u64,
    remainder: PhaseRemainder,
    negative: bool,
}

impl Phase {
    fn sum_is_negative(self, other: Self) -> bool {
        match (self.negative, other.negative) {
            (true, true) => self.remainder.numerator != 0 || other.remainder.numerator != 0,
            (false, false) => false,
            (true, false) => self.remainder.cmp(other.remainder).is_gt(),
            (false, true) => self.remainder.cmp(other.remainder).is_lt(),
        }
    }

    fn floor_cell(self, other: Self) -> u64 {
        self.cell
            .wrapping_add(other.cell)
            .wrapping_sub(u64::from(self.sum_is_negative(other)))
    }

    /// Returns the Euclidean cell and distances to both surrounding lattice points.
    fn distances(self, other: Self, divisor: u128) -> (u64, f64, f64) {
        let negative = self.sum_is_negative(other);
        let cell = self
            .cell
            .wrapping_add(other.cell)
            .wrapping_sub(u64::from(negative));
        let shift = self.remainder.shift.max(other.remainder.shift);
        let aligned = self
            .remainder
            .aligned(shift)
            .zip(other.remainder.aligned(shift));
        let exact = aligned.and_then(|(a, b)| {
            if self.negative == other.negative {
                a.checked_add(b)
            } else {
                Some(a.abs_diff(b))
            }
        });
        let (distance, complement) = if let Some(numerator) = exact {
            PhaseRemainder { numerator, shift }.distances(divisor)
        } else {
            // Very different exponents may exceed the alignment width. Both
            // terms are already local fractions, so floating addition is bounded.
            let a = self.remainder.value(divisor) * if self.negative { -1.0 } else { 1.0 };
            let b = other.remainder.value(divisor) * if other.negative { -1.0 } else { 1.0 };
            let distance = (a + b).abs().min(1.0);
            (distance, 1.0 - distance)
        };
        if negative {
            (cell, complement, distance)
        } else {
            (cell, distance, complement)
        }
    }
}

// Decompose the exact binary64 rational, including subnormal periods. This avoids
// rounding absolute Q64.64 coordinates into a binary64 before finding their phase.
fn binary_parts(value: f64) -> (u128, i32) {
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    let significand = fraction | if exponent == 0 { 0 } else { 1_u64 << 52 };
    (u128::from(significand), exponent.max(1) - 1075)
}

fn period_parts(period: f64) -> Option<(u128, i32)> {
    if !(period.is_finite() && period > 0.0) {
        return None;
    }
    let (significand, exponent) = binary_parts(period);
    let zeros = significand.trailing_zeros();
    Some((significand >> zeros, exponent + zeros as i32))
}

fn reduce_phase(magnitude: u128, shift: i32, negative: bool, divisor: u128) -> Phase {
    let (cell, numerator, right) = if magnitude == 0 {
        (0, 0, 0)
    } else if shift >= 0 {
        // Retain the remainder and low 64 quotient bits, even for microscopic
        // periods whose full quotient would overflow every native integer.
        let modulus = divisor << 64;
        let mut residual = magnitude % modulus;
        let mut remaining = shift as u32;
        while remaining > 0 && residual != 0 {
            let n = remaining.min(modulus.leading_zeros());
            residual = (residual << n) % modulus;
            remaining -= n;
        }
        ((residual / divisor) as u64, residual % divisor, 0)
    } else {
        let right = shift.unsigned_abs();
        if right <= divisor.leading_zeros() {
            let denominator = divisor << right;
            (
                (magnitude / denominator) as u64,
                magnitude % denominator,
                right,
            )
        } else {
            // The denominator exceeds u128, so the whole magnitude is a remainder.
            (0, magnitude, right)
        }
    };
    let mut cell = if negative { cell.wrapping_neg() } else { cell };
    let mut remainder = PhaseRemainder {
        numerator,
        shift: right,
    };
    let half = remainder.cmp(PhaseRemainder {
        numerator: divisor,
        shift: 1,
    });
    let center = half.is_gt() || (half.is_eq() && !negative);
    if center {
        cell = if negative {
            cell.wrapping_sub(1)
        } else {
            cell.wrapping_add(1)
        };
        remainder = remainder.complement(divisor);
    }
    Phase {
        cell,
        remainder,
        negative: negative ^ center,
    }
}

fn wave(time: TickReal, period: f64, phase: f64, shape: WaveShape) -> f64 {
    let Some((divisor, exponent)) = period_parts(period) else {
        return 0.0;
    };
    let (offset, offset_exponent) = binary_parts(phase);
    // Square discontinuities use exact half-cycle ownership, including a single
    // Q64.64 unit before a seam that rounds to the boundary in binary64.
    let double = i32::from(shape == WaveShape::Square);
    let time_phase = reduce_phase(
        time.0.unsigned_abs(),
        -64 - exponent + double,
        time.0 < 0,
        divisor,
    );
    let offset_phase = reduce_phase(
        offset * divisor,
        offset_exponent + double,
        phase.is_sign_negative(),
        divisor,
    );
    if shape == WaveShape::Square {
        return if time_phase.floor_cell(offset_phase) & 1 == 0 {
            1.0
        } else {
            -1.0
        };
    }
    let (_, left, right) = time_phase.distances(offset_phase, divisor);
    let turns = if left <= right { left } else { -right };
    match shape {
        WaveShape::Sine => libm::sin(TAU * turns),
        WaveShape::Triangle => {
            if turns.abs() <= 0.25 {
                4.0 * turns
            } else {
                (2.0 - 4.0 * turns.abs()).copysign(turns)
            }
        }
        WaveShape::Square => unreachable!("handled above"),
    }
}

fn gradient(cell: u64, seed: u64) -> f64 {
    let mut z = cell.wrapping_add(seed).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    if (z ^ (z >> 31)) & 1 == 0 { 1.0 } else { -1.0 }
}

fn noise(time: TickReal, scale: f64, phase_ticks: f64, seed: u64, octaves: u8) -> f64 {
    let Some((divisor, exponent)) = period_parts(scale) else {
        return 0.0;
    };
    let (offset, offset_exponent) = binary_parts(phase_ticks);
    let mut sum = 0.0;
    let mut normalization = 0.0;
    let mut weight = 1.0;
    for octave in 0..i32::from(octaves) {
        let time_phase = reduce_phase(
            time.0.unsigned_abs(),
            -64 - exponent + octave,
            time.0 < 0,
            divisor,
        );
        let offset_phase = reduce_phase(
            offset,
            offset_exponent - exponent + octave,
            phase_ticks.is_sign_negative(),
            divisor,
        );
        let (cell, u, v) = time_phase.distances(offset_phase, divisor);
        let smooth = |x: f64| x * x * (3.0 - 2.0 * x);
        let left = gradient(cell, seed) * u;
        let right = gradient(cell.wrapping_add(1), seed) * -v;
        // Evaluate both smoothstep weights from their local distances to retain
        // precision immediately before and after a lattice boundary.
        let sample = (2.0 * (left * smooth(v) + right * smooth(u))).clamp(-1.0, 1.0);
        sum += weight * sample;
        normalization += weight;
        weight *= 0.5;
    }
    (sum / normalization).clamp(-1.0, 1.0)
}

/// Conservative analytic bounds over a closed time window. The base query receives
/// the stepped time domain, and may use an envelope cache or direct span bounds.
/// For held curves a missing base bound falls back to the held sample bounds.
///
/// Range boundaries divide the window into intervals of constant modifier membership.
/// Each boundary belongs to the following interval in Q64.64 time.
pub fn range_bounds_with_modifiers(
    track_samples: CurveSamples<'_>,
    default_value: f64,
    modifiers: &[CurveModifier],
    min_t: TickReal,
    max_t: TickReal,
    mut base_bounds_fn: impl FnMut(TickReal, TickReal) -> Option<SpanValueBounds>,
) -> Option<SpanValueBounds> {
    if min_t > max_t {
        return None;
    }
    if modifiers.is_empty() {
        return base_bounds_fn(min_t, max_t);
    }
    let mut total: Option<SpanValueBounds> = None;
    let mut lo = min_t;
    loop {
        let boundary = next_range_boundary(modifiers, lo, max_t);
        let hi = boundary.map_or(max_t, |t| TickReal(t.0 - 1));
        let mapped_lo = map_time(modifiers, lo, lo);
        let mapped_hi = map_time(modifiers, lo, hi);
        let mut bounds = base_bounds_fn(mapped_lo, mapped_hi)
            .or_else(|| track_samples.held_range_bounds(mapped_lo, mapped_hi, default_value))?;
        bounds.min_v = finite(bounds.min_v);
        bounds.max_v = finite(bounds.max_v);
        for &modifier in modifiers {
            if modifier.active_at(lo) {
                bounds = transform_bounds(bounds, modifier);
            }
        }
        total = Some(total.map_or(bounds, |prior| SpanValueBounds {
            min_v: prior.min_v.min(bounds.min_v),
            max_v: prior.max_v.max(bounds.max_v),
        }));
        let Some(next) = boundary else { break };
        lo = next;
    }
    total
}

fn transform_bounds(b: SpanValueBounds, modifier: CurveModifier) -> SpanValueBounds {
    let shifted = |lo: f64, hi: f64| SpanValueBounds {
        min_v: finite(b.min_v + lo),
        max_v: finite(b.max_v + hi),
    };
    match modifier {
        CurveModifier::Stepped { .. } => b,
        CurveModifier::Noise { strength, .. } => shifted(-strength.abs(), strength.abs()),
        CurveModifier::Wave {
            blend,
            offset,
            amplitude,
            ..
        } => {
            let lo = finite(offset - amplitude.abs());
            let hi = finite(offset + amplitude.abs());
            match blend {
                WaveBlend::Additive => shifted(lo, hi),
                WaveBlend::Multiplicative => {
                    let products =
                        [b.min_v * lo, b.min_v * hi, b.max_v * lo, b.max_v * hi].map(finite);
                    SpanValueBounds {
                        min_v: products.into_iter().fold(f64::MAX, f64::min),
                        max_v: products.into_iter().fold(-f64::MAX, f64::max),
                    }
                }
            }
        }
        CurveModifier::Limits { min_v, max_v, .. } => SpanValueBounds {
            min_v: limit(b.min_v, min_v, max_v),
            max_v: limit(b.max_v, min_v, max_v),
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::float_cmp)]

    use super::*;

    fn tick_phase(time: TickReal, period: f64) -> (u64, f64) {
        let (divisor, exponent) = period_parts(period).unwrap();
        let zero = reduce_phase(0, 0, false, divisor);
        let (cell, fraction, _) =
            reduce_phase(time.0.unsigned_abs(), -64 - exponent, time.0 < 0, divisor)
                .distances(zero, divisor);
        (cell, fraction)
    }

    #[test]
    fn wide_phase_reduction_matches_fixed_point_oracle_on_both_sides_of_zero() {
        let period = 2.5;
        let period_q = 5_u128 << 63;
        let fraction = 1_i128 << 62;
        for tick in [i64::MIN, -(1_i64 << 60) - 1, (1_i64 << 60) + 1, i64::MAX] {
            for raw in [
                TickReal::from_tick(Tick(tick)),
                TickReal(TickReal::from_tick(Tick(tick)).0 + fraction),
            ] {
                let (lap, rem) = raw.div_rem_euclid(TickReal::ZERO, period_q).unwrap();
                let (cell, fraction) = tick_phase(raw, period);
                assert_eq!(cell, lap as u64);
                assert!((fraction - rem as f64 / period_q as f64).abs() < 1e-15);
                let expected = libm::sin(TAU * rem as f64 / period_q as f64);
                assert!((wave(raw, period, 0.0, WaveShape::Sine) - expected).abs() < 1e-14);
            }
        }
        // A sub-Q64.64 period still has an exact binary denominator.
        let tiny = libm::scalbn(3.0, -100);
        let (cell, fraction) = tick_phase(TickReal(1), tiny);
        assert_eq!(cell, (1_u64 << 36) / 3);
        assert_eq!(fraction, ((1_u64 << 36) % 3) as f64 / 3.0);
    }

    #[test]
    fn wave_shapes_and_normalized_gradient_noise_remain_bounded() {
        for shape in [WaveShape::Sine, WaveShape::Triangle, WaveShape::Square] {
            assert!((wave(TickReal::ZERO, 4.0, 0.25, shape) - 1.0).abs() < 1e-15);
            assert!((wave(TickReal::ZERO, 4.0, 0.75, shape) + 1.0).abs() < 1e-15);
        }
        let mut changed_seed = false;
        for tick in -100..100 {
            let origin = Tick((1_i64 << 60) + tick);
            let time = TickReal(TickReal::from_tick(origin).0 + (1_i128 << 61));
            for octaves in 1..=6 {
                let value = noise(time, 3.25, -0.375, 42, octaves);
                assert!((-1.0..=1.0).contains(&value));
                assert_eq!(value, noise(time, 3.25, -0.375, 42, octaves));
                changed_seed |= value != noise(time, 3.25, -0.375, 43, octaves);
                // Moving the phase in ticks must give the same noise as moving the time.
                let shifted = TickReal(time.0 - (3_i128 << 61));
                assert!((value - noise(shifted, 3.25, 0.0, 42, octaves)).abs() < 1e-13);
                let modifier = CurveModifier::Noise {
                    scale_ticks: 3.25,
                    strength: -19.0,
                    phase_ticks: -0.375,
                    seed: 42,
                    octaves,
                    range: None,
                };
                assert!((-19.0..=19.0).contains(&eval_modifier_value(&[modifier], time, 0.0)));
            }
        }
        assert!(changed_seed);
        assert!(noise(TickReal(i128::MAX), f64::from_bits(1), f64::MAX, 2, 6).is_finite());
    }

    #[test]
    fn square_and_continuous_waves_keep_one_quantum_before_wide_seams() {
        for base in [-(1_i64 << 60), 1_i64 << 60] {
            for (phase, shift) in [(0.0, 0), (0.25, -1), (-0.25, 1), (0.5, -2)] {
                let seam = TickReal::from_tick(Tick(base + shift));
                let before = TickReal(seam.0 - 1);
                let half = TickReal(seam.0 + (2_i128 << 64));
                assert_eq!(wave(before, 4.0, phase, WaveShape::Square), -1.0);
                assert_eq!(wave(seam, 4.0, phase, WaveShape::Square), 1.0);
                assert_eq!(
                    wave(TickReal(half.0 - 1), 4.0, phase, WaveShape::Square),
                    1.0
                );
                assert_eq!(wave(half, 4.0, phase, WaveShape::Square), -1.0);
                assert!(wave(before, 4.0, phase, WaveShape::Sine) < 0.0);
                assert_eq!(
                    wave(before, 4.0, phase, WaveShape::Triangle),
                    -libm::scalbn(1.0, -64)
                );
            }
        }
        // Small offsets must retain their sign even when the period spans more
        // than the whole canonical tick domain.
        assert_eq!(wave(TickReal(-1), f64::MAX, 0.0, WaveShape::Square), -1.0);
        assert_eq!(
            wave(TickReal(1), f64::MAX, -f64::from_bits(1), WaveShape::Square),
            -1.0
        );
    }

    #[test]
    fn modifier_domains_and_overflow_are_explicit() {
        for modifier in [
            CurveModifier::Stepped {
                step_ticks: Tick(-1),
                offset_ticks: Tick::ZERO,
                range: None,
            },
            CurveModifier::Noise {
                scale_ticks: 1.0,
                strength: 2.0,
                phase_ticks: 0.0,
                seed: 0,
                octaves: 7,
                range: None,
            },
            CurveModifier::Noise {
                scale_ticks: f64::INFINITY,
                strength: 1.0,
                phase_ticks: 0.0,
                seed: 0,
                octaves: 1,
                range: None,
            },
            CurveModifier::Wave {
                shape: WaveShape::Square,
                blend: WaveBlend::Additive,
                period_ticks: 0.0,
                amplitude: 1.0,
                phase: 0.0,
                offset: 0.0,
                range: None,
            },
            CurveModifier::Limits {
                min_v: Some(2.0),
                max_v: Some(1.0),
                range: None,
            },
            CurveModifier::Limits {
                min_v: Some(f64::NAN),
                max_v: None,
                range: None,
            },
        ] {
            assert!(modifier.validate().is_err());
        }
        let wave = CurveModifier::Wave {
            shape: WaveShape::Square,
            blend: WaveBlend::Multiplicative,
            period_ticks: 1.0,
            amplitude: f64::MAX,
            phase: 0.0,
            offset: f64::MAX,
            range: None,
        };
        assert_eq!(eval_modifier_value(&[wave], TickReal::ZERO, 2.0), f64::MAX);
        assert_eq!(eval_modifier_value(&[wave], TickReal::ZERO, 0.0), 0.0);
        assert_eq!(
            eval_modifier_value(
                &[
                    wave,
                    CurveModifier::Limits {
                        min_v: None,
                        max_v: Some(1.0),
                        range: None
                    }
                ],
                TickReal::ZERO,
                f64::MAX
            ),
            1.0
        );
    }
}
