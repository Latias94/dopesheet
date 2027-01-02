//! Allocation-free labels for timeline and graph editor adapters.

use core::fmt::{self, Write as _};

use crate::model::UnitTag;
use crate::time::ruler::{RulerLabel, RulerMode};
use crate::time::{SmpteTimecode, Tick, TickReal, Timebase};

/// Fixed-capacity UTF-8 label. Each write either fits in full or returns [`fmt::Error`].
#[derive(Clone, Debug)]
pub struct StackLabel<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> StackLabel<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    pub const fn clear(&mut self) {
        self.len = 0;
    }

    pub fn as_str(&self) -> &str {
        // Only `write_str` extends the occupied prefix, using complete UTF-8 strings.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl<const N: usize> Default for StackLabel<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for StackLabel<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl<const N: usize> AsRef<str> for StackLabel<N> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Formats a ruler position, using one-based bars and denominator-note beats in musical mode.
/// Displays `--` for an invalid position or unsupported timecode rate.
pub fn format_ruler_tick<const N: usize>(
    timebase: &Timebase,
    mode: RulerMode,
    tick: Tick,
    buf: &mut StackLabel<N>,
) {
    format_position(timebase, mode, tick.into(), false, buf);
}

/// Formats the transport readout. Seconds use `HH:MM:SS.mmm`.
pub fn format_playhead_readout<const N: usize>(
    timebase: &Timebase,
    mode: RulerMode,
    tick: TickReal,
    buf: &mut StackLabel<N>,
) {
    format_position(timebase, mode, tick, true, buf);
}

fn format_position<const N: usize>(
    timebase: &Timebase,
    mode: RulerMode,
    position: TickReal,
    readout: bool,
    buf: &mut StackLabel<N>,
) {
    buf.clear();
    let tick = position
        .round_tick()
        .unwrap_or_else(|| position.floor_tick());
    let rate = timebase.ticks_per_second;
    let label = match mode {
        RulerMode::Seconds if readout && rate > 0 => {
            let whole = position.raw_q64_64().unsigned_abs() >> TickReal::FRAC_BITS;
            let fraction = position.raw_q64_64().unsigned_abs() as u64;
            let millis = (whole * 1000 + ((u128::from(fraction) * 1000) >> TickReal::FRAC_BITS))
                / rate as u128;
            let sign = if position < TickReal::ZERO { "-" } else { "" };
            let _ = write!(
                buf,
                "{sign}{:02}:{:02}:{:02}.{:03}",
                millis / 3_600_000,
                millis / 60_000 % 60,
                millis / 1000 % 60,
                millis % 1000
            );
            return;
        }
        RulerMode::Seconds if rate > 0 => Some(RulerLabel::Seconds {
            seconds: tick.0.div_euclid(rate),
            subsecond_ticks: tick.0.rem_euclid(rate),
        }),
        RulerMode::Frames => timebase
            .frame_rate
            .tick_to_frame_nearest(tick, rate)
            .ok()
            .map(RulerLabel::Frames),
        RulerMode::Smpte { drop_frame } => timebase
            .frame_rate
            .tick_to_frame_nearest(tick, rate)
            .and_then(|frame| timebase.frame_rate.to_smpte(frame, drop_frame))
            .ok()
            .map(RulerLabel::Smpte),
        RulerMode::Musical => {
            // A ruler mark rounded to Tick may sit just before the authored meter boundary.
            let position = if readout {
                position
            } else {
                position
                    .checked_add(TickReal(1_i128 << 63))
                    .unwrap_or(position)
            };
            timebase
                .tempo_map
                .tick_real_to_beat(position)
                .and_then(|beat| timebase.time_sig_map.beat_to_bar_beat(beat))
                .ok()
                .map(|(bar, beat)| RulerLabel::Musical { bar, beat })
        }
        RulerMode::Seconds => None,
    };
    if let Some(label) = label {
        format_grid_label(timebase, label, buf);
    } else {
        let _ = buf.write_str("--");
    }
}

/// Formats the canonical label supplied by a ruler grid tick.
pub fn format_grid_label<const N: usize>(
    timebase: &Timebase,
    label: RulerLabel,
    buf: &mut StackLabel<N>,
) {
    buf.clear();
    let _ = match label {
        RulerLabel::Seconds {
            seconds,
            subsecond_ticks,
        } => {
            let rate = i128::from(timebase.ticks_per_second);
            if rate <= 0 {
                return;
            }
            let ticks = i128::from(seconds) * rate + i128::from(subsecond_ticks);
            let sign = if ticks < 0 { "-" } else { "" };
            let ticks = ticks.abs();
            let mut whole = ticks / rate;
            let mut fraction = ((ticks % rate) * 1_000_000_000 + rate / 2) / rate;
            if fraction == 1_000_000_000 {
                whole += 1;
                fraction = 0;
            }
            if fraction == 0 {
                write!(buf, "{sign}{whole}s")
            } else {
                let mut digits = 9;
                while fraction % 10 == 0 {
                    fraction /= 10;
                    digits -= 1;
                }
                write!(buf, "{sign}{whole}.{fraction:0digits$}s")
            }
        }
        RulerLabel::Frames(frame) => write!(buf, "{frame}"),
        RulerLabel::Smpte(SmpteTimecode {
            negative,
            hours,
            minutes,
            seconds,
            frames,
            drop_frame,
        }) => {
            let sign = if negative { "-" } else { "" };
            let sep = if drop_frame { ';' } else { ':' };
            write!(
                buf,
                "{sign}{hours:02}:{minutes:02}:{seconds:02}{sep}{frames:02}"
            )
        }
        RulerLabel::Musical { bar, beat } => {
            let changes = timebase.time_sig_map.changes();
            let meter = &changes[changes
                .partition_point(|change| change.bar <= bar)
                .saturating_sub(1)];
            let subdivisions = 960_u64;
            let sub = libm::round(beat * (f64::from(meter.denominator) / 4.0) * subdivisions as f64)
                as u64;
            let bar_len = u64::from(meter.numerator) * subdivisions;
            let bar = i128::from(bar) + i128::from(sub >= bar_len);
            let display_bar = if bar < 0 { bar } else { bar + 1 };
            let sub = sub % bar_len;
            let beat = sub / subdivisions + 1;
            let remainder = sub % subdivisions;
            if remainder == 0 {
                write!(buf, "{display_bar}:{beat}")
            } else {
                write!(buf, "{display_bar}:{beat}.{remainder:03}")
            }
        }
    };
}

fn trim_fractional_zeros<const N: usize>(buf: &mut StackLabel<N>) {
    if buf.as_str().contains('.') {
        while buf.as_str().ends_with('0') {
            buf.len -= 1;
        }
        if buf.as_str().ends_with('.') {
            buf.len -= 1;
        }
    }
}

fn canonicalize_neg_zero<const N: usize>(buf: &mut StackLabel<N>) {
    let text = buf.as_str();
    if text == "-0" || text == "-0.0" {
        buf.clear();
        let _ = buf.write_str("0");
    }
}

fn write_axis_label_with_unit<const N: usize>(
    formatted: &StackLabel<64>,
    unit: Option<UnitTag>,
    buf: &mut StackLabel<N>,
) {
    buf.clear();
    if buf.write_str(formatted.as_str()).is_err() {
        buf.clear();
        let _ = buf.write_str("--");
        return;
    }
    if let Some(unit) = unit.filter(|unit| *unit != UnitTag::Unitless) {
        let mut suffix = StackLabel::<16>::new();
        if suffix.write_char(' ').is_ok() && write_unit_suffix(unit, &mut suffix).is_ok() {
            let _ = buf.write_str(suffix.as_str());
        }
    }
}

/// Formats a numeric axis value with an optional unit suffix.
pub fn format_value_axis_label<const N: usize>(
    val: f64,
    unit: Option<UnitTag>,
    buf: &mut StackLabel<N>,
) {
    let mut scratch = StackLabel::<64>::new();
    let magnitude = val.abs();
    let status = if !val.is_finite() {
        scratch.write_str("--")
    } else if magnitude == 0.0 {
        scratch.write_str("0")
    } else if !(0.001..100_000.0).contains(&magnitude) {
        write!(scratch, "{val:.2e}")
    } else {
        let res = write!(scratch, "{val:.3}");
        if res.is_ok() {
            trim_fractional_zeros(&mut scratch);
            canonicalize_neg_zero(&mut scratch);
        }
        res
    };
    if status.is_err() {
        scratch.clear();
        let _ = scratch.write_str("--");
    }
    write_axis_label_with_unit(&scratch, unit, buf);
}

pub use format_value_axis_label as format_axis_value;

/// Formats graph values at the precision of the grid step, using scientific
/// notation when the decimal representation would be too long.
pub fn format_axis_value_with_step<const N: usize>(
    value: f64,
    step: f64,
    unit: Option<UnitTag>,
    buf: &mut StackLabel<N>,
) {
    if !value.is_finite() || value == 0.0 || !step.is_finite() || step <= 0.0 {
        format_axis_value(value, unit, buf);
        return;
    }
    let mut scratch = StackLabel::<64>::new();
    let exponent = libm::floor(libm::log10(value.abs())) as i32;
    let step_exponent = libm::floor(libm::log10(step) + 1e-10) as i32;
    let decimals = (-step_exponent).max(0);
    let status = if decimals <= 9 && exponent + decimals <= 12 && exponent < 9 {
        let decimals = decimals as usize;
        let res = write!(scratch, "{value:.decimals$}");
        if res.is_ok() {
            if decimals > 0 {
                trim_fractional_zeros(&mut scratch);
            }
            canonicalize_neg_zero(&mut scratch);
        }
        res
    } else {
        let precision = (exponent - step_exponent).clamp(0, 16) as usize;
        write!(scratch, "{value:.precision$e}")
    };
    if status.is_err() {
        scratch.clear();
        let _ = scratch.write_str("--");
    }
    write_axis_label_with_unit(&scratch, unit, buf);
}

/// A representative readout used to reserve space before transport moves.
pub const fn playhead_readout_baseline(mode: RulerMode) -> &'static str {
    match mode {
        RulerMode::Seconds => "-00:00:00.000",
        RulerMode::Frames => "-00000000",
        RulerMode::Smpte { .. } => "-00:00:00:00",
        RulerMode::Musical => "-0000:00.000",
    }
}

