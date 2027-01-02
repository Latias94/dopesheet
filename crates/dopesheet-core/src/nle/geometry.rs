//! Affine placement bounds and connected drag feasibility.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::CoreError;
use crate::id::{ClipId, TrackId};
use crate::model::doc::edit::clip_overlaps;
use crate::model::{Clip, ClipPlacementPolicy, ClipTimeWarp, CurveTrack, TimelineDoc};
use crate::time::{Tick, TickRange};

use super::{
    ConstraintBlocker, CrossfadeEditPolicy, FadePlacement, FadeSide, FadeSplitPolicy,
    NleEditOptions,
};
use crate::{ClipFades, FadeEnvelope, TransitionEnvelope};

pub(super) type GeometryResult<T> = core::result::Result<T, ConstraintBlocker>;

/// Allocation-free projection from the gesture's original clip, never from a prior preview.
pub fn project_clip_fades_for_placement(
    clip: &Clip,
    placement: TickRange,
    kind: FadePlacement,
    policy: FadeSplitPolicy,
) -> core::result::Result<ClipFades, ConstraintBlocker> {
    if placement.is_empty() {
        return Err(ConstraintBlocker::MinClipDuration);
    }
    let original = clip.range().map_err(|_| ConstraintBlocker::TimelineFloor)?;
    if kind == FadePlacement::Rigid || original == placement {
        return Ok(clip.fades);
    }
    let consumed = placement.start().diff_i128(clip.start);
    let project = |fade: FadeEnvelope, side: FadeSide| -> GeometryResult<Option<FadeEnvelope>> {
        match policy {
            FadeSplitPolicy::RejectInsideFade => {
                let start = i128::from(fade.start.0);
                let end = start + i128::from(fade.duration.0);
                for (tick, previous) in [
                    (placement.start(), original.start()),
                    (placement.end(), original.end()),
                ] {
                    let local = tick.diff_i128(clip.start);
                    if tick != previous && start < local && local < end {
                        return Err(ConstraintBlocker::InsideFade {
                            clip: clip.id,
                            side,
                            tick,
                        });
                    }
                }
            }
            FadeSplitPolicy::RefitToClipBounds => {
                let outer = match side {
                    FadeSide::Incoming => placement.start() == original.start(),
                    FadeSide::Outgoing => placement.end() == original.end(),
                };
                if kind == FadePlacement::Fragment && !outer {
                    return Ok(None);
                }
                let duration = fade.duration.min(placement.duration());
                let start = match side {
                    FadeSide::Incoming => Tick::ZERO,
                    FadeSide::Outgoing => Tick(placement.duration().0 - duration.0),
                };
                return Ok(Some(FadeEnvelope {
                    start,
                    duration,
                    ..fade
                }));
            }
            FadeSplitPolicy::PreserveEnvelopePhase => {}
        }
        fade.shift_wide(consumed)
            .map(Some)
            .map_err(|_| ConstraintBlocker::FadePhaseOverflow { clip: clip.id })
    };
    Ok(ClipFades {
        incoming: match clip.fades.incoming {
            Some(fade) => project(fade, FadeSide::Incoming)?,
            None => None,
        },
        outgoing: match clip.fades.outgoing {
            Some(fade) => project(fade, FadeSide::Outgoing)?,
            None => None,
        },
    })
}

/// Projects a surviving overlap. Supply the common timeline translation separately
/// from the crop, and the descendant of the original rising clip in the final pair.
pub fn project_transition_envelope_for_placement(
    envelope: TransitionEnvelope,
    original: TickRange,
    placement: TickRange,
    translation: Tick,
    rising_clip: ClipId,
    policy: CrossfadeEditPolicy,
) -> core::result::Result<TransitionEnvelope, ConstraintBlocker> {
    if placement.is_empty() {
        return Err(ConstraintBlocker::MinClipDuration);
    }
    let consumed = placement.start().diff_i128(original.start()) - i128::from(translation.0);
    let duration = placement.duration();
    let phase = if consumed == 0 && duration == original.duration() {
        envelope.phase
    } else if policy == CrossfadeEditPolicy::RefitOverlap {
        FadeEnvelope {
            start: Tick::ZERO,
            duration,
            ..envelope.phase
        }
    } else {
        if policy == CrossfadeEditPolicy::RejectInsideTransition
            && [consumed, consumed + i128::from(duration.0)]
                .into_iter()
                .any(|edge| edge > 0 && edge < i128::from(original.duration().0))
        {
            return Err(ConstraintBlocker::SplitInsideTransition(
                envelope.rising_clip,
            ));
        }
        envelope
            .phase
            .shift_wide(consumed)
            .map_err(|_| ConstraintBlocker::FadePhaseOverflow {
                clip: envelope.rising_clip,
            })?
    };
    Ok(TransitionEnvelope { phase, rising_clip })
}

/// Effective linear slip rate for converting timeline ticks into `source_in` ticks.
/// Freeze-frame (`Linear(0.0)`) falls back to `1.0` so slipping a frozen clip scrubs
/// its held frame 1:1 with timeline ticks and never falsely blocks linked peers.
/// Non-linear `Curve` warps return `None` (handled 1:1 for single-clip slip or blocked
/// for multi-clip linked slip).
pub(crate) fn slip_rate(warp: ClipTimeWarp) -> Option<f64> {
    match warp {
        ClipTimeWarp::Linear(speed) => {
            let eff = if speed == 0.0 { 1.0 } else { speed };
            eff.is_finite().then_some(eff)
        }
        ClipTimeWarp::Curve(_) => None,
    }
}

