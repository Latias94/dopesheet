//! Field and hierarchy edits with the same lock and no-change contracts as key gestures.
use crate::curve::{CurveModifier, CurveSmoothMode, Extrapolation};
use crate::model::preview::{CommitProposal, validate_curve_key};
use crate::model::{Clip, CurveKey, CurveTrack, TimelineDoc, TrackFlags};
use crate::transaction::{EditDelta, EditOp, EditOutcome, delta_from_commit_proposal};
use crate::{ClipId, CoreError, KeyId, Result, Tick, TrackId};
use alloc::{vec, vec::Vec};

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct CurveSettings {
    pub smooth_mode: CurveSmoothMode,
    pub pre_extrapolation: Extrapolation,
    pub post_extrapolation: Extrapolation,
    pub cyclic_handles: bool,
}

impl From<&CurveTrack> for CurveSettings {
    fn from(track: &CurveTrack) -> Self {
        Self {
            smooth_mode: track.smooth_mode,
            pre_extrapolation: track.pre_extrapolation,
            post_extrapolation: track.post_extrapolation,
            cyclic_handles: track.cyclic_handles,
        }
    }
}

fn change(doc: &TimelineDoc, track: TrackId, op: EditOp) -> EditOutcome {
    let mut delta = EditDelta::new(doc, vec![op]);
    delta.dirty_tracks.push(track);
    EditOutcome::Changed(delta)
}

pub fn plan_update_curve_key(
    doc: &TimelineDoc,
    track: TrackId,
    key: KeyId,
    updated: CurveKey,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    let old = curve
        .key(key)
        .ok_or(CoreError::InvalidHandle("curve key"))?;
    if old == updated {
        return Ok(EditOutcome::NoChange);
    }
    validate_curve_key(updated)?;
    if old.tick != updated.tick && curve.times().binary_search(&updated.tick).is_ok() {
        return Err(super::coincident());
    }
    Ok(change(
        doc,
        track,
        EditOp::UpdateCurveKey {
            track,
            id: key,
            key: updated,
        },
    ))
}

/// The target handle is authoritative, as in [`TimelineDoc::replace_clip`].
pub fn plan_update_clip(doc: &TimelineDoc, clip: ClipId, mut updated: Clip) -> Result<EditOutcome> {
    let track = doc
        .clip_owner(clip)
        .ok_or(CoreError::InvalidHandle("clip"))?;
    doc.ensure_track_editable(track)?;
    updated.id = clip;
    let original = doc.clip(clip).ok_or(CoreError::InvalidHandle("clip"))?;
    if original.duration != updated.duration
        && original.fades == updated.fades
        && original.has_legacy_fades()
    {
        updated.set_legacy_fades(original.fade_in_duration(), original.fade_out_duration())?;
    }
    if original == &updated {
        return Ok(EditOutcome::NoChange);
    }
    doc.validate_clip_replacement(track, clip, &updated)?;
    Ok(change(
        doc,
        track,
        EditOp::ReplaceClip {
            track,
            id: clip,
            clip: updated,
        },
    ))
}

pub fn plan_set_curve_settings(
    doc: &TimelineDoc,
    track: TrackId,
    settings: CurveSettings,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    if CurveSettings::from(doc.curve_track(track)?) == settings {
        return Ok(EditOutcome::NoChange);
    }
    let CurveSettings {
        smooth_mode,
        pre_extrapolation,
        post_extrapolation,
        cyclic_handles,
    } = settings;
    Ok(change(
        doc,
        track,
        EditOp::SetCurveSettings {
            track,
            smooth_mode,
            pre_extrapolation,
            post_extrapolation,
            cyclic_handles,
        },
    ))
}

pub fn plan_set_curve_modifiers(
    doc: &TimelineDoc,
    track: TrackId,
    modifiers: Vec<CurveModifier>,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    if doc.curve_track(track)?.modifiers() == modifiers {
        return Ok(EditOutcome::NoChange);
    }
    for modifier in &modifiers {
        modifier.validate()?;
    }
    Ok(change(
        doc,
        track,
        EditOp::SetCurveModifiers { track, modifiers },
    ))
}

