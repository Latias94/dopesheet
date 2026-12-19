use crate::error::CoreError;
use crate::id::ClipId;
use crate::model::{Clip, TimelineDoc};

use super::draft::{Draft, owner_of, with_linked};
use super::geometry::MotionKind;
use super::{ConstraintBlocker, EditFeasibility, NleEditOptions, PlanOutcome, PlanResult};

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
        doc.ensure_track_editable(owner_of(doc, clip)?)?;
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
    single_clip(doc, clip, kind, edit_options)
}

pub fn slip_feasibility(doc: &TimelineDoc, clip: ClipId) -> PlanResult<EditFeasibility> {
    slip_feasibility_with_options(doc, clip, NleEditOptions::default())
}

pub fn slip_feasibility_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    Ok(single_clip(doc, clip, MotionKind::Slip, edit_options)?.feasibility())
}

/// Adds `delta` source ticks to `source_in` while keeping the timeline placement and phase.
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
    Ok(single_clip(doc, clip, MotionKind::Slip, edit_options)?.validate_span(delta, delta)?)
}

pub fn plan_slip_with_options(
    doc: &TimelineDoc,
    clip: ClipId,
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    if delta == 0 {
        doc.ensure_track_editable(owner_of(doc, clip)?)?;
        return Ok(PlanOutcome::NoChange);
    }
    single_clip(doc, clip, MotionKind::Slip, edit_options)?.plan(delta)
}

fn single_clip(
    doc: &TimelineDoc,
    clip: ClipId,
    kind: MotionKind,
    edit_options: NleEditOptions,
) -> PlanResult<Draft<'_>> {
    let owner = owner_of(doc, clip)?;
    let mut edit = Draft::new(doc, edit_options);
    edit.put(owner, edit.clip(clip)?.clone(), kind)?;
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
        doc.ensure_track_editable(owner_of(doc, clip)?)?;
        return Ok(PlanOutcome::NoChange);
    }
    slide(doc, clip, edit_options)?.plan(delta)
}

fn slide(doc: &TimelineDoc, id: ClipId, edit_options: NleEditOptions) -> PlanResult<Draft<'_>> {
    let track = owner_of(doc, id)?;
    let window = doc
        .clip_track(track)?
        .clips()
        .windows(3)
        .find(|ids| ids[1] == id)
        .ok_or(ConstraintBlocker::SlideMissingNeighbors)?;
    let mut edit = Draft::new(doc, edit_options);
    let (a, b, c): (&Clip, &Clip, &Clip) =
        (edit.clip(window[0])?, edit.clip(id)?, edit.clip(window[2])?);
    let (a_end, b_end, c_end) = (a.range()?.end(), b.range()?.end(), c.range()?.end());
    if a_end > b_end || b_end > c_end {
        return Err(ConstraintBlocker::SlideUnorderedBoundaries.into());
    }
    edit.bound_edit_point(a.start.diff_i128(b.start), c_end.diff_i128(b_end));
    edit.put(track, a.clone(), MotionKind::Tail)?;
    edit.put(track, b.clone(), MotionKind::Shift)?;
    edit.put(track, c.clone(), MotionKind::Head)?;
    Ok(edit)
}

/// Rigid movement includes all linked peers, even across tracks.
pub fn move_feasibility(doc: &TimelineDoc, clips: &[ClipId]) -> PlanResult<EditFeasibility> {
    move_feasibility_with_options(doc, clips, NleEditOptions::default())
}

pub fn move_feasibility_with_options(
    doc: &TimelineDoc,
    clips: &[ClipId],
    edit_options: NleEditOptions,
) -> PlanResult<EditFeasibility> {
    let members = with_linked(doc, clips.iter().copied())?;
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
    Ok(
        move_draft(doc, with_linked(doc, clips.iter().copied())?, edit_options)?
            .validate_span(delta, delta)?,
    )
}

pub fn plan_move_with_options(
    doc: &TimelineDoc,
    clips: &[ClipId],
    delta: i64,
    edit_options: NleEditOptions,
) -> PlanResult<PlanOutcome> {
    let members = with_linked(doc, clips.iter().copied())?;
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
