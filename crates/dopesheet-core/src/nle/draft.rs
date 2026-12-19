use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::{CoreError, Result};
use crate::id::{ClipId, LinkGroupId, TrackId};
use crate::model::doc::edit::{clip_id_at, clip_overlaps, link_id_at};
use crate::model::{Clip, Marker, TimelineDoc, TransitionCurve};
use crate::time::{Tick, TickRange};
use crate::transaction::{EditDelta, EditOp};

use super::geometry::{
    BoundaryEvents, FeasibilityScratch, GeometryResult, Motion, MotionKind, PreparedTrack,
    TrackMotion, connected_side,
};
use super::{ConstraintBlocker, EditFeasibility, EditPlan, PlanOutcome, PlanResult, SplitRecord};

#[derive(Debug)]
pub(super) enum MarkerEdit {
    Shift(Marker),
    Remove(Marker),
}

/// Prospective clip placement and marker changes, shared by checking and emitting plans.
pub(super) struct Draft<'a> {
    pub doc: &'a TimelineDoc,
    pub splits: Vec<SplitRecord>,
    tracks: BTreeMap<TrackId, TrackMotion>,
    new_clips: Vec<(TrackId, ClipId)>,
    right_groups: Vec<Vec<ClipId>>,
    markers: Vec<(TrackId, MarkerEdit)>,
    edit_point_bounds: (i128, i128),
    blocked: Option<ConstraintBlocker>,
}

impl<'a> Draft<'a> {
    pub fn new(doc: &'a TimelineDoc) -> Self {
        Self {
            doc,
            splits: Vec::new(),
            tracks: BTreeMap::new(),
            new_clips: Vec::new(),
            right_groups: Vec::new(),
            markers: Vec::new(),
            edit_point_bounds: (i128::MIN, i128::MAX),
            blocked: None,
        }
    }

