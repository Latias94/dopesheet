//! Clip gestures use the NLE solvers and cache the affine placement preview at Begin.

use alloc::vec::Vec;

use crate::error::CoreError;
use crate::id::{ClipId, MarkerId, TrackId};
use crate::model::{Clip, ClipLoopMode, ClipTimeWarp, TimelineDoc};
use crate::nle::{
    ConstraintBlocker, EditFeasibility, EditPlan, FadePlacement, NleEditOptions, PlanResult,
    RippleOptions, RipplePreviewMode, TrimEdge, project_clip_fades_for_placement,
};
use crate::time::{Tick, TickRange};
use crate::transaction::EditOp;
use crate::view::{ClipMediaBounds, RippleGhostClip};

use super::hit::ClipEdge;
use super::snap::SnapExclusions;

#[derive(Debug)]
pub(super) enum ClipAction {
    Move(Vec<ClipId>),
    Trim(ClipId, TrimEdge),
    Roll {
        left: ClipId,
        right: ClipId,
    },
    Slip(ClipId),
    Slide(ClipId),
    Ripple {
        tracks: Vec<TrackId>,
        pivot: Tick,
        options: RippleOptions,
    },
}

impl ClipAction {
    pub fn roll(
        doc: &TimelineDoc,
        track: TrackId,
        clip: ClipId,
        edge: ClipEdge,
    ) -> PlanResult<Self> {
        let clips = doc.clip_track(track)?.clips();
        let [left, right] = clips
            .windows(2)
            .find_map(|pair| {
                let [left, right] = *pair else { return None };
                (match edge {
                    ClipEdge::Start => right == clip,
                    ClipEdge::End => left == clip,
                })
                .then_some([left, right])
            })
            .ok_or(ConstraintBlocker::RollNotAdjacent)?;
        Ok(Self::Roll { left, right })
    }

    fn feasibility(&self, doc: &TimelineDoc, edit: NleEditOptions) -> PlanResult<EditFeasibility> {
        match self {
            Self::Move(motion) => crate::nle::move_feasibility_with_options(doc, motion, edit),
            Self::Trim(clip, edge) => {
                crate::nle::trim_feasibility_with_options(doc, *clip, *edge, edit)
            }
            Self::Roll { left, right } => {
                crate::nle::roll_feasibility_with_options(doc, *left, *right, edit)
            }
            Self::Slip(clip) => crate::nle::slip_feasibility_with_options(doc, *clip, edit),
            Self::Slide(clip) => crate::nle::slide_feasibility_with_options(doc, *clip, edit),
            Self::Ripple {
                tracks,
                pivot,
                options,
            } => crate::nle::ripple_feasibility_with_options(doc, tracks, *pivot, *options, edit),
        }
    }

    fn plan(
        &self,
        doc: &TimelineDoc,
        delta: i64,
        edit: NleEditOptions,
    ) -> PlanResult<crate::nle::PlanOutcome> {
        match self {
            Self::Move(motion) => crate::nle::plan_move_with_options(doc, motion, delta, edit),
            Self::Trim(clip, edge) => {
                crate::nle::plan_trim_with_options(doc, *clip, *edge, delta, edit)
            }
            Self::Roll { left, right } => {
                crate::nle::plan_roll_with_options(doc, *left, *right, delta, edit)
            }
            Self::Slip(clip) => crate::nle::plan_slip_with_options(doc, *clip, delta, edit),
            Self::Slide(clip) => crate::nle::plan_slide_with_options(doc, *clip, delta, edit),
            Self::Ripple {
                tracks,
                pivot,
                options,
            } => crate::nle::plan_ripple_with_options(doc, tracks, *pivot, delta, *options, edit),
        }
    }