/// Converts a timeline-tick slip `delta` into `source_in` ticks using `rate`.
pub(crate) fn scale_slip_delta(rate: f64, delta: i64) -> Option<i64> {
    if delta == 0 {
        return Some(0);
    }
    if rate.to_bits() == 1.0_f64.to_bits() {
        return Some(delta);
    }
    if rate.to_bits() == (-1.0_f64).to_bits() {
        return delta.checked_neg();
    }
    let scaled = libm::round(delta as f64 * rate);
    // 9_223_372_036_854_775_808.0 == 2^63; strict `<` keeps `as i64` in range.
    if !scaled.is_finite()
        || scaled < -9_223_372_036_854_775_808.0
        || scaled >= 9_223_372_036_854_775_808.0
    {
        return None;
    }
    Some(scaled as i64)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum MotionKind {
    #[default]
    Fixed,
    /// Rigid per-clip pre-computed timeline shift applied independently of drag `delta`.
    FixedShift(i64),
    Shift,
    Head,
    Tail,
    Slip,
    /// Slip scaled from timeline ticks to `source_in` ticks by `f64::from_bits(bits)`.
    SlipScaled(u64),
}

#[derive(Debug)]
pub(super) struct Motion {
    pub clip: Clip,
    pub kind: MotionKind,
    pub origin: ClipId,
    pub options: NleEditOptions,
}

/// A split can shorten the overlap before both pieces translate. Rolls and
/// slides instead move opposite boundaries of an unchanged overlap.
pub(crate) fn transition_translation(
    a: (bool, bool),
    b: (bool, bool),
    original: TickRange,
    overlap: TickRange,
    delta: Tick,
) -> Tick {
    let both_shift = a == (true, true) && b == (true, true);
    let moves_together = (a.1 && b.0 || b.1 && a.0)
        && overlap.duration() == original.duration()
        && overlap.start().diff_i128(original.start()) == i128::from(delta.0);
    if both_shift || moves_together {
        delta
    } else {
        Tick::ZERO
    }
}

impl Motion {
    pub fn new(clip: Clip, kind: MotionKind, options: NleEditOptions) -> Self {
        Self {
            origin: clip.id,
            clip,
            kind,
            options,
        }
    }

    fn moves_start(&self) -> bool {
        matches!(self.kind, MotionKind::Head | MotionKind::Shift)
    }

    fn moves_end(&self) -> bool {
        matches!(self.kind, MotionKind::Tail | MotionKind::Shift)
    }

    fn is_slip(&self) -> bool {
        matches!(self.kind, MotionKind::Slip | MotionKind::SlipScaled(_))
    }

    fn fixed_shift(&self) -> i64 {
        match self.kind {
            MotionKind::FixedShift(shift) => shift,
            _ => 0,
        }
    }

    fn slip_delta(&self, delta: i64) -> GeometryResult<i64> {
        match self.kind {
            MotionKind::Slip => Ok(delta),
            MotionKind::SlipScaled(bits) => scale_slip_delta(f64::from_bits(bits), delta)
                .ok_or(ConstraintBlocker::WarpBoundsExceeded(self.clip.id)),
            _ => Ok(0),
        }
    }

    fn start_at_zero(&self) -> i128 {
        i128::from(self.clip.start.0) + i128::from(self.fixed_shift())
    }

    fn end_at_zero(&self) -> i128 {
        self.start_at_zero() + i128::from(self.clip.duration.0)
    }

    /// Exact inclusive `delta` range for which [`Self::range_at`] succeeds,
    /// assuming `delta = 0` is already valid.
    fn delta_range_bounds(&self) -> (i64, i64) {
        let s0 = self.start_at_zero();
        let dur0 = i128::from(self.clip.duration.0);
        let e0 = s0 + dur0;
        let floor = i128::from(self.clip.start.0.min(0));
        let min_i64 = i128::from(i64::MIN);
        let max_i64 = i128::from(i64::MAX);
        let (lo, hi) = match self.kind {
            MotionKind::Fixed
            | MotionKind::FixedShift(_)
            | MotionKind::Slip
            | MotionKind::SlipScaled(_) => (min_i64, max_i64),
            MotionKind::Shift => (floor - s0, max_i64 - e0),
            MotionKind::Head => ((floor - s0).max(dur0 - max_i64), dur0 - 1),
            MotionKind::Tail => (1 - dur0, (max_i64 - e0).min(max_i64 - dur0)),
        };
        (
            lo.clamp(min_i64, max_i64) as i64,
            hi.clamp(min_i64, max_i64) as i64,
        )
    }

    pub(super) fn range_at(&self, delta: i64) -> GeometryResult<TickRange> {
        let floor = self.clip.start.0.min(0);
        let start = self.start_at_zero() + i128::from(delta) * i128::from(self.moves_start());
        let end = self.end_at_zero() + i128::from(delta) * i128::from(self.moves_end());
        if start < i128::from(floor) || end > i128::from(i64::MAX) {
            return Err(ConstraintBlocker::TimelineFloor);
        }
        let duration = end - start;
        if !(1..=i128::from(i64::MAX)).contains(&duration) {
            return Err(ConstraintBlocker::MinClipDuration);
        }
        TickRange::try_new(Tick(start as i64), Tick(duration as i64))
            .map_err(|_| ConstraintBlocker::TimelineFloor)
    }

    pub fn clip_at(&self, delta: i64) -> GeometryResult<Clip> {
        let range = self.range_at(delta)?;
        let mut clip = self.clip.clone();
        clip.start = range.start();
        clip.duration = range.duration();
        if self.kind == MotionKind::Head {
            clip.warp_phase_offset = clip
                .warp_phase_offset
                .checked_add(Tick(delta))
                .ok_or(ConstraintBlocker::WarpBoundsExceeded(clip.id))?;
        }
        if self.is_slip() {
            let sd = self.slip_delta(delta)?;
            clip.source_in = clip
                .source_in
                .checked_add(Tick(sd))
                .ok_or(ConstraintBlocker::WarpBoundsExceeded(clip.id))?;
        }
        if matches!(self.kind, MotionKind::Head | MotionKind::Tail) {
            clip.fades = project_clip_fades_for_placement(
                &self.clip,
                range,
                FadePlacement::Trim,
                self.options.fade_split,
            )?;
        }
        Ok(clip)
    }

    pub fn transition_at(
        &self,
        other: &Self,
        doc: &TimelineDoc,
        track: TrackId,
        delta: i64,
    ) -> GeometryResult<Option<TransitionEnvelope>> {
        let Some(edge) = doc
            .crossfade(track, self.origin, other.origin)
            .or_else(|| doc.crossfade(track, other.origin, self.origin))
        else {
            return Ok(None);
        };
        let Some(overlap) = self.range_at(delta)?.intersection(other.range_at(delta)?) else {
            return Ok(None);
        };
        let original = doc
            .clip(self.origin)
            .and_then(|clip| clip.range().ok())
            .and_then(|a| a.intersection(doc.clip(other.origin)?.range().ok()?))
            .ok_or(ConstraintBlocker::OverlapExceeded(track))?;
        let rising = if edge.rising_clip() == self.origin {
            self.clip.id
        } else {
            other.clip.id
        };
        let translation = match (self.kind, other.kind) {
            (MotionKind::FixedShift(a), MotionKind::FixedShift(b)) if a == b => Tick(a),
            _ => transition_translation(
                (self.moves_start(), self.moves_end()),
                (other.moves_start(), other.moves_end()),
                original,
                overlap,
                Tick(delta),
            ),
        };
        if self.origin == self.clip.id
            && other.origin == other.clip.id
            && original.duration() == overlap.duration()
            && overlap.start().diff_i128(original.start()) == i128::from(translation.0)
        {
            return Ok(None);
        }
        let projected = project_transition_envelope_for_placement(
            edge.envelope,
            original,
            overlap,
            translation,
            rising,
            self.options.crossfade_edit,
        )
        .map_err(|blocker| match blocker {
            ConstraintBlocker::SplitInsideTransition(_) => {
                let edited = if self.kind == MotionKind::Fixed {
                    other.origin
                } else {
                    self.origin
                };
                ConstraintBlocker::SplitInsideTransition(edited)
            }
            other => other,
        })?;
        Ok(Some(projected))
    }
}

#[derive(Debug)]
pub(super) struct TrackMotion {
    pub policy: ClipPlacementPolicy,
    pub clips: BTreeMap<ClipId, Motion>,
    pub changed: BTreeSet<ClipId>,
}

impl TrackMotion {
    pub fn validate_span(
        &self,
        doc: &TimelineDoc,
        track: TrackId,
        first: i64,
        last: i64,
        mut transition: impl FnMut(ClipId, ClipId, TransitionEnvelope),
    ) -> GeometryResult<()> {
        let mut intervals = Vec::with_capacity(self.clips.len());
        for (&id, clip) in &self.clips {
            intervals.push((id, clip.range_at(first)?));
            clip.range_at(last)?;
        }
        let overlaps = clip_overlaps(self.policy, intervals)
            .map_err(|_| ConstraintBlocker::OverlapExceeded(track))?;
        for clip in self.clips.values() {
            validate_source_span(doc, clip, None, (first, last), (0, 0), (0, 0))?;
        }
        for (left, right) in overlaps {
            let a = &self.clips[&left];
            let b = &self.clips[&right];
            if let Some(envelope) = a.transition_at(b, doc, track, first)? {
                transition(left, right, envelope);
            }
            if last != first {
                a.transition_at(b, doc, track, last)?;
            }
            let margin = |delta| -> GeometryResult<i64> {
                let a = a.range_at(delta)?;
                let b = b.range_at(delta)?;
                Ok(a.end().min(b.end()).diff_i128(a.start().max(b.start())) as i64)
            };
            let (m0, m1) = (margin(first)?, margin(last)?);
            validate_source_span(doc, a, None, (first, last), (0, 0), (m0, m1))?;
            validate_source_span(doc, b, None, (first, last), (m0, m1), (0, 0))?;
        }
        Ok(())
    }
}

/// Precompiled per-track geometry accelerator built once per feasibility query
/// (after `delta = 0` has already passed full validation).
pub(super) struct PreparedTrack<'a> {
    track_id: TrackId,
    policy: ClipPlacementPolicy,
    /// Dense clips in ascending `ClipId` order (matching `BTreeMap` blocker order).
    clips: Vec<PreparedClip<'a>>,
    /// Exact inclusive `delta` range where every clip's `range_at` succeeds.
    range_bounds: (i64, i64),
    /// Exact inclusive `delta` range where track overlap policy holds (available for rigid tracks).
    overlap_bounds: Option<(i64, i64)>,
    /// Indices into `clips` for non-`Fixed` motions (checked for exact blocker on range error).
    non_fixed_indices: Vec<usize>,
    /// Indices into `clips` whose own body source window depends on `delta` (`Head`/`Tail`/`Slip`).
    body_change_indices: Vec<usize>,
    /// Indices into `clips` whose `[start, end)` changes with `delta` (`Shift`/`Head`/`Tail`).
    dynamic_indices: Vec<usize>,
    /// Stationary clips (`Fixed`/`Slip`) sorted by `(start, clip_id)` with prefix `max_end`.
    stationary_sorted: Vec<IndexedInterval>,
    stationary_max_end: Vec<i128>,
    /// Rigid moving clips (`Shift`) at `delta = 0`, sorted by `(start, clip_id)` with prefix `max_end`.
    rigid_sorted: Vec<IndexedInterval>,
    rigid_max_end: Vec<i128>,
    /// Pre-existing overlaps at `delta = 0` involving a `Slip` clip and another stationary clip.
    slip_stationary_pairs: Vec<(usize, usize)>,
    /// Handle-sensitive rigid/stationary clips (only populated when `AllowCrossfadeOverlap` + rigid).
    handle_sensitive_stationary: Vec<usize>,
    handle_sensitive_rigid: Vec<usize>,
    /// Pre-sorted fixed and moving boundaries for the rare multi-edge general fallback.
    fixed_boundaries: Vec<RawBoundary>,
    moving_boundaries: Vec<RawBoundary>,
    mode: TrackEvalMode,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TrackEvalMode {
    /// Only `Fixed`/`Shift` clips, zero `handle_sensitive` clips: `O(1)` span validation!
    RigidAnalytical,
    /// Only `Fixed`/`Shift`/`Slip` clips with some `handle_sensitive` clips: `O(1)` overlap + targeted handles.
    RigidWithHandles,
    /// Small number of dynamic (`Head`/`Tail`/`Shift`) clips (`<= 8`): `O(log N + k)` local neighborhood check.
    LocalDynamic,
    /// General fallback for large numbers of `Head`/`Tail` clips: `O(N)` 2-way boundary merge.
    FullMerge,
}

struct PreparedClip<'a> {
    id: ClipId,
    motion: &'a Motion,
    warp: Option<&'a CurveTrack>,
}

