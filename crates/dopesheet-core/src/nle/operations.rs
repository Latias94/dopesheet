use crate::error::CoreError;
use crate::id::ClipId;
use crate::model::{Clip, TimelineDoc};

use super::draft::{Draft, owner_of};
use super::geometry::MotionKind;
use super::{EditFeasibility, EditPlan, PlanResult};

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
    Ok(trim(doc, clip, edge)?.feasibility())
}

/// Moves the selected edge by `delta` timeline ticks. A head trim preserves surviving source phase.
/// Repeating clips can extend past the original media span as long as their source map fits.
pub fn plan_trim(
    doc: &TimelineDoc,
    clip: ClipId,
    edge: TrimEdge,
    delta: i64,
) -> PlanResult<EditPlan> {
    trim(doc, clip, edge)?.plan(delta)
}

fn trim(doc: &TimelineDoc, clip: ClipId, edge: TrimEdge) -> PlanResult<Draft<'_>> {
    let kind = match edge {
        TrimEdge::Head => MotionKind::Head,
        TrimEdge::Tail => MotionKind::Tail,
    };
    single_clip(doc, clip, kind)
}

pub fn slip_feasibility(doc: &TimelineDoc, clip: ClipId) -> PlanResult<EditFeasibility> {
    Ok(single_clip(doc, clip, MotionKind::Slip)?.feasibility())
}

/// Adds `delta` source ticks to `source_in` while keeping the timeline placement and phase.
pub fn plan_slip(doc: &TimelineDoc, clip: ClipId, delta: i64) -> PlanResult<EditPlan> {
    single_clip(doc, clip, MotionKind::Slip)?.plan(delta)
}

fn single_clip(doc: &TimelineDoc, clip: ClipId, kind: MotionKind) -> PlanResult<Draft<'_>> {
    let owner = owner_of(doc, clip)?;
    let mut edit = Draft::new(doc);
    edit.put(owner, edit.clip(clip)?.clone(), kind)?;
    Ok(edit)
}

pub fn roll_feasibility(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
) -> PlanResult<EditFeasibility> {
    Ok(roll(doc, left, right)?.feasibility())
}

/// Moves an adjacent edit point or crossfade, preserving its overlap and the outer endpoints.
/// Each clip's loop mode governs its own media handles.
pub fn plan_roll(
    doc: &TimelineDoc,
    left: ClipId,
    right: ClipId,
    delta: i64,
) -> PlanResult<EditPlan> {
    roll(doc, left, right)?.plan(delta)
}

fn roll(doc: &TimelineDoc, left: ClipId, right: ClipId) -> PlanResult<Draft<'_>> {
    let track = owner_of(doc, left)?;
    if !doc
        .clip_track(track)?
        .clips()
        .windows(2)
        .any(|pair| pair == [left, right])
    {
        return Err(CoreError::EditRejected("roll clips must be consecutive on one track").into());
    }
    let mut edit = Draft::new(doc);
    let a = edit.clip(left)?;
    let b = edit.clip(right)?;
    let (a_end, b_end) = (a.range()?.end(), b.range()?.end());
    if b.start > a_end || a_end > b_end {
        return Err(
            CoreError::EditRejected("roll requires a shared edit point or a crossfade").into(),
        );
    }
    edit.bound_edit_point(a.start.diff_i128(b.start), b_end.diff_i128(a_end));
    edit.put(track, a.clone(), MotionKind::Tail)?;
    edit.put(track, b.clone(), MotionKind::Head)?;
    Ok(edit)
}

pub fn slide_feasibility(doc: &TimelineDoc, clip: ClipId) -> PlanResult<EditFeasibility> {
    Ok(slide(doc, clip)?.feasibility())
}

/// Moves the clip and its nearest edit points. The gaps or overlaps at those points are preserved.
pub fn plan_slide(doc: &TimelineDoc, clip: ClipId, delta: i64) -> PlanResult<EditPlan> {
    slide(doc, clip)?.plan(delta)
}

fn slide(doc: &TimelineDoc, id: ClipId) -> PlanResult<Draft<'_>> {
    let track = owner_of(doc, id)?;
    let window = doc
        .clip_track(track)?
        .clips()
        .windows(3)
        .find(|ids| ids[1] == id)
        .ok_or(CoreError::EditRejected("slide needs two neighboring clips"))?;
    let mut edit = Draft::new(doc);
    let (a, b, c): (&Clip, &Clip, &Clip) =
        (edit.clip(window[0])?, edit.clip(id)?, edit.clip(window[2])?);
    let (a_end, b_end, c_end) = (a.range()?.end(), b.range()?.end(), c.range()?.end());
    if a_end > b_end || b_end > c_end {
        return Err(CoreError::EditRejected("slide requires ordered outer clip boundaries").into());
    }
    edit.bound_edit_point(a.start.diff_i128(b.start), c_end.diff_i128(b_end));
    edit.put(track, a.clone(), MotionKind::Tail)?;
    edit.put(track, b.clone(), MotionKind::Shift)?;
    edit.put(track, c.clone(), MotionKind::Head)?;
    Ok(edit)
}