/// A locked track permits clearing its own lock alone. Ancestor locks always apply.
pub fn plan_set_track_flags(
    doc: &TimelineDoc,
    track: TrackId,
    flags: TrackFlags,
) -> Result<EditOutcome> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let old = entry.properties().flags;
    if old.contains(TrackFlags::LOCKED) && old.bits() ^ flags.bits() == TrackFlags::LOCKED.bits() {
        if let Some(parent) = entry.parent() {
            doc.ensure_track_editable(parent)?;
        }
    } else {
        doc.ensure_track_editable(track)?;
    }
    if flags == old {
        return Ok(EditOutcome::NoChange);
    }
    let mut properties = entry.properties().clone();
    properties.flags = flags;
    Ok(change(
        doc,
        track,
        EditOp::SetTrackProperties { track, properties },
    ))
}

pub fn plan_toggle_track_flag(
    doc: &TimelineDoc,
    track: TrackId,
    flag: TrackFlags,
) -> Result<EditOutcome> {
    let old = doc
        .track(track)
        .ok_or(CoreError::InvalidHandle("track"))?
        .properties()
        .flags;
    plan_set_track_flags(doc, track, TrackFlags::from_bits(old.bits() ^ flag.bits()))
}

/// Index in the final sibling list after removing the moving track. Append at the end.
pub fn plan_move_track(
    doc: &TimelineDoc,
    track: TrackId,
    parent: Option<TrackId>,
    index: usize,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    doc.validate_move_parent(track, parent)?;
    if let Some(parent) = parent {
        doc.ensure_track_editable(parent)?;
    }
    let siblings = doc.siblings(parent);
    let old = siblings.iter().position(|&id| id == track);
    if index > siblings.len() - usize::from(old.is_some()) {
        return Err(CoreError::EditRejected("sibling index out of bounds"));
    }
    if old == Some(index) {
        return Ok(EditOutcome::NoChange);
    }
    let insert_before = siblings
        .get(index + usize::from(old.is_some_and(|i| i < index)))
        .copied();
    Ok(change(
        doc,
        track,
        EditOp::MoveTrack {
            track,
            parent,
            insert_before,
        },
    ))
}

/// Forward moves towards higher sibling indices. Moving past an edge has no effect.
pub fn plan_move_sibling(doc: &TimelineDoc, track: TrackId, forward: bool) -> Result<EditOutcome> {
    let parent = doc
        .track(track)
        .ok_or(CoreError::InvalidHandle("track"))?
        .parent();
    let siblings = doc.siblings(parent);
    let index = siblings
        .iter()
        .position(|&id| id == track)
        .ok_or(CoreError::InvariantViolation("missing sibling"))?;
    let target = if forward {
        (index + 1).min(siblings.len() - 1)
    } else {
        index.saturating_sub(1)
    };
    plan_move_track(doc, track, parent, target)
}

/// Replace strictly increasing keys, preserving existing handles at equal ticks.
pub fn plan_replace_curve_keys(
    doc: &TimelineDoc,
    track: TrackId,
    keys: &[CurveKey],
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    if keys.len() == curve.times().len()
        && keys
            .iter()
            .zip(curve.dense_to_key())
            .all(|(&key, &id)| curve.key(id) == Some(key))
    {
        return Ok(EditOutcome::NoChange);
    }
    if keys.windows(2).any(|w| w[0].tick >= w[1].tick) {
        return Err(CoreError::EditRejected(
            "replacement keys must be strictly sorted by tick",
        ));
    }
    let mut replacement = Vec::with_capacity(keys.len());
    for &key in keys {
        validate_curve_key(key)?;
        let id = curve
            .times()
            .binary_search(&key.tick)
            .ok()
            .map(|i| curve.dense_to_key()[i]);
        replacement.push((id, key));
    }
    Ok(change(
        doc,
        track,
        EditOp::ReplaceCurveRange {
            track,
            min_tick: Tick::MIN,
            max_tick: Tick::MAX,
            keys: replacement,
        },
    ))
}

pub fn plan_commit_proposal(doc: &TimelineDoc, proposal: &CommitProposal) -> Result<EditOutcome> {
    Ok(super::edit_outcome(delta_from_commit_proposal(
        doc, proposal,
    )?))
}
