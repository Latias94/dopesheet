use crate::error::{CoreError, Result};

/// Canonical integer timestamp or duration in ticks (default Flicks).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tick(pub i64);

impl Tick {
    pub const ZERO: Self = Self(0);
    pub const MIN: Self = Self(i64::MIN);
    pub const MAX: Self = Self(i64::MAX);

    #[inline]
    pub const fn new(raw: i64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn as_i64(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        match self.0.checked_add(rhs.0) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// Exact signed difference `self - other` across the entire timestamp domain.
    #[inline]
    pub const fn diff_i128(self, other: Self) -> i128 {
        self.0 as i128 - other.0 as i128
    }

    #[inline]
    pub const fn abs_diff_u128(self, other: Self) -> u128 {
        self.diff_i128(other).unsigned_abs()
    }

    /// The sign (true for negative) and magnitude of `self - other`.
    #[inline]
    pub const fn diff_signed_u128(self, other: Self) -> (bool, u128) {
        (self.0 < other.0, self.abs_diff_u128(other))
    }

    /// Euclidean quotient and remainder of `self - origin` for a positive period in ticks.
    pub const fn div_rem_euclid(self, origin: Self, period: i128) -> Option<(i128, i128)> {
        if period <= 0 {
            return None;
        }
        let delta = self.diff_i128(origin);
        Some((delta.div_euclid(period), delta.rem_euclid(period)))
    }
}

/// Half-open canonical interval `[start, start + duration)` with a nonnegative duration.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "TickRangeDto")
)]
pub struct TickRange {
    start: Tick,
    duration: Tick,
}

impl TickRange {
    /// Constructs a range with a representable exclusive end.
    #[inline]
    pub const fn try_new(start: Tick, duration: Tick) -> Result<Self> {
        if duration.0 < 0 || start.checked_add(duration).is_none() {
            return Err(CoreError::InvalidTickRange {
                start: start.0,
                duration: duration.0,
            });
        }
        Ok(Self { start, duration })
    }

    #[inline]
    pub const fn start(self) -> Tick {
        self.start
    }

    #[inline]
    pub const fn duration(self) -> Tick {
        self.duration
    }

    #[inline]
    pub const fn end(self) -> Tick {
        Tick(self.start.0 + self.duration.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.duration.0 == 0
    }

    #[inline]
    pub const fn contains(self, tick: Tick) -> bool {
        tick.0 >= self.start.0 && tick.0 < self.end().0
    }

    /// Tests membership at fractional tick precision, excluding the end boundary.
    #[inline]
    pub const fn contains_real(self, tick: TickReal) -> bool {
        self.contains(tick.floor_tick())
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.start.max(other.start) < self.end().min(other.end())
    }

    /// Returns the shared interval when it contains at least one tick.
    pub fn intersection(self, other: Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = self.end().min(other.end());
        (start < end).then(|| Self {
            start,
            duration: Tick(end.0 - start.0),
        })
    }

    /// Merges overlapping or adjacent intervals, treating empty intervals as the empty set.
    /// Returns `None` for a gap or a duration that would exceed `Tick::MAX`.
    pub fn union(self, other: Self) -> Option<Self> {
        if self.is_empty() {
            return Some(other);
        }
        if other.is_empty() {
            return Some(self);
        }
        if self.start.max(other.start) > self.end().min(other.end()) {
            return None;
        }
        let start = self.start.min(other.start);
        let duration = self.end().max(other.end()).checked_sub(start)?;
        Self::try_new(start, duration).ok()
    }

    /// Shifts both endpoints forward by `delta`.
    pub fn checked_add(self, delta: Tick) -> Option<Self> {
        Self::try_new(self.start.checked_add(delta)?, self.duration).ok()
    }

    /// Shifts both endpoints backward by `delta`.
    pub fn checked_sub(self, delta: Tick) -> Option<Self> {
        Self::try_new(self.start.checked_sub(delta)?, self.duration).ok()
    }
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct TickRangeDto {
    start: Tick,
    duration: Tick,
}

#[cfg(feature = "serde")]
impl TryFrom<TickRangeDto> for TickRange {
    type Error = CoreError;

    fn try_from(dto: TickRangeDto) -> Result<Self> {
        Self::try_new(dto.start, dto.duration)
    }
}

/// Signed `Q64.64` fixed-point tick coordinate for viewport, playback, and sub-frame math.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TickReal(pub i128);

impl TickReal {
    pub const ZERO: Self = Self(0);
    pub const FRAC_BITS: u32 = 64;

    const SCALE: f64 = (1_u128 << Self::FRAC_BITS) as f64;
    /// Exact reciprocal `2^-64` (exact IEEE-754 power of two; bit-identical to `/ SCALE`).
    const INV_SCALE: f64 = 1.0 / Self::SCALE;

    #[inline]
    pub const fn from_tick(tick: Tick) -> Self {
        Self((tick.0 as i128) << Self::FRAC_BITS)
    }

    #[inline]
    pub const fn floor_tick(self) -> Tick {
        Tick((self.0 >> Self::FRAC_BITS) as i64)
    }

    /// Rounds toward positive infinity. Returns `None` above `Tick::MAX`.
    pub const fn ceil_tick(self) -> Option<Tick> {
        let floor = self.floor_tick();
        floor.checked_add(Tick((self.0 as u64 != 0) as i64))
    }

    /// Rounds to the nearest tick, with half-tick ties away from zero.
    pub const fn round_tick(self) -> Option<Tick> {
        let fraction = self.0 as u64;
        let half = 1_u64 << 63;
        let increment = fraction > half || (fraction == half && self.0 >= 0);
        self.floor_tick().checked_add(Tick(increment as i64))
    }

    #[inline]
    pub const fn raw_q64_64(self) -> i128 {
        self.0
    }

    /// Converts floating-point ticks, rounding to the nearest `Q64.64` unit (ties away from zero).
    #[inline]
    pub fn try_from_f64(ticks: f64) -> Result<Self> {
        if !ticks.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("TickReal::try_from_f64"));
        }
        let scaled = libm::round(ticks * Self::SCALE);
        let min = i128::MIN as f64;
        if !(min..-min).contains(&scaled) {
            return Err(CoreError::ArithmeticOverflow);
        }
        Ok(Self(scaled as i128))
    }

