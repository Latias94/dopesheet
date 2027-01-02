use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::{CoreError, Result};
use crate::id::{ClipId, LinkGroupId, ScalarCurveRef, TrackId};
use crate::model::{
    Clip, ClipTimeWarp, CurveTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
};
use crate::time::{Tick, TickRange};

use super::draft::{Draft, MarkerEdit, expand_members, owner_of, require_nonempty};
use super::geometry::MotionKind;
use super::{
    ConstraintBlocker, EditFeasibility, LinkEditPolicy, MarkerRipplePolicy, NleEditOptions,
    PlanOutcome, PlanResult, RippleOptions, SpanningClipPolicy, SplitRecord,
};

/// Clones a warp [`CurveTrack`] and its [`TrackProperties`] (marking it [`TrackFlags::HIDDEN`]
/// and stripping [`TrackFlags::SOLO`]) for an independent right split fragment.
pub fn clone_warp_curve_on_split(
    doc: &TimelineDoc,
    warp_track: TrackId,
) -> Result<(CurveTrack, TrackProperties)> {
    let entry = doc
        .track(warp_track)
        .ok_or(CoreError::InvalidHandle("clip warp curve"))?;
    let curve = doc.curve_track(warp_track)?.clone();
    let mut properties = entry.properties().clone();
    properties.flags |= TrackFlags::HIDDEN;
    properties.flags.set(TrackFlags::SOLO, false);
    Ok((curve, properties))
}

/// Resolves clip participants from `seeds`, expanding link groups only under
/// [`LinkEditPolicy::FollowLinks`].
fn resolve_linked_scope(
    doc: &TimelineDoc,
    seeds: impl IntoIterator<Item = ClipId>,
    link_policy: LinkEditPolicy,
) -> Result<BTreeSet<ClipId>> {
    expand_members(doc, seeds, link_policy)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SpanRelation {
    Disjoint,
    Contained,
    PartialOverlap,
}

/// Classifies `placement` against a sorted, disjoint slice of excised `spans`.
fn classify_span_relation(placement: TickRange, spans: &[TickRange]) -> SpanRelation {
    let mut overlaps = false;
    let mut cursor = placement.start();
    let end = placement.end();
    for &span in spans {
        if span.end() <= cursor {
            continue;
        }
        if span.start() >= end {
            break;
        }
        overlaps = true;
        if span.start() > cursor {
            return SpanRelation::PartialOverlap;
        }
        cursor = cursor.max(span.end());
        if cursor >= end {
            return SpanRelation::Contained;
        }
    }
    if overlaps {
        SpanRelation::PartialOverlap
    } else {
        SpanRelation::Disjoint
    }
}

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
    ripple_feasibility_with_options(doc, tracks, pivot, options, NleEditOptions::default())
}

pub fn ripple_feasibility_with_options(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    options: RippleOptions,
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    match ripple(doc, tracks, pivot, options, edit_options) {
        Ok(draft) => Ok(draft.feasibility()),
        Err(super::PlanError::Blocked(blocker)) => Ok(EditFeasibility {
            contiguous_delta_range: (0, 0),
            min_blocker: Some(blocker),
            max_blocker: Some(blocker),
        }),
        Err(error) => Err(error),
    }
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
    plan_ripple_with_options(
        doc,
        tracks,
        pivot,
        delta,
        options,
        NleEditOptions::default(),
    )
}

pub fn check_ripple(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    delta: i64,
    options: RippleOptions,
) -> PlanResult<()> {
    check_ripple_with_options(
        doc,
        tracks,
        pivot,
        delta,
        options,
        NleEditOptions::default(),
    )
}

pub fn check_ripple_with_options(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    delta: i64,
    options: RippleOptions,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    if delta == 0 {
        return plan_ripple_with_options(doc, tracks, pivot, delta, options, edit_options)
            .map(drop);
    }
    Ok(ripple(doc, tracks, pivot, options, edit_options)?.validate_span(delta, delta)?)
}

