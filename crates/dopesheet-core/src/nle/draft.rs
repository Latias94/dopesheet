use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::{CoreError, Result};
use crate::id::{ClipId, LinkGroupId, ScalarCurveRef, TrackId};
use crate::model::doc::edit::{clip_id_at, link_id_at};
use crate::model::{
    Clip, ClipTimeWarp, CurveTrack, Marker, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
};
use crate::time::{Tick, TickRange};
use crate::transaction::{EditDelta, EditOp};

use super::geometry::{
    BoundaryEvents, FeasibilityScratch, GeometryResult, Motion, MotionKind, PreparedTrack,
    TrackMotion, connected_side,
};
use super::{
    ConstraintBlocker, CrossfadeEditPolicy, EditFeasibility, EditPlan, FadePlacement,
    LinkEditPolicy, NleEditOptions, PlanOutcome, PlanResult, SplitRecord,
    project_clip_fades_for_placement,
};

#[derive(Debug)]
pub(super) enum MarkerEdit {
    Shift(Marker),
    ShiftBy(Marker, i64),
    Remove(Marker),
}

/// Prospective clip placement and marker changes, shared by checking and emitting plans.
pub(super) struct Draft<'a> {
    pub doc: &'a TimelineDoc,
    pub splits: Vec<SplitRecord>,
    options: NleEditOptions,
    tracks: BTreeMap<TrackId, TrackMotion>,
    new_clips: Vec<(TrackId, ClipId)>,
    right_groups: Vec<Vec<ClipId>>,
    markers: Vec<(TrackId, MarkerEdit)>,
    cloned_warps: Vec<(Option<TrackId>, TrackId, CurveTrack, TrackProperties)>,
    warp_remaps: BTreeMap<ClipId, TrackId>,
    track_alloc: Option<TimelineDoc>,
    edit_point_bounds: (i128, i128),
    blocked: Option<ConstraintBlocker>,
}

impl<'a> Draft<'a> {
    pub fn new(doc: &'a TimelineDoc, options: NleEditOptions) -> Self {
        Self {
            doc,
            options,
            splits: Vec::new(),
            tracks: BTreeMap::new(),
            new_clips: Vec::new(),
            right_groups: Vec::new(),
            markers: Vec::new(),
            cloned_warps: Vec::new(),
            warp_remaps: BTreeMap::new(),
            track_alloc: None,
            edit_point_bounds: (i128::MIN, i128::MAX),
            blocked: None,
        }
    }

    pub(super) const fn follow_links(&self) -> bool {
        matches!(self.options.link_policy, LinkEditPolicy::FollowLinks)
    }

    /// Clones `orig_warp_track` into a fresh hidden [`CurveTrack`] and binds `right_clip`
    /// to the newly allocated track ID upon plan emission.
    pub fn clone_warp_curve_for_clip(
        &mut self,
        right_clip: ClipId,
        orig_warp_track: TrackId,
    ) -> Result<TrackId> {
        let orig_entry = self
            .doc
            .track(orig_warp_track)
            .ok_or(CoreError::InvalidHandle("clip warp curve"))?;
        let orig_curve = self.doc.curve_track(orig_warp_track)?.clone();
        let parent = orig_entry.parent();
        if let Some(parent_id) = parent {
            self.doc.ensure_track_editable(parent_id)?;
        }
        let mut props = orig_entry.properties().clone();
        props.flags |= TrackFlags::HIDDEN;
        props.flags.set(TrackFlags::SOLO, false);
        let allocator = self.track_alloc.get_or_insert_with(|| self.doc.clone());
        let new_track_id = allocator.add_track(parent, TrackKind::Curve(orig_curve.clone()))?;
        self.cloned_warps
            .push((parent, new_track_id, orig_curve, props));
        self.warp_remaps.insert(right_clip, new_track_id);
        Ok(new_track_id)
    }