fn write_unit_suffix<const N: usize>(unit: UnitTag, buf: &mut StackLabel<N>) -> fmt::Result {
    match unit {
        UnitTag::Unitless => Ok(()),
        UnitTag::Meters => buf.write_str("m"),
        UnitTag::Degrees => buf.write_str("deg"),
        UnitTag::Radians => buf.write_str("rad"),
        UnitTag::Normalized01 => buf.write_str("0..1"),
        UnitTag::Seconds => buf.write_str("s"),
        UnitTag::Pixels => buf.write_str("px"),
        UnitTag::Custom(id) => write!(buf, "#{id}"),
    }
}

/// Appends a unit abbreviation to the label.
pub fn format_unit_suffix<const N: usize>(unit: UnitTag, buf: &mut StackLabel<N>) {
    let _ = write_unit_suffix(unit, buf);
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::time::{FrameRate, TimeSigChange, TimeSigMap};

    #[test]
    fn axis_step_labels_keep_nearby_values_distinct_without_allocating() {
        let mut label = StackLabel::<64>::new();
        let mut next = StackLabel::<64>::new();
        let allocation = allocation_counter::measure(|| {
            for (value, expected) in [
                (1.0001, "1.0001 m"),
                (1.0002, "1.0002 m"),
                (1.0003, "1.0003 m"),
            ] {
                format_axis_value_with_step(value, 0.0001, Some(UnitTag::Meters), &mut label);
                assert_eq!(label.as_str(), expected);
            }
            for (value, step) in [(1e14, 0.03125), (1e-12, 1e-14)] {
                format_axis_value_with_step(value, step, None, &mut label);
                format_axis_value_with_step(value + step, step, None, &mut next);
                assert_ne!(label.as_str(), next.as_str());
            }
        });
        assert_eq!(allocation.bytes_total, 0);
    }

    #[test]
    fn ruler_and_transport_labels_allocate_nothing() {
        let mut timebase = Timebase {
            frame_rate: FrameRate::NTSC_29_97,
            ..Timebase::default()
        };
        timebase.time_sig_map = TimeSigMap::try_new(vec![
            TimeSigChange {
                bar: 0,
                numerator: 4,
                denominator: 4,
                beat_grouping: None,
            },
            TimeSigChange {
                bar: 1,
                numerator: 7,
                denominator: 8,
                beat_grouping: None,
            },
        ])
        .unwrap();
        let rate = timebase.ticks_per_second;
        let frame = timebase.frame_rate.frame_to_tick(1800, rate).unwrap();
        let mut buf = StackLabel::<64>::new();
        let allocations = allocation_counter::measure(|| {
            for (mode, tick, expected) in [
                (RulerMode::Seconds, Tick(-rate / 4), "-0.25s"),
                (RulerMode::Frames, frame, "1800"),
                (RulerMode::Smpte { drop_frame: true }, frame, "00:01:00;02"),
                (RulerMode::Musical, Tick(2 * rate), "2:1"),
                (RulerMode::Musical, Tick(19 * rate / 8), "2:2.480"),
            ] {
                format_ruler_tick(&timebase, mode, tick, &mut buf);
                assert_eq!(buf.as_str(), expected);
            }
            format_playhead_readout(
                &timebase,
                RulerMode::Seconds,
                Tick(rate * 5 / 4).into(),
                &mut buf,
            );
            assert_eq!(buf.as_str(), "00:00:01.250");
            format_axis_value(-1.25, Some(UnitTag::Meters), &mut buf);
            assert_eq!(buf.as_str(), "-1.25 m");
        });
        assert_eq!(allocations.count_total, 0);
        assert_eq!(allocations.bytes_total, 0);
    }

    #[test]
    fn small_label_preserves_utf8_on_overflow() {
        let mut label = StackLabel::<3>::new();
        label.write_str("é").unwrap();
        assert!(label.write_str("é").is_err());
        assert_eq!(label.as_str(), "é");
        label.clear();
        assert_eq!(label.as_str(), "");
    }

    #[test]
    fn axis_label_preserves_integer_zeros_canonicalizes_neg_zero_and_handles_tight_buffers() {
        let mut wide = StackLabel::<64>::new();
        let mut tight8 = StackLabel::<8>::new();
        let mut tight5 = StackLabel::<5>::new();
        let mut tight6 = StackLabel::<6>::new();
        let mut tiny4 = StackLabel::<4>::new();

        let alloc = allocation_counter::measure(|| {
            // S4 P1-7: NEVER strip integer trailing zeros (10000 -> "10000", never "1").
            format_value_axis_label(10000.0, None, &mut wide);
            assert_eq!(wide.as_str(), "10000");
            format_value_axis_label(10000.0, None, &mut tight8);
            assert_eq!(tight8.as_str(), "10000");
            format_value_axis_label(10000.0, None, &mut tight5);
            assert_eq!(tight5.as_str(), "10000");
            format_value_axis_label(-10000.0, None, &mut wide);
            assert_eq!(wide.as_str(), "-10000");
            format_value_axis_label(10000.0, None, &mut tiny4);
            assert_eq!(tiny4.as_str(), "--");
            // Tight buffer where number fits but " m" does not: no dangling space!
            format_value_axis_label(10000.0, Some(UnitTag::Meters), &mut tight6);
            assert_eq!(tight6.as_str(), "10000");

            // Canonicalize -0 / -0.0 to "0".
            format_value_axis_label(-0.0, None, &mut wide);
            assert_eq!(wide.as_str(), "0");
            format_value_axis_label(-0.0, Some(UnitTag::Meters), &mut wide);
            assert_eq!(wide.as_str(), "0 m");

            // Step-precision formatter: preserves integer zeros and canonicalizes rounded -0.
            format_axis_value_with_step(10000.0, 0.001, None, &mut tight5);
            assert_eq!(tight5.as_str(), "10000");
            format_axis_value_with_step(10000.0, 1.0, None, &mut tight5);
            assert_eq!(tight5.as_str(), "10000");
            format_axis_value_with_step(10000.0, 0.001, None, &mut tiny4);
            assert_eq!(tiny4.as_str(), "--");
            format_axis_value_with_step(-0.0001, 0.1, None, &mut wide);
            assert_eq!(wide.as_str(), "0");
            format_axis_value_with_step(-0.1, 1.0, None, &mut wide);
            assert_eq!(wide.as_str(), "0");
            format_axis_value_with_step(-0.0, 0.1, Some(UnitTag::Degrees), &mut wide);
            assert_eq!(wide.as_str(), "0 deg");
        });
        assert_eq!(alloc.bytes_total, 0);
    }
}