    pub fn clip(&self, id: ClipId) -> Result<&'a Clip> {
        self.doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))
    }

    pub fn put(&mut self, owner: TrackId, clip: Clip, kind: MotionKind) -> Result<()> {
        let track = self.track_mut(owner)?;
        track.changed.insert(clip.id);
        track.clips.insert(clip.id, Motion { clip, kind });
        Ok(())
    }

    pub fn add(&mut self, track: TrackId, mut clip: Clip, kind: MotionKind) -> Result<ClipId> {
        let id = clip_id_at(self.doc, self.new_clips.len())?;
        clip.id = id;
        self.put(track, clip, kind)?;
        self.new_clips.push((track, id));
        Ok(id)
    }

    pub fn remove(&mut self, owner: TrackId, clip: ClipId) -> Result<()> {
        let track = self.track_mut(owner)?;
        track.changed.insert(clip);
        track.clips.remove(&clip);
        Ok(())
    }

    pub fn link_right_fragments(&mut self, mut members: Vec<ClipId>) -> Result<LinkGroupId> {
        let group = link_id_at(self.doc, self.right_groups.len())?;
        members.sort_unstable();
        self.right_groups.push(members);
        Ok(group)
    }

    pub fn marker(&mut self, track: TrackId, edit: MarkerEdit) {
        self.check_lock(track);
        self.markers.push((track, edit));
    }

    pub fn block(&mut self, blocker: ConstraintBlocker) {
        self.blocked.get_or_insert(blocker);
    }

    pub fn bound_edit_point(&mut self, min: i128, max: i128) {
        self.edit_point_bounds = (min, max);
    }

    fn track_mut(&mut self, track: TrackId) -> Result<&mut TrackMotion> {
        use alloc::collections::btree_map::Entry;
        self.check_lock(track);
        match self.tracks.entry(track) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => {
                let source = self.doc.clip_track(track)?;
                let clips = source
                    .clips()
                    .iter()
                    .map(|&id| {
                        let clip = self
                            .doc
                            .clip(id)
                            .ok_or(CoreError::InvalidHandle("clip"))?
                            .clone();
                        Ok((
                            id,
                            Motion {
                                clip,
                                kind: MotionKind::Fixed,
                            },
                        ))
                    })
                    .collect::<Result<_>>()?;
                Ok(entry.insert(TrackMotion {
                    policy: source.policy(),
                    clips,
                    changed: BTreeSet::new(),
                }))
            }
        }
    }

    pub(super) fn check_lock(&mut self, track: TrackId) {
        if let Ok(Some(locked)) = self.doc.locking_track(track) {
            self.block(ConstraintBlocker::LockedTrack(locked));
        }
    }

    pub fn validate_span(&self, first: i64, last: i64) -> GeometryResult<()> {
        if let Some(blocker) = self.blocked {
            return Err(blocker);
        }
        let (min, max) = self.edit_point_bounds;
        if [first, last]
            .into_iter()
            .any(|delta| !(min..=max).contains(&i128::from(delta)))
        {
            return Err(ConstraintBlocker::MinClipDuration);
        }
        for (&id, track) in &self.tracks {
            track.validate_span(self.doc, id, first, last)?;
        }
        for (_, edit) in &self.markers {
            if let MarkerEdit::Shift(marker) = edit {
                validate_shift_marker(marker, first)?;
                validate_shift_marker(marker, last)?;
            }
        }
        Ok(())
    }

    pub fn feasibility(&self) -> EditFeasibility {
        if let Err(blocker) = self.validate_span(0, 0) {
            return EditFeasibility {
                contiguous_delta_range: (0, 0),
                min_blocker: Some(blocker),
                max_blocker: Some(blocker),
            };
        }
        let prepared: Vec<PreparedTrack<'_>> = self
            .tracks
            .iter()
            .map(|(&id, track)| PreparedTrack::new(self.doc, id, track))
            .collect();
        let mut events: Vec<BoundaryEvents> = Vec::new();
        for track in &prepared {
            track.collect_events(&mut events);
        }

        let (mut min_bound, mut max_bound) = (
            self.edit_point_bounds
                .0
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
            self.edit_point_bounds
                .1
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        );
        for track in &prepared {
            let (lo, hi) = track.analytical_bounds();
            min_bound = min_bound.max(lo);
            max_bound = max_bound.min(hi);
        }
        let (mut marker_lo, mut marker_hi) = (i64::MIN, i64::MAX);
        for (_, edit) in &self.markers {
            if let MarkerEdit::Shift(marker) = edit {
                let (lo, hi) = marker_shift_bounds(marker);
                marker_lo = marker_lo.max(lo);
                marker_hi = marker_hi.min(hi);
            }
        }
        min_bound = min_bound.max(marker_lo);
        max_bound = max_bound.min(marker_hi);

        let mut scratch = FeasibilityScratch::default();
        let mut validate_prepared = |first: i64, last: i64| -> GeometryResult<()> {
            if let Some(blocker) = self.blocked {
                return Err(blocker);
            }
            let (min, max) = self.edit_point_bounds;
            if [first, last]
                .into_iter()
                .any(|delta| !(min..=max).contains(&i128::from(delta)))
            {
                return Err(ConstraintBlocker::MinClipDuration);
            }
            for track in &prepared {
                track.validate_span(self.doc, first, last, &mut scratch)?;
            }
            if first < marker_lo || first > marker_hi || last < marker_lo || last > marker_hi {
                return Err(ConstraintBlocker::TimelineFloor);
            }
            Ok(())
        };

        let (min, min_blocker) = connected_side(&events, -1, min_bound, &mut validate_prepared);
        let (max, max_blocker) = connected_side(&events, 1, max_bound, &mut validate_prepared);
        EditFeasibility {
            contiguous_delta_range: (min, max),
            min_blocker,
            max_blocker,
        }
    }

    pub fn plan(self, delta: i64) -> PlanResult<PlanOutcome> {
        self.validate_span(delta, delta)?;
        let mut ops = Vec::new();
        let mut affected = BTreeSet::new();
        // Allocation order matches the model's free stack, including pre-existing vacant slots.
        for &(track, id) in &self.new_clips {
            let clip = self.tracks[&track].clips[&id].clip_at(delta)?;
            ops.push(EditOp::AddClip { track, clip });
            affected.insert(track);
        }
        for (&track, motion) in &self.tracks {
            for &id in &motion.changed {
                if self.doc.clip(id).is_none() {
                    continue;
                }
                if let Some(candidate) = motion.clips.get(&id) {
                    ops.push(EditOp::ReplaceClip {
                        track,
                        id,
                        clip: candidate.clip_at(delta)?,
                    });
                } else {
                    ops.push(EditOp::RemoveClip { track, id });
                }
                affected.insert(track);
            }
        }
        for clips in self.right_groups {
            ops.push(EditOp::AddLinkGroup { clips });
        }
        if !self.splits.is_empty() {
            let mut origin = BTreeMap::new();
            for split in &self.splits {
                let root = origin
                    .get(&split.original)
                    .copied()
                    .unwrap_or(split.original);
                origin.insert(split.right, root);
            }
            for (&track, motion) in &self.tracks {
                let mut intervals = Vec::with_capacity(motion.clips.len());
                for (&id, candidate) in &motion.clips {
                    intervals.push((id, candidate.range_at(delta)?));
                }
                let overlaps = clip_overlaps(motion.policy, intervals)?;
                for (left, right) in overlaps {
                    if self.doc.crossfade(track, left, right).is_some()
                        || self.doc.crossfade(track, right, left).is_some()
                    {
                        continue;
                    }
                    let orig_left = origin.get(&left).copied().unwrap_or(left);
                    let orig_right = origin.get(&right).copied().unwrap_or(right);
                    if orig_left == orig_right {
                        continue;
                    }
                    let Some(edge) = self
                        .doc
                        .crossfade(track, orig_left, orig_right)
                        .or_else(|| self.doc.crossfade(track, orig_right, orig_left))
                    else {
                        continue;
                    };
                    if edge.curve() == TransitionCurve::Linear {
                        continue;
                    }
                    let old_left = self
                        .doc
                        .clip(edge.left_clip)
                        .ok_or(CoreError::InvalidHandle("clip"))?
                        .range()?;
                    let old_right = self
                        .doc
                        .clip(edge.right_clip)
                        .ok_or(CoreError::InvalidHandle("clip"))?
                        .range()?;
                    let Some(old_overlap) = old_left.intersection(old_right) else {
                        continue;
                    };
                    let left_motion = &motion.clips[&left];
                    let right_motion = &motion.clips[&right];
                    let pre_overlap = left_motion.clip.range().ok().and_then(|a| {
                        right_motion
                            .clip
                            .range()
                            .ok()
                            .and_then(|b| a.intersection(b))
                    });
                    let final_overlap = left_motion
                        .range_at(delta)?
                        .intersection(right_motion.range_at(delta)?);
                    let expected_final = if delta != 0
                        && left_motion.kind == MotionKind::Shift
                        && right_motion.kind == MotionKind::Shift
                    {
                        old_overlap.checked_add(Tick(delta))
                    } else {
                        Some(old_overlap)
                    };
                    if pre_overlap == Some(old_overlap) && final_overlap == expected_final {
                        ops.push(EditOp::SetCrossfadeCurve {
                            track,
                            left,
                            right,
                            curve: edge.curve(),
                        });
                        affected.insert(track);
                    }
                }
            }
        }
        for (track, edit) in self.markers {
            ops.push(match edit {
                MarkerEdit::Shift(marker) => {
                    let id = marker.id;
                    EditOp::ReplaceMarker {
                        track,
                        id,
                        marker: shift_marker(&marker, delta)?,
                    }
                }
                MarkerEdit::Remove(marker) => EditOp::RemoveMarker {
                    track,
                    id: marker.id,
                },
            });
            affected.insert(track);
        }
        if ops.is_empty() {
            return Ok(PlanOutcome::NoChange);
        }
        let affected_tracks: Vec<_> = affected.into_iter().collect();
        let mut delta = EditDelta::new(self.doc, ops);
        delta.dirty_tracks.clone_from(&affected_tracks);
        Ok(PlanOutcome::Changed(EditPlan {
            stamp: delta.stamp,
            delta,
            splits: self.splits,
            affected_tracks,
        }))
    }
}