#[derive(Clone, Copy)]
struct IndexedInterval {
    start: i128,
    end: i128,
    id: ClipId,
    clip_idx: usize,
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum SweepEdge {
    End,
    Start,
}

#[derive(Clone, Copy)]
struct RawBoundary {
    tick: i128,
    edge: SweepEdge,
    id: ClipId,
    clip_idx: usize,
}

/// Reusable scratch buffers shared across all `validate_span` probes in a feasibility call.
#[derive(Default)]
pub(super) struct FeasibilityScratch {
    local_clips: Vec<usize>,
    sweep_events: Vec<RawBoundary>,
    overlaps: Vec<(ClipId, ClipId, usize, usize)>,
}

impl<'a> PreparedTrack<'a> {
    pub fn new(doc: &'a TimelineDoc, track_id: TrackId, track: &'a TrackMotion) -> Self {
        let mut clips = Vec::with_capacity(track.clips.len());
        let mut range_lo = i64::MIN;
        let mut range_hi = i64::MAX;
        let mut non_fixed_indices = Vec::new();
        let mut body_change_indices = Vec::new();
        let mut dynamic_indices = Vec::new();
        let mut stationary_sorted = Vec::new();
        let mut rigid_sorted = Vec::new();
        let mut has_edge = false;
        let mut has_slip = false;
        let mut max_stationary_dur = 0_i64;
        let mut max_rigid_dur = 0_i64;

        for (clip_idx, (&id, motion)) in track.clips.iter().enumerate() {
            let warp = match motion.clip.time_warp {
                ClipTimeWarp::Linear(_) => None,
                ClipTimeWarp::Curve(reference) => doc.curve_track(reference.track_id()).ok(),
            };
            let (lo, hi) = motion.delta_range_bounds();
            range_lo = range_lo.max(lo);
            range_hi = range_hi.min(hi);

            let start = motion.start_at_zero();
            let end = motion.end_at_zero();
            match motion.kind {
                MotionKind::Fixed | MotionKind::FixedShift(_) => {
                    max_stationary_dur = max_stationary_dur.max(motion.clip.duration.0);
                    stationary_sorted.push(IndexedInterval {
                        start,
                        end,
                        id,
                        clip_idx,
                    });
                }
                MotionKind::Slip | MotionKind::SlipScaled(_) => {
                    has_slip = true;
                    non_fixed_indices.push(clip_idx);
                    body_change_indices.push(clip_idx);
                    max_stationary_dur = max_stationary_dur.max(motion.clip.duration.0);
                    stationary_sorted.push(IndexedInterval {
                        start,
                        end,
                        id,
                        clip_idx,
                    });
                }
                MotionKind::Shift => {
                    non_fixed_indices.push(clip_idx);
                    dynamic_indices.push(clip_idx);
                    max_rigid_dur = max_rigid_dur.max(motion.clip.duration.0);
                    rigid_sorted.push(IndexedInterval {
                        start,
                        end,
                        id,
                        clip_idx,
                    });
                }
                MotionKind::Head | MotionKind::Tail => {
                    has_edge = true;
                    non_fixed_indices.push(clip_idx);
                    body_change_indices.push(clip_idx);
                    dynamic_indices.push(clip_idx);
                }
            }
            clips.push(PreparedClip { id, motion, warp });
        }

        stationary_sorted.sort_unstable_by_key(|item| (item.start, item.id));
        let stationary_max_end = build_max_end(&stationary_sorted);

        rigid_sorted.sort_unstable_by_key(|item| (item.start, item.id));
        let rigid_max_end = build_max_end(&rigid_sorted);

        let slip_stationary_pairs = if has_slip {
            find_slip_stationary_pairs(&clips, &stationary_sorted, &stationary_max_end)
        } else {
            Vec::new()
        };

        let overlap_bounds = if has_edge {
            None
        } else {
            Some(compute_rigid_overlap_bounds(
                track.policy,
                &stationary_sorted,
                &rigid_sorted,
            ))
        };

        let mut handle_sensitive_stationary = Vec::new();
        let mut handle_sensitive_rigid = Vec::new();
        if !has_edge
            && track.policy == ClipPlacementPolicy::AllowCrossfadeOverlap
            && max_stationary_dur > 0
            && max_rigid_dur > 0
        {
            for item in &stationary_sorted {
                let entry = &clips[item.clip_idx];
                let max_ov = entry.motion.clip.duration.0.min(max_rigid_dur);
                if entry.motion.is_slip()
                    || !clip_guaranteed_handle_safe(&entry.motion.clip, entry.warp, max_ov)
                {
                    handle_sensitive_stationary.push(item.clip_idx);
                }
            }
            for item in &rigid_sorted {
                let entry = &clips[item.clip_idx];
                let max_ov = entry.motion.clip.duration.0.min(max_stationary_dur);
                if !clip_guaranteed_handle_safe(&entry.motion.clip, entry.warp, max_ov)
                    || transition_needs_probes(doc, track_id, entry.motion)
                {
                    handle_sensitive_rigid.push(item.clip_idx);
                }
            }
        }

        let mode = if !has_edge {
            if !has_slip
                && handle_sensitive_stationary.is_empty()
                && handle_sensitive_rigid.is_empty()
            {
                TrackEvalMode::RigidAnalytical
            } else {
                TrackEvalMode::RigidWithHandles
            }
        } else if dynamic_indices.len() <= 8 {
            TrackEvalMode::LocalDynamic
        } else {
            TrackEvalMode::FullMerge
        };

        let (fixed_boundaries, moving_boundaries) = if mode == TrackEvalMode::FullMerge {
            build_split_boundaries(&clips)
        } else {
            (Vec::new(), Vec::new())
        };

        Self {
            track_id,
            policy: track.policy,
            clips,
            range_bounds: (range_lo, range_hi),
            overlap_bounds,
            non_fixed_indices,
            body_change_indices,
            dynamic_indices,
            stationary_sorted,
            stationary_max_end,
            rigid_sorted,
            rigid_max_end,
            slip_stationary_pairs,
            handle_sensitive_stationary,
            handle_sensitive_rigid,
            fixed_boundaries,
            moving_boundaries,
            mode,
        }
    }

