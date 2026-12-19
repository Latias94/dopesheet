//! Clip-local fade domains and directed overlap envelopes.

use super::TransitionCurve;
use crate::{ClipId, CoreError, Result, Tick, TickReal};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FadeCurve {
    #[default]
    Linear,
    SmoothStep,
    CubicBezier {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Exponential {
        exponent: f64,
    },
}

impl From<TransitionCurve> for FadeCurve {
    fn from(curve: TransitionCurve) -> Self {
        match curve {
            TransitionCurve::Linear => Self::Linear,
            TransitionCurve::SmoothStep => Self::SmoothStep,
        }
    }
}

impl FadeCurve {
    pub fn validate(&self) -> Result<()> {
        let valid = match *self {
            Self::Linear | Self::SmoothStep => true,
            Self::CubicBezier { x1, y1, x2, y2 } => [x1, y1, x2, y2]
                .into_iter()
                .all(|v| (0.0..=1.0).contains(&v)),
            Self::Exponential { exponent } => exponent.is_finite() && exponent > 0.0,
        };
        if !valid {
            return Err(CoreError::NonFiniteOrOutOfDomain("fade curve"));
        }
        Ok(())
    }

    pub fn evaluate(&self, progress: f64) -> f64 {
        if progress <= 0.0 {
            return 0.0;
        }
        if progress >= 1.0 {
            return 1.0;
        }
        match *self {
            Self::Linear => progress,
            Self::SmoothStep => TransitionCurve::SmoothStep.right_weight(progress),
            Self::CubicBezier { x1, y1, x2, y2 } => {
                crate::curve::unit_bezier(x1, y1, x2, y2, progress)
            }
            Self::Exponential { exponent } => libm::pow(progress, exponent),
        }
    }
}

/// The domain can start before zero or extend beyond the visible interval.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FadeEnvelope {
    pub start: Tick,
    pub duration: Tick,
    pub curve: FadeCurve,
}

impl FadeEnvelope {
    pub fn validate(&self) -> Result<()> {
        if self.duration <= Tick::ZERO {
            return Err(CoreError::EditRejected("nonpositive fade duration"));
        }
        self.curve.validate()
    }

    /// Evaluates the rising curve at a clip- or overlap-local coordinate.
    pub fn evaluate_progress(&self, local_time: TickReal) -> f64 {
        self.evaluate(local_time, false)
    }

    fn evaluate(&self, local_time: TickReal, reverse: bool) -> f64 {
        // Unsigned Q64.64 distances span the entire signed coordinate domain.
        let start = TickReal::from_tick(self.start);
        let width = TickReal::from_tick(self.duration).raw_q64_64() as u128;
        let elapsed = if local_time <= start {
            0
        } else {
            local_time
                .raw_q64_64()
                .abs_diff(start.raw_q64_64())
                .min(width)
        };
        // Reverse before rounding to retain a short tail on a very long fade.
        let offset = if reverse { width - elapsed } else { elapsed };
        self.curve.evaluate(offset as f64 / width as f64)
    }

    pub fn shift_checked(&self, consumed_local: Tick) -> Result<Self> {
        self.shift_wide(i128::from(consumed_local.0))
    }

