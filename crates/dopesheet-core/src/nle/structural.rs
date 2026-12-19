use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::{CoreError, Result};
use crate::id::{ClipId, LinkGroupId, TrackId};
use crate::model::{Clip, TimelineDoc, TrackKind};
use crate::time::{Tick, TickRange};

use super::draft::{Draft, MarkerEdit, owner_of, placement_clip, require_nonempty, with_linked};
use super::geometry::MotionKind;
use super::{
    ConstraintBlocker, EditFeasibility, MarkerRipplePolicy, PlanOutcome, PlanResult, RippleOptions,
    SpanningClipPolicy, SplitRecord,
};

fn validate_scope_track(doc: &TimelineDoc, track: TrackId) -> Result<()> {
    match doc
        .track(track)
        .ok_or(CoreError::InvalidHandle("ripple track"))?
        .kind()
    {
        TrackKind::Clip(_) | TrackKind::Marker(_) => Ok(()),
        _ => Err(CoreError::TrackKindMismatch { track }),
    }
}
type RightGroups = BTreeMap<LinkGroupId, Vec<ClipId>>;

/// Computes the drag interval shared by the selected tracks, linked clips, and rippling markers.
/// The track list explicitly names the sync-locked clip and marker tracks.
pub fn ripple_feasibility(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    options: RippleOptions,
) -> PlanResult<EditFeasibility> {
    Ok(ripple(doc, tracks, pivot, options)?.feasibility())
}

/// Plans an exact timeline displacement. For continuous drags clamp with [`ripple_feasibility`].
/// A linked spanning clip blocks `ShiftDownstreamOnly` if another member needs to move.
/// With `AutoSplit`, upstream peers stay with the left fragments and downstream peers join
/// the right fragments. Groups without a split move together, including upstream peers.
pub fn plan_ripple(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    delta: i64,
    options: RippleOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        let scope = Scope::new(doc, tracks)?;
        for &track in scope.selected.iter() {
            doc.ensure_track_editable(track)?;
        }
        scope.visit_ripple_participants(
            pivot,
            options.spanning,
            |_| {},
            |id| doc.ensure_track_editable(owner_of(doc, id)?),
        )?;
        scope.visit_markers(pivot, None, options.markers, |track, _, _| {
            doc.ensure_track_editable(track)
        })?;
        return Ok(PlanOutcome::NoChange);
    }
    ripple(doc, tracks, pivot, options)?.plan(delta)
}

fn ripple<'a>(
    doc: &'a TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    options: RippleOptions,
) -> PlanResult<Draft<'a>> {
    let scope = Scope::new(doc, tracks)?;
    let mut draft = Draft::new(doc);
    for &track in scope.selected.iter() {
        draft.check_lock(track);
    }
    let mut participants = BTreeSet::new();
    scope.visit_ripple_participants(
        pivot,
        options.spanning,
        |id| draft.block(ConstraintBlocker::SpanningClipBlocked(id)),
        |id| {
            participants.insert(id);
            Ok(())
        },
    )?;
    let mut split_groups = BTreeSet::new();
    for &id in &participants {
        let clip = draft.clip(id)?;
        if spans(clip, pivot)? {
            if options.spanning == SpanningClipPolicy::AutoSplit {
                split_groups.extend(clip.link_group);
            } else {
                draft.block(ConstraintBlocker::SpanningClipBlocked(id));
            }
        }
    }
    let mut right_groups = RightGroups::new();
    for id in participants {
        let clip = draft.clip(id)?;
        let owner = owner_of(doc, id)?;
        if spans(clip, pivot)? {
            if options.spanning == SpanningClipPolicy::AutoSplit {
                split_clip(
                    &mut draft,
                    owner,
                    clip,
                    (pivot, pivot),
                    MotionKind::Shift,
                    &mut right_groups,
                )?;
            }
        } else if let Some(group) = clip.link_group.filter(|id| split_groups.contains(id)) {
            if clip.start >= pivot {
                let mut right = clip.clone();
                right.link_group = None;
                draft.put(owner, right, MotionKind::Shift)?;
                right_groups.entry(group).or_default().push(id);
            }
        } else {
            draft.put(owner, clip.clone(), MotionKind::Shift)?;
        }
    }
    finish_groups(&mut draft, right_groups)?;
    scope.marker_motion(&mut draft, pivot, None, options.markers)?;
    Ok(draft)
}