    /// Tightest known legal `(min_delta, max_delta)` for this track from analytical bounds.
    pub fn analytical_bounds(&self) -> (i64, i64) {
        let (mut lo, mut hi) = self.range_bounds;
        if let Some((ov_lo, ov_hi)) = self.overlap_bounds {
            lo = lo.max(ov_lo);
            hi = hi.min(ov_hi);
        }
        (lo, hi)
    }

    /// Returns boundary crossing events only if this track can change source-handle
    /// or overlap geometry between integer deltas not already solved analytically.
    pub fn collect_events(&self, out: &mut Vec<BoundaryEvents>) {
        match self.mode {
            TrackEvalMode::RigidAnalytical => return,
            TrackEvalMode::RigidWithHandles => {
                // Depth is already bounded analytically. Only a sensitive endpoint
                // (including Slip) can invalidate a source window at a crossing.
                let sensitive = |indices: &[usize]| {
                    indices
                        .iter()
                        .flat_map(|&i| {
                            let m = self.clips[i].motion;
                            [i128::from(m.clip.start.0), m.end_at_zero()]
                        })
                        .collect()
                };
                if !self.handle_sensitive_stationary.is_empty() {
                    BoundaryEvents::add(
                        out,
                        sensitive(&self.handle_sensitive_stationary),
                        self.rigid_sorted
                            .iter()
                            .flat_map(|item| [item.start, item.end])
                            .collect(),
                    );
                }
                if !self.handle_sensitive_rigid.is_empty() {
                    BoundaryEvents::add(
                        out,
                        self.stationary_sorted
                            .iter()
                            .flat_map(|item| [item.start, item.end])
                            .collect(),
                        sensitive(&self.handle_sensitive_rigid),
                    );
                }
                return;
            }
            TrackEvalMode::LocalDynamic | TrackEvalMode::FullMerge => {}
        }
        let mut fixed = Vec::new();
        let mut moving = Vec::new();
        for entry in &self.clips {
            let m = entry.motion;
            if matches!(m.kind, MotionKind::Head | MotionKind::Tail)
                && m.options.fade_split == FadeSplitPolicy::RejectInsideFade
            {
                for fade in m.clip.fades.incoming.iter().chain(&m.clip.fades.outgoing) {
                    let start = i128::from(m.clip.start.0) + i128::from(fade.start.0);
                    fixed.extend([start, start + i128::from(fade.duration.0)]);
                }
            }
            for (value, moves) in [
                (i128::from(m.clip.start.0), m.moves_start()),
                (m.end_at_zero(), m.moves_end()),
            ] {
                if moves {
                    moving.push(value);
                } else {
                    fixed.push(value);
                }
            }
        }
        BoundaryEvents::add(out, fixed, moving);
    }

