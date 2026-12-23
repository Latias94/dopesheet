//! Adaptive time ruler with nested grid levels and typed labels for UI adapters.

use alloc::vec::Vec;

use crate::error::{CoreError, Result};

use super::frame::{SmpteRate, round_div_i128, validate_tick_rate};
use super::{SmpteTimecode, Tick, TickReal, Timebase};

const MIN_SPACING_PX: f64 = 8.0;
const MAX_TICKS: usize = 16_384;

/// Coordinate system for ruler marks and labels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RulerMode {
    Seconds,
    Frames,
    Smpte { drop_frame: bool },
    Musical,
}

impl RulerMode {
    /// Returns a mode compatible with `timebase`, downgrading drop-frame SMPTE to
    /// non-drop-frame when the frame rate does not support drop-frame timecode.
    #[must_use]
    pub fn resolve_for_timebase(self, timebase: &Timebase) -> Self {
        match self {
            Self::Smpte { drop_frame: true }
                if timebase.frame_rate.timecode_rate(true).is_err() =>
            {
                Self::Smpte { drop_frame: false }
            }
            other => other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum TickTier {
    Small,
    Medium,
    Big,
}

/// Label data by value, suitable for formatting into a caller's stack buffer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RulerLabel {
    /// The signed floor in seconds and its nonnegative remainder in canonical ticks.
    Seconds {
        seconds: i64,
        subsecond_ticks: i64,
    },
    Frames(i64),
    Smpte(SmpteTimecode),
    /// Zero-based bar and quarter-note offset within the bar.
    Musical {
        bar: i64,
        beat: f64,
    },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RulerTick {
    pub tier: TickTier,
    pub line_strength: f32,
    pub label_alpha: f32,
    pub x_px: f32,
    pub tick: Tick,
    pub label: RulerLabel,
}

/// Stateless solver for the three visible levels of a nested time grid.
#[derive(Clone, Copy, Debug, Default)]
pub struct RulerSolver;

impl RulerSolver {
    /// Fills `out` in increasing tick order for the inclusive viewport `[start, end]`.
    /// Capacity is reused across calls, including changes of zoom and mode at the same width.
    pub fn solve(
        &self,
        timebase: &Timebase,
        mode: RulerMode,
        start: TickReal,
        end: TickReal,
        width_px: f32,
        out: &mut Vec<RulerTick>,
    ) -> Result<()> {
        if start >= end || !width_px.is_finite() || width_px <= 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("ruler viewport"));
        }
        validate_tick_rate(timebase.ticks_per_second)?;
        let labels = match mode {
            RulerMode::Seconds => Some(LinearLabels::Seconds),
            RulerMode::Frames => Some(LinearLabels::Frames),
            RulerMode::Smpte { drop_frame } => Some(LinearLabels::Smpte(
                timebase.frame_rate.timecode_rate(drop_frame)?,
            )),
            RulerMode::Musical => None,
        };

        let width = f64::from(width_px);
        let min_spacing = MIN_SPACING_PX.max(width / (MAX_TICKS - 1) as f64);
        let budget = (libm::ceil(width / min_spacing) as usize + 1).min(MAX_TICKS);
        out.clear();
        out.try_reserve(budget)
            .map_err(|_| CoreError::CapacityExceeded {
                required: budget,
                available: out.capacity(),
            })?;
        let viewport = Viewport {
            start,
            end,
            px_per_tick: width / end.diff_f64(start),
            min_spacing,
        };
        let mut output = RulerOutput {
            viewport,
            budget,
            out,
        };
        match labels {
            Some(labels) => solve_linear(timebase, labels, &mut output),
            None => solve_musical(timebase, &mut output),
        }
    }
}

#[derive(Clone, Copy)]
struct Viewport {
    start: TickReal,
    end: TickReal,
    px_per_tick: f64,
    min_spacing: f64,
}

impl Viewport {
    fn tick_spacing(self) -> f64 {
        self.min_spacing.max(self.px_per_tick)
    }
}

struct RulerOutput<'a> {
    viewport: Viewport,
    budget: usize,
    out: &'a mut Vec<RulerTick>,
}

impl RulerOutput<'_> {
    fn emit(&mut self, tick: Tick, label: RulerLabel, index: i128, fade: Fade) {
        let position = TickReal::from_tick(tick);
        if position < self.viewport.start || position > self.viewport.end {
            return;
        }
        let x_px = (position.diff_f64(self.viewport.start) * self.viewport.px_per_tick) as f32;
        let (tier, line_strength, label_alpha) = fade.style(index);
        if line_strength <= 0.0 {
            return;
        }
        let mark = RulerTick {
            tier,
            line_strength,
            label_alpha,
            x_px,
            tick,
            label,
        };
        if let Some(previous) = self.out.last_mut() {
            if tick <= previous.tick {
                return;
            }
            // An adjacent tempo or meter grid can place a mark within the pixel budget's spacing.
            if f64::from(x_px - previous.x_px) < self.viewport.min_spacing {
                if line_strength > previous.line_strength {
                    *previous = mark;
                }
                return;
            }
        }
        if self.out.len() < self.budget {
            self.out.push(mark);
        }
    }
}