/// Checks whether the fixed split request fits before building its transaction.
pub fn check_split(doc: &TimelineDoc, clip: ClipId, cut_tick: Tick) -> PlanResult<()> {
    Ok(split(doc, clip, cut_tick)?.validate_span(0, 0)?)
}

/// Splits linked members spanning `cut_tick`. Members outside the cut stay in the old group.
/// Each left fragment keeps its original handle. All right fragments of a group share one new ID.
/// Fragments preserve the unfolded source map, including the loop lap and direction at the cut.
pub fn plan_split(doc: &TimelineDoc, clip: ClipId, cut_tick: Tick) -> PlanResult<PlanOutcome> {
    split(doc, clip, cut_tick)?.plan(0)
}

pub use plan_split as plan_slice;

fn split(doc: &TimelineDoc, id: ClipId, cut: Tick) -> PlanResult<Draft<'_>> {
    let mut draft = Draft::new(doc);
    let clip = draft.clip(id)?;
    if !spans(clip, cut)? {
        return Err(ConstraintBlocker::MinClipDuration.into());
    }

    let mut groups = RightGroups::new();
    for member in with_linked(doc, [id])? {
        let peer = draft.clip(member)?;
        if spans(peer, cut)? {
            let owner = owner_of(doc, member)?;
            let track = doc.clip_track(owner)?;
            // At the overlap start, equal starts could reverse the fade by ID order.
            // Inside it, splitting would restart the progress function.
            for index in track.query_active_indices(cut) {
                let other = draft.clip(track.clips()[index])?;
                if other.id != member && other.start <= cut {
                    return Err(ConstraintBlocker::SplitInsideTransition(member).into());
                }
            }
            split_clip(
                &mut draft,
                owner,
                peer,
                (cut, cut),
                MotionKind::Fixed,
                &mut groups,
            )?;
        }
    }
    finish_groups(&mut draft, groups)?;
    Ok(draft)
}

