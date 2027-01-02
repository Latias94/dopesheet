use crate::error::{CoreError, Result};
use crate::id::ClipId;
use crate::model::{ClipTimeWarp, TimelineDoc};

use super::draft::{Draft, expand_members, owner_of};
use super::geometry::{MotionKind, slip_rate};
use super::{
    ConstraintBlocker, EditFeasibility, LinkEditPolicy, NleEditOptions, PlanOutcome, PlanResult,
};

/// Zero-allocation editability check for `delta == 0` single-clip edits.
fn ensure_clip_editable_with_links(
    doc: &TimelineDoc,
    clip: ClipId,
    policy: LinkEditPolicy,
) -> Result<()> {
    let item = doc.clip(clip).ok_or(CoreError::InvalidHandle("clip"))?;
    doc.ensure_track_editable(owner_of(doc, clip)?)?;
    if policy == LinkEditPolicy::FollowLinks
        && let Some(group) = item.link_group
    {
        let links = doc
            .link_group(group)
            .ok_or(CoreError::InvalidHandle("link group"))?;
        for &member in links.clips() {
            doc.ensure_track_editable(owner_of(doc, member)?)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrimEdge {
    Head,
    Tail,
}

pub fn trim_feasibility(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
) -> PlanResult<EditFeasibility> {
    trim_feasibility_with_options(doc, clip, edge, NleEditOptions::default())
}

pub fn trim_feasibility_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    Ok(trim(doc, clip, edge, edit_options)?.feasibility())
}

/// Moves the selected edge by `delta` timeline ticks. A head trim preserves surviving source phase.
/// Repeating clips can extend past the original media span as long as their source map fits.
pub fn plan_trim(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
    delta: i64,
) -> PlanResult<PlanOutcome> {
    plan_trim_with_options(doc, clip, edge, delta, NleEditOptions::default())
}

pub fn check_trim(doc: &TimelineDoc, clip: ClipId, edge: TrimEdge, delta: i64) -> PlanResult<()> {
    check_trim_with_options(doc, clip, edge, delta, NleEditOptions::default())
}

pub fn check_trim_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    if delta == 0 {
        return plan_trim_with_options(doc, clip, edge, delta, edit_options).map(drop);
    }
    Ok(trim(doc, clip, edge, edit_options)?.validate_span(delta, delta)?)
}

pub fn plan_trim_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        ensure_clip_editable_with_links(doc, clip, edit_options.link_policy)?;
        return Ok(PlanOutcome::NoChange);
    }
    trim(doc, clip, edge, edit_options)?.plan(delta)
}

fn trim(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'_>> {
    let kind = match edge {
        TrimEdge::Head => MotionKind::Head,
        TrimEdge::Tail => MotionKind::Tail,
    };
    let members = expand_members(doc, [clip], edit_options.link_policy)?;
    let mut edit = Draft::new(doc, edit_options);
    for id in members {
        let owner = owner_of(doc, id)?;
        edit.put(owner, edit.clip(id)?.clone(), kind)?;
    }
    Ok(edit)
}

pub fn slip_feasibility(doc: &TimelineDoc, clip: ClipId) -> PlanResult<EditFeasibility> {
    slip_feasibility_with_options(doc, clip, NleEditOptions::default())
}

pub fn slip_feasibility_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    Ok(slip(doc, clip, edit_options)?.feasibility())
}

/// Slips the clip by `delta` timeline ticks while keeping its timeline placement and phase.
/// For each participating clip, timeline `delta` is converted to `source_in` ticks using its
/// effective linear speed (`Linear(speed)` -> `round(delta * speed)`; `Linear(0.0)` uses `1.0`).
/// A standalone curve-warped clip applies `delta` 1:1; linked slip (`FollowLinks`) across
/// multiple clips requires linear time-warps on every member.
pub fn plan_slip(doc: &TimelineDoc, clip: ClipId, delta: i64) -> PlanResult<PlanOutcome> {
    plan_slip_with_options(doc, clip, delta, NleEditOptions::default())
}

