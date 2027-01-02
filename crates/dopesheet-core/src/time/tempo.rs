use alloc::vec;
use alloc::vec::Vec;

use crate::error::{CoreError, Result};

use super::frame::validate_tick_rate;
use super::{FLICKS_PER_SECOND, TickReal};

/// Minimum validated BPM for [`TempoMap`] points.
pub const MIN_BPM: f64 = 0.01;
/// Maximum validated BPM for [`TempoMap`] points.
pub const MAX_BPM: f64 = 100_000.0;

/// Interpolation from a tempo point to its successor.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TempoCurve {
    #[default]
    Constant,
    LinearRamp,
}

/// Tempo control point at a quarter-note beat position.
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
        if !beat.is_finite() || !(MIN_BPM..=MAX_BPM).contains(&bpm) {
            return Err(CoreError::InvalidMusicalMap("invalid tempo point"));
        }
        Ok(Self { beat, bpm, curve })
    }
}

/// Segmented variable tempo map, with the first tempo point at tick zero.
/// Outside the control points the nearest endpoint BPM remains constant.
#[derive(Clone, PartialEq, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "TempoMapDto")
)]
pub struct TempoMap {
    points: Vec<TempoPoint>,
    ticks_per_second: i64,
    #[cfg_attr(feature = "serde", serde(skip))]
    segments: Vec<TempoSegment>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct TempoSegment {
    start_tick: TickReal,
    ramp: Option<Ramp>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Ramp {
    span: f64,
    bpm_delta: f64,
    end_log_ratio: f64,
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
            segments: vec![TempoSegment {
                start_tick: TickReal::ZERO,
                ramp: None,
            }],
        }
    }
}

