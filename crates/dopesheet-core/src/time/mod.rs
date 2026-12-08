//! Integer Flicks (`Tick`), limb-safe `TickReal` (`Q64.64`), rational `FrameRate`,
//! segmented variable `TempoMap`, `TimeSigMap`, and adaptive `RulerSolver` (ADR-0001).

use alloc::vec;
use alloc::vec::Vec;

use crate::error::{CoreError, Result};

/// Default canonical ticks per second: Facebook/Oculus Flicks (`2^9 * 3^2 * 5^5 * 7^2`).
///
/// Exactly divides `24/25/30/48/50/60/90/100/120/144/240 Hz`, audio `44.1k/48k/96k/192k Hz`,
/// and NTSC fractional rates (`24000/1001`, `30000/1001`, `60000/1001`).
pub const FLICKS_PER_SECOND: i64 = 705_600_000;

/// Minimum validated BPM for [`TempoMap`] points.
pub const MIN_BPM: f64 = 0.01;
/// Maximum validated BPM for [`TempoMap`] points.
pub const MAX_BPM: f64 = 100_000.0;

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
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Exact signed wide difference `self - other` in `i128` (never overflows `i64`).
    #[inline]
    pub const fn diff_i128(self, other: Self) -> i128 {
        (self.0 as i128) - (other.0 as i128)
    }
}

/// Half-open canonical time interval `[start, start + duration)` with `duration >= 0`
/// and validated `i64` exclusive end (ADR-0001).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TickRange {
    start: Tick,
    duration: Tick,
}

impl TickRange {
    /// Constructs a validated half-open range `[start, start + duration)`.
    #[inline]
    pub const fn try_new(start: Tick, duration: Tick) -> Result<Self> {
        if duration.0 < 0 {
            return Err(CoreError::InvalidTickRange {
                start: start.0,
                duration: duration.0,
            });
        }
        if start.0.checked_add(duration.0).is_none() {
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
}

/// Limb-safe signed `Q64.64` fixed-point tick coordinate for smooth viewport zoom,
/// playback, and sub-frame Time Warp evaluation (ADR-0001).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TickReal(pub i128);

impl TickReal {
    pub const ZERO: Self = Self(0);
    pub const FRAC_BITS: u32 = 64;

    #[inline]
    pub const fn from_tick(tick: Tick) -> Self {
        Self((tick.0 as i128) << 64)
    }

    #[inline]
    pub const fn floor_tick(self) -> Tick {
        Tick((self.0 >> 64) as i64)
    }

    #[inline]
    pub const fn raw_q64_64(self) -> i128 {
        self.0
    }

    /// Converts a floating-point tick offset to `TickReal` (fallible on NaN/Inf/out-of-range).
    #[inline]
    pub fn try_from_f64(ticks: f64) -> Result<Self> {
        if !ticks.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("TickReal::try_from_f64"));
        }
        let scale = 18_446_744_073_709_551_616.0_f64; // 2^64
        let scaled = ticks * scale;
        if !scaled.is_finite() || scaled < (i128::MIN as f64) || scaled >= (i128::MAX as f64) {
            return Err(CoreError::ArithmeticOverflow);
        }
        Ok(Self(libm::round(scaled) as i128))
    }

    /// Lossy conversion to `f64` ticks (prefer relative differences for large timestamps).
    #[inline]
    pub fn to_f64(self) -> f64 {
        (self.0 as f64) / 18_446_744_073_709_551_616.0_f64
    }

    /// Exact wide relative difference `(self - origin)` in `f64` ticks without `i128` saturation.
    #[inline]
    pub fn diff_f64(self, origin: Self) -> f64 {
        const INV_2_64: f64 = 1.0 / 18_446_744_073_709_551_616.0_f64;
        if self.0 >= origin.0 {
            (self.0.abs_diff(origin.0) as f64) * INV_2_64
        } else {
            -((self.0.abs_diff(origin.0) as f64) * INV_2_64)
        }
    }
}

impl From<Tick> for TickReal {
    #[inline]
    fn from(value: Tick) -> Self {
        Self::from_tick(value)
    }
}

/// Exact positive rational frame rate `num / den` frames per second.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FrameRate {
    num: u32,
    den: u32,
}