#[derive(Clone, Copy)]
struct Fade {
    medium: i128,
    big: i128,
    persistent: i128,
    blend: f32,
}

impl Fade {
    fn new(spacing: f64, min_spacing: f64, finer_ratio: i128, ratios: [i128; 3]) -> Self {
        let t = ((spacing / min_spacing - 1.0) / (finer_ratio - 1) as f64).clamp(0.0, 1.0) as f32;
        let [a, b, c] = ratios;
        Self {
            medium: a,
            big: a * b,
            persistent: a * b * c,
            blend: t * t * (3.0 - 2.0 * t),
        }
    }

    fn style(self, index: i128) -> (TickTier, f32, f32) {
        // At the next coarser level, surviving marks retain their opacity as their tier changes.
        if index % self.persistent == 0 {
            (TickTier::Big, 1.0, 1.0)
        } else if index % self.big == 0 {
            (
                TickTier::Big,
                0.6 + 0.4 * self.blend,
                0.5 + 0.5 * self.blend,
            )
        } else if index % self.medium == 0 {
            (TickTier::Medium, 0.3 + 0.3 * self.blend, 0.5 * self.blend)
        } else {
            (TickTier::Small, 0.3 * self.blend, 0.0)
        }
    }
}

#[derive(Clone, Copy)]
enum LinearLabels {
    Seconds,
    Frames,
    Smpte(SmpteRate),
}