impl TempoMap {
    /// Validates the definition and accumulates segment-local durations in `Q64.64`.
    pub fn try_new(ticks_per_second: i64, points: Vec<TempoPoint>) -> Result<Self> {
        validate_tick_rate(ticks_per_second)?;
        if points.is_empty() {
            return Err(CoreError::InvalidMusicalMap("missing tempo points"));
        }
        for point in &points {
            TempoPoint::try_new(point.beat, point.bpm, point.curve)?;
        }
        let scale = ticks_per_second as f64 * 60.0;
        let mut segments = Vec::with_capacity(points.len());
        let mut start_tick = TickReal::ZERO;
        for pair in points.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let span = end.beat - start.beat;
            if !span.is_finite() || span <= 0.0 {
                return Err(CoreError::InvalidMusicalMap("invalid tempo beat span"));
            }
            let ramp = Ramp::compile(start, end, span)?;
            let ticks = match ramp {
                Some(ramp) => ramp.ticks_at(scale, start.bpm, end.bpm, span),
                None => span * (scale / start.bpm),
            };
            let duration = TickReal::try_from_f64(ticks)?;
            if duration <= TickReal::ZERO {
                return Err(CoreError::InvalidMusicalMap(
                    "tempo segment below tick precision",
                ));
            }
            segments.push(TempoSegment { start_tick, ramp });
            start_tick = start_tick
                .checked_add(duration)
                .ok_or(CoreError::ArithmeticOverflow)?;
        }
        segments.push(TempoSegment {
            start_tick,
            ramp: None,
        });
        Ok(Self {
            points,
            ticks_per_second,
            segments,
        })
    }

    pub fn points(&self) -> &[TempoPoint] {
        &self.points
    }

    pub const fn ticks_per_second(&self) -> i64 {
        self.ticks_per_second
    }

    /// Projects a finite quarter-note beat position onto the fixed-point timeline.
    pub fn beat_to_tick_real(&self, beat: f64) -> Result<TickReal> {
        if !beat.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("tempo beat"));
        }
        let index = self.index_at_beat(beat);
        let point = self.points[index];
        let segment = self.segments[index];
        let elapsed = beat - point.beat;
        let scale = self.scale();
        let local_ticks = match segment.ramp.filter(|_| elapsed >= 0.0) {
            Some(ramp) => {
                let bpm = ramp.bpm_at(point, self.points[index + 1], beat);
                ramp.ticks_at(scale, point.bpm, bpm, elapsed)
            }
            None => elapsed * (scale / point.bpm),
        };
        segment
            .start_tick
            .checked_add(TickReal::try_from_f64(local_ticks)?)
            .ok_or(CoreError::ArithmeticOverflow)
    }

    /// Inverts the timeline using the fixed-point segment prefix before doing `f64` math.
    pub fn tick_real_to_beat(&self, tick: TickReal) -> Result<f64> {
        let index = self.index_at_tick(tick);
        let point = self.points[index];
        let segment = self.segments[index];
        let elapsed = tick.diff_f64(segment.start_tick);
        let scale = self.scale();
        let beats = match segment.ramp.filter(|_| elapsed >= 0.0) {
            Some(ramp) => ramp.beats_at(scale, point.bpm, elapsed),
            None => elapsed * (point.bpm / scale),
        };
        let mut beat = point.beat + beats;
        if let Some(next) = self.points.get(index + 1) {
            beat = beat.min(next.beat);
        }
        if !beat.is_finite() {
            return Err(CoreError::ArithmeticOverflow);
        }
        Ok(beat)
    }

    /// Returns the instantaneous BPM. A NaN beat returns NaN.
    pub fn bpm_at_beat(&self, beat: f64) -> f64 {
        if beat.is_nan() {
            return f64::NAN;
        }
        let index = self.index_at_beat(beat);
        let point = self.points[index];
        match self.segments[index].ramp.filter(|_| beat >= point.beat) {
            Some(ramp) => ramp.bpm_at(point, self.points[index + 1], beat),
            None => point.bpm,
        }
    }

    /// Returns the instantaneous BPM directly from segment-local time.
    pub fn bpm_at_tick(&self, tick: TickReal) -> f64 {
        let index = self.index_at_tick(tick);
        let segment = self.segments[index];
        let bpm = self.points[index].bpm;
        match segment.ramp.filter(|_| tick >= segment.start_tick) {
            Some(ramp) => {
                let elapsed = tick.diff_f64(segment.start_tick);
                let end_bpm = self.points[index + 1].bpm;
                (bpm * libm::exp(ramp.log_ratio_at_time(self.scale(), elapsed)))
                    .clamp(bpm.min(end_bpm), bpm.max(end_bpm))
            }
            None => bpm,
        }
    }

    /// Snaps to the nearer of the two surrounding grid beats in tick space.
    /// The grid is anchored at beat zero. Ties choose the earlier tick.
    pub fn snap_musical_tick(
        &self,
        candidate: TickReal,
        subdivision_beats: f64,
    ) -> Result<TickReal> {
        if !subdivision_beats.is_finite() || subdivision_beats <= 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain(
                "musical grid subdivision",
            ));
        }
        let grid_position = self.tick_real_to_beat(candidate)? / subdivision_beats;
        let earlier = self.beat_to_tick_real(libm::floor(grid_position) * subdivision_beats);
        let later = self.beat_to_tick_real(libm::ceil(grid_position) * subdivision_beats);
        match (earlier, later) {
            (Ok(a), Ok(b)) if candidate.diff_signed_u128(b).1 < candidate.diff_signed_u128(a).1 => {
                Ok(b)
            }
            (Ok(tick), _) | (_, Ok(tick)) => Ok(tick),
            (Err(error), Err(_)) => Err(error),
        }
    }

    fn index_at_beat(&self, beat: f64) -> usize {
        self.points
            .partition_point(|point| point.beat <= beat)
            .saturating_sub(1)
    }

    fn index_at_tick(&self, tick: TickReal) -> usize {
        self.segments
            .partition_point(|segment| segment.start_tick <= tick)
            .saturating_sub(1)
    }

    fn scale(&self) -> f64 {
        self.ticks_per_second as f64 * 60.0
    }
}

impl Ramp {
    fn compile(start: TempoPoint, end: TempoPoint, span: f64) -> Result<Option<Self>> {
        let bpm_delta = end.bpm - start.bpm;
        if start.curve == TempoCurve::Constant || bpm_delta == 0.0 {
            return Ok(None);
        }
        let end_log_ratio = log_bpm_ratio(bpm_delta / start.bpm, end.bpm, start.bpm);
        let exp_bound = libm::exp(end_log_ratio);
        if !exp_bound.is_finite() || exp_bound <= 0.0 {
            return Err(CoreError::InvalidMusicalMap(
                "tempo ramp exponential out of bounds",
            ));
        }
        Ok(Some(Self {
            span,
            bpm_delta,
            end_log_ratio,
        }))
    }

