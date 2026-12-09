//! Clip gestures use the NLE solvers and cache the affine placement preview at Begin.

use alloc::{collections::BTreeSet, vec::Vec};

use crate::error::CoreError;
use crate::id::{ClipId, MarkerId, TrackId};
use crate::model::doc::edit::clip_overlaps;
use crate::model::{Clip, ClipTimeWarp, TimelineDoc};
use crate::nle::{
    ConstraintBlocker, EditFeasibility, EditPlan, PlanResult, RippleOptions, RipplePreviewMode,
    TrimEdge, plan_ripple, plan_roll, plan_trim, ripple_feasibility, roll_feasibility,
    trim_feasibility,
};
use crate::time::{Tick, TickRange};
use crate::transaction::{EditDelta, EditOp};
use crate::view::RippleGhostClip;

use super::geometry::locked;
use super::hit::ClipEdge;
use super::snap::SnapExclusions;

#[derive(Debug)]
pub(super) enum ClipAction {
    Move(MoveClips),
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
            .ok_or(CoreError::EditRejected("roll needs an adjacent clip"))?;
        Ok(Self::Roll { left, right })
    }

    fn feasibility(&self, doc: &TimelineDoc) -> PlanResult<EditFeasibility> {
        match self {
            Self::Move(motion) => motion.feasibility(doc),
            Self::Trim(clip, edge) => trim_feasibility(doc, *clip, *edge),
            Self::Roll { left, right } => roll_feasibility(doc, *left, *right),
            Self::Ripple {
                tracks,
                pivot,
                options,
            } => ripple_feasibility(doc, tracks, *pivot, *options),
        }
    }

    fn plan(&self, doc: &TimelineDoc, delta: i64) -> PlanResult<EditPlan> {
        match self {
            Self::Move(motion) => motion.plan(doc, delta),
            Self::Trim(clip, edge) => plan_trim(doc, *clip, *edge, delta),
            Self::Roll { left, right } => plan_roll(doc, *left, *right, delta),
            Self::Ripple {
                tracks,
                pivot,
                options,
            } => plan_ripple(doc, tracks, *pivot, delta, *options),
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
    action: ClipAction,
    pub anchor: Tick,
    pub feasibility: EditFeasibility,
    pub mode: RipplePreviewMode,
    delta: i64,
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
        mode: RipplePreviewMode,
    ) -> PlanResult<Self> {
        let feasibility = action.feasibility(doc)?;
        let sample = if feasibility.contiguous_delta_range.1 > 0 {
            1
        } else {
            feasibility.contiguous_delta_range.0.max(-1)
        };
        let mut drag = Self {
            action,
            anchor,
            feasibility,
            mode,
            delta: 0,
            clips: Vec::new(),
            markers: Vec::new(),
            motions: Vec::new(),
            marker_origins: Vec::new(),
            placements: Vec::new(),
            clip_data: Vec::new(),
            marker_placements: Vec::new(),
        };
        if sample != 0 {
            let plan = drag.action.plan(doc, sample)?;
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
                            base_clip.fade_in = original.fade_in;
                            base_clip.fade_out = original.fade_out;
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
                    clip.fade_in = clip.fade_in.min(clip.duration);
                    clip.fade_out = clip.fade_out.min(clip.duration);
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
        (self.delta != 0)
            .then(|| self.action.plan(doc, self.delta))
            .transpose()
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

/// Rigidly moves selected clips and their linked peers. All shifted source windows retain
/// their phase. Only crossfades to fixed neighbors can introduce new media constraints.
#[derive(Debug)]
pub(super) struct MoveClips {
    members: BTreeSet<ClipId>,
    tracks: Vec<TrackId>,
}

impl MoveClips {
    pub fn new(doc: &TimelineDoc, clips: impl IntoIterator<Item = ClipId>) -> Self {
        let mut members = BTreeSet::new();
        for id in clips {
            members.insert(id);
            if let Some(group) = doc
                .clip(id)
                .and_then(|clip| clip.link_group)
                .and_then(|group| doc.link_group(group))
            {
                members.extend(group.clips());
            }
        }
        let mut tracks: Vec<_> = doc
            .tracks()
            .filter_map(|(track, _)| {
                doc.clip_track(track).ok().and_then(|index| {
                    index
                        .clips()
                        .iter()
                        .any(|id| members.contains(id))
                        .then_some(track)
                })
            })
            .collect();
        tracks.sort_unstable();
        Self { members, tracks }
    }

    fn feasibility(&self, doc: &TimelineDoc) -> PlanResult<EditFeasibility> {
        if let Some(track) = self.tracks.iter().find_map(|&id| locked(doc, id)) {
            let blocker = Some(ConstraintBlocker::LockedTrack(track));
            return Ok(EditFeasibility {
                contiguous_delta_range: (0, 0),
                min_blocker: blocker,
                max_blocker: blocker,
            });
        }
        let mut events = Vec::new();
        let (mut min, mut max) = (i64::MIN, i64::MAX);
        for &track in &self.tracks {
            let mut moving = Vec::new();
            let mut fixed = Vec::new();
            for &id in doc.clip_track(track)?.clips() {
                let range = doc
                    .clip(id)
                    .ok_or(CoreError::InvalidHandle("clip"))?
                    .range()?;
                if self.members.contains(&id) {
                    min = min.max(range.start().0.min(0) - range.start().0);
                    max = max.min(i64::MAX.saturating_sub(range.end().0));
                    moving.extend([range.start(), range.end()]);
                } else {
                    fixed.extend([range.start(), range.end()]);
                }
            }
            events.extend(moving.into_iter().flat_map(|tick| {
                fixed
                    .iter()
                    .filter_map(move |&edge| i64::try_from(edge.diff_i128(tick)).ok())
            }));
        }
        events.sort_unstable();
        events.dedup();
        let position = |delta| self.validate(doc, delta);
        let (min, min_blocker) = connected_side(&events, min, -1, position);
        let (max, max_blocker) = connected_side(&events, max, 1, position);
        Ok(EditFeasibility {
            contiguous_delta_range: (min, max),
            min_blocker,
            max_blocker,
        })
    }

    fn validate(&self, doc: &TimelineDoc, delta: i64) -> Result<(), ConstraintBlocker> {
        for &track in &self.tracks {
            if let Some(locked) = locked(doc, track) {
                return Err(ConstraintBlocker::LockedTrack(locked));
            }
            let index = doc
                .clip_track(track)
                .map_err(|_| ConstraintBlocker::OverlapExceeded(track))?;
            let intervals = index
                .clips()
                .iter()
                .map(|&id| self.range(doc, id, delta).map(|range| (id, range)))
                .collect::<Result<_, _>>()?;
            let pairs = clip_overlaps(index.policy(), intervals)
                .map_err(|_| ConstraintBlocker::OverlapExceeded(track))?;
            for (left, right) in pairs {
                if self.members.contains(&left) == self.members.contains(&right) {
                    continue;
                }
                let overlap = self
                    .range(doc, left, delta)?
                    .intersection(self.range(doc, right, delta)?)
                    .ok_or(ConstraintBlocker::OverlapExceeded(track))?
                    .duration();
                let a = doc
                    .clip(left)
                    .ok_or(ConstraintBlocker::MediaHandleExhausted(left))?;
                let b = doc
                    .clip(right)
                    .ok_or(ConstraintBlocker::MediaHandleExhausted(right))?;
                let tail = a
                    .duration
                    .checked_add(overlap)
                    .ok_or(ConstraintBlocker::WarpBoundsExceeded(left))?;
                validate_window(doc, a, Tick::ZERO, tail)?;
                validate_window(doc, b, Tick(-overlap.0), b.duration)?;
            }
        }
        Ok(())
    }

    fn range(
        &self,
        doc: &TimelineDoc,
        id: ClipId,
        delta: i64,
    ) -> Result<TickRange, ConstraintBlocker> {
        let clip = doc.clip(id).ok_or(ConstraintBlocker::TimelineFloor)?;
        let range = clip.range().map_err(|_| ConstraintBlocker::TimelineFloor)?;
        if !self.members.contains(&id) {
            return Ok(range);
        }
        range
            .checked_add(Tick(delta))
            .filter(|next| next.start().0 >= clip.start.0.min(0))
            .ok_or(ConstraintBlocker::TimelineFloor)
    }

    fn plan(&self, doc: &TimelineDoc, delta: i64) -> PlanResult<EditPlan> {
        self.validate(doc, delta)?;
        let mut ops = Vec::with_capacity(self.members.len());
        for &track in &self.tracks {
            for &id in doc
                .clip_track(track)?
                .clips()
                .iter()
                .filter(|id| self.members.contains(id))
            {
                let mut clip = doc
                    .clip(id)
                    .ok_or(CoreError::InvalidHandle("clip"))?
                    .clone();
                clip.start = self.range(doc, id, delta)?.start();
                ops.push(EditOp::ReplaceClip { track, id, clip });
            }
        }
        let mut delta = EditDelta::new(doc, ops);
        delta.dirty_tracks.clone_from(&self.tracks);
        Ok(EditPlan {
            doc_id: delta.doc_id,
            base_head: delta.expected_head,
            delta,
            splits: Vec::new(),
            affected_tracks: self.tracks.clone(),
        })
    }
}

fn validate_window(
    doc: &TimelineDoc,
    clip: &Clip,
    min: Tick,
    max: Tick,
) -> Result<(), ConstraintBlocker> {
    let warp = match clip.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(curve) => Some(
            doc.curve_track(curve.track_id())
                .map_err(|_| ConstraintBlocker::WarpBoundsExceeded(clip.id))?,
        ),
    };
    clip.validate_source_window(min, max, warp)
        .map_err(|error| match error {
            CoreError::EditRejected(_) => ConstraintBlocker::MediaHandleExhausted(clip.id),
            _ => ConstraintBlocker::WarpBoundsExceeded(clip.id),
        })
}

// Between consecutive boundary crossings, each overlap length is affine in the drag
// delta. A source window is legal over a cell if the windows at both ends are legal.
fn connected_side(
    events: &[i64],
    limit: i64,
    direction: i64,
    validate: impl Fn(i64) -> Result<(), ConstraintBlocker>,
) -> (i64, Option<ConstraintBlocker>) {
    let mut legal = 0;
    while legal != limit {
        let first = legal + direction;
        if let Err(blocker) = validate(first) {
            return (legal, Some(blocker));
        }
        let nearest = if direction > 0 {
            events
                .get(events.partition_point(|&delta| delta < first))
                .copied()
                .unwrap_or(limit)
                .min(limit)
        } else {
            events
                .partition_point(|&delta| delta <= first)
                .checked_sub(1)
                .map_or(limit, |idx| events[idx])
                .max(limit)
        };
        let end = if nearest == first || (nearest == limit && events.binary_search(&limit).is_err())
        {
            nearest
        } else {
            nearest - direction
        };
        legal = first;
        if end == first {
            continue;
        }
        if let Err(mut blocker) = validate(end) {
            let mut illegal = end;
            while legal.abs_diff(illegal) > 1 {
                let mid = i64::midpoint(legal, illegal);
                match validate(mid) {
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
    (legal, Some(ConstraintBlocker::TimelineFloor))
}