    fn edges(&self, doc: &TimelineDoc, clip: ClipId, plan: &EditPlan) -> (bool, bool) {
        match self {
            Self::Trim(_, edge) => (*edge == TrimEdge::Head, *edge == TrimEdge::Tail),
            Self::Roll { left, right } => (clip == *right, clip == *left),
            Self::Slip(_) => (false, false),
            Self::Slide(center) => {
                if clip == *center {
                    (true, true)
                } else if let Some(track_id) = doc.clip_owner(*center)
                    && let Ok(track) = doc.clip_track(track_id)
                {
                    let clips = track.clips();
                    let center_pos = clips.iter().position(|&c| c == *center);
                    let clip_pos = clips.iter().position(|&c| c == clip);
                    match (clip_pos, center_pos) {
                        (Some(p), Some(c)) if p < c => (false, true),
                        (Some(p), Some(c)) if p > c => (true, false),
                        _ => (false, false),
                    }
                } else {
                    (false, false)
                }
            }
            Self::Ripple { .. } if plan.splits.iter().any(|split| split.left == clip) => {
                (false, false)
            }
            Self::Move(_) | Self::Ripple { .. } => (true, true),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum PlacementTransform {
    /// Timeline range edit (move, head/tail trim, roll, slide, ripple).
    Edges((bool, bool)),
    /// Source-only slip: timeline range stays fixed; `source_in` shifts by `delta * ratio`.
    Slip { ratio: f64 },
}

#[derive(Debug)]
pub(super) struct ClipDrag {
    pub lease: Option<crate::LeaseId>,
    origins: Vec<(ClipId, ClipId)>,
    pub(super) action: ClipAction,
    pub anchor: Tick,
    pub second_anchor: Option<Tick>,
    edit: NleEditOptions,
    pub feasibility: EditFeasibility,
    pub mode: RipplePreviewMode,
    pub(super) delta: i64,
    pub(super) clamped_min: bool,
    pub(super) clamped_max: bool,
    #[allow(dead_code)] // Consumed by ClipDrag::media_bounds (wired in Wave 2-Glue)
    primary_clip: ClipId,
    primary_range: TickRange,
    primary_moves: (bool, bool),
    primary_source_in: Option<Tick>,
    primary_warp_phase: Tick,
    primary_linear_speed: Option<f64>,
    secondary_range: Option<(TickRange, (bool, bool))>,
    clips: Vec<ClipId>,
    markers: Vec<MarkerId>,
    motions: Vec<PlacementMotion>,
    marker_origins: Vec<(MarkerId, TickRange)>,
    pub placements: Vec<RippleGhostClip>,
    pub clip_data: Vec<Clip>,
    pub marker_placements: Vec<(MarkerId, TickRange)>,
}

#[derive(Debug)]
struct PlacementMotion {
    track: TrackId,
    clip: Clip,
    range: TickRange,
    transform: PlacementTransform,
}

impl ClipDrag {
    pub fn new(
        doc: &TimelineDoc,
        action: ClipAction,
        anchor: Tick,
        #[allow(dead_code)] // Consumed by ClipDrag::media_bounds (wired in Wave 2-Glue)
        primary_clip: ClipId,
        primary_range: TickRange,
        mode: RipplePreviewMode,
        edit: NleEditOptions,
    ) -> PlanResult<Self> {
        let feasibility = action.feasibility(doc, edit)?;
        let sample = if feasibility.contiguous_delta_range.1 > 0 {
            1
        } else {
            feasibility.contiguous_delta_range.0.max(-1)
        };
        let primary_moves = match &action {
            ClipAction::Trim(_, edge) => (*edge == TrimEdge::Head, *edge == TrimEdge::Tail),
            ClipAction::Roll { left, right } => (primary_clip == *right, primary_clip == *left),
            ClipAction::Slip(_) => (false, false),
            ClipAction::Slide(_) | ClipAction::Move(_) | ClipAction::Ripple { .. } => (true, true),
        };
        let primary_doc_clip = doc.clip(primary_clip);
        let primary_source_in = primary_doc_clip.map(|c| c.source_in);
        let primary_warp_phase = primary_doc_clip.map_or(Tick::ZERO, |c| c.warp_phase_offset);
        let primary_linear_speed = primary_doc_clip.and_then(|c| match c.time_warp {
            ClipTimeWarp::Linear(speed) => Some(speed),
            ClipTimeWarp::Curve(_) => None,
        });
        let secondary_range = match &action {
            ClipAction::Roll { left, right } => {
                let (other, moves) = if primary_clip == *left {
                    (*right, (true, false))
                } else {
                    (*left, (false, true))
                };
                doc.clip(other)
                    .and_then(|c| c.range().ok())
                    .map(|r| (r, moves))
            }
            ClipAction::Slide(center) => doc
                .clip_owner(*center)
                .and_then(|track_id| doc.clip_track(track_id).ok())
                .and_then(|track| {
                    let clips = track.clips();
                    let pos = clips.iter().position(|&c| c == *center)?;
                    if let Some(&right_id) = clips.get(pos + 1) {
                        doc.clip(right_id)
                            .and_then(|c| c.range().ok())
                            .map(|r| (r, (true, false)))
                    } else if let Some(prev) = pos.checked_sub(1) {
                        doc.clip(clips[prev])
                            .and_then(|c| c.range().ok())
                            .map(|r| (r, (false, true)))
                    } else {
                        None
                    }
                }),
            _ => None,
        };
        let mut drag = Self {
            lease: None,
            origins: Vec::new(),
            action,
            edit,
            second_anchor: None,
            anchor,
            feasibility,
            mode,
            delta: 0,
            clamped_min: false,
            clamped_max: false,
            primary_clip,
            primary_range,
            primary_moves,
            primary_source_in,
            primary_warp_phase,
            primary_linear_speed,
            secondary_range,
            clips: Vec::new(),
            markers: Vec::new(),
            motions: Vec::new(),
            marker_origins: Vec::new(),
            placements: Vec::new(),
            clip_data: Vec::new(),
            marker_placements: Vec::new(),
        };
        if sample != 0 {
            let Some(plan) = drag.action.plan(doc, sample, edit)?.into_inner() else {
                return Ok(drag);
            };
            drag.origins
                .extend(plan.splits.iter().map(|s| (s.right, s.original)));
            for op in &plan.delta.forward_ops {
                match op {
                    EditOp::AddClip { track, clip } | EditOp::ReplaceClip { track, clip, .. } => {
                        if let ClipAction::Slip(_) = drag.action {
                            // Reconstruct directly from the committed clip (or undo `sample`) so
                            // zero-delta identity and per-clip linear slip rates stay exact.
                            let base_clip = if let Some(original) = doc.clip(clip.id) {
                                original.clone()
                            } else {
                                let mut fallback = clip.clone();
                                let rate = crate::nle::slip_rate(fallback.time_warp).unwrap_or(1.0);
                                let sd = crate::nle::scale_slip_delta(rate, sample)
                                    .ok_or(CoreError::ArithmeticOverflow)?;
                                fallback.source_in = clip
                                    .source_in
                                    .checked_sub(Tick(sd))
                                    .ok_or(CoreError::ArithmeticOverflow)?;
                                fallback
                            };
                            let ratio = crate::nle::slip_rate(base_clip.time_warp).unwrap_or(1.0);
                            let range = base_clip.range()?;
                            drag.motions.push(PlacementMotion {
                                track: *track,
                                clip: base_clip,
                                range,
                                transform: PlacementTransform::Slip { ratio },
                            });
                            drag.clips.push(clip.id);
                            continue;
                        }
                        let moves = drag.action.edges(doc, clip.id, &plan);
                        let range = shift_edges(clip.range()?, moves, -sample)?;
                        let mut base_clip = clip.clone();
                        // Probe plans for Ripple `AutoSplit` allocate a future cloned warp track
                        // ID that is not committed in `doc` yet. Fall back to the split source's
                        // committed warp track during LiveReflow preview; `finish()` still builds
                        // and commits the cloned hidden warp track cleanly.
                        if let ClipTimeWarp::Curve(warp_ref) = base_clip.time_warp
                            && doc.track(warp_ref.track_id()).is_none()
                            && let Some(source_clip) = plan
                                .splits
                                .iter()
                                .find(|s| s.right == clip.id)
                                .and_then(|s| doc.clip(s.original))
                        {
                            base_clip.time_warp = source_clip.time_warp;
                        }
                        if moves == (true, false) {
                            // Reverse the sample head trim so each update starts at the same phase.
                            base_clip.warp_phase_offset = clip
                                .warp_phase_offset
                                .checked_sub(Tick(sample))
                                .ok_or(CoreError::ArithmeticOverflow)?;
                        }
                        if moves.0 != moves.1
                            && let Some(original) = doc.clip(clip.id)
                        {
                            base_clip.start = original.start;
                            base_clip.duration = original.duration;
                            base_clip.fades = original.fades;
                        }
                        drag.motions.push(PlacementMotion {
                            track: *track,
                            clip: base_clip,
                            range,
                            transform: PlacementTransform::Edges(moves),
                        });
                        drag.clips.push(clip.id);
                    }
                    EditOp::ReplaceMarker { id, marker, .. } => {
                        let range = marker
                            .range
                            .checked_sub(Tick(sample))
                            .ok_or(CoreError::ArithmeticOverflow)?;
                        drag.marker_origins.push((*id, range));
                        drag.markers.push(*id);
                    }
                    _ => {}
                }
            }
            drag.placements.reserve(drag.motions.len());
            if mode == RipplePreviewMode::LiveReflow {
                drag.clip_data.reserve(drag.motions.len());
            }
            drag.marker_placements.reserve(drag.marker_origins.len());
        }
        Ok(drag)
    }

    pub fn begin_reflow(
        &mut self,
        doc: &mut TimelineDoc,
        owner: crate::SessionId,
    ) -> crate::Result<()> {
        if self.mode == RipplePreviewMode::LiveReflow {
            let mut tracks = self
                .motions
                .iter()
                .map(|m| m.track)
                .chain(self.markers.iter().filter_map(|&id| doc.marker_owner(id)))
                .collect::<Vec<_>>();
            tracks.sort_unstable();
            tracks.dedup();
            if !tracks.is_empty() {
                self.lease = Some(doc.begin_clip_preview_lease(owner, &tracks)?);
            }
        }
        Ok(())
    }
    pub fn publish_reflow(
        &self,
        doc: &mut TimelineDoc,
        lease: crate::LeaseId,
    ) -> crate::Result<()> {
        doc.update_reflow(
            lease,
            self.placements
                .iter()
                .zip(&self.clip_data)
                .map(|(p, c)| (p.track_id, c)),
            &self.marker_placements,
            self.edit.crossfade_edit,
            &self.origins,
        )
    }
    pub fn feasible(&self, delta: i128) -> bool {
        let (min, max) = self.feasibility.contiguous_delta_range;
        (i128::from(min)..=i128::from(max)).contains(&delta)
    }

    /// Projects the primary clip's available source-media span into timeline ticks for
    /// `Slip`, `Trim`, and `Roll` handle rails. Reads directly from `doc.clip(primary_clip)`
    /// so zero-slack clips still show their media walls.
    #[allow(dead_code)] // Wired into ViewOverlayInput in Wave 2-Glue
    pub fn media_bounds(&self, doc: &TimelineDoc) -> Option<ClipMediaBounds> {
        if !matches!(
            self.action,
            ClipAction::Slip(_) | ClipAction::Trim(..) | ClipAction::Roll { .. }
        ) {
            return None;
        }
        let clip = doc.clip(self.primary_clip)?;
        let track_id = doc.clip_owner(self.primary_clip)?;
        if clip.loop_mode != ClipLoopMode::Clamp {
            return None;
        }
        let avail = clip.available_range?;
        let clip_range = clip.range().ok()?;
        let (start, end) = match clip.time_warp {
            ClipTimeWarp::Linear(_) => {
                let eff_speed = crate::nle::slip_rate(clip.time_warp)?;
                let current_source_in = match self.action {
                    ClipAction::Slip(_) => {
                        let sd = crate::nle::scale_slip_delta(eff_speed, self.delta)?;
                        i128::from(clip.source_in.0) + i128::from(sd)
                    }
                    _ => i128::from(clip.source_in.0),
                };
                // Anchor `start - warp_phase_offset` is invariant across Head trims / Rolls.
                let t0 = i128::from(clip.start.0) - i128::from(clip.warp_phase_offset.0);
                let map_bound = |src: Tick| -> Option<i128> {
                    let offset = (i128::from(src.0) - current_source_in) as f64 / eff_speed;
                    if !offset.is_finite() {
                        return None;
                    }
                    let rounded = libm::round(offset);
                    if !rounded.is_finite()
                        || rounded < -9_223_372_036_854_775_808.0
                        || rounded >= 9_223_372_036_854_775_808.0
                    {
                        return None;
                    }
                    Some(t0 + rounded as i128)
                };
                let t_lo = map_bound(avail.start())?;
                let t_hi = map_bound(avail.end())?;
                let lo = t_lo
                    .min(t_hi)
                    .clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                    as i64;
                let hi = t_lo
                    .max(t_hi)
                    .clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                    as i64;
                (Tick(lo), Tick(hi))
            }
            ClipTimeWarp::Curve(_) => {
                let (min_d, max_d) = self.feasibility.contiguous_delta_range;
                let s0 = i128::from(clip_range.start().0);
                let e0 = i128::from(clip_range.end().0);
                let (lo, hi) = match self.action {
                    ClipAction::Slip(_) => (
                        s0 + i128::from(min_d) - i128::from(self.delta),
                        e0 + i128::from(max_d) - i128::from(self.delta),
                    ),
                    ClipAction::Trim(_, TrimEdge::Head) => (s0 + i128::from(min_d), e0),
                    ClipAction::Trim(_, TrimEdge::Tail) => (s0, e0 + i128::from(max_d)),
                    ClipAction::Roll { left, .. } => {
                        if self.primary_clip == left {
                            (s0, e0 + i128::from(max_d))
                        } else {
                            (s0 + i128::from(min_d), e0)
                        }
                    }
                    _ => return None,
                };
                (
                    Tick(lo.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64),
                    Tick(hi.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64),
                )
            }
        };
        Some(ClipMediaBounds {
            track_id,
            clip_id: self.primary_clip,
            start,
            end,
        })
    }

    pub fn feedback(&self) -> super::DragFeedbackKind {
        let duration = shift_edges(self.primary_range, self.primary_moves, self.delta)
            .map_or(self.primary_range.duration(), TickRange::duration);
        let action = match self.action {
            ClipAction::Move(_) => super::ClipEditKind::Move,
            ClipAction::Trim(_, TrimEdge::Head) => super::ClipEditKind::TrimStart,
            ClipAction::Trim(_, TrimEdge::Tail) => super::ClipEditKind::TrimEnd,
            ClipAction::Roll { .. } => super::ClipEditKind::Roll,
            ClipAction::Slip(_) => super::ClipEditKind::Slip,
            ClipAction::Slide(_) => super::ClipEditKind::Slide,
            ClipAction::Ripple { .. } => super::ClipEditKind::Ripple,
        };
        let secondary_duration = self.secondary_range.map(|(range, moves)| {
            shift_edges(range, moves, self.delta).map_or(range.duration(), TickRange::duration)
        });
        let source_in = match self.action {
            ClipAction::Slip(_) => self.primary_source_in.and_then(|src| {
                let rate = self
                    .primary_linear_speed
                    .and_then(|s| crate::nle::slip_rate(ClipTimeWarp::Linear(s)))
                    .unwrap_or(1.0);
                let sd = crate::nle::scale_slip_delta(rate, self.delta)?;
                src.checked_add(Tick(sd))
            }),
            ClipAction::Trim(_, TrimEdge::Head) => self.primary_source_in.and_then(|src| {
                let Some(speed) = self.primary_linear_speed else {
                    return Some(src);
                };
                let phase = i128::from(self.primary_warp_phase.0) + i128::from(self.delta);
                let delta_src = if speed.to_bits() == 1.0_f64.to_bits() {
                    phase
                } else if speed.to_bits() == (-1.0_f64).to_bits() {
                    -phase
                } else if speed == 0.0 {
                    0
                } else {
                    let scaled = libm::round(phase as f64 * speed);
                    if !scaled.is_finite()
                        || scaled < -9_223_372_036_854_775_808.0
                        || scaled >= 9_223_372_036_854_775_808.0
                    {
                        return None;
                    }
                    scaled as i128
                };
                let total = i128::from(src.0).checked_add(delta_src)?;
                i64::try_from(total).ok().map(Tick)
            }),
            _ => None,
        };
        super::DragFeedbackKind::Clip {
            action,
            delta_ticks: i128::from(self.delta),
            duration,
            secondary_duration,
            source_in,
            feasibility: self.feasibility,
            clamped_min: self.clamped_min,
            clamped_max: self.clamped_max,
        }
    }

    pub fn exclusions(&self) -> SnapExclusions<'_> {
        SnapExclusions {
            clips: &self.clips,
            markers: &self.markers,
            ..SnapExclusions::default()
        }
    }

    pub fn update(
        &mut self,
        raw_delta: i128,
        snapped_delta: Option<i128>,
    ) -> Result<bool, CoreError> {
        let (min, max) = self.feasibility.contiguous_delta_range;
        let legal = i128::from(min)..=i128::from(max);
        let snap_is_legal = snapped_delta.is_some_and(|delta| legal.contains(&delta));
        self.clamped_min = !snap_is_legal && raw_delta < i128::from(min);
        self.clamped_max = !snap_is_legal && raw_delta > i128::from(max);
        let delta = if let Some(snapped) = snapped_delta.filter(|_| snap_is_legal) {
            snapped as i64
        } else {
            raw_delta.clamp(i128::from(min), i128::from(max)) as i64
        };
        if delta == self.delta {
            return Ok(snap_is_legal);
        }
        self.placements.clear();
        self.clip_data.clear();
        self.marker_placements.clear();
        if delta != 0 {
            for motion in &self.motions {
                match motion.transform {
                    PlacementTransform::Edges(moves) => {
                        let range = shift_edges(motion.range, moves, delta)?;
                        self.placements.push(RippleGhostClip {
                            track_id: motion.track,
                            clip_id: motion.clip.id,
                            range,
                        });
                        if self.mode == RipplePreviewMode::LiveReflow {
                            let mut clip = motion.clip.clone();
                            clip.start = range.start();
                            clip.duration = range.duration();
                            if moves.0 != moves.1 {
                                if self.edit.fade_split
                                    == crate::nle::FadeSplitPolicy::RefitToClipBounds
                                    && motion.clip.has_legacy_fades()
                                {
                                    clip.refit_legacy_fades(&motion.clip)?;
                                } else {
                                    clip.fades = project_clip_fades_for_placement(
                                        &motion.clip,
                                        range,
                                        FadePlacement::Trim,
                                        self.edit.fade_split,
                                    )
                                    .map_err(|_| {
                                        CoreError::EditRejected("invalid live fade placement")
                                    })?;
                                }
                            }
                            if moves == (true, false) {
                                clip.warp_phase_offset = clip
                                    .warp_phase_offset
                                    .checked_add(Tick(delta))
                                    .ok_or(CoreError::ArithmeticOverflow)?;
                            }
                            self.clip_data.push(clip);
                        }
                    }
                    PlacementTransform::Slip { ratio } => {
                        let range = motion.range;
                        self.placements.push(RippleGhostClip {
                            track_id: motion.track,
                            clip_id: motion.clip.id,
                            range,
                        });
                        if self.mode == RipplePreviewMode::LiveReflow {
                            let mut clip = motion.clip.clone();
                            let slip_delta = crate::nle::scale_slip_delta(ratio, delta)
                                .ok_or(CoreError::ArithmeticOverflow)?;
                            clip.source_in = clip
                                .source_in
                                .checked_add(Tick(slip_delta))
                                .ok_or(CoreError::ArithmeticOverflow)?;
                            self.clip_data.push(clip);
                        }
                    }
                }
            }
            for &(id, origin) in &self.marker_origins {
                let range = origin
                    .checked_add(Tick(delta))
                    .ok_or(CoreError::ArithmeticOverflow)?;
                self.marker_placements.push((id, range));
            }
        }
        self.delta = delta;
        Ok(snap_is_legal)
    }

    pub fn finish(&self, doc: &TimelineDoc) -> PlanResult<Option<EditPlan>> {
        Ok(self.action.plan(doc, self.delta, self.edit)?.into_inner())
    }
}

fn shift_edges(range: TickRange, moves: (bool, bool), delta: i64) -> Result<TickRange, CoreError> {
    let start = range
        .start()
        .checked_add(Tick(if moves.0 { delta } else { 0 }))
        .ok_or(CoreError::ArithmeticOverflow)?;
    let end = range
        .end()
        .checked_add(Tick(if moves.1 { delta } else { 0 }))
        .ok_or(CoreError::ArithmeticOverflow)?;
    TickRange::try_new(
        start,
        end.checked_sub(start)
            .ok_or(CoreError::ArithmeticOverflow)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{DocId, PayloadId};
    use crate::interaction::{ClipEditKind, DragFeedbackKind};
    use crate::model::{ClipPlacementPolicy, ClipTrack, TrackKind};
    use crate::nle::apply_plan;
    use crate::time::FrameRate;

    fn tr(start: i64, end: i64) -> TickRange {
        TickRange::try_new(Tick(start), Tick(end - start)).unwrap()
    }

    fn make_clip(start: i64, end: i64, source_in: i64, avail: Option<(i64, i64)>) -> Clip {
        let mut c = Clip::new(
            tr(start, end),
            Tick(source_in),
            FrameRate::default(),
            PayloadId(1),
        )
        .unwrap();
        c.available_range = avail.map(|(a, b)| tr(a, b));
        c
    }

    #[test]
    fn slip_drag_live_reflow_matches_plan_and_reports_media_bounds_and_feedback() {
        let mut doc = TimelineDoc::new(DocId(901));
        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
            )
            .unwrap();
        let clip_id = doc
            .add_clip(track, make_clip(100, 120, 10, Some((0, 50))))
            .unwrap();

        let mut drag = ClipDrag::new(
            &doc,
            ClipAction::Slip(clip_id),
            Tick(110),
            clip_id,
            tr(100, 120),
            RipplePreviewMode::LiveReflow,
            NleEditOptions::default(),
        )
        .unwrap();
        assert_eq!(drag.feasibility.contiguous_delta_range, (-10, 20));
        assert_eq!(
            drag.media_bounds(&doc),
            Some(ClipMediaBounds {
                track_id: track,
                clip_id,
                start: Tick(90),
                end: Tick(140),
            })
        );

        // Update forward by +5: media rail shifts left by 5, source_in becomes 15, range stays [100, 120).
        drag.update(5, None).unwrap();
        assert_eq!(drag.placements.len(), 1);
        assert_eq!(drag.placements[0].range, tr(100, 120));
        assert_eq!(drag.clip_data.len(), 1);
        assert_eq!(drag.clip_data[0].source_in, Tick(15));
        assert_eq!(
            drag.media_bounds(&doc),
            Some(ClipMediaBounds {
                track_id: track,
                clip_id,
                start: Tick(85),
                end: Tick(135),
            })
        );
        match drag.feedback() {
            DragFeedbackKind::Clip {
                action,
                delta_ticks,
                duration,
                secondary_duration,
                source_in,
                ..
            } => {
                assert_eq!(action, ClipEditKind::Slip);
                assert_eq!(delta_ticks, 5);
                assert_eq!(duration, Tick(20));
                assert_eq!(secondary_duration, None);
                assert_eq!(source_in, Some(Tick(15)));
            }
            other => panic!("unexpected feedback: {other:?}"),
        }

        // Returning to zero restores empty live delta cleanly, then +5 commits exact match.
        drag.update(0, None).unwrap();
        assert_eq!(drag.placements.len(), 0);
        assert_eq!(drag.clip_data.len(), 0);
        drag.update(5, None).unwrap();
        let plan = drag.finish(&doc).unwrap().unwrap();
        apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
        assert_eq!(doc.clip(clip_id).unwrap().source_in, Tick(15));
        assert_eq!(doc.clip(clip_id).unwrap().range().unwrap(), tr(100, 120));
    }

    #[test]
    fn zero_slack_clip_still_reports_exact_media_bounds() {
        let mut doc = TimelineDoc::new(DocId(902));
        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
            )
            .unwrap();
        let clip_id = doc
            .add_clip(track, make_clip(50, 70, 0, Some((0, 20))))
            .unwrap();
        let drag = ClipDrag::new(
            &doc,
            ClipAction::Slip(clip_id),
            Tick(60),
            clip_id,
            tr(50, 70),
            RipplePreviewMode::LiveReflow,
            NleEditOptions::default(),
        )
        .unwrap();
        assert_eq!(drag.feasibility.contiguous_delta_range, (0, 0));
        assert_eq!(
            drag.media_bounds(&doc),
            Some(ClipMediaBounds {
                track_id: track,
                clip_id,
                start: Tick(50),
                end: Tick(70),
            })
        );
    }

    #[test]
    fn slide_roll_and_trim_feedback_populate_secondary_duration_and_source_in() {
        let mut doc = TimelineDoc::new(DocId(903));
        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
            )
            .unwrap();
        let left = doc
            .add_clip(track, make_clip(0, 20, 0, Some((0, 40))))
            .unwrap();
        let mid = doc
            .add_clip(track, make_clip(20, 40, 5, Some((0, 40))))
            .unwrap();
        let right = doc
            .add_clip(track, make_clip(40, 70, 10, Some((0, 50))))
            .unwrap();

        // Slide middle clip by +5: left -> [0, 25), mid -> [25, 45), right -> [45, 70) (dur 25).
        let mut slide = ClipDrag::new(
            &doc,
            ClipAction::Slide(mid),
            Tick(30),
            mid,
            tr(20, 40),
            RipplePreviewMode::LiveReflow,
            NleEditOptions::default(),
        )
        .unwrap();
        slide.update(5, None).unwrap();
        assert_eq!(slide.clip_data.len(), 3);
        let right_preview = slide.clip_data.iter().find(|c| c.id == right).unwrap();
        assert_eq!(right_preview.range().unwrap(), tr(45, 70));
        assert_eq!(right_preview.warp_phase_offset, Tick(5));
        match slide.feedback() {
            DragFeedbackKind::Clip {
                action,
                duration,
                secondary_duration,
                ..
            } => {
                assert_eq!(action, ClipEditKind::Slide);
                assert_eq!(duration, Tick(20));
                assert_eq!(secondary_duration, Some(Tick(25)));
            }
            other => panic!("unexpected feedback: {other:?}"),
        }

        // Roll seam (left, mid) by +4: left dur 24, mid (secondary) dur 16.
        let mut roll = ClipDrag::new(
            &doc,
            ClipAction::Roll { left, right: mid },
            Tick(20),
            left,
            tr(0, 20),
            RipplePreviewMode::GhostOverlay,
            NleEditOptions::default(),
        )
        .unwrap();
        roll.update(4, None).unwrap();
        match roll.feedback() {
            DragFeedbackKind::Clip {
                action,
                duration,
                secondary_duration,
                ..
            } => {
                assert_eq!(action, ClipEditKind::Roll);
                assert_eq!(duration, Tick(24));
                assert_eq!(secondary_duration, Some(Tick(16)));
            }
            other => panic!("unexpected feedback: {other:?}"),
        }

        // TrimStart on right by +6: source_in feedback reports 10 + 6 = 16; media bounds stay fixed.
        let mut trim = ClipDrag::new(
            &doc,
            ClipAction::Trim(right, TrimEdge::Head),
            Tick(40),
            right,
            tr(40, 70),
            RipplePreviewMode::LiveReflow,
            NleEditOptions::default(),
        )
        .unwrap();
        let bounds_before = trim.media_bounds(&doc).unwrap();
        trim.update(6, None).unwrap();
        assert_eq!(trim.media_bounds(&doc).unwrap(), bounds_before);
        assert_eq!(bounds_before.start, Tick(30));
        assert_eq!(bounds_before.end, Tick(80));
        match trim.feedback() {
            DragFeedbackKind::Clip {
                action,
                duration,
                source_in,
                ..
            } => {
                assert_eq!(action, ClipEditKind::TrimStart);
                assert_eq!(duration, Tick(24));
                assert_eq!(source_in, Some(Tick(16)));
            }
            other => panic!("unexpected feedback: {other:?}"),
        }
    }