    pub fn validate_span(
        &self,
        doc: &TimelineDoc,
        first: i64,
        last: i64,
        scratch: &mut FeasibilityScratch,
    ) -> GeometryResult<()> {
        // Step 1: exact range check (O(1) fast path, exact ClipId order on error).
        let (r_lo, r_hi) = self.range_bounds;
        if first < r_lo || first > r_hi || last < r_lo || last > r_hi {
            for &idx in &self.non_fixed_indices {
                let motion = self.clips[idx].motion;
                motion.range_at(first)?;
                motion.range_at(last)?;
            }
        }

        match self.mode {
            TrackEvalMode::RigidAnalytical => {
                let (ov_lo, ov_hi) = self.overlap_bounds.expect("rigid overlap bounds");
                if first < ov_lo || first > ov_hi || last < ov_lo || last > ov_hi {
                    return Err(ConstraintBlocker::OverlapExceeded(self.track_id));
                }
                Ok(())
            }
            TrackEvalMode::RigidWithHandles => {
                let (ov_lo, ov_hi) = self.overlap_bounds.expect("rigid overlap bounds");
                if first < ov_lo || first > ov_hi || last < ov_lo || last > ov_hi {
                    return Err(ConstraintBlocker::OverlapExceeded(self.track_id));
                }
                for &idx in &self.body_change_indices {
                    let entry = &self.clips[idx];
                    validate_source_span(
                        doc,
                        entry.motion,
                        entry.warp,
                        (first, last),
                        (0, 0),
                        (0, 0),
                    )?;
                }
                self.validate_rigid_handle_overlaps(doc, first, last, scratch)
            }
            TrackEvalMode::LocalDynamic => self.validate_local_dynamic(doc, first, last, scratch),
            TrackEvalMode::FullMerge => self.validate_full_merge(doc, first, last, scratch),
        }
    }

    fn validate_rigid_handle_overlaps(
        &self,
        doc: &TimelineDoc,
        first: i64,
        last: i64,
        scratch: &mut FeasibilityScratch,
    ) -> GeometryResult<()> {
        scratch.overlaps.clear();
        for &(a_idx, b_idx) in &self.slip_stationary_pairs {
            scratch
                .overlaps
                .push((self.clips[a_idx].id, self.clips[b_idx].id, a_idx, b_idx));
        }
        let d = i128::from(first);
        // Query Shift clips overlapping each handle-sensitive stationary clip at `first`.
        for &s_idx in &self.handle_sensitive_stationary {
            let s_clip = &self.clips[s_idx];
            let s_start = i128::from(s_clip.motion.clip.start.0);
            let s_end = s_clip.motion.end_at_zero();
            let q_lo = s_start - d;
            let q_hi = s_end - d;
            let pos = self.rigid_max_end.partition_point(|&end| end <= q_lo);
            for item in &self.rigid_sorted[pos..] {
                if item.start >= q_hi {
                    break;
                }
                if item.end > q_lo {
                    let (left_idx, right_idx) = ordered_pair(
                        (s_start, s_clip.id, s_idx),
                        (item.start + d, item.id, item.clip_idx),
                    );
                    scratch.overlaps.push((
                        self.clips[left_idx].id,
                        self.clips[right_idx].id,
                        left_idx,
                        right_idx,
                    ));
                }
            }
        }
        // Query stationary clips overlapping each handle-sensitive Shift clip at `first`.
        for &r_idx in &self.handle_sensitive_rigid {
            let r_clip = &self.clips[r_idx];
            let r_start = i128::from(r_clip.motion.clip.start.0) + d;
            let r_end = r_clip.motion.end_at_zero() + d;
            let pos = self
                .stationary_max_end
                .partition_point(|&end| end <= r_start);
            for item in &self.stationary_sorted[pos..] {
                if item.start >= r_end {
                    break;
                }
                if item.end > r_start {
                    let (left_idx, right_idx) = ordered_pair(
                        (item.start, item.id, item.clip_idx),
                        (r_start, r_clip.id, r_idx),
                    );
                    scratch.overlaps.push((
                        self.clips[left_idx].id,
                        self.clips[right_idx].id,
                        left_idx,
                        right_idx,
                    ));
                }
            }
        }
        scratch
            .overlaps
            .sort_unstable_by_key(|&(l, r, _, _)| (l, r));
        scratch.overlaps.dedup_by_key(|item| (item.0, item.1));
        self.validate_overlap_pairs(doc, first, last, &scratch.overlaps)
    }