pub fn plan_ripple_with_options(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    delta: i64,
    options: RippleOptions,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        let scope = Scope::new(doc, tracks)?;
        for &track in scope.selected.iter() {
            doc.ensure_track_editable(track)?;
        }
        let mut blocked = None;
        let mut span_blocked = None;
        scope.visit_ripple_participants(
            pivot,
            options.spanning,
            edit_options.link_policy,
            |id| {
                blocked.get_or_insert(ConstraintBlocker::SpanningClipBlocked(id));
            },
            |id| {
                doc.ensure_track_editable(owner_of(doc, id)?)?;
                if options.spanning != SpanningClipPolicy::AutoSplit {
                    let clip = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
                    if spans(clip, pivot)? {
                        span_blocked.get_or_insert(ConstraintBlocker::SpanningClipBlocked(id));
                    }
                }
                Ok(())
            },
        )?;
        scope.visit_markers(pivot, None, options.markers, |track, _, _| {
            doc.ensure_track_editable(track)
        })?;
        if let Some(blocker) = blocked.or(span_blocked) {
            return Err(blocker.into());
        }
        return Ok(PlanOutcome::NoChange);
    }
    ripple(doc, tracks, pivot, options, edit_options)?.plan(delta)
}

fn ripple<'a>(
    doc: &'a TimelineDoc,
    tracks: &[TrackId],
    pivot: Tick,
    options: RippleOptions,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'a>> {
    let scope = Scope::new(doc, tracks)?;
    let mut draft = Draft::new(doc, edit_options);
    for &track in scope.selected.iter() {
        draft.check_lock(track);
    }
    let mut seeds = BTreeSet::new();
    scope.visit_ripple_seeds(
        pivot,
        options.spanning,
        |id| draft.block(ConstraintBlocker::SpanningClipBlocked(id)),
        |id| {
            seeds.insert(id);
            Ok(())
        },
    )?;
    let participants = resolve_linked_scope(doc, seeds, edit_options.link_policy)?;
    let follow_links = draft.follow_links();
    let mut split_groups = BTreeSet::new();
    for &id in &participants {
        let clip = draft.clip(id)?;
        if spans(clip, pivot)? {
            if options.spanning == SpanningClipPolicy::AutoSplit {
                if follow_links {
                    split_groups.extend(clip.link_group);
                }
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
        } else if follow_links
            && let Some(group) = clip.link_group.filter(|id| split_groups.contains(id))
        {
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
    check_split_with_options(doc, clip, cut_tick, NleEditOptions::default())
}

pub fn check_split_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    cut_tick: Tick,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    Ok(split(doc, clip, cut_tick, edit_options)?.validate_span(0, 0)?)
}

/// Splits linked members spanning `cut_tick`. Members outside the cut stay in the old group.
/// Each left fragment keeps its original handle. All right fragments of a group share one new ID.
/// Fragments preserve the unfolded source map, including the loop lap and direction at the cut.
pub fn plan_split(doc: &TimelineDoc, clip: ClipId, cut_tick: Tick) -> PlanResult<PlanOutcome> {
    plan_split_with_options(doc, clip, cut_tick, NleEditOptions::default())
}

pub fn plan_split_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    cut_tick: Tick,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    split(doc, clip, cut_tick, edit_options)?.plan(0)
}

pub use check_split as check_slice;
pub use check_split_with_options as check_slice_with_options;
pub use plan_split as plan_slice;
pub use plan_split_with_options as plan_slice_with_options;

fn split(
    doc: &TimelineDoc,
    id: ClipId,
    cut: Tick,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'_>> {
    let clip = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
    if !spans(clip, cut)? {
        return Err(ConstraintBlocker::MinClipDuration.into());
    }

    split_many(doc, &[id], cut, edit_options)
}

/// Reserve right-hand clip and link IDs once across all selected cuts.
pub(crate) fn plan_split_selection(
    doc: &TimelineDoc,
    ids: &[ClipId],
    cut: Tick,
    options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if let [id] = ids {
        return plan_split_with_options(doc, *id, cut, options);
    }
    split_many(doc, ids, cut, options)?.plan(0)
}