    pub(crate) fn shift_wide(&self, consumed_local: i128) -> Result<Self> {
        let start = i64::try_from(i128::from(self.start.0) - consumed_local)
            .map_err(|_| CoreError::ArithmeticOverflow)?;
        Ok(Self {
            start: Tick(start),
            ..*self
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ClipFades {
    pub incoming: Option<FadeEnvelope>,
    pub outgoing: Option<FadeEnvelope>,
}

impl ClipFades {
    pub const fn none() -> Self {
        Self {
            incoming: None,
            outgoing: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        for fade in self.incoming.iter().chain(&self.outgoing) {
            fade.validate()?;
        }
        Ok(())
    }

    pub fn from_legacy_durations(
        clip_duration: Tick,
        fade_in: Tick,
        fade_out: Tick,
    ) -> Result<Self> {
        if [fade_in, fade_out]
            .into_iter()
            .any(|d| d < Tick::ZERO || d > clip_duration)
        {
            return Err(CoreError::EditRejected("invalid clip duration or fades"));
        }
        let linear = |start, duration| {
            (duration != Tick::ZERO).then_some(FadeEnvelope {
                start,
                duration,
                curve: FadeCurve::Linear,
            })
        };
        Ok(Self {
            incoming: linear(Tick::ZERO, fade_in),
            outgoing: linear(Tick(clip_duration.0 - fade_out.0), fade_out),
        })
    }

    /// Distance from the head to the end of the incoming ramp.
    pub fn legacy_fade_in(&self) -> Tick {
        self.incoming.map_or(Tick::ZERO, |fade| {
            Tick(fade.start.0.saturating_add(fade.duration.0).max(0))
        })
    }

    /// Distance from the outgoing ramp start to the tail.
    pub fn legacy_fade_out(&self, clip_duration: Tick) -> Tick {
        self.outgoing.map_or(Tick::ZERO, |fade| {
            Tick(clip_duration.0.saturating_sub(fade.start.0).max(0))
        })
    }

    pub fn evaluate_weight(&self, local_time: TickReal) -> f64 {
        let incoming = self
            .incoming
            .map_or(1.0, |fade| fade.evaluate_progress(local_time));
        let outgoing = self
            .outgoing
            .map_or(1.0, |fade| fade.evaluate(local_time, true));
        incoming.min(outgoing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TransitionEnvelope {
    pub phase: FadeEnvelope,
    pub rising_clip: ClipId,
}

impl TransitionEnvelope {
    pub fn from_legacy_curve(
        overlap_duration: Tick,
        curve: TransitionCurve,
        rising_clip: ClipId,
    ) -> Result<Self> {
        let phase = FadeEnvelope {
            start: Tick::ZERO,
            duration: overlap_duration,
            curve: curve.into(),
        };
        phase.validate()?;
        Ok(Self { phase, rising_clip })
    }

    pub fn evaluate_rising_weight(&self, overlap_local_time: TickReal) -> f64 {
        self.phase.evaluate_progress(overlap_local_time)
    }

    pub const fn legacy_curve(&self) -> Option<TransitionCurve> {
        match self.phase.curve {
            FadeCurve::Linear => Some(TransitionCurve::Linear),
            FadeCurve::SmoothStep => Some(TransitionCurve::SmoothStep),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_progress_uses_local_distances_even_at_tick_extremes() {
        let phase = FadeEnvelope {
            start: Tick(i64::MAX - 1),
            duration: Tick(2),
            curve: FadeCurve::Exponential { exponent: 2.0 },
        };
        let sample = TickReal(TickReal::from_tick(phase.start).0 + (1_i128 << 63));
        assert_eq!(phase.evaluate_progress(sample), 0.0625);
        assert_eq!(phase.evaluate_progress(Tick::MIN.into()), 0.0);
        assert!(phase.shift_checked(Tick(-2)).is_err());
        let shifted = phase.shift_checked(phase.start).unwrap();
        assert_eq!(shifted.start, Tick::ZERO);
        assert_eq!(shifted.evaluate_progress(Tick(2).into()), 1.0);
        let early = FadeEnvelope {
            start: Tick::MIN,
            ..shifted
        };
        assert!(early.shift_checked(Tick(1)).is_err());
        assert_eq!(early.evaluate_progress(Tick::MAX.into()), 1.0);
        let fades = ClipFades {
            incoming: None,
            outgoing: Some(shifted),
        };
        assert_eq!(fades.evaluate_weight(Tick(1).into()), 0.25);
    }

    #[test]
    fn curves_validate_and_follow_the_unit_cubic() {
        for exponent in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
            assert!(FadeCurve::Exponential { exponent }.validate().is_err());
        }
        for x1 in [f64::NAN, -0.01, 1.1] {
            assert!(
                FadeCurve::CubicBezier {
                    x1,
                    x2: 0.5,
                    y1: 0.0,
                    y2: 1.0
                }
                .validate()
                .is_err()
            );
        }
        let curve = FadeCurve::CubicBezier {
            x1: 1.0,
            x2: 0.0,
            y1: 0.0,
            y2: 1.0,
        };
        curve.validate().unwrap();
        let mut previous = 0.0;
        for i in 0..=128 {
            let value = curve.evaluate(f64::from(i) / 128.0);
            assert!((previous..=1.0).contains(&value));
            previous = value;
        }
        assert!((curve.evaluate(0.4375) - 0.15625).abs() < 1e-10);
        let legacy = ClipFades::from_legacy_durations(Tick(10), Tick(8), Tick(8)).unwrap();
        assert_eq!(legacy.evaluate_weight(Tick(5).into()), 0.625);
        for bad in [Tick(-1), Tick(11)] {
            assert!(ClipFades::from_legacy_durations(Tick(10), bad, Tick::ZERO).is_err());
            assert!(ClipFades::from_legacy_durations(Tick(10), Tick::ZERO, bad).is_err());
        }
    }
}