fn solve_linear(
    timebase: &Timebase,
    labels: LinearLabels,
    output: &mut RulerOutput<'_>,
) -> Result<()> {
    let Viewport {
        start,
        end,
        px_per_tick,
        ..
    } = output.viewport;
    let tps = timebase.ticks_per_second;
    let (base_numerator, denominator, is_seconds) = if matches!(labels, LinearLabels::Seconds) {
        (i128::from(tps), 10_i128.pow(tps.ilog10()), true)
    } else {
        let (numerator, denominator) = timebase.frame_rate.tick_ratio(tps)?;
        (numerator, denominator, false)
    };
    let min_spacing = output.viewport.tick_spacing();
    let mut numerator = base_numerator;
    let mut step_index = 0_usize;
    let mut finer_ratio = if is_seconds { 5_i128 } else { 2_i128 };
    let spacing = loop {
        let spacing = numerator as f64 / denominator as f64 * px_per_tick;
        if spacing >= min_spacing {
            break spacing;
        }
        let factor = if is_seconds {
            if step_index.is_multiple_of(2) {
                5_i128
            } else {
                2_i128
            }
        } else {
            2_i128
        };
        let Some(next) = numerator.checked_mul(factor) else {
            break spacing;
        };
        numerator = next;
        finer_ratio = factor;
        step_index += 1;
    };
    let frame_stride = numerator / base_numerator;
    let ratios = if is_seconds {
        if step_index.is_multiple_of(2) {
            [5, 2, 5]
        } else {
            [2, 5, 2]
        }
    } else {
        [2, 2, 2]
    };
    let fade = Fade::new(spacing, min_spacing, finer_ratio, ratios);
    let first = (i128::from(start.floor_tick().0) * denominator).div_euclid(numerator);
    let last = (i128::from(end.floor_tick().0) * denominator).div_euclid(numerator) + 1;
    for index in first..=last {
        let Some(scaled) = index.checked_mul(numerator) else {
            continue;
        };
        let Ok(tick) = i64::try_from(round_div_i128(scaled, denominator)) else {
            continue;
        };
        let label = if matches!(labels, LinearLabels::Seconds) {
            RulerLabel::Seconds {
                seconds: tick.div_euclid(tps),
                subsecond_ticks: tick.rem_euclid(tps),
            }
        } else {
            // The selected grid size is in integral frames in both frame modes.
            let Ok(frame) = i64::try_from(index * frame_stride) else {
                continue;
            };
            if let LinearLabels::Smpte(rate) = labels {
                RulerLabel::Smpte(rate.encode(frame))
            } else {
                RulerLabel::Frames(frame)
            }
        };
        output.emit(Tick(tick), label, index, fade);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum MusicStep {
    Bars(i128),
    Subdivisions(i128),
}

impl MusicStep {
    fn bar_units(self) -> f64 {
        match self {
            Self::Bars(stride) => stride as f64,
            Self::Subdivisions(divisions) => 1.0 / divisions as f64,
        }
    }

    fn finer(self, notes: i128) -> Option<(Self, i128)> {
        match self {
            Self::Bars(stride) if stride > 1 => Some((Self::Bars(stride / 2), 2)),
            Self::Bars(_) => {
                let divisions = notes.max(2);
                Some((Self::Subdivisions(divisions), divisions))
            }
            Self::Subdivisions(divisions) if divisions < (1_i128 << 62) => {
                Some((Self::Subdivisions(divisions * 2), 2))
            }
            Self::Subdivisions(_) => None,
        }
    }

    fn coarser(self, notes: i128) -> (Self, i128) {
        match self {
            Self::Bars(stride) => (Self::Bars(stride * 2), 2),
            Self::Subdivisions(divisions) if divisions == notes.max(2) => {
                (Self::Bars(1), divisions)
            }
            Self::Subdivisions(divisions) => (Self::Subdivisions(divisions / 2), 2),
        }
    }

    fn index_at(self, (bar, phase): (i64, f64), length: f64) -> i128 {
        match self {
            Self::Bars(stride) => i128::from(bar).div_euclid(stride),
            Self::Subdivisions(divisions) => {
                let subindex = ((phase / length * divisions as f64) as i128).min(divisions - 1);
                i128::from(bar) * divisions + subindex
            }
        }
    }

    fn bar_beat_at(self, index: i128, length: f64) -> Option<(i64, f64)> {
        let (bar, phase) = match self {
            Self::Bars(stride) => (index * stride, 0.0),
            Self::Subdivisions(divisions) => {
                let phase = (index.rem_euclid(divisions) as f64 / divisions as f64) * length;
                (index.div_euclid(divisions), phase.min(length.next_down()))
            }
        };
        Some((i64::try_from(bar).ok()?, phase))
    }
}

fn solve_musical(timebase: &Timebase, output: &mut RulerOutput<'_>) -> Result<()> {
    let tempo = &timebase.tempo_map;
    let meter = &timebase.time_sig_map;
    let mut start = tempo.tick_real_to_beat(output.viewport.start)?;
    let end = tempo.tick_real_to_beat(output.viewport.end)?;
    let mut next_tempo = tempo.points().partition_point(|point| point.beat <= start);
    let mut meter_index = meter.index_at_beat(start);
    loop {
        let tempo_cut = tempo
            .points()
            .get(next_tempo)
            .map_or(f64::INFINITY, |point| point.beat);
        let meter_cut = meter.start_beat(meter_index + 1).unwrap_or(f64::INFINITY);
        let next_cut = tempo_cut.min(meter_cut);
        let inclusive = end < next_cut;
        let stop = end.min(next_cut);
        let beats = BeatWindow {
            start,
            stop,
            inclusive,
        };
        emit_musical_grid(timebase, meter_index, beats, output)?;
        if inclusive {
            break;
        }
        start = stop;
        if tempo_cut <= stop {
            next_tempo += 1;
        }
        if meter_cut <= stop {
            meter_index += 1;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct BeatWindow {
    start: f64,
    stop: f64,
    inclusive: bool,
}

fn emit_musical_grid(
    timebase: &Timebase,
    meter_index: usize,
    window: BeatWindow,
    output: &mut RulerOutput<'_>,
) -> Result<()> {
    let tempo = &timebase.tempo_map;
    let meter = &timebase.time_sig_map;
    let signature = &meter.changes()[meter_index];
    let length = signature.bar_length();
    let notes = i128::from(signature.numerator);
    let bpm = tempo
        .bpm_at_beat(window.start)
        .max(tempo.bpm_at_beat(window.stop.next_down().max(window.start)));
    let bar_px =
        length * (tempo.ticks_per_second() as f64 * 60.0 / bpm) * output.viewport.px_per_tick;
    let limit = window.start.abs().max(window.stop.abs());
    let beat_ulp = limit.next_up() - limit;
    let min_spacing = output
        .viewport
        .tick_spacing()
        .max(bar_px * (beat_ulp / length));
    let mut step = MusicStep::Bars(1);
    // A stride spanning the complete i64 bar domain can only emit the origin.
    while bar_px * step.bar_units() < min_spacing
        && !matches!(step, MusicStep::Bars(stride) if stride >= 1_i128 << 64)
    {
        step = step.coarser(notes).0;
    }
    while let Some((finer, _)) = step.finer(notes) {
        if bar_px * finer.bar_units() < min_spacing {
            break;
        }
        step = finer;
    }
    let finer_ratio = step.finer(notes).map_or(2, |(_, ratio)| ratio);
    let (medium, medium_ratio) = step.coarser(notes);
    let (big, big_ratio) = medium.coarser(notes);
    let fade = Fade::new(
        bar_px * step.bar_units(),
        min_spacing,
        finer_ratio,
        [medium_ratio, big_ratio, big.coarser(notes).1],
    );
    let first = step.index_at(meter.beat_to_bar_beat(window.start)?, length);
    let last = step.index_at(meter.beat_to_bar_beat(window.stop)?, length);
    // One grid index of padding on either side covers rounding in the beat bounds.
    for index in first - 1..=last + 1 {
        let Some((bar, beat)) = step.bar_beat_at(index, length) else {
            continue;
        };
        let Ok(position) = meter.bar_beat_to_beat_hint(meter_index, bar, beat) else {
            continue;
        };
        if position < window.start
            || position > window.stop
            || (!window.inclusive && position >= window.stop)
        {
            continue;
        }
        if let Ok(tick) = tempo.beat_to_tick_real(position)
            && let Some(tick) = tick.round_tick()
        {
            output.emit(tick, RulerLabel::Musical { bar, beat }, index, fade);
        }
    }
    Ok(())
}