fn split_many<'a>(
    doc: &'a TimelineDoc,
    ids: &[ClipId],
    cut: Tick,
    options: NleEditOptions,
) -> PlanResult<Draft<'a>> {
    let mut draft = Draft::new(doc, options);
    let mut groups = RightGroups::new();
    for member in resolve_linked_scope(doc, ids.iter().copied(), options.link_policy)? {
        let peer = draft.clip(member)?;
        if spans(peer, cut)? {
            let owner = owner_of(doc, member)?;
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
    check_overwrite_with_options(doc, track, clip, NleEditOptions::default())
}

pub fn check_overwrite_with_options(
    doc: &TimelineDoc,
    track: TrackId,
    clip: &Clip,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    Ok(overwrite(doc, track, clip, edit_options)?.validate_span(0, 0)?)
}

/// Replaces the destination interval on one track, preserving each unaffected source window.
/// Linked peers on other tracks keep their placement and original group.
pub fn plan_overwrite(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<PlanOutcome> {
    plan_overwrite_with_options(doc, track, clip, NleEditOptions::default())
}

pub fn plan_overwrite_with_options(
    doc: &TimelineDoc,
    track: TrackId,
    clip: &Clip,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    overwrite(doc, track, clip, edit_options)?.plan(0)
}

fn overwrite<'a>(
    doc: &'a TimelineDoc,
    track: TrackId,
    clip: &Clip,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'a>> {
    let range = input_range(doc, clip)?;
    let mut draft = Draft::new(doc, edit_options);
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
    draft.add(track, clip.clone(), MotionKind::Fixed, None)?;
    finish_groups(&mut draft, right_groups)?;
    Ok(draft)
}

pub fn check_insert(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<()> {
    check_insert_with_options(doc, track, clip, NleEditOptions::default())
}

pub fn check_insert_with_options(
    doc: &TimelineDoc,
    track: TrackId,
    clip: &Clip,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    let (draft, shift) = insert(doc, track, clip, edit_options)?;
    Ok(draft.validate_span(shift, shift)?)
}

/// Opens space on the destination track and its linked clips, splitting any clip at the pivot.
/// Marker positions remain fixed.
pub fn plan_insert(doc: &TimelineDoc, track: TrackId, clip: &Clip) -> PlanResult<PlanOutcome> {
    plan_insert_with_options(doc, track, clip, NleEditOptions::default())
}

pub fn plan_insert_with_options(
    doc: &TimelineDoc,
    track: TrackId,
    clip: &Clip,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    let (draft, shift) = insert(doc, track, clip, edit_options)?;
    draft.plan(shift)
}

fn insert<'a>(
    doc: &'a TimelineDoc,
    track: TrackId,
    clip: &Clip,
    edit_options: NleEditOptions,
) -> PlanResult<(Draft<'a>, i64)> {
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
        edit_options,
    )?;
    draft.add(track, clip.clone(), MotionKind::Fixed, None)?;
    Ok((draft, range.duration().0))
}

pub fn check_ripple_delete(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    markers: MarkerRipplePolicy,
) -> PlanResult<()> {
    check_ripple_delete_with_options(doc, tracks, range, markers, NleEditOptions::default())
}

pub fn check_ripple_delete_with_options(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    markers: MarkerRipplePolicy,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    let (draft, shift) = ripple_delete(
        doc,
        tracks,
        range,
        SpanningClipPolicy::AutoSplit,
        markers,
        edit_options,
    )?;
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
    plan_ripple_delete_with_options(doc, tracks, range, markers, NleEditOptions::default())
}

pub fn plan_ripple_delete_with_options(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    markers: MarkerRipplePolicy,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    let (draft, shift) = ripple_delete(
        doc,
        tracks,
        range,
        SpanningClipPolicy::AutoSplit,
        markers,
        edit_options,
    )?;
    draft.plan(shift)
}