pub fn check_slip(doc: &TimelineDoc, clip: ClipId, delta: i64) -> PlanResult<()> {
    check_slip_with_options(doc, clip, delta, NleEditOptions::default())
}

pub fn check_slip_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    if delta == 0 {
        return plan_slip_with_options(doc, clip, delta, edit_options).map(drop);
    }
    Ok(slip(doc, clip, edit_options)?.validate_span(delta, delta)?)
}

pub fn plan_slip_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        let item = doc.clip(clip).ok_or(CoreError::InvalidHandle("clip"))?;
        doc.ensure_track_editable(owner_of(doc, clip)?)?;
        if edit_options.link_policy == LinkEditPolicy::FollowLinks
            && let Some(group) = item.link_group
        {
            let links = doc
                .link_group(group)
                .ok_or(CoreError::InvalidHandle("link group"))?;
            let allow_curve = links.clips().len() <= 1;
            for &member in links.clips() {
                doc.ensure_track_editable(owner_of(doc, member)?)?;
                let peer = doc.clip(member).ok_or(CoreError::InvalidHandle("clip"))?;
                validate_slip_member(member, peer.time_warp, allow_curve)?;
            }
        } else {
            validate_slip_member(clip, item.time_warp, true)?;
        }
        return Ok(PlanOutcome::NoChange);
    }
    slip(doc, clip, edit_options)?.plan(delta)
}

fn validate_slip_member(
    id: ClipId,
    time_warp: ClipTimeWarp,
    allow_curve: bool,
) -> super::geometry::GeometryResult<MotionKind> {
    match time_warp {
        ClipTimeWarp::Linear(_) => match slip_rate(time_warp) {
            Some(rate) if rate.to_bits() == 1.0_f64.to_bits() => Ok(MotionKind::Slip),
            Some(rate) => Ok(MotionKind::SlipScaled(rate.to_bits())),
            None => Err(ConstraintBlocker::WarpBoundsExceeded(id)),
        },
        ClipTimeWarp::Curve(_) if allow_curve => Ok(MotionKind::Slip),
        ClipTimeWarp::Curve(_) => Err(ConstraintBlocker::WarpBoundsExceeded(id)),
    }
}

fn slip_motion_kind(
    edit: &mut Draft<'_>,
    id: ClipId,
    time_warp: ClipTimeWarp,
    allow_curve: bool,
) -> MotionKind {
    match validate_slip_member(id, time_warp, allow_curve) {
        Ok(kind) => kind,
        Err(blocker) => {
            edit.block(blocker);
            MotionKind::Fixed
        }
    }
}

fn slip(doc: &TimelineDoc, clip: ClipId, edit_options: NleEditOptions) -> PlanResult<Draft<'_>> {
    let members = expand_members(doc, [clip], edit_options.link_policy)?;
    let mut edit = Draft::new(doc, edit_options);
    let allow_curve = members.len() <= 1;
    for id in members {
        let owner = owner_of(doc, id)?;
        let member = edit.clip(id)?.clone();
        let kind = slip_motion_kind(&mut edit, id, member.time_warp, allow_curve);
        edit.put(owner, member, kind)?;
    }
    Ok(edit)
}

pub fn roll_feasibility(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
) -> PlanResult<EditFeasibility> {
    roll_feasibility_with_options(doc, left, right, NleEditOptions::default())
}

pub fn roll_feasibility_with_options(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    Ok(roll(doc, left, right, edit_options)?.feasibility())
}

/// Moves an adjacent edit point or crossfade, preserving its overlap and the outer endpoints.
/// Each clip's loop mode governs its own media handles.
pub fn plan_roll(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
    delta: i64,
) -> PlanResult<PlanOutcome> {
    plan_roll_with_options(doc, left, right, delta, NleEditOptions::default())
}

