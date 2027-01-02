//! Unit-aware curve value field specification, zero-allocation formatting, and parsing (`no_std + alloc`).

use core::fmt::Write as _;

use crate::error::{CoreError, Result};
use crate::format::StackLabel;
use crate::model::UnitTag;

/// Display, scrubbing, and precision metadata for a numeric curve value field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveFieldSpec {
    pub unit: UnitTag,
    pub suffix: &'static str,
    pub drag_speed: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub decimals: usize,
}

impl CurveFieldSpec {
    #[inline]
    pub const fn for_unit(unit: UnitTag) -> Self {
        let (min, max, decimals) = match unit {
            UnitTag::Normalized01 => (Some(0.0), Some(1.0), 3),
            UnitTag::Degrees => (None, None, 2),
            UnitTag::Pixels => (None, None, 1),
            UnitTag::Radians => (None, None, 4),
            UnitTag::Seconds | UnitTag::Meters | UnitTag::Unitless | UnitTag::Custom(_) => {
                (None, None, 3)
            }
        };
        Self {
            unit,
            suffix: unit_suffix(unit),
            drag_speed: drag_speed_for_unit(unit),
            min,
            max,
            decimals,
        }
    }
}

/// Canonical short unit suffix for curve value inputs and readouts.
#[inline]
pub const fn unit_suffix(unit: UnitTag) -> &'static str {
    match unit {
        UnitTag::Unitless | UnitTag::Custom(_) => "",
        UnitTag::Meters => "m",
        UnitTag::Degrees => "deg",
        UnitTag::Radians => "rad",
        UnitTag::Normalized01 => "0..1",
        UnitTag::Seconds => "s",
        UnitTag::Pixels => "px",
    }
}

/// Recommended pointer drag sensitivity (value units per logical pixel) for a [`UnitTag`].
#[inline]
pub const fn drag_speed_for_unit(unit: UnitTag) -> f64 {
    match unit {
        UnitTag::Normalized01 => 0.005,
        UnitTag::Radians | UnitTag::Meters | UnitTag::Seconds => 0.01,
        UnitTag::Degrees => 0.5,
        UnitTag::Pixels => 1.0,
        UnitTag::Unitless | UnitTag::Custom(_) => 0.02,
    }
}

/// Formats `value` with clean precision and its unit suffix directly into `buf` with `0 B` heap alloc.
pub fn format_curve_value<const N: usize>(value: f64, unit: UnitTag, buf: &mut StackLabel<N>) {
    buf.clear();
    if !value.is_finite() {
        let _ = buf.write_str("--");
        return;
    }
    let spec = CurveFieldSpec::for_unit(unit);
    let abs = value.abs();
    if abs == 0.0 {
        let _ = buf.write_str("0");
    } else if !(1e-4..1e6).contains(&abs) {
        let _ = write!(buf, "{value:.3e}");
    } else {
        let mut tmp = StackLabel::<48>::new();
        let decimals = spec.decimals;
        if write!(tmp, "{value:.decimals$}").is_ok() {
            let trimmed = trim_decimal_zeros(tmp.as_str());
            let _ = buf.write_str(trimmed);
        } else {
            let _ = write!(buf, "{value:.3}");
        }
    }
    let suffix = unit_suffix(unit);
    if !suffix.is_empty() && unit != UnitTag::Normalized01 {
        let _ = buf.write_char(' ');
        let _ = buf.write_str(suffix);
    }
}

/// Parses a user-entered numeric curve value, stripping optional whitespace and unit suffixes
/// (`deg`, `°`, `rad`, `m`, `s`, `px`, `%`) and validating finiteness.
pub fn parse_curve_value(input: &str, unit: UnitTag) -> Result<f64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CoreError::NonFiniteOrOutOfDomain("empty curve value"));
    }
    if let Some(pct_body) = trimmed.strip_suffix('%')
        && unit == UnitTag::Normalized01
    {
        let raw: f64 = pct_body
            .trim()
            .parse()
            .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid percentage value"))?;
        if !raw.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("non-finite curve value"));
        }
        return Ok(raw / 100.0);
    }
    let body = strip_unit_suffix(trimmed, unit).trim();
    if body.is_empty() || body.starts_with("--") || body.starts_with("++") {
        return Err(CoreError::NonFiniteOrOutOfDomain("invalid curve value"));
    }
    let value: f64 = body
        .parse()
        .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid curve value"))?;
    if !value.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("non-finite curve value"));
    }
    Ok(value)
}

fn strip_unit_suffix(s: &str, unit: UnitTag) -> &str {
    match unit {
        UnitTag::Degrees => strip_ascii_ci_suffix(s, "deg")
            .or_else(|| s.strip_suffix('°'))
            .unwrap_or(s),
        UnitTag::Radians => strip_ascii_ci_suffix(s, "rad").unwrap_or(s),
        UnitTag::Meters => strip_ascii_ci_suffix(s, "m").unwrap_or(s),
        UnitTag::Seconds => strip_ascii_ci_suffix(s, "s").unwrap_or(s),
        UnitTag::Pixels => strip_ascii_ci_suffix(s, "px").unwrap_or(s),
        UnitTag::Normalized01 => s.strip_suffix("0..1").unwrap_or(s),
        UnitTag::Unitless | UnitTag::Custom(_) => s,
    }
}

fn strip_ascii_ci_suffix<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    if s.is_char_boundary(split) && s.as_bytes()[split..].eq_ignore_ascii_case(suffix.as_bytes()) {
        Some(&s[..split])
    } else {
        None
    }
}

fn trim_decimal_zeros(s: &str) -> &str {
    if !s.contains('.') {
        return s;
    }
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0"
    } else {
        trimmed
    }
}