/// Checks whether excising `range` across `tracks` and closing the gap succeeds,
/// respecting `options.spanning` and `options.markers`.
pub fn check_ripple_delete_range(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<()> {
    let (draft, shift) =
        ripple_delete(doc, tracks, range, options.spanning, options.markers, edit)?;
    Ok(draft.validate_span(shift, shift)?)
}

/// Excises `range` across `tracks` and closes the gap cleanly, respecting `options.spanning`
/// (`AutoSplit`, `Block`, or `ShiftDownstreamOnly`) and `options.markers`.
pub fn plan_ripple_delete_range(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    let (draft, shift) =
        ripple_delete(doc, tracks, range, options.spanning, options.markers, edit)?;
    draft.plan(shift)
}

/// Checks whether inserting a gap of `duration` ticks at `at` succeeds.
pub fn check_insert_gap(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    at: Tick,
    duration: Tick,
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<()> {
    if duration < Tick::ZERO {
        return Err(ConstraintBlocker::MinClipDuration.into());
    }
    check_ripple_with_options(doc, tracks, at, duration.0, options, edit)
}

/// Splits spanning clips at `at` (per `options.spanning`) and shifts clips and markers
/// at or after `at` right by `duration` ticks.
pub fn plan_insert_gap(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    at: Tick,
    duration: Tick,
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if duration < Tick::ZERO {
        return Err(ConstraintBlocker::MinClipDuration.into());
    }
    plan_ripple_with_options(doc, tracks, at, duration.0, options, edit)
}

/// Checks whether deleting `clips` and closing their merged timeline intervals succeeds.
pub fn check_ripple_delete_clips(
    doc: &TimelineDoc,
    clips: &[ClipId],
    ripple_tracks: &[TrackId],
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<()> {
    let Some(draft) = ripple_delete_clips(doc, clips, ripple_tracks, options, edit)? else {
        return Ok(());
    };
    Ok(draft.validate_span(0, 0)?)
}

/// Merges selected clips' timeline intervals into sorted disjoint union spans, deletes the clips,
/// and shifts all subsequent clips and markers on affected tracks left by the cumulative closed
/// gap in one atomic [`super::EditPlan`].
pub fn plan_ripple_delete_clips(
    doc: &TimelineDoc,
    clips: &[ClipId],
    ripple_tracks: &[TrackId],
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    let Some(draft) = ripple_delete_clips(doc, clips, ripple_tracks, options, edit)? else {
        return Ok(PlanOutcome::NoChange);
    };
    draft.plan(0)
}

fn merge_disjoint_spans(mut raw: Vec<(Tick, Tick)>) -> PlanResult<Vec<TickRange>> {
    raw.sort_unstable_by_key(|&(start, end)| (start, end));
    let mut merged: Vec<(Tick, Tick)> = Vec::with_capacity(raw.len());
    for (start, end) in raw {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            if end > last.1 {
                last.1 = end;
            }
        } else {
            merged.push((start, end));
        }
    }
    merged
        .into_iter()
        .map(|(start, end)| {
            let dur = end
                .checked_sub(start)
                .ok_or(ConstraintBlocker::TimelineFloor)?;
            let range =
                TickRange::try_new(start, dur).map_err(|_| ConstraintBlocker::TimelineFloor)?;
            require_nonempty(range)?;
            Ok(range)
        })
        .collect()
}

fn span_bucket(tick: Tick, spans: &[TickRange]) -> usize {
    spans.partition_point(|span| span.end() <= tick)
}

fn shift_for_bucket(bucket: usize, spans: &[TickRange]) -> PlanResult<i64> {
    let mut closed = 0_i128;
    for span in &spans[..bucket] {
        closed = closed
            .checked_add(i128::from(span.duration().0))
            .ok_or(ConstraintBlocker::TimelineFloor)?;
    }
    let neg = closed
        .checked_neg()
        .ok_or(ConstraintBlocker::TimelineFloor)?;
    i64::try_from(neg).map_err(|_| ConstraintBlocker::TimelineFloor.into())
}

fn cumulative_closed_shift(tick: Tick, spans: &[TickRange]) -> PlanResult<i64> {
    shift_for_bucket(span_bucket(tick, spans), spans)
}

#[derive(Default)]
struct MultiSpanGroupInfo {
    cuts_group: bool,
    min_bucket: Option<usize>,
    max_bucket: Option<usize>,
}

impl MultiSpanGroupInfo {
    fn record_bucket(&mut self, bucket: usize) {
        self.min_bucket = Some(self.min_bucket.map_or(bucket, |cur| cur.min(bucket)));
        self.max_bucket = Some(self.max_bucket.map_or(bucket, |cur| cur.max(bucket)));
    }
}

fn finish_multi_groups(
    draft: &mut Draft<'_>,
    right_groups: BTreeMap<(LinkGroupId, usize), Vec<ClipId>>,
    split_keys: &[(usize, LinkGroupId, usize)],
) -> Result<()> {
    let mut ids = BTreeMap::new();
    for (key, clips) in right_groups {
        ids.insert(key, draft.link_right_fragments(clips)?);
    }
    for &(split_idx, old_group, bucket) in split_keys {
        draft.splits[split_idx].right_link_group = ids.get(&(old_group, bucket)).copied();
    }
    Ok(())
}

fn subtract_spans(clip_range: TickRange, spans: &[TickRange]) -> Vec<(Tick, Tick)> {
    let mut pieces = Vec::new();
    let mut cursor = clip_range.start();
    let clip_end = clip_range.end();
    for span in spans {
        if span.end() <= cursor {
            continue;
        }
        if span.start() >= clip_end {
            break;
        }
        if span.start() > cursor {
            pieces.push((cursor, span.start()));
        }
        cursor = cursor.max(span.end());
        if cursor >= clip_end {
            break;
        }
    }
    if cursor < clip_end {
        pieces.push((cursor, clip_end));
    }
    pieces
}

fn ripple_delete_clips<'a>(
    doc: &'a TimelineDoc,
    clips: &[ClipId],
    ripple_tracks: &[TrackId],
    options: RippleOptions,
    edit: NleEditOptions,
) -> PlanResult<Option<Draft<'a>>> {
    let scope = Scope::new(doc, ripple_tracks)?;
    let delete_set = resolve_linked_scope(doc, clips.iter().copied(), edit.link_policy)?;
    if delete_set.is_empty() {
        for &track in scope.selected.iter() {
            doc.ensure_track_editable(track)?;
        }
        return Ok(None);
    }

    let mut raw_spans = Vec::with_capacity(delete_set.len());
    let mut affected_clip_tracks = BTreeSet::new();
    for &track in scope.selected.iter() {
        if doc.clip_track(track).is_ok() {
            affected_clip_tracks.insert(track);
        }
    }
    for &id in &delete_set {
        let clip = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
        let r = clip.range()?;
        raw_spans.push((r.start(), r.end()));
        affected_clip_tracks.insert(owner_of(doc, id)?);
    }
    let spans = merge_disjoint_spans(raw_spans)?;
    let first_start = spans[0].start();

    let mut draft = Draft::new(doc, edit);
    for &track in scope.selected.iter() {
        draft.check_lock(track);
    }
    for &track in &affected_clip_tracks {
        draft.check_lock(track);
    }
    for &id in &delete_set {
        draft.remove(owner_of(doc, id)?, id)?;
    }

    let mut seeds = BTreeSet::new();
    for &track in &affected_clip_tracks {
        for &id in doc.clip_track(track)?.clips() {
            if delete_set.contains(&id) {
                continue;
            }
            if draft.clip(id)?.range()?.end() > first_start {
                seeds.insert(id);
            }
        }
    }
    let participants = resolve_linked_scope(doc, seeds, edit.link_policy)?;
    let follow_links = draft.follow_links();
    let mut group_info = BTreeMap::<LinkGroupId, MultiSpanGroupInfo>::new();
    if follow_links {
        for &id in &participants {
            if delete_set.contains(&id) {
                continue;
            }
            let clip = draft.clip(id)?;
            let Some(group) = clip.link_group else {
                continue;
            };
            let placement = clip.range()?;
            let relation = classify_span_relation(placement, &spans);
            let info = group_info.entry(group).or_default();
            match relation {
                SpanRelation::Disjoint => {
                    info.record_bucket(span_bucket(placement.start(), &spans));
                }
                SpanRelation::Contained => {
                    info.cuts_group = true;
                }
                SpanRelation::PartialOverlap => {
                    info.cuts_group = true;
                    match options.spanning {
                        SpanningClipPolicy::AutoSplit => {
                            for (piece_s, _) in subtract_spans(placement, &spans) {
                                info.record_bucket(span_bucket(piece_s, &spans));
                            }
                        }
                        SpanningClipPolicy::ShiftDownstreamOnly | SpanningClipPolicy::Block => {
                            info.record_bucket(span_bucket(placement.start(), &spans));
                        }
                    }
                }
            }
        }
    }

    let mut right_groups = BTreeMap::<(LinkGroupId, usize), Vec<ClipId>>::new();
    let mut split_group_keys = Vec::<(usize, LinkGroupId, usize)>::new();
    for id in participants {
        if delete_set.contains(&id) {
            continue;
        }
        let clip = draft.clip(id)?;
        let owner = owner_of(doc, id)?;
        let placement = clip.range()?;
        let relation = classify_span_relation(placement, &spans);
        let info = clip
            .link_group
            .filter(|_| follow_links)
            .and_then(|group| group_info.get(&group));
        match relation {
            SpanRelation::Disjoint => {
                if let Some(info) = info {
                    if info.cuts_group {
                        let bucket = span_bucket(placement.start(), &spans);
                        let shift = shift_for_bucket(bucket, &spans)?;
                        if info.min_bucket != info.max_bucket && Some(bucket) != info.min_bucket {
                            let group = clip.link_group.expect("grouped clip");
                            let motion = if shift == 0 {
                                MotionKind::Fixed
                            } else {
                                MotionKind::FixedShift(shift)
                            };
                            let mut moved = clip.clone();
                            moved.link_group = None;
                            right_groups.entry((group, bucket)).or_default().push(id);
                            draft.put(owner, moved, motion)?;
                        } else if shift != 0 {
                            draft.put(owner, clip.clone(), MotionKind::FixedShift(shift))?;
                        }
                    } else {
                        // Uncut link group moves rigidly together (mirroring `ripple_delete`).
                        let group_bucket = info.max_bucket.unwrap_or(0);
                        let shift = shift_for_bucket(group_bucket, &spans)?;
                        if shift != 0 {
                            draft.put(owner, clip.clone(), MotionKind::FixedShift(shift))?;
                        }
                    }
                } else {
                    let shift = cumulative_closed_shift(placement.start(), &spans)?;
                    if shift != 0 {
                        draft.put(owner, clip.clone(), MotionKind::FixedShift(shift))?;
                    }
                }
                continue;
            }
            SpanRelation::Contained => {
                draft.remove(owner, id)?;
                continue;
            }
            SpanRelation::PartialOverlap => {}
        }
        match options.spanning {
            SpanningClipPolicy::Block => {
                draft.block(ConstraintBlocker::SpanningClipBlocked(id));
            }
            SpanningClipPolicy::ShiftDownstreamOnly => {
                if info.is_some_and(|info| info.min_bucket != info.max_bucket) {
                    draft.block(ConstraintBlocker::SpanningClipBlocked(id));
                } else {
                    let shift = cumulative_closed_shift(placement.start(), &spans)?;
                    if shift != 0 {
                        draft.put(owner, clip.clone(), MotionKind::FixedShift(shift))?;
                    }
                }
            }
            SpanningClipPolicy::AutoSplit => {
                let pieces = subtract_spans(placement, &spans);
                if pieces.is_empty() {
                    draft.remove(owner, id)?;
                } else {
                    let (first_s, first_e) = pieces[0];
                    let mut first_frag = draft.fragment(clip, first_s, first_e)?;
                    let first_bucket = span_bucket(first_s, &spans);
                    let first_shift = shift_for_bucket(first_bucket, &spans)?;
                    let first_motion = if first_shift == 0 {
                        MotionKind::Fixed
                    } else {
                        MotionKind::FixedShift(first_shift)
                    };
                    if follow_links
                        && let Some(group) = clip.link_group
                        && info.is_some_and(|info| {
                            info.min_bucket != info.max_bucket
                                && Some(first_bucket) != info.min_bucket
                        })
                    {
                        first_frag.link_group = None;
                        right_groups
                            .entry((group, first_bucket))
                            .or_default()
                            .push(clip.id);
                    }
                    draft.put(owner, first_frag, first_motion)?;
                    for (prev_idx, &(piece_s, piece_e)) in pieces[1..].iter().enumerate() {
                        let cut_tick = pieces[prev_idx].1;
                        let piece_bucket = span_bucket(piece_s, &spans);
                        let mut right = draft.fragment(clip, piece_s, piece_e)?;
                        right.link_group = None;
                        let shift = shift_for_bucket(piece_bucket, &spans)?;
                        let motion = if shift == 0 {
                            MotionKind::Fixed
                        } else {
                            MotionKind::FixedShift(shift)
                        };
                        let right_id = draft.add(owner, right, motion, Some(clip.id))?;
                        if let ClipTimeWarp::Curve(ScalarCurveRef(warp_track)) = clip.time_warp {
                            draft.clone_warp_curve_for_clip(right_id, warp_track)?;
                        }
                        let split_idx = draft.splits.len();
                        if follow_links && let Some(group) = clip.link_group {
                            right_groups
                                .entry((group, piece_bucket))
                                .or_default()
                                .push(right_id);
                            split_group_keys.push((split_idx, group, piece_bucket));
                        }
                        draft.splits.push(SplitRecord {
                            original: clip.id,
                            left: clip.id,
                            right: right_id,
                            cut_tick,
                            original_local_offset: piece_s
                                .checked_sub(clip.start)
                                .ok_or(ConstraintBlocker::MinClipDuration)?,
                            old_link_group: clip.link_group,
                            right_link_group: None,
                        });
                    }
                }
            }
        }
    }
    finish_multi_groups(&mut draft, right_groups, &split_group_keys)?;

    if options.markers != MarkerRipplePolicy::Fixed {
        for (track_id, entry) in doc.tracks() {
            let TrackKind::Marker(markers) = entry.kind() else {
                continue;
            };
            if options.markers == MarkerRipplePolicy::RippleWithTrack
                && scope.selected.binary_search(&track_id).is_err()
            {
                continue;
            }
            for &marker_id in markers.markers() {
                let marker = doc
                    .marker(marker_id)
                    .ok_or(CoreError::InvalidHandle("marker"))?;
                let start = marker.range.start();
                if spans.iter().any(|span| span.contains(start)) {
                    draft.marker(track_id, MarkerEdit::Remove(marker.clone()));
                } else {
                    let shift = cumulative_closed_shift(start, &spans)?;
                    if shift != 0 {
                        draft.marker(track_id, MarkerEdit::ShiftBy(marker.clone(), shift));
                    }
                }
            }
        }
    }

    Ok(Some(draft))
}