pub fn check_overwrite(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<()> {
    Ok(overwrite(doc, track, clip)?.validate_span(0, 0)?)
}

/// Replaces the destination interval on one track, preserving each unaffected source window.
/// Linked peers on other tracks keep their placement and original group.
pub fn plan_overwrite(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<PlanOutcome> {
    overwrite(doc, track, clip)?.plan(0)
}

fn overwrite<'a>(doc: &'a TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<Draft<'a>> {
    let range = input_range(doc, clip)?;
    let mut draft = Draft::new(doc);
    let mut right_groups = RightGroups::new();
    for &id in doc.clip_track(track)?.clips() {
        let current = draft.clip(id)?;
        if current.range()?.overlaps(range) {
            cut_overlap(
                &mut draft,
                track,
                current,
                range,
                MotionKind::Fixed,
                false,
                &mut right_groups,
            )?;
        }
    }
    draft.add(track, clip.clone(), MotionKind::Fixed)?;
    finish_groups(&mut draft, right_groups)?;
    Ok(draft)
}

pub fn check_insert(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<()> {
    let (draft, shift) = insert(doc, track, clip)?;
    Ok(draft.validate_span(shift, shift)?)
}

/// Opens space on the destination track and its linked clips, splitting any clip at the pivot.
/// Marker positions remain fixed.
pub fn plan_insert(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<PlanOutcome> {
    let (draft, shift) = insert(doc, track, clip)?;
    draft.plan(shift)
}

fn insert<'a>(doc: &'a TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<(Draft<'a>, i64)> {
    let range = input_range(doc, clip)?;
    doc.clip_track(track)?;
    let mut draft = ripple(
        doc,
        &[track],
        range.start(),
        RippleOptions {
            spanning: SpanningClipPolicy::AutoSplit,
            ..RippleOptions::default()
        },
    )?;
    draft.add(track, clip.clone(), MotionKind::Fixed)?;
    Ok((draft, range.duration().0))
}

pub fn check_ripple_delete(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    markers: MarkerRipplePolicy,
) -> PlanResult<()> {
    let (draft, shift) = ripple_delete(doc, tracks, range, markers)?;
    Ok(draft.validate_span(shift, shift)?)
}

/// Excises an interval, then brings the material at its exclusive end to its start.
/// Linked clips participate in the cut. Marker ripple removes markers anchored in the cut
/// and moves markers anchored at or after its end. Earlier marker anchors stay fixed.
pub fn plan_ripple_delete(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    markers: MarkerRipplePolicy,
) -> PlanResult<PlanOutcome> {
    let (draft, shift) = ripple_delete(doc, tracks, range, markers)?;
    draft.plan(shift)
}

fn ripple_delete<'a>(
    doc: &'a TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    markers: MarkerRipplePolicy,
) -> PlanResult<(Draft<'a>, i64)> {
    require_nonempty(range)?;
    let scope = Scope::new(doc, tracks)?;
    let mut draft = Draft::new(doc);
    for &track in scope.selected.iter() {
        draft.check_lock(track);
    }
    let mut seeds = BTreeSet::new();
    for id in scope.selected_clips() {
        if draft.clip(id)?.range()?.end() > range.start() {
            seeds.insert(id);
        }
    }
    let participants = with_linked(doc, seeds)?;
    let mut group_sides = BTreeMap::<LinkGroupId, (bool, bool, bool)>::new();
    for &id in &participants {
        let clip = draft.clip(id)?;
        if let Some(group) = clip.link_group {
            let placement = clip.range()?;
            let (left, right, cut) = group_sides.entry(group).or_default();
            *left |= clip.start < range.start();
            *right |= placement.end() > range.end();
            *cut |= placement.overlaps(range);
        }
    }
    let mut right_groups = RightGroups::new();
    for id in participants {
        let clip = draft.clip(id)?;
        let placement = clip.range()?;
        let owner = owner_of(doc, id)?;
        let (left, right, cuts_group) = clip
            .link_group
            .map_or((false, false, false), |group| group_sides[&group]);
        let divided = clip.link_group.filter(|_| left && right && cuts_group);
        if placement.overlaps(range) {
            cut_overlap(
                &mut draft,
                owner,
                clip,
                range,
                MotionKind::Shift,
                divided.is_some(),
                &mut right_groups,
            )?;
        } else if !cuts_group || placement.end() > range.start() {
            if let Some(group) = divided {
                move_to_right_group(
                    &mut draft,
                    owner,
                    clip.clone(),
                    MotionKind::Shift,
                    group,
                    &mut right_groups,
                )?;
            } else {
                draft.put(owner, clip.clone(), MotionKind::Shift)?;
            }
        }
    }
    finish_groups(&mut draft, right_groups)?;
    scope.marker_motion(&mut draft, range.end(), Some(range), markers)?;
    Ok((draft, -range.duration().0))
}

fn input_range(doc: &TimelineDoc, clip: &Clip) -> PlanResult<TickRange> {
    let range = clip.range()?;
    require_nonempty(range)?;
    if let Some(group) = clip.link_group
        && doc.link_group(group).is_none()
    {
        return Err(CoreError::InvalidHandle("link group").into());
    }
    Ok(range)
}

fn cut_overlap(
    draft: &mut Draft<'_>,
    track: TrackId,
    clip: &Clip,
    cut: TickRange,
    right_motion: MotionKind,
    divided: bool,
    groups: &mut RightGroups,
) -> PlanResult<()> {
    let end = clip.range()?.end();
    match (clip.start < cut.start(), end > cut.end()) {
        (true, true) => split_clip(
            draft,
            track,
            clip,
            (cut.start(), cut.end()),
            right_motion,
            groups,
        )?,
        (true, false) => draft.put(
            track,
            placement_clip(clip, clip.start, cut.start())?,
            MotionKind::Fixed,
        )?,
        (false, true) => {
            let right = placement_clip(clip, cut.end(), end)?;
            if let Some(group) = clip.link_group.filter(|_| divided) {
                move_to_right_group(draft, track, right, right_motion, group, groups)?;
            } else {
                draft.put(track, right, right_motion)?;
            }
        }
        (false, false) => draft.remove(track, clip.id)?,
    }
    Ok(())
}

fn move_to_right_group(
    draft: &mut Draft<'_>,
    track: TrackId,
    mut clip: Clip,
    motion: MotionKind,
    group: LinkGroupId,
    groups: &mut RightGroups,
) -> Result<()> {
    groups.entry(group).or_default().push(clip.id);
    clip.link_group = None;
    draft.put(track, clip, motion)
}

fn spans(clip: &Clip, cut: Tick) -> Result<bool> {
    Ok(clip.start < cut && cut < clip.range()?.end())
}

fn split_clip(
    draft: &mut Draft<'_>,
    track: TrackId,
    clip: &Clip,
    (left_end, right_start): (Tick, Tick),
    right_motion: MotionKind,
    groups: &mut RightGroups,
) -> PlanResult<()> {
    let left = placement_clip(clip, clip.start, left_end)?;
    let mut right = placement_clip(clip, right_start, clip.range()?.end())?;
    right.link_group = None;
    let right = draft.add(track, right, right_motion)?;
    draft.put(track, left, MotionKind::Fixed)?;
    if let Some(group) = clip.link_group {
        groups.entry(group).or_default().push(right);
    }
    draft.splits.push(SplitRecord {
        original: clip.id,
        left: clip.id,
        right,
        cut_tick: left_end,
        old_link_group: clip.link_group,
        right_link_group: None,
    });
    Ok(())
}

fn finish_groups(draft: &mut Draft<'_>, right_groups: RightGroups) -> Result<()> {
    let mut ids = BTreeMap::new();
    for (old, clips) in right_groups {
        ids.insert(old, draft.link_right_fragments(clips)?);
    }
    for split in &mut draft.splits {
        split.right_link_group = split.old_link_group.map(|group| ids[&group]);
    }
    Ok(())
}

struct Scope<'a> {
    doc: &'a TimelineDoc,
    selected: Cow<'a, [TrackId]>,
}

impl<'a> Scope<'a> {
    fn new(doc: &'a TimelineDoc, selected: &'a [TrackId]) -> Result<Self> {
        let selected = if selected.windows(2).all(|w| w[0] < w[1]) {
            Cow::Borrowed(selected)
        } else {
            let mut sorted = selected.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            Cow::Owned(sorted)
        };
        for &track in selected.iter() {
            validate_scope_track(doc, track)?;
        }
        Ok(Self { doc, selected })
    }

    fn selected_clips(&self) -> impl Iterator<Item = ClipId> + '_ {
        self.selected
            .iter()
            .filter_map(|&track| self.doc.clip_track(track).ok())
            .flat_map(|track| track.clips().iter().copied())
    }

    fn visit_ripple_participants(
        &self,
        pivot: Tick,
        spanning: SpanningClipPolicy,
        mut blocked: impl FnMut(ClipId),
        mut visit: impl FnMut(ClipId) -> Result<()>,
    ) -> Result<()> {
        let mut expanded = BTreeSet::new();
        for id in self.selected_clips() {
            let clip = self.doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
            if clip.start < pivot {
                if clip.range()?.end() <= pivot {
                    continue;
                }
                match spanning {
                    SpanningClipPolicy::Block => {
                        blocked(id);
                        continue;
                    }
                    SpanningClipPolicy::ShiftDownstreamOnly => continue,
                    SpanningClipPolicy::AutoSplit => (),
                }
            }
            if let Some(group) = clip.link_group {
                if expanded.insert(group) {
                    let links = self
                        .doc
                        .link_group(group)
                        .ok_or(CoreError::InvalidHandle("link group"))?;
                    for &member in links.clips() {
                        visit(member)?;
                    }
                }
            } else {
                visit(id)?;
            }
        }
        Ok(())
    }

    fn marker_motion(
        &self,
        draft: &mut Draft<'_>,
        pivot: Tick,
        cut: Option<TickRange>,
        policy: MarkerRipplePolicy,
    ) -> Result<()> {
        self.visit_markers(pivot, cut, policy, |track, marker, remove| {
            draft.marker(
                track,
                if remove {
                    MarkerEdit::Remove(marker.clone())
                } else {
                    MarkerEdit::Shift(marker.clone())
                },
            );
            Ok(())
        })
    }

    fn visit_markers(
        &self,
        pivot: Tick,
        cut: Option<TickRange>,
        policy: MarkerRipplePolicy,
        mut visit: impl FnMut(TrackId, &crate::model::Marker, bool) -> Result<()>,
    ) -> Result<()> {
        if policy == MarkerRipplePolicy::Fixed {
            return Ok(());
        }
        for (id, entry) in self.doc.tracks() {
            let TrackKind::Marker(markers) = entry.kind() else {
                continue;
            };
            if policy == MarkerRipplePolicy::RippleWithTrack
                && self.selected.binary_search(&id).is_err()
            {
                continue;
            }
            for &marker in markers.markers() {
                let marker = self
                    .doc
                    .marker(marker)
                    .ok_or(CoreError::InvalidHandle("marker"))?;
                let start = marker.range.start();
                if cut.is_some_and(|cut| cut.contains(start)) {
                    visit(id, marker, true)?;
                } else if start >= pivot {
                    visit(id, marker, false)?;
                }
            }
        }
        Ok(())
    }
}