impl Default for FrameRate {
    fn default() -> Self {
        Self::FPS_60
    }
}

impl FrameRate {
    pub const FPS_24: Self = Self { num: 24, den: 1 };
    pub const FPS_25: Self = Self { num: 25, den: 1 };
    pub const FPS_30: Self = Self { num: 30, den: 1 };
    pub const FPS_60: Self = Self { num: 60, den: 1 };
    pub const FPS_120: Self = Self { num: 120, den: 1 };
    pub const FPS_240: Self = Self { num: 240, den: 1 };
    pub const NTSC_23_976: Self = Self {
        num: 24_000,
        den: 1001,
    };
    pub const NTSC_29_97: Self = Self {
        num: 30_000,
        den: 1001,
    };
    pub const NTSC_59_94: Self = Self {
        num: 60_000,
        den: 1001,
    };

    #[inline]
    pub const fn try_new(num: u32, den: u32) -> Result<Self> {
        if num == 0 || den == 0 {
            return Err(CoreError::InvalidFrameRate { num, den });
        }
        Ok(Self { num, den })
    }

    #[inline]
    pub const fn num(self) -> u32 {
        self.num
    }

    #[inline]
    pub const fn den(self) -> u32 {
        self.den
    }
}

/// Segment interpolation mode inside a [`TempoMap`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TempoCurve {
    #[default]
    Constant,
    LinearRamp,
}

/// Validated tempo control point at quarter-note beat position `beat`.
#[derive(Clone, Copy, PartialEq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TempoPoint {
    pub beat: f64,
    pub bpm: f64,
    pub curve: TempoCurve,
}

impl TempoPoint {
    #[inline]
    pub fn try_new(beat: f64, bpm: f64, curve: TempoCurve) -> Result<Self> {
        if !beat.is_finite() || !bpm.is_finite() || !(MIN_BPM..=MAX_BPM).contains(&bpm) {
            return Err(CoreError::InvalidMusicalMap("invalid tempo point"));
        }
        Ok(Self { beat, bpm, curve })
    }
}

/// Segmented variable tempo map (constant and linear BPM ramps, ADR-0001).
#[derive(Clone, PartialEq, Debug)]
pub struct TempoMap {
    points: Vec<TempoPoint>,
    ticks_per_second: i64,
}

impl Default for TempoMap {
    fn default() -> Self {
        Self {
            points: vec![TempoPoint {
                beat: 0.0,
                bpm: 120.0,
                curve: TempoCurve::Constant,
            }],
            ticks_per_second: FLICKS_PER_SECOND,
        }
    }
}

impl TempoMap {
    pub fn points(&self) -> &[TempoPoint] {
        &self.points
    }

    pub const fn ticks_per_second(&self) -> i64 {
        self.ticks_per_second
    }
}

/// Meter change anchored by strictly increasing `bar` index (ADR-0001).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeSigChange {
    pub bar: i64,
    pub numerator: u16,
    pub denominator: u16,
}

/// Ordered time signature map deriving exact rational bar boundaries from bar `0`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TimeSigMap {
    changes: Vec<TimeSigChange>,
}

impl Default for TimeSigMap {
    fn default() -> Self {
        Self {
            changes: vec![TimeSigChange {
                bar: 0,
                numerator: 4,
                denominator: 4,
            }],
        }
    }
}

impl TimeSigMap {
    pub fn changes(&self) -> &[TimeSigChange] {
        &self.changes
    }
}

/// Document-level canonical timebase combining ticks/sec, display frame rate, and musical maps.
#[derive(Clone, PartialEq, Debug)]
pub struct Timebase {
    pub ticks_per_second: i64,
    pub frame_rate: FrameRate,
    pub tempo_map: TempoMap,
    pub time_sig_map: TimeSigMap,
}

impl Default for Timebase {
    fn default() -> Self {
        Self {
            ticks_per_second: FLICKS_PER_SECOND,
            frame_rate: FrameRate::FPS_60,
            tempo_map: TempoMap::default(),
            time_sig_map: TimeSigMap::default(),
        }
    }
}

#[cfg(feature = "edit")]
pub mod ruler {
    //! Adaptive 3-tier smooth time ruler solver (implemented in Wave 1A).
}