fn ripple_delete<'a>(
    doc: &'a TimelineDoc,
    tracks: &[TrackId],
    range: TickRange,
    spanning: SpanningClipPolicy,
    markers: MarkerRipplePolicy,
    edit_options: NleEditOptions,
) -> PlanResult<(Draft<'a>, i64)> {
    require_nonempty(range)?;
    let scope = Scope::new(doc, tracks)?;
    let mut draft = Draft::new(doc, edit_options);
    for &track in scope.selected.iter() {
        draft.check_lock(track);
    }
    let spans = [range];
    let mut seeds = BTreeSet::new();
    for id in scope.selected_clips() {
        let placement = draft.clip(id)?.range()?;
        if placement.end() <= range.start() {
            continue;
        }
        if classify_span_relation(placement, &spans) == SpanRelation::PartialOverlap {
            match spanning {
                SpanningClipPolicy::Block => {
                    draft.block(ConstraintBlocker::SpanningClipBlocked(id));
                    continue;
                }
                SpanningClipPolicy::ShiftDownstreamOnly => continue,
                SpanningClipPolicy::AutoSplit => {}
            }
        }
        seeds.insert(id);
    }
    let participants = resolve_linked_scope(doc, seeds, edit_options.link_policy)?;
    let follow_links = draft.follow_links();
    if spanning != SpanningClipPolicy::AutoSplit {
        for &id in &participants {
            if classify_span_relation(draft.clip(id)?.range()?, &spans)
                == SpanRelation::PartialOverlap
            {
                draft.block(ConstraintBlocker::SpanningClipBlocked(id));
            }
        }
    }
    let mut group_sides = BTreeMap::<LinkGroupId, (bool, bool, bool)>::new();
    if follow_links {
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
    }
    let mut right_groups = RightGroups::new();
    for id in participants {
        let clip = draft.clip(id)?;
        let placement = clip.range()?;
        let relation = classify_span_relation(placement, &spans);
        if spanning != SpanningClipPolicy::AutoSplit && relation == SpanRelation::PartialOverlap {
            continue;
        }
        let owner = owner_of(doc, id)?;
        let (left, right, cuts_group) = if follow_links {
            clip.link_group
                .map_or((false, false, false), |group| group_sides[&group])
        } else {
            (false, false, false)
        };
        let divided = clip
            .link_group
            .filter(|_| follow_links && left && right && cuts_group);
        if relation != SpanRelation::Disjoint {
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
            draft.fragment(clip, clip.start, cut.start())?,
            MotionKind::Fixed,
        )?,
        (false, true) => {
            let right = draft.fragment(clip, cut.end(), end)?;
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
    let left = draft.fragment(clip, clip.start, left_end)?;
    let mut right = draft.fragment(clip, right_start, clip.range()?.end())?;
    right.link_group = None;
    let right = draft.add(track, right, right_motion, Some(clip.id))?;
    if let ClipTimeWarp::Curve(ScalarCurveRef(warp_track)) = clip.time_warp {
        draft.clone_warp_curve_for_clip(right, warp_track)?;
    }
    draft.put(track, left, MotionKind::Fixed)?;
    if draft.follow_links()
        && let Some(group) = clip.link_group
    {
        groups.entry(group).or_default().push(right);
    }
    draft.splits.push(SplitRecord {
        original: clip.id,
        left: clip.id,
        right,
        cut_tick: left_end,
        original_local_offset: right_start
            .checked_sub(clip.start)
            .ok_or(ConstraintBlocker::MinClipDuration)?,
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
        split.right_link_group = split
            .old_link_group
            .and_then(|group| ids.get(&group).copied());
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

    fn visit_ripple_seeds(
        &self,
        pivot: Tick,
        spanning: SpanningClipPolicy,
        mut blocked: impl FnMut(ClipId),
        mut visit: impl FnMut(ClipId) -> Result<()>,
    ) -> Result<()> {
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
            visit(id)?;
        }
        Ok(())
    }

    fn visit_ripple_participants(
        &self,
        pivot: Tick,
        spanning: SpanningClipPolicy,
        link_policy: LinkEditPolicy,
        blocked: impl FnMut(ClipId),
        mut visit: impl FnMut(ClipId) -> Result<()>,
    ) -> Result<()> {
        let mut expanded = BTreeSet::new();
        self.visit_ripple_seeds(pivot, spanning, blocked, |id| {
            let clip = self.doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
            if link_policy == LinkEditPolicy::FollowLinks
                && let Some(group) = clip.link_group
            {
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
            Ok(())
        })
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