    /// Lossy conversion to `f64` ticks. Use relative differences for large coordinates.
    #[inline]
    pub fn to_f64(self) -> f64 {
        self.0 as f64 * Self::INV_SCALE
    }

    #[inline]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }

    #[inline]
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }

    /// Multiplies and rounds once to the nearest `Q64.64` unit (ties away from zero).
    pub fn checked_mul_tick_real(self, rhs: Self) -> Option<Self> {
        self.checked_mul_scaled(rhs.0.unsigned_abs(), -64, rhs.0 < 0)
    }

    /// Multiplies by a finite binary64 value, rounding once to `Q64.64` (ties away from zero).
    pub fn checked_mul_f64(self, rhs: f64) -> Option<Self> {
        if !rhs.is_finite() {
            return None;
        }
        let bits = rhs.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = bits & ((1_u64 << 52) - 1);
        let (significand, shift) = if exponent == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1_u64 << 52), exponent - 1075)
        };
        self.checked_mul_scaled(u128::from(significand), shift, bits >> 63 != 0)
    }

    fn checked_mul_scaled(self, significand: u128, shift: i32, rhs_negative: bool) -> Option<Self> {
        if self.0 == 0 || significand == 0 {
            return Some(Self::ZERO);
        }
        let (high, low) = wide_product(self.0.unsigned_abs(), significand);
        let magnitude = scale_product(high, low, shift)?;
        signed_magnitude((self.0 < 0) ^ rhs_negative, magnitude).map(Self)
    }

    /// The sign (true for negative) and exact magnitude of `self - origin` in `Q64.64` units.
    #[inline]
    pub const fn diff_signed_u128(self, origin: Self) -> (bool, u128) {
        (self.0 < origin.0, self.0.abs_diff(origin.0))
    }

    /// Relative difference in ticks, computed before converting to `f64`.
    #[inline]
    pub fn diff_f64(self, origin: Self) -> f64 {
        if ((self.0 | origin.0) as u64) == 0
            && let Some(delta) = self.floor_tick().0.checked_sub(origin.floor_tick().0)
        {
            return delta as f64;
        }
        let (negative, magnitude) = self.diff_signed_u128(origin);
        let ticks = magnitude as f64 * Self::INV_SCALE;
        if negative { -ticks } else { ticks }
    }

    /// Unclamped normalized position in a directed span. An empty span returns zero.
    #[inline]
    pub fn ratio_in_span(self, t0: Tick, t1: Tick) -> f64 {
        let span = t1.diff_i128(t0);
        if span == 0 {
            return 0.0;
        }
        self.diff_f64(Self::from_tick(t0)) / span as f64
    }

    /// Euclidean quotient and remainder of `self - origin` in raw `Q64.64` units.
    /// Returns `None` for a zero period or an unrepresentable signed quotient.
    pub fn div_rem_euclid(self, origin: Self, period: u128) -> Option<(i128, u128)> {
        let (negative, magnitude) = self.diff_signed_u128(origin);
        let quotient = magnitude.checked_div(period)?;
        let remainder = magnitude % period;
        if negative && remainder != 0 {
            Some((signed_magnitude(true, quotient + 1)?, period - remainder))
        } else {
            Some((signed_magnitude(negative, quotient)?, remainder))
        }
    }
}

impl From<Tick> for TickReal {
    #[inline]
    fn from(value: Tick) -> Self {
        Self::from_tick(value)
    }
}

pub(super) fn signed_magnitude(negative: bool, magnitude: u128) -> Option<i128> {
    if negative && magnitude == i128::MIN.unsigned_abs() {
        return Some(i128::MIN);
    }
    let magnitude = i128::try_from(magnitude).ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Full unsigned 256-bit product using four 64-bit limb products and explicit carries.
fn wide_product(a: u128, b: u128) -> (u128, u128) {
    const MASK: u128 = u64::MAX as u128;
    let (a_high, a_low) = (a >> 64, a & MASK);
    let (b_high, b_low) = (b >> 64, b & MASK);
    let low = a_low * b_low;
    let cross_a = a_high * b_low;
    let cross_b = a_low * b_high;
    let middle = (low >> 64) + (cross_a & MASK) + (cross_b & MASK);
    let high = a_high * b_high + (cross_a >> 64) + (cross_b >> 64) + (middle >> 64);
    (high, (middle << 64) | (low & MASK))
}

/// Scales a nonzero wide magnitude by a power of two and rounds to the nearest integer.
fn scale_product(high: u128, low: u128, shift: i32) -> Option<u128> {
    if shift >= 0 {
        let shift = shift as u32;
        return (high == 0 && low <= u128::MAX.checked_shr(shift)?).then(|| low << shift);
    }
    let (whole, round_up) = match shift.unsigned_abs() {
        n @ 1..=127 if high >> n == 0 => ((high << (128 - n)) | (low >> n), (low >> (n - 1)) & 1),
        1..=127 => return None,
        128 => (high, low >> 127),
        n @ 129..=255 => (high >> (n - 128), (high >> (n - 129)) & 1),
        256 => (0, high >> 127),
        _ => (0, 0),
    };
    whole.checked_add(round_up)
}
