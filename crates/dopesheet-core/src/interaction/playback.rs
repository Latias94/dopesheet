//! Clock-free playback. The caller supplies elapsed ticks.

use crate::error::{CoreError, Result};
use crate::eval::{EvalInterval, TraversalMode};
use crate::time::{Tick, TickRange, TickReal, Timebase};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlayState {
    #[default]
    Paused,
    Playing,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LoopMode {
    #[default]
    None,
    Range(TickRange),
}

impl LoopMode {
    pub const fn range(self) -> Option<TickRange> {
        match self {
            Self::Range(range) if !range.is_empty() => Some(range),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackController {
    pub playhead: TickReal,
    pub state: PlayState,
    pub speed: f64,
    pub loop_mode: LoopMode,
    pub cursor_unstarted: bool,
}

impl Default for PlaybackController {
    fn default() -> Self {
        Self::new(TickReal::ZERO)
    }
}

impl PlaybackController {
    pub const fn new(playhead: TickReal) -> Self {
        Self {
            playhead,
            state: PlayState::Paused,
            speed: 1.0,
            loop_mode: LoopMode::None,
            cursor_unstarted: true,
        }
    }

    pub fn play(&mut self) {
        self.state = PlayState::Playing;
    }

    pub fn pause(&mut self) {
        self.state = PlayState::Paused;
    }

    pub fn toggle(&mut self) {
        match self.state {
            PlayState::Paused => self.play(),
            PlayState::Playing => self.pause(),
        }
    }

    /// Rearm initial marker dispatch at the new starting position.
    pub fn stop_at(&mut self, tick: TickReal) {
        self.pause();
        self.playhead = tick;
        self.cursor_unstarted = true;
    }

    pub fn set_loop_range(&mut self, range: Option<TickRange>) {
        self.loop_mode = range.map_or(LoopMode::None, LoopMode::Range);
    }

    pub fn step_seconds(&mut self, dt_secs: f64, ticks_per_second: i64) -> Result<EvalInterval> {
        if !dt_secs.is_finite() || dt_secs < 0.0 || ticks_per_second <= 0 {
            return Err(CoreError::NonFiniteOrOutOfDomain(
                "playback duration or tick rate",
            ));
        }
        Ok(self.step(TickReal::try_from_f64(dt_secs * ticks_per_second as f64)?))
    }

    /// Advances only while playing. The interval retains whole laps while the playhead wraps.
    /// Finite advances are bounded by the representable traversal domain. A nonfinite speed
    /// advances by zero ticks.
    pub fn step(&mut self, dt_ticks: TickReal) -> EvalInterval {
        if self.state == PlayState::Paused {
            return EvalInterval {
                start: self.playhead,
                ..EvalInterval::default()
            };
        }
        let delta = if self.speed.is_finite() {
            dt_ticks.checked_mul_f64(self.speed).unwrap_or_else(|| {
                if (dt_ticks.0 < 0) ^ self.speed.is_sign_negative() {
                    TickReal(i128::MIN)
                } else {
                    TickReal(i128::MAX)
                }
            })
        } else {
            TickReal::ZERO
        };
        let window = self.loop_mode.range();
        let (start, end) = window.map_or_else(
            || (self.playhead.0, self.playhead.0.saturating_add(delta.0)),
            |range| loop_traversal(self.playhead, delta, range),
        );
        self.playhead = window.map_or(TickReal(end), |range| {
            let origin = TickReal::from_tick(range.start()).0;
            let period = TickReal::from_tick(range.duration()).0;
            TickReal(origin + residue(end, origin, period))
        });
        EvalInterval {
            start: TickReal(start),
            delta: TickReal(end - start),
            loop_window: window,
            include_start_closed: core::mem::take(&mut self.cursor_unstarted),
            ..EvalInterval::default()
        }
    }

    /// Samples an absolute destination. Looping affects advances, and scrubbing may seek
    /// anywhere on the timeline. Seeking starts the cursor at the destination.
    pub fn seek(&mut self, target: TickReal) -> EvalInterval {
        let start = core::mem::replace(&mut self.playhead, target);
        self.cursor_unstarted = false;
        let (start, delta) = target
            .checked_sub(start)
            .map_or((target, TickReal::ZERO), |delta| (start, delta));
        EvalInterval {
            start,
            delta,
            mode: TraversalMode::Seek,
            ..EvalInterval::default()
        }
    }

    /// Seeks by a signed number of frames from the closest display frame.
    pub fn step_frame(&mut self, timebase: &Timebase, delta_frames: i64) -> Result<EvalInterval> {
        let frame = nearest_frame(timebase, self.playhead)?
            .checked_add(delta_frames)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let tick = timebase
            .frame_rate
            .frame_to_tick(frame, timebase.ticks_per_second)?;
        Ok(self.seek(tick.into()))
    }
}

// Resolve the rational frame coordinate using the integer tick and fractional limb separately.
// This keeps the sub-frame decision exact even near the edges of the Tick domain.
pub(super) fn nearest_frame(timebase: &Timebase, position: TickReal) -> Result<i64> {
    if timebase.ticks_per_second <= 0 {
        return Err(CoreError::NonFiniteOrOutOfDomain("ticks per second"));
    }
    let num = i128::from(timebase.frame_rate.num());
    let den = i128::from(timebase.ticks_per_second) * i128::from(timebase.frame_rate.den());
    let whole = i128::from(position.floor_tick().0) * num;
    let fraction = i128::from(position.0 as u64) * num;
    let remainder = whole.rem_euclid(den) + (fraction >> TickReal::FRAC_BITS);
    let quotient = whole.div_euclid(den) + remainder / den;
    let remainder = 2 * (remainder % den);
    let frac = fraction as u64;
    let round_up = remainder > den
        || (remainder == den && (frac != 0 || position.0 >= 0))
        || (remainder + 1 == den && (frac > (1 << 63) || (frac == (1 << 63) && position.0 >= 0)));
    i64::try_from(quotient + i128::from(round_up)).map_err(|_| CoreError::ArithmeticOverflow)
}

fn residue(time: i128, origin: i128, period: i128) -> i128 {
    (time.rem_euclid(period) - origin.rem_euclid(period)).rem_euclid(period)
}

fn loop_traversal(playhead: TickReal, delta: TickReal, window: TickRange) -> (i128, i128) {
    let origin = TickReal::from_tick(window.start()).0;
    let period = TickReal::from_tick(window.duration()).0;
    let mut start = origin + residue(playhead.0, origin, period);
    // EvalInterval carries both a representable absolute endpoint and signed i64 lap counts.
    // Shift the whole traversal by an integral number of laps if either bound requires it.
    let lap_bound = |lap: i64, last: bool| {
        let duration = i128::from(window.duration().0);
        let whole = i128::from(window.start().0) + i128::from(lap) * duration;
        let edge = if last { whole + duration - 1 } else { whole };
        TickReal::from_tick(Tick(
            edge.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
        ))
        .0 | if last { i128::from(u64::MAX) } else { 0 }
    };
    let min = lap_bound(i64::MIN, false);
    let max = lap_bound(i64::MAX, true);
    if delta.0 >= 0 {
        let limit = max.saturating_sub(delta.0);
        if start > limit {
            start = limit
                .checked_sub(residue(limit, start, period))
                .filter(|&rebased| rebased >= min)
                .unwrap_or_else(|| min + residue(start, min, period));
        }
    } else {
        let limit = min.saturating_sub(delta.0);
        if start < limit {
            start = limit
                .checked_add(residue(start, limit, period))
                .filter(|&rebased| rebased <= max)
                .unwrap_or_else(|| max - residue(max, start, period));
        }
    }
    (start, start.saturating_add(delta.0).clamp(min, max))
}