    pub fn clip(&self, id: ClipId) -> Result<&'a Clip> {
        self.doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))
    }

    pub fn put(&mut self, owner: TrackId, clip: Clip, kind: MotionKind) -> Result<()> {
        let motion = Motion::new(clip, kind, self.options);
        let track = self.track_mut(owner)?;
        track.changed.insert(motion.clip.id);
        track.clips.insert(motion.clip.id, motion);
        Ok(())
    }

    pub fn add(
        &mut self,
        track: TrackId,
        mut clip: Clip,
        kind: MotionKind,
        origin: Option<ClipId>,
    ) -> Result<ClipId> {
        let id = clip_id_at(self.doc, self.new_clips.len())?;
        clip.id = id;
        let mut motion = Motion::new(clip, kind, self.options);
        motion.origin = origin.unwrap_or(id);
        self.track_mut(track)?.clips.insert(id, motion);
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

    pub fn fragment(&self, clip: &Clip, start: Tick, end: Tick) -> GeometryResult<Clip> {
        // A ripple can separate the two participants entirely. Check each cut
        // against the committed layout before looking for surviving overlaps.
        if self.options.crossfade_edit == CrossfadeEditPolicy::RejectInsideTransition {
            let owner = self.doc.clip_owner(clip.id).expect("committed clip");
            let track = self.doc.clip_track(owner).expect("committed clip track");
            for tick in [start, end] {
                if tick > clip.start
                    && tick.diff_i128(clip.start) < i128::from(clip.duration.0)
                    && track.query_active_indices(tick).any(|index| {
                        let other = track.clips()[index];
                        other != clip.id
                            && self.doc.clip(other).is_some_and(|peer| peer.start < tick)
                    })
                {
                    return Err(ConstraintBlocker::SplitInsideTransition(clip.id));
                }
            }
        }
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
        cropped.fades = project_clip_fades_for_placement(
            clip,
            cropped
                .range()
                .map_err(|_| ConstraintBlocker::TimelineFloor)?,
            FadePlacement::Fragment,
            self.options.fade_split,
        )?;
        Ok(cropped)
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
                        Ok((id, Motion::new(clip, MotionKind::Fixed, self.options)))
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
        self.validate_with(first, last, |_, _, _, _| {})
    }

    fn validate_with(
        &self,
        first: i64,
        last: i64,
        mut transition: impl FnMut(TrackId, ClipId, ClipId, crate::TransitionEnvelope),
    ) -> GeometryResult<()> {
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
            track.validate_span(self.doc, id, first, last, |a, b, envelope| {
                transition(id, a, b, envelope);
            })?;
        }
        for (_, edit) in &self.markers {
            match edit {
                MarkerEdit::Shift(marker) => {
                    validate_shift_marker(marker, first)?;
                    validate_shift_marker(marker, last)?;
                }
                MarkerEdit::ShiftBy(marker, shift) => {
                    validate_shift_marker(marker, *shift)?;
                }
                MarkerEdit::Remove(_) => {}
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
        let mut transitions = Vec::new();
        self.validate_with(delta, delta, |track, left, right, envelope| {
            transitions.push((track, left, right, envelope));
        })?;
        let mut ops = Vec::new();
        let mut affected = BTreeSet::new();
        // Emit cloned hidden warp curves first so newly split right fragments resolve their handles.
        for (parent, track_id, curve, properties) in self.cloned_warps {
            ops.push(EditOp::AddTrack {
                parent,
                kind: TrackKind::Curve(curve),
            });
            ops.push(EditOp::SetTrackProperties {
                track: track_id,
                properties,
            });
            affected.insert(track_id);
        }
        // Allocation order matches the model's free stack, including pre-existing vacant slots.
        for &(track, id) in &self.new_clips {
            let mut clip = self.tracks[&track].clips[&id].clip_at(delta)?;
            if let Some(&new_warp) = self.warp_remaps.get(&id) {
                clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(new_warp));
            }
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
        // Staging preserves IDs on pair reversal. A newly split pair gets an ID only
        // after all tracks have been rebuilt, including any recycled transition slots.
        // Resolve those IDs once with the canonical allocator on an isolated snapshot.
        let mut layout = None;
        for (track, left, right, envelope) in transitions {
            let existing = self
                .doc
                .crossfade(track, left, right)
                .or_else(|| self.doc.crossfade(track, right, left));
            let transition = if let Some(edge) = existing {
                edge.id
            } else {
                if layout.is_none() {
                    let mut snapshot = self.doc.clone();
                    let delta = EditDelta::new(&snapshot, ops.clone());
                    snapshot.apply_owned(delta)?;
                    layout = Some(snapshot);
                }
                layout
                    .as_ref()
                    .and_then(|doc| doc.crossfade(track, left, right))
                    .ok_or(CoreError::InvariantViolation(
                        "missing projected transition",
                    ))?
                    .id
            };
            ops.push(EditOp::SetTransitionEnvelope {
                transition,
                envelope,
            });
            affected.insert(track);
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
                MarkerEdit::ShiftBy(marker, shift) => {
                    let id = marker.id;
                    EditOp::ReplaceMarker {
                        track,
                        id,
                        marker: shift_marker(&marker, shift)?,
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

/// Expands `seeds` through link groups when `policy == LinkEditPolicy::FollowLinks`,
/// or validates and deduplicates `seeds` directly when `policy == LinkEditPolicy::IgnoreLinks`.
pub(super) fn expand_members(
    doc: &TimelineDoc,
    seeds: impl IntoIterator<Item = ClipId>,
    policy: LinkEditPolicy,
) -> Result<BTreeSet<ClipId>> {
    match policy {
        LinkEditPolicy::FollowLinks => with_linked(doc, seeds),
        LinkEditPolicy::IgnoreLinks => {
            let mut members = BTreeSet::new();
            for id in seeds {
                doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
                members.insert(id);
            }
            Ok(members)
        }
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