    #[test]
    fn slip_drag_agrees_across_feasibility_live_reflow_media_bounds_and_commit_for_linear_speeds() {
        // (speed, source_in, avail, expected_feas, expected_bounds_0, test_delta, expected_src_after)
        let cases = [
            (
                1.0_f64,
                10_i64,
                (0_i64, 50_i64),
                (-10_i64, 20_i64),
                (90_i64, 140_i64),
                6_i64,
                16_i64,
            ),
            (
                2.0_f64,
                20_i64,
                (0_i64, 100_i64),
                (-10_i64, 20_i64),
                (90_i64, 140_i64),
                6_i64,
                32_i64,
            ),
            (
                0.5_f64,
                10_i64,
                (0_i64, 30_i64),
                (-20_i64, 20_i64),
                (80_i64, 140_i64),
                6_i64,
                13_i64,
            ),
            (
                -1.0_f64,
                30_i64,
                (0_i64, 50_i64),
                (-20_i64, 10_i64),
                (80_i64, 130_i64),
                6_i64,
                24_i64,
            ),
        ];
        for (idx, (speed, src_in, avail, expected_feas, bounds0, delta, expected_src)) in
            cases.into_iter().enumerate()
        {
            let mut doc = TimelineDoc::new(DocId(910 + idx as u64));
            let track = doc
                .add_track(
                    None,
                    TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
                )
                .unwrap();
            let mut clip = make_clip(100, 120, src_in, Some(avail));
            clip.time_warp = ClipTimeWarp::Linear(speed);
            let clip_id = doc.add_clip(track, clip).unwrap();

            let mut drag = ClipDrag::new(
                &doc,
                ClipAction::Slip(clip_id),
                Tick(110),
                clip_id,
                tr(100, 120),
                RipplePreviewMode::LiveReflow,
                NleEditOptions::default(),
            )
            .unwrap();
            assert_eq!(
                drag.feasibility.contiguous_delta_range, expected_feas,
                "speed {speed}"
            );
            assert_eq!(
                drag.media_bounds(&doc),
                Some(ClipMediaBounds {
                    track_id: track,
                    clip_id,
                    start: Tick(bounds0.0),
                    end: Tick(bounds0.1),
                }),
                "speed {speed} initial bounds"
            );

            // At min_delta the left media wall meets clip.start (100); at max_delta the right wall meets clip.end (120).
            drag.update(i128::from(expected_feas.0), None).unwrap();
            assert_eq!(drag.media_bounds(&doc).unwrap().start, Tick(100));
            drag.update(i128::from(expected_feas.1), None).unwrap();
            assert_eq!(drag.media_bounds(&doc).unwrap().end, Tick(120));

            // At `delta`: LiveReflow, media_bounds, feedback, and commit all agree bit-for-bit.
            drag.update(i128::from(delta), None).unwrap();
            assert_eq!(drag.clip_data[0].source_in, Tick(expected_src));
            assert_eq!(
                drag.media_bounds(&doc),
                Some(ClipMediaBounds {
                    track_id: track,
                    clip_id,
                    start: Tick(bounds0.0 - delta),
                    end: Tick(bounds0.1 - delta),
                }),
                "speed {speed} shifted bounds"
            );
            match drag.feedback() {
                DragFeedbackKind::Clip {
                    action: ClipEditKind::Slip,
                    delta_ticks,
                    source_in,
                    ..
                } => {
                    assert_eq!(delta_ticks, i128::from(delta));
                    assert_eq!(source_in, Some(Tick(expected_src)));
                }
                other => panic!("unexpected feedback for speed {speed}: {other:?}"),
            }

            let plan = drag.finish(&doc).unwrap().unwrap();
            apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
            assert_eq!(doc.clip(clip_id).unwrap().source_in, Tick(expected_src));
        }
    }

