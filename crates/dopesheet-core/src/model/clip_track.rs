//! Clip placement, source-time maps, and crossfade edges.

use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::id::{ClipId, LinkGroupId, PayloadId, ScalarCurveRef, TrackId, TransitionId};
use crate::time::{FrameRate, Tick, TickRange, TickReal};

use super::{
    ClipFades, CurveSamples, CurveTrack, TransitionEnvelope,
    scale::{scale_offset, scale_sum},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClipPlacementPolicy {
    #[default]
    StrictNonOverlapping,
    AllowCrossfadeOverlap,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClipTimeWarp {
    /// Source ticks per local tick, including zero (freeze) and negative (reverse).
    Linear(f64),
    /// A raw scalar curve of source-tick offsets sampled at `warp_phase_offset + u`.
    /// Holds endpoints and ignores the curve's modifiers and extrapolation settings.
    Curve(ScalarCurveRef),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClipLoopMode {
    #[default]
    Clamp,
    Loop,
    PingPong,
}

/// A folded media coordinate and the outgoing lap that owns it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FoldedMediaSample {
    pub folded: TickReal,
    pub lap: i128,
    pub reversed: bool,
}

/// Folds an unfolded media coordinate into a media span with half-open lap ownership.
/// Loop laps own `[lo, hi)`. Ping-pong laps alternate `[lo, hi)` and `(lo, hi]`.
pub fn fold_media_tick(
    unfolded: TickReal,
    lo: Tick,
    hi: Tick,
    mode: ClipLoopMode,
) -> Result<FoldedMediaSample> {
    let span = hi.diff_i128(lo);
    if span < 0 || (span == 0 && mode != ClipLoopMode::Clamp) {
        return Err(CoreError::EditRejected("invalid media loop span"));
    }
    if mode == ClipLoopMode::Clamp {
        return Ok(FoldedMediaSample {
            folded: unfolded.clamp(lo.into(), hi.into()),
            lap: 0,
            reversed: false,
        });
    }
    // Integer media endpoints let the floor limb carry the signed quotient.
    // Its fractional limb cannot cross a lap boundary, even at the i64 extremes.
    let elapsed = unfolded.floor_tick().diff_i128(lo);
    let lap = elapsed.div_euclid(span);
    let remainder = elapsed.rem_euclid(span);
    let fraction = i128::from(unfolded.0 as u64);
    let reversed = mode == ClipLoopMode::PingPong && lap & 1 != 0;
    let folded = if reversed {
        TickReal(((i128::from(hi.0) - remainder) << TickReal::FRAC_BITS) - fraction)
    } else {
        TickReal(((i128::from(lo.0) + remainder) << TickReal::FRAC_BITS) + fraction)
    };
    Ok(FoldedMediaSample {
        folded,
        lap,
        reversed,
    })
}

/// Canonical clip placement and source mapping. The document assigns `id` on insertion.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Clip {
    pub id: ClipId,
    pub start: Tick,
    pub duration: Tick,
    pub source_in: Tick,
    pub source_rate: FrameRate,
    pub available_range: Option<TickRange>,
    pub warp_phase_offset: Tick,
    pub time_warp: ClipTimeWarp,
    #[cfg_attr(feature = "serde", serde(default))]
    pub loop_mode: ClipLoopMode,
    pub fades: ClipFades,
    pub link_group: Option<LinkGroupId>,
    pub payload: PayloadId,
}

impl Clip {
    pub fn new(
        placement: TickRange,
        source_in: Tick,
        source_rate: FrameRate,
        payload: PayloadId,
    ) -> Result<Self> {
        let clip = Self {
            id: ClipId::from_raw(0, 0),
            start: placement.start(),
            duration: placement.duration(),
            source_in,
            source_rate,
            available_range: None,
            warp_phase_offset: Tick::ZERO,
            time_warp: ClipTimeWarp::Linear(1.0),
            loop_mode: ClipLoopMode::Clamp,
            fades: ClipFades::none(),
            link_group: None,
            payload,
        };
        clip.validate_placement()?;
        Ok(clip)
    }

    pub fn range(&self) -> Result<TickRange> {
        TickRange::try_new(self.start, self.duration)
    }

    pub fn fade_in_duration(&self) -> Tick {
        self.fades.legacy_fade_in()
    }

    pub fn fade_out_duration(&self) -> Tick {
        self.fades.legacy_fade_out(self.duration)
    }

    /// Whether the v1 duration pair can reproduce both complete envelopes.
    pub fn has_legacy_fades(&self) -> bool {
        ClipFades::from_legacy_durations(
            self.duration,
            self.fade_in_duration(),
            self.fade_out_duration(),
        ) == Ok(self.fades)
    }

    pub fn set_legacy_fades(&mut self, fade_in: Tick, fade_out: Tick) -> Result<()> {
        self.fades = ClipFades::from_legacy_durations(self.duration, fade_in, fade_out)?;
        Ok(())
    }

    /// Resize a fade while preserving its curve and phase. An aligned outgoing
    /// fade stays anchored to the tail. A zero duration removes the fade.
    pub fn set_fade_duration(&mut self, incoming: bool, duration: Tick) -> Result<()> {
        let slot = if incoming {
            &mut self.fades.incoming
        } else {
            &mut self.fades.outgoing
        };
        if duration == Tick::ZERO {
            *slot = None;
            return Ok(());
        }
        let mut fade = slot.unwrap_or(crate::FadeEnvelope {
            start: if incoming { Tick::ZERO } else { self.duration },
            duration: Tick::ZERO,
            curve: crate::FadeCurve::Linear,
        });
        if !incoming && fade.start.checked_add(fade.duration) == Some(self.duration) {
            fade.start = self
                .duration
                .checked_sub(duration)
                .ok_or(CoreError::ArithmeticOverflow)?;
        }
        fade.duration = duration;
        fade.validate()?;
        *slot = Some(fade);
        Ok(())
    }

    pub fn set_legacy_fade_in(&mut self, duration: Tick) -> Result<()> {
        self.fades.incoming =
            ClipFades::from_legacy_durations(self.duration, duration, Tick::ZERO)?.incoming;
        Ok(())
    }

    pub fn set_legacy_fade_out(&mut self, duration: Tick) -> Result<()> {
        self.fades.outgoing =
            ClipFades::from_legacy_durations(self.duration, Tick::ZERO, duration)?.outgoing;
        Ok(())
    }

    #[cfg(feature = "edit")]
    pub(crate) fn refit_legacy_fades(&mut self, original: &Self) -> Result<()> {
        self.set_legacy_fades(
            original.fade_in_duration().min(self.duration),
            original.fade_out_duration().min(self.duration),
        )
    }

    pub(super) fn validate_placement(&self) -> Result<TickRange> {
        let range = self.range()?;
        self.fades.validate()?;
        if range.is_empty() {
            return Err(CoreError::EditRejected("invalid clip duration or fades"));
        }
        FrameRate::try_new(self.source_rate.num(), self.source_rate.den())?;
        Ok(range)
    }

    /// The source map `source_in + warp(warp_phase_offset + u)`, in canonical source ticks.
    ///
    /// A curve warp holds its raw boundary values and requires the resolved scalar track.
    pub fn source_tick_at(&self, u: TickReal, warp_curve: Option<&CurveTrack>) -> Result<TickReal> {
        self.source_tick_at_samples(
            u,
            warp_curve.map(|curve| (curve.samples(), curve.default_value())),
        )
    }

    pub(crate) fn source_tick_at_samples(
        &self,
        u: TickReal,
        warp: Option<(CurveSamples<'_>, f64)>,
    ) -> Result<TickReal> {
        let origin = TickReal::from_tick(self.source_in).raw_q64_64();
        let phase = TickReal::from_tick(self.warp_phase_offset).raw_q64_64();
        let local = u.raw_q64_64();
        let source = match self.time_warp {
            ClipTimeWarp::Linear(speed) => scale_sum(origin, phase, local, speed)?,
            ClipTimeWarp::Curve(_) => {
                let position = TickReal(
                    phase
                        .checked_add(local)
                        .ok_or(CoreError::ArithmeticOverflow)?,
                );
                let (samples, default) = warp.ok_or(CoreError::InvalidHandle("clip warp curve"))?;
                let offset = samples.held_value_at(position, default);
                scale_offset(origin, TickReal::from_tick(Tick(1)).raw_q64_64(), offset)?
            }
        };
        Ok(TickReal(source))
    }

    /// Samples the same source map in fractional media frames at the native source rate.
    pub fn source_frame_at(
        &self,
        u: TickReal,
        warp_curve: Option<&CurveTrack>,
        ticks_per_second: i64,
    ) -> Result<f64> {
        if ticks_per_second <= 0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("ticks per second"));
        }
        let rate = FrameRate::try_new(self.source_rate.num(), self.source_rate.den())?;
        let source = self.source_tick_at(u, warp_curve)?.diff_f64(TickReal::ZERO);
        Ok(source / ticks_per_second as f64 * f64::from(rate.num()) / f64::from(rate.den()))
    }

    /// Validates placement and the entire closed source image of the clip.
    pub fn validate_clip_source_bounds(&self, warp_curve: Option<&CurveTrack>) -> Result<()> {
        self.validate_placement()?;
        self.validate_source_window(Tick::ZERO, self.duration, warp_curve)
    }

    pub(crate) fn loop_range(&self) -> Result<Option<TickRange>> {
        if self.loop_mode == ClipLoopMode::Clamp {
            return Ok(None);
        }
        self.available_range
            .filter(|range| !range.is_empty())
            .map(Some)
            .ok_or(CoreError::EditRejected(
                "repeating clip requires a nonempty media range",
            ))
    }

    /// Validates a clip-local source window, including windows extended for transition handles.
    /// Clamp checks media containment and permits equality at the exclusive media endpoint.
    /// Repeating clips can traverse any representable unfolded source window.
    pub fn validate_source_window(
        &self,
        min: Tick,
        max: Tick,
        warp_curve: Option<&CurveTrack>,
    ) -> Result<()> {
        if min > max {
            return Err(CoreError::EditRejected("reversed clip source window"));
        }
        let (lo, hi) = self.unfolded_source_bounds(min, max, warp_curve)?;
        self.validate_unfolded_range(lo, hi)
    }

    /// Validates precomputed curve-warp offset bounds for this clip without rescanning the warp curve.
    pub(crate) fn validate_precomputed_curve_bounds(
        &self,
        bounds: crate::curve::SpanValueBounds,
    ) -> Result<()> {
        let origin = TickReal::from_tick(self.source_in).raw_q64_64();
        let unit = TickReal::from_tick(Tick(1)).raw_q64_64();
        let lo = TickReal(scale_offset(origin, unit, bounds.min_v)?);
        let hi = TickReal(scale_offset(origin, unit, bounds.max_v)?);
        self.validate_unfolded_range(lo, hi)
    }

    fn validate_unfolded_range(&self, lo: TickReal, hi: TickReal) -> Result<()> {
        if self.loop_range()?.is_none()
            && let Some(available) = self.available_range
            && (available.is_empty()
                || lo < available.start().into()
                || hi > available.end().into())
        {
            return Err(CoreError::EditRejected(
                "clip source window exceeds available media",
            ));
        }
        Ok(())
    }

    fn unfolded_source_bounds(
        &self,
        min: Tick,
        max: Tick,
        warp_curve: Option<&CurveTrack>,
    ) -> Result<(TickReal, TickReal)> {
        Ok(match self.time_warp {
            ClipTimeWarp::Linear(_) => {
                let a = self.source_tick_at(min.into(), None)?;
                let b = self.source_tick_at(max.into(), None)?;
                (a.min(b), a.max(b))
            }
            ClipTimeWarp::Curve(_) => {
                let curve = warp_curve.ok_or(CoreError::InvalidHandle("clip warp curve"))?;
                let start = self
                    .warp_phase_offset
                    .checked_add(min)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                let end = self
                    .warp_phase_offset
                    .checked_add(max)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                let bounds = curve
                    .samples()
                    .held_range_bounds(start.into(), end.into(), curve.default_value())
                    .ok_or(CoreError::InvariantViolation("invalid warp bounds window"))?;
                let origin = TickReal::from_tick(self.source_in).raw_q64_64();
                let unit = TickReal::from_tick(Tick(1)).raw_q64_64();
                (
                    TickReal(scale_offset(origin, unit, bounds.min_v)?),
                    TickReal(scale_offset(origin, unit, bounds.max_v)?),
                )
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TransitionCurve {
    #[default]
    Linear,
    SmoothStep,
}

impl TransitionCurve {
    /// Weight of the right clip at normalized overlap progress.
    pub fn right_weight(self, progress: f64) -> f64 {
        let u = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => u,
            Self::SmoothStep => u * u * (3.0 - 2.0 * u),
        }
    }
}

/// The sole transition for an overlapping clip pair on a track.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CrossfadeEdge {
    pub id: TransitionId,
    pub track: TrackId,
    pub left_clip: ClipId,
    pub right_clip: ClipId,
    pub envelope: TransitionEnvelope,
}

impl CrossfadeEdge {
    /// Legacy display projection. Custom curves have a linear fallback.
    pub fn curve(&self) -> TransitionCurve {
        self.envelope.legacy_curve().unwrap_or_default()
    }

    pub(super) fn has_legacy_envelope(&self, overlap_duration: Tick) -> bool {
        self.envelope.legacy_curve().is_some()
            && self.rising_clip() == self.right_clip
            && self.envelope.phase.start == Tick::ZERO
            && self.envelope.phase.duration == overlap_duration
    }

    pub const fn rising_clip(&self) -> ClipId {
        self.envelope.rising_clip
    }
}

/// A stable group of linked clips, potentially across tracks.
#[derive(Clone, Debug, Default)]
pub struct LinkGroup {
    pub(super) clips: Vec<ClipId>,
}

impl LinkGroup {
    pub fn clips(&self) -> &[ClipId] {
        &self.clips
    }
}

/// Sorted clip IDs and their derived half-open active-interval index.
#[derive(Clone, Debug, Default)]
pub struct ClipTrack {
    pub(super) policy: ClipPlacementPolicy,
    pub(super) clips: Vec<ClipId>,
    pub(super) starts: Vec<Tick>,
    pub(super) ends: Vec<Tick>,
    pub(super) max_end: Vec<Tick>,
}

impl ClipTrack {
    pub fn new(policy: ClipPlacementPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }

    pub const fn policy(&self) -> ClipPlacementPolicy {
        self.policy
    }

    pub fn clips(&self) -> &[ClipId] {
        &self.clips
    }

    pub fn max_end(&self) -> &[Tick] {
        &self.max_end
    }

    /// Returns active dense clip indices in start order in `O(log N + k)`.
    pub fn query_active_indices<T: Into<TickReal>>(
        &self,
        tick: T,
    ) -> impl Iterator<Item = usize> + use<T> {
        let tick = tick.into();
        let upper = self
            .starts
            .partition_point(|&start| TickReal::from_tick(start) <= tick);
        let first = self.max_end[..upper].partition_point(|&end| TickReal::from_tick(end) <= tick);
        let earliest = (first < upper).then_some(first);
        // If two earlier clips survived until this tick, the latest start would have formed
        // a triple overlap. Consequently the latest clip is the only possible second hit.
        let latest = upper
            .checked_sub(1)
            .filter(|&index| index > first && TickReal::from_tick(self.ends[index]) > tick);
        [earliest, latest].into_iter().flatten()
    }

    /// Candidates intersecting a closed query window, in placement start order.
    pub(crate) fn intersecting_indices(
        &self,
        lo: TickReal,
        hi: TickReal,
    ) -> impl Iterator<Item = usize> + '_ {
        let upper = self
            .starts
            .partition_point(|&start| TickReal::from_tick(start) <= hi);
        let first = self.max_end[..upper].partition_point(|&end| TickReal::from_tick(end) <= lo);
        (first..upper).filter(move |&index| TickReal::from_tick(self.ends[index]) > lo)
    }

    pub(super) fn rebuild(
        policy: ClipPlacementPolicy,
        mut intervals: Vec<(ClipId, TickRange)>,
    ) -> Result<(Self, Vec<(ClipId, ClipId)>)> {
        intervals.sort_unstable_by_key(|&(id, range)| (range.start(), id));
        let mut track = Self::new(policy);
        let mut boundaries = Vec::with_capacity(2 * intervals.len());
        let mut max = Tick::MIN;
        for (id, range) in intervals {
            if range.is_empty() {
                return Err(CoreError::EditRejected("empty clip interval"));
            }
            let (start, end) = (range.start(), range.end());
            track.clips.push(id);
            track.starts.push(start);
            track.ends.push(end);
            max = max.max(end);
            track.max_end.push(max);
            boundaries.push((start, Boundary::Start, id));
            boundaries.push((end, Boundary::End, id));
        }
        boundaries.sort_unstable();
        let limit = if policy == ClipPlacementPolicy::StrictNonOverlapping {
            1
        } else {
            2
        };
        let mut overlaps = Vec::new();
        let mut active = [None; 2];
        for (_, boundary, id) in boundaries {
            match boundary {
                Boundary::End => {
                    let slot = active
                        .iter_mut()
                        .find(|slot| **slot == Some(id))
                        .ok_or(CoreError::InvariantViolation("unmatched clip boundary"))?;
                    *slot = None;
                }
                Boundary::Start => {
                    let previous = active.into_iter().flatten().next();
                    let slot = active[..limit]
                        .iter_mut()
                        .find(|slot| slot.is_none())
                        .ok_or(CoreError::EditRejected(
                            "clip overlap exceeds track placement policy",
                        ))?;
                    if let Some(left) = previous {
                        overlaps.push((left, id));
                    }
                    *slot = Some(id);
                }
            }
        }
        overlaps.sort_unstable();
        Ok((track, overlaps))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Boundary {
    End,
    Start,
}