    fn validate_local_dynamic(
        &self,
        doc: &TimelineDoc,
        first: i64,
        last: i64,
        scratch: &mut FeasibilityScratch,
    ) -> GeometryResult<()> {
        scratch.local_clips.clear();
        scratch.local_clips.extend_from_slice(&self.dynamic_indices);
        for &d_idx in &self.dynamic_indices {
            let range = self.clips[d_idx].motion.range_at(first)?;
            let ds = i128::from(range.start().0);
            let de = i128::from(range.end().0);
            let pos = self.stationary_max_end.partition_point(|&end| end <= ds);
            for item in &self.stationary_sorted[pos..] {
                if item.start >= de {
                    break;
                }
                if item.end > ds {
                    scratch.local_clips.push(item.clip_idx);
                }
            }
        }
        scratch.local_clips.sort_unstable();
        scratch.local_clips.dedup();

        scratch.sweep_events.clear();
        for &idx in &scratch.local_clips {
            let entry = &self.clips[idx];
            let range = entry.motion.range_at(first)?;
            scratch.sweep_events.push(RawBoundary {
                tick: i128::from(range.start().0),
                edge: SweepEdge::Start,
                id: entry.id,
                clip_idx: idx,
            });
            scratch.sweep_events.push(RawBoundary {
                tick: i128::from(range.end().0),
                edge: SweepEdge::End,
                id: entry.id,
                clip_idx: idx,
            });
        }
        scratch
            .sweep_events
            .sort_unstable_by_key(|e| (e.tick, e.edge, e.id));

        scratch.overlaps.clear();
        sweep_overlaps(
            self.policy,
            self.track_id,
            &scratch.sweep_events,
            &self.clips,
            &mut scratch.overlaps,
        )?;
        for &(a_idx, b_idx) in &self.slip_stationary_pairs {
            scratch
                .overlaps
                .push((self.clips[a_idx].id, self.clips[b_idx].id, a_idx, b_idx));
        }
        scratch
            .overlaps
            .sort_unstable_by_key(|&(l, r, _, _)| (l, r));
        scratch.overlaps.dedup_by_key(|item| (item.0, item.1));

        for &idx in &self.body_change_indices {
            let entry = &self.clips[idx];
            validate_source_span(doc, entry.motion, entry.warp, (first, last), (0, 0), (0, 0))?;
        }
        self.validate_overlap_pairs(doc, first, last, &scratch.overlaps)
    }

    fn validate_full_merge(
        &self,
        doc: &TimelineDoc,
        first: i64,
        last: i64,
        scratch: &mut FeasibilityScratch,
    ) -> GeometryResult<()> {
        let delta = i128::from(first);
        scratch.sweep_events.clear();
        let (mut fixed_idx, mut moving_idx) = (0, 0);
        let fixed = &self.fixed_boundaries;
        let moving = &self.moving_boundaries;
        while fixed_idx < fixed.len() && moving_idx < moving.len() {
            let fixed_edge = fixed[fixed_idx];
            let mut moving_edge = moving[moving_idx];
            moving_edge.tick += delta;
            if (fixed_edge.tick, fixed_edge.edge, fixed_edge.id)
                <= (moving_edge.tick, moving_edge.edge, moving_edge.id)
            {
                scratch.sweep_events.push(fixed_edge);
                fixed_idx += 1;
            } else {
                scratch.sweep_events.push(moving_edge);
                moving_idx += 1;
            }
        }
        scratch.sweep_events.extend_from_slice(&fixed[fixed_idx..]);
        for &moving_edge in &moving[moving_idx..] {
            scratch.sweep_events.push(RawBoundary {
                tick: moving_edge.tick + delta,
                ..moving_edge
            });
        }

        scratch.overlaps.clear();
        sweep_overlaps(
            self.policy,
            self.track_id,
            &scratch.sweep_events,
            &self.clips,
            &mut scratch.overlaps,
        )?;
        scratch
            .overlaps
            .sort_unstable_by_key(|&(l, r, _, _)| (l, r));

        for &idx in &self.body_change_indices {
            let entry = &self.clips[idx];
            validate_source_span(doc, entry.motion, entry.warp, (first, last), (0, 0), (0, 0))?;
        }
        self.validate_overlap_pairs(doc, first, last, &scratch.overlaps)
    }

