use crate::error::{CoreError, Result};

use super::Tick;
use super::tick::signed_magnitude;

/// Exact positive rational frame rate `num / den` frames per second in lowest terms.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "FrameRateDto")
)]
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
        let divisor = super::gcd(num as u128, den as u128) as u32;
        Ok(Self {
            num: num / divisor,
            den: den / divisor,
        })
    }

    #[inline]
    pub const fn num(self) -> u32 {
        self.num
    }

    #[inline]
    pub const fn den(self) -> u32 {
        self.den
    }

    /// Converts an absolute frame index to the nearest tick (ties away from zero).
    pub fn frame_to_tick(self, frame: i64, ticks_per_second: i64) -> Result<Tick> {
        let (numerator, denominator) = self.tick_ratio(ticks_per_second)?;
        let ticks = i128::from(frame)
            .checked_mul(numerator)
            .ok_or(CoreError::ArithmeticOverflow)?;
        narrow(round_div_i128(ticks, denominator)).map(Tick)
    }

    /// Rounds the exact rational frame position down.
    pub fn tick_to_frame_floor(self, tick: Tick, ticks_per_second: i64) -> Result<i64> {
        let (numerator, denominator) = self.tick_ratio(ticks_per_second)?;
        narrow((i128::from(tick.0) * denominator).div_euclid(numerator))
    }

    /// Rounds the exact rational frame position to the nearest frame (ties away from zero).
    pub fn tick_to_frame_nearest(self, tick: Tick, ticks_per_second: i64) -> Result<i64> {
        let (numerator, denominator) = self.tick_ratio(ticks_per_second)?;
        narrow(round_div_i128(i128::from(tick.0) * denominator, numerator))
    }

    /// Rounds the exact rational frame position up.
    pub fn tick_to_frame_ceil(self, tick: Tick, ticks_per_second: i64) -> Result<i64> {
        let (numerator, denominator) = self.tick_ratio(ticks_per_second)?;
        narrow(-(-i128::from(tick.0) * denominator).div_euclid(numerator))
    }

    pub(super) fn tick_ratio(self, ticks_per_second: i64) -> Result<(i128, i128)> {
        validate_tick_rate(ticks_per_second)?;
        Ok((
            i128::from(ticks_per_second) * i128::from(self.den),
            i128::from(self.num),
        ))
    }

    /// Encodes a signed absolute frame index as SMPTE without wrapping at 24 hours.
    pub fn to_smpte(self, frame: i64, drop_frame: bool) -> Result<SmpteTimecode> {
        Ok(self.timecode_rate(drop_frame)?.encode(frame))
    }

    /// Decodes a SMPTE label, rejecting skipped labels, noncanonical fields, and overflow.
    #[allow(
        clippy::wrong_self_convention,
        reason = "Decoding uses this frame rate"
    )]
    pub fn from_smpte(self, code: SmpteTimecode) -> Result<i64> {
        let SmpteRate {
            nominal_fps,
            dropped,
        } = self.timecode_rate(code.drop_frame)?;
        if code.minutes >= 60
            || code.seconds >= 60
            || u64::from(code.frames) >= nominal_fps
            || (!code.minutes.is_multiple_of(10)
                && code.seconds == 0
                && u64::from(code.frames) < dropped)
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("invalid SMPTE label"));
        }
        let minutes = u128::from(code.hours) * 60 + u128::from(code.minutes);
        let seconds = minutes * 60 + u128::from(code.seconds);
        let labels = seconds * u128::from(nominal_fps) + u128::from(code.frames);
        let frames = labels - (minutes - minutes / 10) * u128::from(dropped);
        if code.negative && frames == 0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("negative SMPTE zero"));
        }
        narrow(signed_magnitude(code.negative, frames).ok_or(CoreError::ArithmeticOverflow)?)
    }

    pub(super) fn timecode_rate(self, drop_frame: bool) -> Result<SmpteRate> {
        if drop_frame {
            return match self {
                Self::NTSC_29_97 => Ok(SmpteRate {
                    nominal_fps: 30,
                    dropped: 2,
                }),
                Self::NTSC_59_94 => Ok(SmpteRate {
                    nominal_fps: 60,
                    dropped: 4,
                }),
                _ => Err(CoreError::InvalidFrameRate {
                    num: self.num,
                    den: self.den,
                }),
            };
        }
        // Non-drop timecode counts nominal frames, even at fractional rates.
        let nominal = round_div_i128(i128::from(self.num), i128::from(self.den)).max(1);
        Ok(SmpteRate {
            nominal_fps: nominal as u64,
            dropped: 0,
        })
    }
}

/// SMPTE label for a signed absolute frame index, with an unwrapped hour count.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SmpteTimecode {
    pub negative: bool,
    pub hours: u64,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u32,
    pub drop_frame: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SmpteRate {
    nominal_fps: u64,
    dropped: u64,
}

impl SmpteRate {
    pub(super) fn encode(self, frame: i64) -> SmpteTimecode {
        let Self {
            nominal_fps,
            dropped,
        } = self;
        let mut label = frame.unsigned_abs();
        if dropped != 0 {
            let minute = nominal_fps * 60;
            let drop_minute = minute - dropped;
            let ten_minutes = minute + 9 * drop_minute;
            let blocks = label / ten_minutes;
            let rest = label % ten_minutes;
            let skipped_minutes = if rest < minute {
                0
            } else {
                1 + (rest - minute) / drop_minute
            };
            label += (blocks * 9 + skipped_minutes) * dropped;
        }
        let seconds = label / nominal_fps;
        SmpteTimecode {
            negative: frame < 0,
            hours: seconds / 3600,
            minutes: (seconds / 60 % 60) as u8,
            seconds: (seconds % 60) as u8,
            frames: (label % nominal_fps) as u32,
            drop_frame: self.dropped != 0,
        }
    }
}

pub(super) fn validate_tick_rate(ticks_per_second: i64) -> Result<()> {
    if ticks_per_second <= 0 {
        return Err(CoreError::NonFiniteOrOutOfDomain("ticks per second"));
    }
    Ok(())
}

/// Nearest integer with ties away from zero. The denominator must be positive.
pub(super) fn round_div_i128(numerator: i128, denominator: i128) -> i128 {
    let quotient = numerator / denominator;
    let remainder = (numerator % denominator).abs();
    if remainder >= denominator - remainder {
        quotient + numerator.signum()
    } else {
        quotient
    }
}

fn narrow(value: i128) -> Result<i64> {
    i64::try_from(value).map_err(|_| CoreError::ArithmeticOverflow)
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct FrameRateDto {
    num: u32,
    den: u32,
}

#[cfg(feature = "serde")]
impl TryFrom<FrameRateDto> for FrameRate {
    type Error = CoreError;

    fn try_from(dto: FrameRateDto) -> Result<Self> {
        Self::try_new(dto.num, dto.den)
    }
}