    #[test]
    fn live_reflow_autosplit_curve_warp_falls_back_to_committed_warp_track_and_commits_clone() {
        use crate::ReadView;
        use crate::curve::{Interpolation, KeyTangent};
        use crate::id::{ScalarCurveRef, SessionId};
        use crate::model::{CurveKey, CurveTrack, TrackFlags};
        use crate::nle::SpanningClipPolicy;
        use crate::view::{
            TimelineViewSnapshot, ViewOverlayInput, Viewport2D, build_view_snapshot,
        };

        let mut doc = TimelineDoc::new(DocId(920));
        let mut curve = CurveTrack::default();
        let linear = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        curve
            .insert_key(CurveKey::new(Tick(0), 0.0, linear))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(100), 100.0, linear))
            .unwrap();
        let orig_warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
            )
            .unwrap();
        let mut clip = make_clip(0, 40, 0, Some((0, 100)));
        clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(orig_warp));
        let clip_id = doc.add_clip(track, clip).unwrap();

        let options = RippleOptions {
            spanning: SpanningClipPolicy::AutoSplit,
            preview: RipplePreviewMode::LiveReflow,
            ..RippleOptions::default()
        };
        let mut drag = ClipDrag::new(
            &doc,
            ClipAction::Ripple {
                tracks: alloc::vec![track],
                pivot: Tick(20),
                options,
            },
            Tick(20),
            clip_id,
            tr(0, 40),
            RipplePreviewMode::LiveReflow,
            NleEditOptions::default(),
        )
        .unwrap();
        drag.begin_reflow(&mut doc, SessionId(7)).unwrap();
        let lease = drag.lease.expect("live reflow lease");
        drag.update(10, None).unwrap();

        // Every LiveReflow clip (including the AutoSplit right fragment) must reference
        // an existing committed warp TrackId and pass source bounds validation.
        assert_eq!(drag.clip_data.len(), 2);
        for preview_clip in &drag.clip_data {
            let ClipTimeWarp::Curve(warp_ref) = preview_clip.time_warp else {
                panic!("expected curve warp on preview clip");
            };
            assert_eq!(warp_ref.track_id(), orig_warp);
            let warp_curve = doc.curve_track(warp_ref.track_id()).unwrap();
            preview_clip
                .validate_clip_source_bounds(Some(warp_curve))
                .unwrap();
        }

        // Publishing reflow and building a view snapshot must succeed with both fragments visible.
        drag.publish_reflow(&mut doc, lease).unwrap();
        let mut snapshot = TimelineViewSnapshot::default();
        let viewport = Viewport2D {
            time_spanned: 80.0,
            ..Viewport2D::default()
        };
        build_view_snapshot(
            &mut doc,
            ReadView::Preview(lease),
            &viewport,
            &ViewOverlayInput::default(),
            &mut snapshot,
        )
        .unwrap();
        assert_eq!(snapshot.clips.len(), 2);

        // Ending the preview lease and committing still emits the cloned independent hidden warp track.
        doc.cancel_lease(lease).unwrap();
        let plan = drag.finish(&doc).unwrap().unwrap();
        let right_id = plan.splits[0].right;
        apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
        let ClipTimeWarp::Curve(right_warp) = doc.clip(right_id).unwrap().time_warp else {
            panic!("expected cloned curve warp on committed right fragment");
        };
        assert_ne!(right_warp.track_id(), orig_warp);
        assert!(
            doc.track(right_warp.track_id())
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::HIDDEN)
        );
    }
}
