use alloc::{string::ToString, vec::Vec};

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};

use crate::{CoreError, FLICKS_PER_SECOND, FrameRate, Tick, TickRange};

use super::{Diagnostic, DiagnosticKind, Result, core_error, diagnostic, invalid, schema};

#[derive(Clone, Copy)]
struct Ratio(i128, i128);

impl Ratio {
    fn reduced(num: i128, den: i128) -> Self {
        let divisor = gcd(num.unsigned_abs(), den as u128) as i128;
        Self(num / divisor, den / divisor)
    }

    fn multiply(self, rhs: Self) -> Option<Self> {
        let a = Self::reduced(self.0, rhs.1);
        let b = Self::reduced(rhs.0, self.1);
        Some(Self(a.0.checked_mul(b.0)?, a.1.checked_mul(b.1)?))
    }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Reads the decimal lexeme to preserve integer values and half-tick ties.
fn decimal(number: &Number) -> Option<Ratio> {
    if let Some(value) = number.as_i64() {
        return Some(Ratio(i128::from(value), 1));
    }
    let text = number.to_string();
    let (mantissa, exponent) = if let Some((m, e)) = text.split_once(['e', 'E']) {
        (m, e.parse::<i32>().ok()?)
    } else {
        (text.as_str(), 0)
    };
    let negative = mantissa.starts_with('-');
    let mantissa = mantissa.trim_start_matches('-');
    let (integral, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let fraction = fraction.trim_end_matches('0');
    let mut coefficient = 0_i128;
    for digit in integral.bytes().chain(fraction.bytes()) {
        coefficient = coefficient
            .checked_mul(10)?
            .checked_add(i128::from(digit - b'0'))?;
    }
    if coefficient == 0 {
        return Some(Ratio(0, 1));
    }
    if negative {
        coefficient = -coefficient;
    }
    let scale = exponent.checked_sub(i32::try_from(fraction.len()).ok()?)?;
    if scale >= 0 {
        Some(Ratio(
            coefficient.checked_mul(10_i128.checked_pow(scale as u32)?)?,
            1,
        ))
    } else {
        Some(Ratio::reduced(
            coefficient,
            10_i128.checked_pow(scale.unsigned_abs())?,
        ))
    }
}

fn read_rate(number: &Number) -> Option<Ratio> {
    // OTIO writes the canonical NTSC rates as double literals. Recognize only
    // their nearest binary64 values, retaining short decimal rates as written.
    let real = number.as_f64()?;
    for num in [24_000, 30_000, 48_000, 60_000, 120_000] {
        let canonical = f64::from(num) / 1001.0;
        if real.to_bits().abs_diff(canonical.to_bits()) <= 1 {
            return Some(Ratio(i128::from(num), 1001));
        }
    }
    decimal(number).filter(|r| r.0 > 0)
}

fn parts<'a>(value: &'a Value, path: &str) -> Result<(&'a Number, &'a Number)> {
    if schema(value) != "RationalTime" {
        return Err(invalid(path, "expected RationalTime"));
    }
    let frames = value["value"]
        .as_number()
        .ok_or_else(|| invalid(path, "invalid RationalTime value"))?;
    let rate = value["rate"]
        .as_number()
        .ok_or_else(|| invalid(path, "invalid RationalTime rate"))?;
    Ok((frames, rate))
}

pub(super) fn source_rate(value: &Value, path: &str) -> Result<FrameRate> {
    let (_, rate) = parts(value, path)?;
    let Ratio(num, den) =
        read_rate(rate).ok_or_else(|| invalid(path, "invalid RationalTime rate"))?;
    let num =
        u32::try_from(num).map_err(|_| invalid(path, "source rate exceeds FrameRate numerator"))?;
    let den = u32::try_from(den)
        .map_err(|_| invalid(path, "source rate exceeds FrameRate denominator"))?;
    FrameRate::try_new(num, den).map_err(|error| core_error(path, error))
}

fn scaled_time(value: &Value, tick_rate: i64, path: &str) -> Result<(Tick, bool)> {
    let (frames, rate) = parts(value, path)?;
    let frames = decimal(frames)
        .ok_or_else(|| invalid(path, "RationalTime value exceeds checked decimal range"))?;
    let Ratio(rate_num, rate_den) =
        read_rate(rate).ok_or_else(|| invalid(path, "invalid RationalTime rate"))?;
    let Ratio(num, den) = Ratio(i128::from(tick_rate), 1)
        .multiply(Ratio(rate_den, rate_num))
        .and_then(|scale| scale.multiply(frames))
        .ok_or_else(|| invalid(path, "RationalTime conversion overflow"))?;
    let remainder = num % den;
    let rounding = if remainder.unsigned_abs() >= (den as u128).div_ceil(2) {
        num.signum()
    } else {
        0
    };
    let tick = i64::try_from(num / den + rounding)
        .map_err(|_| invalid(path, "RationalTime exceeds the canonical tick range"))?;
    Ok((Tick(tick), remainder != 0))
}

pub(super) fn read(value: &Value, path: &str, diagnostics: &mut Vec<Diagnostic>) -> Result<Tick> {
    let (tick, rounded) = scaled_time(value, FLICKS_PER_SECOND, path)?;
    if rounded {
        diagnostic(
            diagnostics,
            DiagnosticKind::RoundedTime,
            path,
            "rounded to the nearest Flick",
        );
    }
    Ok(tick)
}

pub(super) fn range(
    value: &Value,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<TickRange> {
    let (start, duration) = range_parts(value, path, diagnostics)?;
    TickRange::try_new(start, duration).map_err(|error| core_error(path, error))
}

pub(super) fn range_parts(
    value: &Value,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(Tick, Tick)> {
    if schema(value) != "TimeRange" {
        return Err(invalid(path, "expected TimeRange"));
    }
    let start = read(&value["start_time"], path, diagnostics)?;
    let duration = read(&value["duration"], path, diagnostics)?;
    if duration < Tick::ZERO {
        return Err(core_error(
            path,
            CoreError::InvalidTickRange {
                start: start.0,
                duration: duration.0,
            },
        ));
    }
    Ok((start, duration))
}

/// Recovers the exact affine source map after an edit moves the cut off the integer tick grid.
/// The phase is relative to the OTIO body start, before any incoming handle is restored.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(super) struct WarpAnchor {
    pub source_in: Tick,
    pub cut_phase: i128,
    pub time_scalar: f64,
}

/// Compact typed JSON number avoiding `serde_json::Number`'s `arbitrary_precision` heap `String`
/// allocation during OTIO export.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(untagged)]
pub(super) enum OtioNumber {
    Int(i64),
    Float(f64),
}

/// Typed `RationalTime.1` payload for zero-DOM OTIO serialization.
#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct RationalTimeJson {
    #[serde(rename = "OTIO_SCHEMA")]
    pub schema: &'static str,
    pub value: OtioNumber,
    pub rate: OtioNumber,
}

#[inline]
const fn is_canonical_exact_rate(rate: FrameRate) -> bool {
    rate.den() == 1
        || (rate.den() == 1001 && matches!(rate.num(), 24_000 | 30_000 | 48_000 | 60_000 | 120_000))
}

/// Encodes `tick` as a typed `RationalTime.1` plus a flag indicating whether an integer value
/// exceeds binary64's exact `2^53` integer precision.
pub(super) fn write_typed(tick: Tick, tick_rate: i64, rate: FrameRate) -> (RationalTimeJson, bool) {
    let num = i128::from(tick.0) * i128::from(rate.num());
    let den = i128::from(tick_rate) * i128::from(rate.den());
    // Fast exact path: when `tick` lands on an exact integer frame at an integer or canonical
    // NTSC rate, `read_rate` + `scaled_time` round-trip is mathematically guaranteed without
    // allocating a `serde_json::Value`, formatting strings, or running `u128` gcd.
    if num % den == 0
        && let Ok(frames) = i64::try_from(num / den)
        && is_canonical_exact_rate(rate)
    {
        let rate_num = if rate.den() == 1 {
            OtioNumber::Float(f64::from(rate.num()))
        } else {
            OtioNumber::Float(f64::from(rate.num()) / f64::from(rate.den()))
        };
        let rounded_in_f64 = frames as f64 as i128 != i128::from(frames);
        return (
            RationalTimeJson {
                schema: "RationalTime.1",
                value: OtioNumber::Int(frames),
                rate: rate_num,
            },
            rounded_in_f64,
        );
    }

    let real_rate = f64::from(rate.num()) / f64::from(rate.den());
    let (preferred_val, preferred_json) = if num % den == 0 {
        if let Ok(frames) = i64::try_from(num / den) {
            (OtioNumber::Int(frames), json!(frames))
        } else {
            let f = num as f64 / den as f64;
            (OtioNumber::Float(f), json!(f))
        }
    } else {
        let f = num as f64 / den as f64;
        (OtioNumber::Float(f), json!(f))
    };
    let probe =
        json!({"OTIO_SCHEMA": "RationalTime.1", "value": preferred_json, "rate": real_rate});
    // Large times or rates that cannot round-trip as binary64 use integer ticks
    // and a canonical rate. Clips carry their native rate in OTIO metadata.
    if scaled_time(&probe, tick_rate, "")
        .is_ok_and(|(decoded, rounded)| decoded == tick && !rounded)
    {
        let rounded_in_f64 = match preferred_val {
            OtioNumber::Int(integer) => integer as f64 as i128 != i128::from(integer),
            OtioNumber::Float(_) => false,
        };
        (
            RationalTimeJson {
                schema: "RationalTime.1",
                value: preferred_val,
                rate: OtioNumber::Float(real_rate),
            },
            rounded_in_f64,
        )
    } else {
        let rounded_in_f64 = tick.0 as f64 as i128 != i128::from(tick.0);
        (
            RationalTimeJson {
                schema: "RationalTime.1",
                value: OtioNumber::Int(tick.0),
                rate: OtioNumber::Int(tick_rate),
            },
            rounded_in_f64,
        )
    }
}

pub(super) fn write_value(tick: Tick, tick_rate: i64, rate: FrameRate) -> (Value, bool) {
    let (typed, rounded) = write_typed(tick, tick_rate, rate);
    (
        serde_json::to_value(typed).expect("RationalTimeJson serializes cleanly"),
        rounded,
    )
}