pub fn check_roll(doc: &TimelineDoc, left: ClipId, right: ClipId, delta: i64) -> PlanResult<()> {
    check_roll_with_options(doc, left, right, delta, NleEditOptions::default())
}

pub fn check_roll_with_options(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    if delta == 0 {
        return plan_roll_with_options(doc, left, right, delta, edit_options).map(drop);
    }
    Ok(roll(doc, left, right, edit_options)?.validate_span(delta, delta)?)
}

pub fn plan_roll_with_options(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        let track = roll_track(doc, left, right)?;
        doc.ensure_track_editable(track)?;
        return Ok(PlanOutcome::NoChange);
    }
    roll(doc, left, right, edit_options)?.plan(delta)
}

fn roll(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'_>> {
    let track = roll_track(doc, left, right)?;
    let mut edit = Draft::new(doc, edit_options);
    let a = edit.clip(left)?;
    let b = edit.clip(right)?;
    edit.bound_edit_point(
        a.start.diff_i128(b.start),
        b.range()?.end().diff_i128(a.range()?.end()),
    );
    edit.put(track, a.clone(), MotionKind::Tail)?;
    edit.put(track, b.clone(), MotionKind::Head)?;
    Ok(edit)
}

fn roll_track(doc: &TimelineDoc, left: ClipId, right: ClipId) -> PlanResult<crate::TrackId> {
    let track = owner_of(doc, left)?;
    owner_of(doc, right)?;
    if !doc
        .clip_track(track)?
        .clips()
        .windows(2)
        .any(|pair| pair == [left, right])
    {
        return Err(ConstraintBlocker::RollNotAdjacent.into());
    }
    let a = doc.clip(left).ok_or(CoreError::InvalidHandle("clip"))?;
    let b = doc.clip(right).ok_or(CoreError::InvalidHandle("clip"))?;
    let (a_end, b_end) = (a.range()?.end(), b.range()?.end());
    if b.start > a_end || a_end > b_end {
        return Err(ConstraintBlocker::RollNoSharedEditPoint.into());
    }
    Ok(track)
}

pub fn slide_feasibility(doc: &TimelineDoc, clip: ClipId) -> PlanResult<EditFeasibility> {
    slide_feasibility_with_options(doc, clip, NleEditOptions::default())
}

pub fn slide_feasibility_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    Ok(slide(doc, clip, edit_options)?.feasibility())
}

/// Moves the clip and its nearest edit points. The gaps or overlaps at those points are preserved.
pub fn plan_slide(doc: &TimelineDoc, clip: ClipId, delta: i64) -> PlanResult<PlanOutcome> {
    plan_slide_with_options(doc, clip, delta, NleEditOptions::default())
}

pub fn check_slide(doc: &TimelineDoc, clip: ClipId, delta: i64) -> PlanResult<()> {
    check_slide_with_options(doc, clip, delta, NleEditOptions::default())
}

pub fn check_slide_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    if delta == 0 {
        return plan_slide_with_options(doc, clip, delta, edit_options).map(drop);
    }
    Ok(slide(doc, clip, edit_options)?.validate_span(delta, delta)?)
}

pub fn plan_slide_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        let (track, _, _) = slide_neighbors(doc, clip)?;
        doc.ensure_track_editable(track)?;
        return Ok(PlanOutcome::NoChange);
    }
    slide(doc, clip, edit_options)?.plan(delta)
}

fn slide_neighbors(
    doc: &TimelineDoc,
    id: ClipId,
) -> PlanResult<(crate::TrackId, Option<ClipId>, Option<ClipId>)> {
    let track = owner_of(doc, id)?;
    let clips = doc.clip_track(track)?.clips();
    let pos = clips
        .iter()
        .position(|&candidate| candidate == id)
        .ok_or(CoreError::InvalidHandle("clip"))?;
    let left_id = pos.checked_sub(1).map(|i| clips[i]);
    let right_id = clips.get(pos + 1).copied();
    let b = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
    let b_end = b.range()?.end();
    if let Some(a_id) = left_id {
        let a_end = doc
            .clip(a_id)
            .ok_or(CoreError::InvalidHandle("clip"))?
            .range()?
            .end();
        if a_end > b_end {
            return Err(ConstraintBlocker::SlideUnorderedBoundaries.into());
        }
    }
    if let Some(c_id) = right_id {
        let c_end = doc
            .clip(c_id)
            .ok_or(CoreError::InvalidHandle("clip"))?
            .range()?
            .end();
        if b_end > c_end {
            return Err(ConstraintBlocker::SlideUnorderedBoundaries.into());
        }
    }
    Ok((track, left_id, right_id))
}