    fn bpm_at(self, start: TempoPoint, end: TempoPoint, beat: f64) -> f64 {
        let from_start = (beat - start.beat) / self.span;
        // Anchor close to the right endpoint to keep a small final BPM significant.
        let bpm = if from_start <= 0.5 {
            libm::fma(self.bpm_delta, from_start, start.bpm)
        } else {
            libm::fma(-self.bpm_delta, (end.beat - beat) / self.span, end.bpm)
        };
        bpm.clamp(start.bpm.min(end.bpm), start.bpm.max(end.bpm))
    }

    fn ticks_at(self, scale: f64, bpm0: f64, bpm: f64, beats: f64) -> f64 {
        let r = (beats / self.span) * (self.bpm_delta / bpm0);
        if r.abs() < 1e-6 {
            beats * (scale / bpm0) * log1p_over_r_taylor(r)
        } else {
            self.span * (scale / self.bpm_delta) * log_bpm_ratio(r, bpm, bpm0)
        }
    }

    fn log_ratio_at_time(self, scale: f64, ticks: f64) -> f64 {
        let x = (ticks / self.span) * (self.bpm_delta / scale);
        x.clamp(self.end_log_ratio.min(0.0), self.end_log_ratio.max(0.0))
    }

    fn beats_at(self, scale: f64, bpm0: f64, ticks: f64) -> f64 {
        let x = self.log_ratio_at_time(scale, ticks);
        let ratio = if x.abs() < 1e-6 {
            1.0 + x * (0.5 + x * (1.0 / 6.0 + x / 24.0))
        } else {
            libm::expm1(x) / x
        };
        (ticks * (bpm0 / scale) * ratio).min(self.span)
    }
}

fn log1p_over_r_taylor(r: f64) -> f64 {
    1.0 + r * (-0.5 + r * (1.0 / 3.0 - r * 0.25))
}

fn log_bpm_ratio(r: f64, bpm: f64, bpm0: f64) -> f64 {
    if r.abs() < 1e-6 {
        r * log1p_over_r_taylor(r)
    } else if r.abs() < 0.25 {
        libm::log1p(r)
    } else {
        libm::log(bpm / bpm0)
    }
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct TempoMapDto {
    points: Vec<TempoPoint>,
    ticks_per_second: i64,
}

#[cfg(feature = "serde")]
impl TryFrom<TempoMapDto> for TempoMap {
    type Error = CoreError;

    fn try_from(dto: TempoMapDto) -> Result<Self> {
        Self::try_new(dto.ticks_per_second, dto.points)
    }
}

#[cfg(test)]
mod monotonicity_tests {
    use super::*;

    #[test]
    fn tick_real_to_beat_is_monotonic_across_constant_segment_boundaries() {
        for bpm in [93.333_333_333_333_33, 137.0, 173.7, 299.97, 71.111_111_1] {
            let map = TempoMap::try_new(
                FLICKS_PER_SECOND,
                vec![
                    TempoPoint::try_new(0.0, bpm, TempoCurve::Constant).unwrap(),
                    TempoPoint::try_new(17.0, 120.0, TempoCurve::Constant).unwrap(),
                    TempoPoint::try_new(41.0, 88.3, TempoCurve::Constant).unwrap(),
                ],
            )
            .unwrap();
            for boundary in [17.0, 41.0] {
                let exact_tick = map.beat_to_tick_real(boundary).unwrap();
                let before = TickReal(exact_tick.raw_q64_64() - 1);
                let b_before = map.tick_real_to_beat(before).unwrap();
                let b_at = map.tick_real_to_beat(exact_tick).unwrap();
                assert!(
                    b_before <= b_at,
                    "non-monotonic constant boundary at bpm={bpm}, beat={boundary}: {b_before} > {b_at}"
                );
            }
        }
    }
}