/// Each clip belongs to at most one link group. Expand each group only once.
pub(super) fn with_linked(
    doc: &TimelineDoc,
    seeds: impl IntoIterator<Item = ClipId>,
) -> Result<BTreeSet<ClipId>> {
    let mut members = BTreeSet::new();
    for id in seeds {
        if members.insert(id)
            && let Some(group) = doc
                .clip(id)
                .ok_or(CoreError::InvalidHandle("clip"))?
                .link_group
        {
            members.extend(
                doc.link_group(group)
                    .ok_or(CoreError::InvalidHandle("link group"))?
                    .clips(),
            );
        }
    }
    Ok(members)
}

pub(super) fn owner_of(doc: &TimelineDoc, id: ClipId) -> Result<TrackId> {
    doc.clip_owner(id).ok_or(CoreError::InvalidHandle("clip"))
}

pub(super) fn placement_clip(clip: &Clip, start: Tick, end: Tick) -> GeometryResult<Clip> {
    let duration = end
        .checked_sub(start)
        .filter(|d| *d > Tick::ZERO)
        .ok_or(ConstraintBlocker::MinClipDuration)?;
    let phase = i128::from(clip.warp_phase_offset.0) + start.diff_i128(clip.start);
    let mut cropped = clip.clone();
    cropped.warp_phase_offset =
        Tick(i64::try_from(phase).map_err(|_| ConstraintBlocker::WarpBoundsExceeded(clip.id))?);
    cropped.start = start;
    cropped.duration = duration;
    let fade_in = if start == clip.start {
        clip.fade_in_duration().min(duration)
    } else {
        Tick::ZERO
    };
    let fade_out = if end
        == clip
            .range()
            .map_err(|_| ConstraintBlocker::TimelineFloor)?
            .end()
    {
        clip.fade_out_duration().min(duration)
    } else {
        Tick::ZERO
    };
    cropped
        .set_legacy_fades(fade_in, fade_out)
        .map_err(|_| ConstraintBlocker::MinClipDuration)?;
    Ok(cropped)
}

