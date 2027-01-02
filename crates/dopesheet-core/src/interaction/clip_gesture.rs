//! Clip gestures use the NLE solvers and cache the affine placement preview at Begin.

use alloc::vec::Vec;

use crate::error::CoreError;
use crate::id::{ClipId, MarkerId, TrackId};
use crate::model::{Clip, TimelineDoc};
use crate::nle::{
    ConstraintBlocker, EditFeasibility, EditPlan, FadePlacement, NleEditOptions, PlanResult,
    RippleOptions, RipplePreviewMode, TrimEdge, project_clip_fades_for_placement,
};
use crate::time::{Tick, TickRange};
use crate::transaction::EditOp;
use crate::view::RippleGhostClip;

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
            Self::Ripple {
                tracks,
                pivot,
                options,
            } => crate::nle::plan_ripple_with_options(doc, tracks, *pivot, delta, *options, edit),
        }
    }

    fn edges(&self, clip: ClipId, plan: &EditPlan) -> (bool, bool) {
        match self {
            Self::Trim(_, edge) => (*edge == TrimEdge::Head, *edge == TrimEdge::Tail),
            Self::Roll { left, right } => (clip == *right, clip == *left),
            Self::Ripple { .. } if plan.splits.iter().any(|split| split.left == clip) => {
                (false, false)
            }
            Self::Move(_) | Self::Ripple { .. } => (true, true),
        }
    }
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
    primary_range: TickRange,
    primary_moves: (bool, bool),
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
    moves: (bool, bool),
}

impl ClipDrag {
    pub fn new(
        doc: &TimelineDoc,
        action: ClipAction,
        anchor: Tick,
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
            ClipAction::Move(_) | ClipAction::Ripple { .. } => (true, true),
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
            primary_range,
            primary_moves,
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
                        let moves = drag.action.edges(clip.id, &plan);
                        let range = shift_edges(clip.range()?, moves, -sample)?;
                        let mut base_clip = clip.clone();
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
                            moves,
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

    pub fn feedback(&self) -> super::DragFeedbackKind {
        let duration = shift_edges(self.primary_range, self.primary_moves, self.delta)
            .map_or(self.primary_range.duration(), TickRange::duration);
        let action = match self.action {
            ClipAction::Move(_) => super::ClipEditKind::Move,
            ClipAction::Trim(_, TrimEdge::Head) => super::ClipEditKind::TrimStart,
            ClipAction::Trim(_, TrimEdge::Tail) => super::ClipEditKind::TrimEnd,
            ClipAction::Roll { .. } => super::ClipEditKind::Roll,
            ClipAction::Ripple { .. } => super::ClipEditKind::Ripple,
        };
        super::DragFeedbackKind::Clip {
            action,
            delta_ticks: i128::from(self.delta),
            duration,
            secondary_duration: None,
            source_in: None,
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
                let range = shift_edges(motion.range, motion.moves, delta)?;
                self.placements.push(RippleGhostClip {
                    track_id: motion.track,
                    clip_id: motion.clip.id,
                    range,
                });
                if self.mode == RipplePreviewMode::LiveReflow {
                    let mut clip = motion.clip.clone();
                    clip.start = range.start();
                    clip.duration = range.duration();
                    if motion.moves.0 != motion.moves.1 {
                        if self.edit.fade_split == crate::nle::FadeSplitPolicy::RefitToClipBounds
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
                            .map_err(|_| CoreError::EditRejected("invalid live fade placement"))?;
                        }
                    }
                    if motion.moves == (true, false) {
                        clip.warp_phase_offset = clip
                            .warp_phase_offset
                            .checked_add(Tick(delta))
                            .ok_or(CoreError::ArithmeticOverflow)?;
                    }
                    self.clip_data.push(clip);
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