fn slide(doc: &TimelineDoc, id: ClipId, edit_options: NleEditOptions) -> PlanResult<Draft<'_>> {
    let (track, left_id, right_id) = slide_neighbors(doc, id)?;

    let mut edit = Draft::new(doc, edit_options);
    let b = edit.clip(id)?.clone();
    let b_end = b.range()?.end();

    let mut min_bound = i128::MIN;
    let mut max_bound = i128::MAX;

    if let Some(a_id) = left_id {
        let a = edit.clip(a_id)?.clone();
        min_bound = a.start.diff_i128(b.start);
        edit.put(track, a, MotionKind::Tail)?;
    }

    edit.put(track, b.clone(), MotionKind::Shift)?;

    if let Some(c_id) = right_id {
        let c = edit.clip(c_id)?.clone();
        let c_end = c.range()?.end();
        max_bound = c_end.diff_i128(b_end);
        edit.put(track, c, MotionKind::Head)?;
    }

    edit.bound_edit_point(min_bound, max_bound);
    Ok(edit)
}

/// Rigid movement includes linked peers when `link_policy == FollowLinks`, even across tracks.
pub fn move_feasibility(doc: &TimelineDoc, clips: &[ClipId]) -> PlanResult<EditFeasibility> {
    move_feasibility_with_options(doc, clips, NleEditOptions::default())
}

pub fn move_feasibility_with_options(
    doc: &TimelineDoc,
    clips: &[ClipId],
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    let members = expand_members(doc, clips.iter().copied(), edit_options.link_policy)?;
    Ok(move_draft(doc, members, edit_options)?.feasibility())
}

/// Plan an exact displacement, validating linked peers even on a stationary drag.
pub fn plan_move(doc: &TimelineDoc, clips: &[ClipId], delta: i64) -> PlanResult<PlanOutcome> {
    plan_move_with_options(doc, clips, delta, NleEditOptions::default())
}

pub fn check_move(doc: &TimelineDoc, clips: &[ClipId], delta: i64) -> PlanResult<()> {
    check_move_with_options(doc, clips, delta, NleEditOptions::default())
}

pub fn check_move_with_options(
    doc: &TimelineDoc,
    clips: &[ClipId],
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<()> {
    if delta == 0 {
        return plan_move_with_options(doc, clips, delta, edit_options).map(drop);
    }
    Ok(move_draft(
        doc,
        expand_members(doc, clips.iter().copied(), edit_options.link_policy)?,
        edit_options,
    )?
    .validate_span(delta, delta)?)
}

pub fn plan_move_with_options(
    doc: &TimelineDoc,
    clips: &[ClipId],
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    let members = expand_members(doc, clips.iter().copied(), edit_options.link_policy)?;
    if delta == 0 {
        for id in members {
            doc.ensure_track_editable(owner_of(doc, id)?)?;
        }
        return Ok(PlanOutcome::NoChange);
    }
    move_draft(doc, members, edit_options)?.plan(delta)
}

fn move_draft(
    doc: &TimelineDoc,
    members: impl IntoIterator<Item = ClipId>,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'_>> {
    let mut draft = Draft::new(doc, edit_options);
    for id in members {
        draft.put(
            owner_of(doc, id)?,
            draft.clip(id)?.clone(),
            MotionKind::Shift,
        )?;
    }
    Ok(draft)
}