fn validate_shift_marker(marker: &Marker, delta: i64) -> GeometryResult<TickRange> {
    let range = marker
        .range
        .checked_add(Tick(delta))
        .ok_or(ConstraintBlocker::TimelineFloor)?;
    if range.start() < marker.range.start().min(Tick::ZERO) {
        return Err(ConstraintBlocker::TimelineFloor);
    }
    Ok(range)
}

fn marker_shift_bounds(marker: &Marker) -> (i64, i64) {
    let s0 = i128::from(marker.range.start().0);
    let e0 = s0 + i128::from(marker.range.duration().0);
    let floor = i128::from(marker.range.start().0.min(0));
    let min_i64 = i128::from(i64::MIN);
    let max_i64 = i128::from(i64::MAX);
    (
        (floor - s0).clamp(min_i64, max_i64) as i64,
        (max_i64 - e0).clamp(min_i64, max_i64) as i64,
    )
}

fn shift_marker(marker: &Marker, delta: i64) -> GeometryResult<Marker> {
    let range = validate_shift_marker(marker, delta)?;
    Ok(Marker {
        range,
        ..marker.clone()
    })
}

pub(super) fn require_nonempty(range: TickRange) -> GeometryResult<()> {
    if range.is_empty() {
        return Err(ConstraintBlocker::MinClipDuration);
    }
    if range.start() < Tick::ZERO {
        return Err(ConstraintBlocker::TimelineFloor);
    }
    Ok(())
}
