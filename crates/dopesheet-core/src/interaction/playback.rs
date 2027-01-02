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

/// Independent counters for explicit transport commands. Ordinary advances,
/// including reverse traversal and whole laps, leave all four counters unchanged.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransportRevisions {
    /// Increments on every explicit seek, scrub, jump, or stop (even to the same tick).
    pub seek: u64,
    /// Increments when [`PlayState`] or playback speed changes.
    pub state: u64,
    /// Increments when [`LoopMode`] changes.
    pub loop_range: u64,
    /// Increments when playback is reset for a document reload.
    pub reset: u64,
}

/// Reason recorded alongside the latest explicit [`TransportRevisions::seek`] bump.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeekCause {
    Scrub,
    Programmatic,
    FrameStep,
    KeyJump,
    MarkerJump,
    RangeStart,
    RangeEnd,
    Stop,
}

fn bump(counter: &mut u64) {
    *counter = counter
        .checked_add(1)
        .expect("transport revision exhausted");
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackController {
    playhead: TickReal,
    state: PlayState,
    speed: f64,
    loop_mode: LoopMode,
    remembered_loop: Option<TickRange>,
    cursor_unstarted: bool,
    revisions: TransportRevisions,
    last_seek_cause: Option<SeekCause>,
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
            remembered_loop: None,
            cursor_unstarted: true,
            revisions: TransportRevisions {
                seek: 0,
                state: 0,
                loop_range: 0,
                reset: 0,
            },
            last_seek_cause: None,
        }
    }

    pub const fn playhead(&self) -> TickReal {
        self.playhead
    }
    pub const fn state(&self) -> PlayState {
        self.state
    }
    pub const fn speed(&self) -> f64 {
        self.speed
    }
    pub const fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }
    pub const fn loop_range(&self) -> Option<TickRange> {
        self.loop_mode.range()
    }
    /// Active loop range if enabled, or the remembered range kept across loop toggles.
    pub const fn loop_selection(&self) -> Option<TickRange> {
        match self.loop_mode.range() {
            Some(range) => Some(range),
            None => self.remembered_loop,
        }
    }
    pub const fn loop_enabled(&self) -> bool {
        self.loop_mode.range().is_some()
    }
    pub const fn is_playing(&self) -> bool {
        matches!(self.state, PlayState::Playing)
    }
    pub const fn cursor_unstarted(&self) -> bool {
        self.cursor_unstarted
    }
    pub const fn revisions(&self) -> TransportRevisions {
        self.revisions
    }
    pub const fn last_seek_cause(&self) -> Option<SeekCause> {
        self.last_seek_cause
    }

    /// Start a cold transport at zero. The reset revision invalidates all prior state.
    pub fn reset_for_reload(&mut self) {
        bump(&mut self.revisions.reset);
        *self = Self {
            revisions: self.revisions,
            ..Self::default()
        };
    }

    /// Follow a running clock without issuing transport commands.
    pub fn sync_progress_from(&mut self, other: &Self) {
        self.playhead = other.playhead;
        self.state = other.state;
        self.speed = other.speed;
        self.loop_mode = other.loop_mode;
        self.remembered_loop = other.remembered_loop;
        self.cursor_unstarted = other.cursor_unstarted;
    }

    /// Forward commands issued since the last observation of this clock.
    pub fn sync_commands_from(&mut self, other: &Self, observed: TransportRevisions) {
        let next = other.revisions;
        let advance = |counter: &mut u64, old: u64, new: u64| {
            *counter = counter
                .checked_add(new.saturating_sub(old))
                .expect("transport revision exhausted");
        };
        advance(&mut self.revisions.seek, observed.seek, next.seek);
        advance(&mut self.revisions.state, observed.state, next.state);
        advance(
            &mut self.revisions.loop_range,
            observed.loop_range,
            next.loop_range,
        );
        advance(&mut self.revisions.reset, observed.reset, next.reset);
        self.last_seek_cause = other.last_seek_cause;
        self.sync_progress_from(other);
    }

    /// Adopt another transport's values without importing its independent counters.
    pub fn adopt_state_preserving_revisions(&mut self, other: &Self) {
        if self.playhead != other.playhead
            || self.cursor_unstarted != other.cursor_unstarted
            || self.last_seek_cause != other.last_seek_cause
        {
            bump(&mut self.revisions.seek);
        }
        if self.state != other.state || self.speed.to_bits() != other.speed.to_bits() {
            bump(&mut self.revisions.state);
        }
        if self.loop_mode != other.loop_mode || self.remembered_loop != other.remembered_loop {
            bump(&mut self.revisions.loop_range);
        }
        *self = Self {
            revisions: self.revisions,
            ..*other
        };
    }

    pub fn set_speed(&mut self, speed: f64) {
        bump(&mut self.revisions.state);
        self.speed = speed;
    }

    pub fn play(&mut self) {
        bump(&mut self.revisions.state);
        self.state = PlayState::Playing;
    }

    pub fn pause(&mut self) {
        bump(&mut self.revisions.state);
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
        self.seek_with_cause(tick, SeekCause::Stop);
        self.cursor_unstarted = true;
    }

    pub fn set_loop_range(&mut self, range: Option<TickRange>) {
        bump(&mut self.revisions.loop_range);
        let non_empty = range.filter(|r| !r.is_empty());
        self.remembered_loop = non_empty.or_else(|| self.loop_selection());
        self.loop_mode = non_empty.map_or(LoopMode::None, LoopMode::Range);
    }

    /// Edits the remembered loop selection independently of whether looping is currently enabled.
    pub fn set_loop_selection(&mut self, range: Option<TickRange>) {
        bump(&mut self.revisions.loop_range);
        let non_empty = range.filter(|r| !r.is_empty());
        self.remembered_loop = non_empty;
        if self.loop_enabled() {
            self.loop_mode = non_empty.map_or(LoopMode::None, LoopMode::Range);
        }
    }

    /// Enables or disables playback looping while preserving the remembered range across clocks.
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        bump(&mut self.revisions.loop_range);
        self.remembered_loop = self.loop_selection();
        self.loop_mode = self
            .remembered_loop
            .filter(|_| enabled)
            .map_or(LoopMode::None, LoopMode::Range);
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
        let interval = EvalInterval {
            start: TickReal(start),
            delta: TickReal(end - start),
            loop_window: window,
            include_start_closed: core::mem::take(&mut self.cursor_unstarted),
            ..EvalInterval::default()
        };
        self.playhead = interval.normalized_destination();
        interval
    }

    /// Samples an absolute destination. Looping affects advances, and scrubbing may seek
    /// anywhere on the timeline. Seeking starts the cursor at the destination.
    pub fn seek(&mut self, target: TickReal) -> EvalInterval {
        self.seek_with_cause(target, SeekCause::Programmatic)
    }

    pub fn seek_with_cause(&mut self, target: TickReal, cause: SeekCause) -> EvalInterval {
        bump(&mut self.revisions.seek);
        self.last_seek_cause = Some(cause);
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
        Ok(self.seek_with_cause(tick.into(), SeekCause::FrameStep))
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