    fn validate_overlap_pairs(
        &self,
        doc: &TimelineDoc,
        first: i64,
        last: i64,
        overlaps: &[(ClipId, ClipId, usize, usize)],
    ) -> GeometryResult<()> {
        for &(_, _, left_idx, right_idx) in overlaps {
            let a = &self.clips[left_idx];
            let b = &self.clips[right_idx];
            if (a.motion.kind == MotionKind::Fixed && b.motion.kind == MotionKind::Fixed)
                || (a.motion.kind == MotionKind::Shift && b.motion.kind == MotionKind::Shift)
            {
                continue;
            }
            a.motion
                .transition_at(b.motion, doc, self.track_id, first)?;
            if first != last {
                a.motion.transition_at(b.motion, doc, self.track_id, last)?;
            }
            let margin = |delta| -> GeometryResult<i64> {
                let a = a.motion.range_at(delta)?;
                let b = b.motion.range_at(delta)?;
                Ok(a.end().min(b.end()).diff_i128(a.start().max(b.start())) as i64)
            };
            let (m0, m1) = (margin(first)?, margin(last)?);
            validate_source_span(doc, a.motion, a.warp, (first, last), (0, 0), (m0, m1))?;
            validate_source_span(doc, b.motion, b.warp, (first, last), (m0, m1), (0, 0))?;
        }
        Ok(())
    }
}

fn ordered_pair(a: (i128, ClipId, usize), b: (i128, ClipId, usize)) -> (usize, usize) {
    if (a.0, a.1) <= (b.0, b.1) {
        (a.2, b.2)
    } else {
        (b.2, a.2)
    }
}

fn build_max_end(sorted: &[IndexedInterval]) -> Vec<i128> {
    let mut out = Vec::with_capacity(sorted.len());
    let mut max_end = i128::MIN;
    for item in sorted {
        max_end = max_end.max(item.end);
        out.push(max_end);
    }
    out
}

fn find_slip_stationary_pairs(
    clips: &[PreparedClip<'_>],
    stationary_sorted: &[IndexedInterval],
    stationary_max_end: &[i128],
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    for item in stationary_sorted {
        if !clips[item.clip_idx].motion.is_slip() {
            continue;
        }
        let pos = stationary_max_end.partition_point(|&end| end <= item.start);
        for other in &stationary_sorted[pos..] {
            if other.start >= item.end {
                break;
            }
            if other.clip_idx != item.clip_idx && other.end > item.start {
                let pair = ordered_pair(
                    (item.start, item.id, item.clip_idx),
                    (other.start, other.id, other.clip_idx),
                );
                pairs.push(pair);
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}

fn build_split_boundaries(clips: &[PreparedClip<'_>]) -> (Vec<RawBoundary>, Vec<RawBoundary>) {
    let mut fixed = Vec::new();
    let mut moving = Vec::new();
    for (clip_idx, entry) in clips.iter().enumerate() {
        let start = RawBoundary {
            tick: i128::from(entry.motion.clip.start.0),
            edge: SweepEdge::Start,
            id: entry.id,
            clip_idx,
        };
        let end = RawBoundary {
            tick: entry.motion.end_at_zero(),
            edge: SweepEdge::End,
            id: entry.id,
            clip_idx,
        };
        if entry.motion.moves_start() {
            moving.push(start);
        } else {
            fixed.push(start);
        }
        if entry.motion.moves_end() {
            moving.push(end);
        } else {
            fixed.push(end);
        }
    }
    fixed.sort_unstable_by_key(|e| (e.tick, e.edge, e.id));
    moving.sort_unstable_by_key(|e| (e.tick, e.edge, e.id));
    (fixed, moving)
}

fn sweep_overlaps(
    policy: ClipPlacementPolicy,
    track: TrackId,
    events: &[RawBoundary],
    clips: &[PreparedClip<'_>],
    out: &mut Vec<(ClipId, ClipId, usize, usize)>,
) -> GeometryResult<()> {
    let limit = if policy == ClipPlacementPolicy::StrictNonOverlapping {
        1
    } else {
        2
    };
    let mut active: [Option<(ClipId, usize)>; 2] = [None; 2];
    for &event in events {
        match event.edge {
            SweepEdge::End => {
                if let Some(slot) = active
                    .iter_mut()
                    .find(|slot| slot.is_some_and(|(id, _)| id == event.id))
                {
                    *slot = None;
                }
            }
            SweepEdge::Start => {
                let previous = active.into_iter().flatten().next();
                let Some(slot) = active[..limit].iter_mut().find(|slot| slot.is_none()) else {
                    return Err(ConstraintBlocker::OverlapExceeded(track));
                };
                if let Some((left_id, left_idx)) = previous {
                    let left_kind = clips[left_idx].motion.kind;
                    let right_kind = clips[event.clip_idx].motion.kind;
                    let same_rigid_group = matches!(
                        (left_kind, right_kind),
                        (MotionKind::Fixed, MotionKind::Fixed)
                            | (MotionKind::Shift, MotionKind::Shift)
                    );
                    if !same_rigid_group {
                        out.push((left_id, event.id, left_idx, event.clip_idx));
                    }
                }
                *slot = Some((event.id, event.clip_idx));
            }
        }
    }
    Ok(())
}

/// Computes exact `(min_legal, max_legal)` delta bounds for rigid (`Fixed`/`Slip` + `Shift`)
/// tracks in `O(N log N)` using depth-1 and depth-2 interval profiles.
fn compute_rigid_overlap_bounds(
    policy: ClipPlacementPolicy,
    stationary: &[IndexedInterval],
    rigid: &[IndexedInterval],
) -> (i64, i64) {
    if stationary.is_empty() || rigid.is_empty() {
        return (i64::MIN, i64::MAX);
    }
    let (f1, f2) = depth_bands(stationary);
    let (m1, m2) = depth_bands(rigid);
    match policy {
        ClipPlacementPolicy::StrictNonOverlapping => first_overlap_deltas(&f1, &m1),
        ClipPlacementPolicy::AllowCrossfadeOverlap => {
            let (lo1, hi1) = first_overlap_deltas(&f2, &m1);
            let (lo2, hi2) = first_overlap_deltas(&f1, &m2);
            (lo1.max(lo2), hi1.min(hi2))
        }
    }
}

type SpanBands = Vec<(i128, i128)>;

/// Returns disjoint sorted maximal half-open intervals where coverage depth is `>= 1` and `>= 2`.
fn depth_bands(intervals: &[IndexedInterval]) -> (SpanBands, SpanBands) {
    let mut edges = Vec::with_capacity(intervals.len() * 2);
    for item in intervals {
        edges.push((item.start, 1_i8));
        edges.push((item.end, -1_i8));
    }
    edges.sort_unstable();
    let mut d1 = Vec::new();
    let mut d2 = Vec::new();
    let mut depth = 0_i32;
    let mut d1_start: Option<i128> = None;
    let mut d2_start: Option<i128> = None;
    let mut i = 0;
    while i < edges.len() {
        let tick = edges[i].0;
        let mut delta = 0_i32;
        while i < edges.len() && edges[i].0 == tick {
            delta += i32::from(edges[i].1);
            i += 1;
        }
        let next_depth = depth + delta;
        if depth == 0 && next_depth >= 1 {
            d1_start = Some(tick);
        } else if depth >= 1
            && next_depth == 0
            && let Some(start) = d1_start.take()
        {
            d1.push((start, tick));
        }
        if depth < 2 && next_depth >= 2 {
            d2_start = Some(tick);
        } else if depth >= 2
            && next_depth < 2
            && let Some(start) = d2_start.take()
        {
            d2.push((start, tick));
        }
        depth = next_depth;
    }
    (d1, d2)
}

/// Given two sorted lists of disjoint half-open intervals that are disjoint from each other
/// at `delta = 0`, returns the exact inclusive `(min_legal, max_legal)` shift range of `moving`
/// before any interval in `moving + delta` intersects any interval in `fixed`.
fn first_overlap_deltas(fixed: &[(i128, i128)], moving: &[(i128, i128)]) -> (i64, i64) {
    if fixed.is_empty() || moving.is_empty() {
        return (i64::MIN, i64::MAX);
    }
    let min_i64 = i128::from(i64::MIN);
    let max_i64 = i128::from(i64::MAX);
    let mut min_legal = min_i64;
    let mut max_legal = max_i64;

    let mut j = 0;
    for &(_, m1) in moving {
        while j < fixed.len() && fixed[j].0 < m1 {
            j += 1;
        }
        if j < fixed.len() {
            max_legal = max_legal.min(fixed[j].0 - m1);
        } else {
            break;
        }
    }

    let mut j = 0;
    for &(m0, _) in moving {
        while j < fixed.len() && fixed[j].1 <= m0 {
            j += 1;
        }
        if let Some(prev) = j.checked_sub(1) {
            min_legal = min_legal.max(fixed[prev].1 - m0);
        }
    }

    (
        min_legal.clamp(min_i64, 0) as i64,
        max_legal.clamp(0, max_i64) as i64,
    )
}

// A relative shift can crop an existing overlap. A zero phase origin always
// fits because both overlap starts lie within the same stationary clip.
fn transition_needs_probes(doc: &TimelineDoc, track: TrackId, motion: &Motion) -> bool {
    let policy = motion.options.crossfade_edit;
    if policy == CrossfadeEditPolicy::RefitOverlap {
        return false;
    }
    let Some(original) = doc.clip(motion.origin) else {
        return false;
    };
    let index = doc.clip_track(track).expect("validated clip track");
    let range = original.range().expect("validated placement");
    index
        .intersecting_indices(range.start().into(), range.end().into())
        .any(|i| {
            let other = index.clips()[i];
            doc.crossfade(track, motion.origin, other)
                .or_else(|| doc.crossfade(track, other, motion.origin))
                .is_some_and(|edge| {
                    policy == CrossfadeEditPolicy::RejectInsideTransition
                        || edge.envelope.phase.start != Tick::ZERO
                })
        })
}

fn clip_guaranteed_handle_safe(clip: &Clip, warp: Option<&CurveTrack>, max_ov: i64) -> bool {
    let Some(ae) = clip.duration.checked_add(Tick(max_ov)) else {
        return false;
    };
    let Some(al) = Tick::ZERO.checked_sub(Tick(max_ov)) else {
        return false;
    };
    if matches!(clip.time_warp, ClipTimeWarp::Curve(_)) && warp.is_none() {
        return false;
    }
    clip.validate_source_window(al, ae, warp).is_ok()
}

/// Extending the outgoing tail and incoming head by the overlap reserves the transition handles.
fn validate_source_span(
    doc: &TimelineDoc,
    motion: &Motion,
    resolved_warp: Option<&CurveTrack>,
    (first, last): (i64, i64),
    (head0, head1): (i64, i64),
    (tail0, tail1): (i64, i64),
) -> GeometryResult<()> {
    let a = motion.clip_at(first)?;
    let b = motion.clip_at(last)?;
    let id = a.id;
    let outside_warp = ConstraintBlocker::WarpBoundsExceeded(id);
    let ae = a.duration.checked_add(Tick(tail0)).ok_or(outside_warp)?;
    let be = b.duration.checked_add(Tick(tail1)).ok_or(outside_warp)?;
    let (al, bl) = (Tick(-head0), Tick(-head1));
    let warp = match a.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(reference) => Some(match resolved_warp {
            Some(curve) => curve,
            None => doc
                .curve_track(reference.track_id())
                .map_err(|_| outside_warp)?,
        }),
    };
    let classify = |error| match error {
        CoreError::EditRejected(_) => ConstraintBlocker::MediaHandleExhausted(id),
        _ => outside_warp,
    };
    if warp.is_some() && !motion.is_slip() && first != last {
        // Body windows at consecutive integer deltas share at least an endpoint. Adding
        // transition handles keeps their union continuous. Within a boundary cell each
        // endpoint is affine, so its extreme occurs at the first or last delta.
        let phase =
            |clip: &Clip, tick| clip.warp_phase_offset.checked_add(tick).ok_or(outside_warp);
        let lo = phase(&a, al)?.min(phase(&b, bl)?);
        let hi = phase(&a, ae)?.max(phase(&b, be)?);
        let mut swept = a;
        swept.warp_phase_offset = Tick::ZERO;
        swept.validate_source_window(lo, hi, warp).map_err(classify)
    } else {
        a.validate_source_window(al, ae, warp).map_err(classify)?;
        if first != last {
            b.validate_source_window(bl, be, warp).map_err(classify)?;
        }
        Ok(())
    }
}

/// Boundary order is constant between crossings. Isolate equality so End precedes Start
/// and coincident starts retain the model's handle tie break.
#[derive(Debug)]
pub(super) struct BoundaryEvents {
    fixed: Vec<i128>,
    moving: Vec<i128>,
}

impl BoundaryEvents {
    #[cfg(test)]
    pub(super) fn probe_width(&self) -> usize {
        self.moving.len()
    }

    fn add(out: &mut Vec<Self>, mut fixed: Vec<i128>, mut moving: Vec<i128>) {
        if fixed.is_empty() || moving.is_empty() {
            return;
        }
        // Preserve fixed - moving while scanning only the smaller set per probe.
        if fixed.len() < moving.len() {
            core::mem::swap(&mut fixed, &mut moving);
            for x in fixed.iter_mut().chain(&mut moving) {
                *x = -*x;
            }
        }
        for side in [&mut fixed, &mut moving] {
            side.sort_unstable();
            side.dedup();
        }
        out.push(Self { fixed, moving });
    }

    pub fn cell_end(&self, delta: i64, direction: i64, limit: i64) -> i64 {
        let mut end = i128::from(limit);
        for &moving in &self.moving {
            match self.fixed.binary_search(&(moving + i128::from(delta))) {
                Ok(_) => return delta,
                Err(index) if direction > 0 => {
                    if let Some(&fixed) = self.fixed.get(index) {
                        end = end.min(fixed - moving - 1);
                    }
                }
                Err(index) => {
                    if let Some(&fixed) = index.checked_sub(1).and_then(|i| self.fixed.get(i)) {
                        end = end.max(fixed - moving + 1);
                    }
                }
            }
        }
        end as i64
    }
}

pub(super) fn connected_side(
    events: &[BoundaryEvents],
    direction: i64,
    tight_limit: i64,
    mut validate: impl FnMut(i64, i64) -> GeometryResult<()>,
) -> (i64, Option<ConstraintBlocker>) {
    let limit = if direction > 0 { i64::MAX } else { i64::MIN };
    let mut legal = 0;
    while legal != limit {
        let first = legal + direction;
        let mut end = events
            .iter()
            .fold(limit, |end, events| events.cell_end(first, direction, end));
        // Analytical upper bound: any delta strictly past `tight_limit` is guaranteed invalid.
        // Probing `tight_limit` directly jumps straight to the blocker without 63 bisections.
        if direction > 0 {
            if tight_limit < first {
                end = first;
            } else if end > tight_limit {
                end = tight_limit;
            }
        } else if tight_limit > first {
            end = first;
        } else if end < tight_limit {
            end = tight_limit;
        }
        if let Err(mut blocker) = validate(first, end) {
            let mut illegal = end;
            // The swept source windows test every integer delta from `first` to `mid`.
            // Once a prefix is invalid, extending it cannot make it legal again.
            while legal.abs_diff(illegal) > 1 {
                let mid = i64::midpoint(legal, illegal);
                match validate(first, mid) {
                    Ok(()) => legal = mid,
                    Err(reason) => {
                        illegal = mid;
                        blocker = reason;
                    }
                }
            }
            return (legal, Some(blocker));
        }
        legal = end;
    }
    (legal, None)
}
