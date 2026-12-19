//! Stages canonical changes with the model's private indices and publishes one revision.

use alloc::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    sync::Arc,
    vec::Vec,
};

use crate::TransitionEnvelope;
use crate::error::{CoreError, Result};
use crate::id::{
    ClipId, DocumentStamp, HistoryHeadId, KeyId, LinkGroupId, ScalarCurveRef, SlotArena, SlotKey,
    TrackId, TransitionId,
};
use crate::model::{
    Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, DiscreteTrack,
    QuatTrack, TrackEntry, TrackKind, TransitionCurve,
};
use crate::time::{TickRange, Timebase};
use crate::transaction::{ChangeSet, EditOp};

use super::{Effects, TimelineDoc};

#[path = "restore.rs"]
mod restore;
use restore::{Changes, StatePatch};

/// An opaque, exact restore of the canonical storage changed by an edit.
/// Its source state may have been reached by undoing later edits at fresh publication heads.
#[derive(Clone, Debug)]
pub struct RestoreEdit {
    stamp: DocumentStamp,
    to: HistoryHeadId,
    patch: Arc<StatePatch>,
    effects: Effects,
}

// Inverses carry affected tiers, never previous counters. Moves can be no-ops even
// in a mixed transaction, so only count hierarchy changes performed by staging.
fn publication_effects(ops: &[EditOp], hierarchy_changed: bool) -> Effects {
    let mut effects = Effects::default();
    for op in ops {
        match op {
            EditOp::Restore(restore) => effects = restore.effects,
            EditOp::SetTimebase { .. } => effects.timebase = true,
            EditOp::AddTrack { .. }
            | EditOp::RemoveTrack { .. }
            | EditOp::ReparentTrack { .. }
            | EditOp::MoveTrack { .. } => effects.structure |= hierarchy_changed,
            EditOp::SetTrackProperties { .. } => effects.structure = true,
            EditOp::InsertCurveKey { .. }
            | EditOp::UpdateCurveKey { .. }
            | EditOp::UpdateCurveKeys { .. }
            | EditOp::RemoveCurveKey { .. }
            | EditOp::SetCurveTrackKeys { .. }
            | EditOp::ReplaceCurveRange { .. }
            | EditOp::SetCurveSettings { .. }
            | EditOp::SetCurveDefaultValue { .. }
            | EditOp::AddCurveModifier { .. }
            | EditOp::UpdateCurveModifier { .. }
            | EditOp::RemoveCurveModifier { .. }
            | EditOp::ReorderCurveModifiers { .. }
            | EditOp::SetCurveModifiers { .. }
            | EditOp::InsertQuatKey { .. }
            | EditOp::UpdateQuatKey { .. }
            | EditOp::InsertQuatHermiteKey { .. }
            | EditOp::UpdateQuatHermiteKey { .. }
            | EditOp::RemoveQuatKey { .. }
            | EditOp::InsertDiscreteKey { .. }
            | EditOp::UpdateDiscreteKey { .. }
            | EditOp::RemoveDiscreteKey { .. }
            | EditOp::AddMarker { .. }
            | EditOp::ReplaceMarker { .. }
            | EditOp::RemoveMarker { .. }
            | EditOp::AddClip { .. }
            | EditOp::ReplaceClip { .. }
            | EditOp::RemoveClip { .. }
            | EditOp::SetClipPolicy { .. }
            | EditOp::SetClipFades { .. }
            | EditOp::SetTransitionEnvelope { .. }
            | EditOp::SetTransitionCurve { .. }
            | EditOp::SetCrossfadeCurve { .. }
            | EditOp::AddLinkGroup { .. }
            | EditOp::ReplaceLinkGroup { .. }
            | EditOp::RemoveLinkGroup { .. }
            | EditOp::AddChannelGroup { .. }
            | EditOp::RemoveChannelGroup { .. } => effects.data = true,
        }
    }
    effects
}

// These comparisons are sufficient validation only for exact identity. Invalid
// ranges, stale handles and non-identical samples go through normal staging.
fn unchanged_curve_op(doc: &TimelineDoc, op: &EditOp) -> bool {
    match op {
        EditOp::UpdateCurveKeys { track, changes } if changes.is_empty() => {
            doc.curve_track(*track).is_ok()
        }
        EditOp::SetCurveTrackKeys { track, keys } => doc.curve_track(*track).is_ok_and(|curve| {
            keys.len() == curve.times().len()
                && keys
                    .iter()
                    .zip(curve.dense_to_key())
                    .all(|(&(id, key), &current)| id == current && curve.key(id) == Some(key))
        }),
        EditOp::ReplaceCurveRange {
            track,
            min_tick,
            max_tick,
            keys,
        } if min_tick <= max_tick && keys.is_empty() => {
            doc.curve_track(*track).is_ok_and(|curve| {
                let times = curve.times();
                times
                    .get(times.partition_point(|t| t < min_tick))
                    .is_none_or(|t| t > max_tick)
            })
        }
        _ => false,
    }
}

pub(crate) fn apply(
    doc: &mut TimelineDoc,
    ops: &[EditOp],
    dirty_hint: &[TrackId],
) -> Result<Option<(RestoreEdit, Vec<TrackId>, ChangeSet)>> {
    if ops.iter().all(|op| unchanged_curve_op(doc, op)) {
        return Ok(None);
    }
    let from = doc.restored_from.unwrap_or(doc.history_head);
    let mut hierarchy_changed = false;
    let (patch, restored_from) = if let [EditOp::Restore(restore)] = ops {
        DocumentStamp {
            history_head: from,
            ..doc.stamp()
        }
        .validate(restore.stamp)?;
        ((*restore.patch).clone(), Some(restore.to))
    } else if let Some(result) = try_apply_track_local(doc, ops) {
        (result?, None)
    } else {
        let mut staged = Staging::new(doc, ops);
        for op in ops {
            staged.run(op)?;
        }
        // Staging starts at revision zero and routes structural edits through the model.
        hierarchy_changed = staged.doc.revisions().structure != 0;
        if !hierarchy_changed
            && ops.iter().all(|op| {
                matches!(op, EditOp::MoveTrack { .. } | EditOp::ReparentTrack { .. })
                    || unchanged_curve_op(doc, op)
            })
        {
            return Ok(None);
        }
        (staged.finish()?, None)
    };
    let dirty: Vec<_> = patch
        .dirty
        .iter()
        .copied()
        .chain(dirty_hint.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // The revision counters are checked before discarding the active lease. Everything after
    // publication preparation is an infallible swap of already validated state.
    let effects = publication_effects(ops, hierarchy_changed);
    let mut changes = ChangeSet::before_edit(doc, ops, &dirty, effects.structure, effects.timebase);
    doc.publish(effects)?;
    doc.restored_from = restored_from;
    let inverse = patch.exchange(doc);
    changes.after_edit(doc);
    for &id in &dirty {
        if let Some(track) = doc.tracks.get_mut(id) {
            track.revision = doc.publish_rev;
        }
    }
    Ok(Some((
        RestoreEdit {
            stamp: DocumentStamp {
                history_head: restored_from.unwrap_or(doc.history_head),
                ..doc.stamp()
            },
            to: from,
            patch: Arc::new(inverse),
            effects,
        },
        dirty,
        changes,
    )))
}

pub(crate) fn clip_id_at(doc: &TimelineDoc, index: usize) -> Result<ClipId> {
    next_id(&doc.clips, index)
}

pub(crate) fn link_id_at(doc: &TimelineDoc, index: usize) -> Result<LinkGroupId> {
    next_id(&doc.link_groups, index)
}

fn next_id<K: SlotKey, T>(arena: &SlotArena<K, T>, index: usize) -> Result<K> {
    arena
        .peek_next_key_at(index)
        .ok_or(CoreError::ArithmeticOverflow)
}

pub(crate) fn clip_overlaps(
    policy: ClipPlacementPolicy,
    intervals: Vec<(ClipId, TickRange)>,
) -> Result<Vec<(ClipId, ClipId)>> {
    ClipTrack::rebuild(policy, intervals).map(|(_, pairs)| pairs)
}

enum TransitionUpdate {
    Curve(TransitionId, TransitionCurve),
    Pair(TrackId, ClipId, ClipId, TransitionCurve),
    Envelope(TransitionId, TransitionEnvelope),
}

struct Staging<'a> {
    original: &'a TimelineDoc,
    doc: TimelineDoc,
    changes: Changes,
    dirty: BTreeSet<TrackId>,
    clip_indexes: BTreeSet<TrackId>,
    edited_warps: BTreeSet<TrackId>,
    related_clips: BTreeSet<ClipId>,
    related_groups: BTreeSet<LinkGroupId>,
    transition_updates: Vec<TransitionUpdate>,
}

fn overlay_track_mut<'a>(
    doc: &TimelineDoc,
    overlay: &'a mut BTreeMap<TrackId, TrackEntry>,
    track: TrackId,
) -> Result<&'a mut TrackEntry> {
    match overlay.entry(track) {
        Entry::Occupied(entry) => Ok(entry.into_mut()),
        Entry::Vacant(slot) => {
            let entry = doc
                .tracks
                .get(track)
                .ok_or(CoreError::InvalidHandle("track"))?
                .clone();
            Ok(slot.insert(entry))
        }
    }
}

/// Fast `O(dirty)` copy-on-write path for transactions that only mutate track-local keys,
/// curve settings, or track properties without touching clip warp dependents or document arenas.
///
/// Avoids cloning untouched tracks (e.g., dense 100k-key mocap curves) and all secondary arenas.
fn try_apply_track_local(doc: &TimelineDoc, ops: &[EditOp]) -> Option<Result<StatePatch>> {
    for op in ops {
        match op {
            EditOp::InsertCurveKey { track, .. }
            | EditOp::UpdateCurveKey { track, .. }
            | EditOp::UpdateCurveKeys { track, .. }
            | EditOp::RemoveCurveKey { track, .. }
            | EditOp::SetCurveTrackKeys { track, .. }
            | EditOp::ReplaceCurveRange { track, .. }
            | EditOp::SetCurveSettings { track, .. }
            | EditOp::SetCurveDefaultValue { track, .. } => {
                // Warp curves with dependent clips require full crossfade/source-handle checks.
                if doc.warp_dependents.contains_key(track) {
                    return None;
                }
            }
            EditOp::AddCurveModifier { .. }
            | EditOp::UpdateCurveModifier { .. }
            | EditOp::RemoveCurveModifier { .. }
            | EditOp::ReorderCurveModifiers { .. }
            | EditOp::SetCurveModifiers { .. }
            | EditOp::InsertQuatHermiteKey { .. }
            | EditOp::UpdateQuatHermiteKey { .. }
            | EditOp::InsertQuatKey { .. }
            | EditOp::UpdateQuatKey { .. }
            | EditOp::RemoveQuatKey { .. }
            | EditOp::InsertDiscreteKey { .. }
            | EditOp::UpdateDiscreteKey { .. }
            | EditOp::RemoveDiscreteKey { .. }
            | EditOp::SetTrackProperties { .. } => {}
            _ => return None,
        }
    }

    let mut overlay: BTreeMap<TrackId, TrackEntry> = BTreeMap::new();

    let result: Result<()> = (|| {
        for op in ops {
            match op {
                EditOp::InsertCurveKey { track, key } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    curve.insert_key(*key)?;
                }
                EditOp::UpdateCurveKey { track, id, key } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    curve.update_key(*id, *key)?;
                }
                EditOp::UpdateCurveKeys { track, changes } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    update_curve_keys(curve, changes)?;
                }
                EditOp::RemoveCurveKey { track, id } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    curve.remove_key(*id)?;
                }
                EditOp::SetCurveTrackKeys { track, keys } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    set_curve_keys(curve, keys)?;
                }
                EditOp::ReplaceCurveRange {
                    track,
                    min_tick,
                    max_tick,
                    keys,
                } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    curve.replace_range(*min_tick, *max_tick, keys)?;
                }
                EditOp::SetCurveSettings {
                    track,
                    smooth_mode,
                    pre_extrapolation,
                    post_extrapolation,
                    cyclic_handles,
                } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    curve.smooth_mode = *smooth_mode;
                    curve.pre_extrapolation = *pre_extrapolation;
                    curve.post_extrapolation = *post_extrapolation;
                    curve.cyclic_handles = *cyclic_handles;
                }
                EditOp::SetCurveDefaultValue { track, value } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    curve.set_default_value(*value)?;
                }
                EditOp::AddCurveModifier { track, .. }
                | EditOp::UpdateCurveModifier { track, .. }
                | EditOp::RemoveCurveModifier { track, .. }
                | EditOp::ReorderCurveModifiers { track, .. }
                | EditOp::SetCurveModifiers { track, .. } => {
                    let TrackKind::Curve(curve) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    apply_modifier_op(curve, op)?;
                }
                EditOp::InsertQuatHermiteKey {
                    track,
                    tick,
                    quat,
                    interp,
                    in_tangent,
                    out_tangent,
                } => {
                    let TrackKind::Quat(quats) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    quats.write_authored_key(
                        None,
                        *tick,
                        *quat,
                        *interp,
                        *in_tangent,
                        *out_tangent,
                    )?;
                }
                EditOp::UpdateQuatHermiteKey {
                    track,
                    id,
                    tick,
                    quat,
                    interp,
                    in_tangent,
                    out_tangent,
                } => {
                    let TrackKind::Quat(quats) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    quats.write_authored_key(
                        Some(*id),
                        *tick,
                        *quat,
                        *interp,
                        *in_tangent,
                        *out_tangent,
                    )?;
                }
                EditOp::InsertQuatKey {
                    track,
                    tick,
                    quat,
                    interp,
                } => {
                    let TrackKind::Quat(quats) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    quats.insert_key(*tick, *quat, *interp)?;
                }
                EditOp::UpdateQuatKey {
                    track,
                    id,
                    tick,
                    quat,
                    interp,
                } => {
                    let TrackKind::Quat(quats) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    quats.update_key(*id, *tick, *quat, *interp)?;
                }
                EditOp::RemoveQuatKey { track, id } => {
                    let TrackKind::Quat(quats) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    quats.remove_key(*id)?;
                }
                EditOp::InsertDiscreteKey {
                    track,
                    tick,
                    payload,
                } => {
                    let TrackKind::Discrete(keys) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    keys.insert_key(*tick, *payload)?;
                }
                EditOp::UpdateDiscreteKey {
                    track,
                    id,
                    tick,
                    payload,
                } => {
                    let TrackKind::Discrete(keys) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    keys.update_key(*id, *tick, *payload)?;
                }
                EditOp::RemoveDiscreteKey { track, id } => {
                    let TrackKind::Discrete(keys) =
                        &mut overlay_track_mut(doc, &mut overlay, *track)?.kind
                    else {
                        return Err(CoreError::TrackKindMismatch { track: *track });
                    };
                    keys.remove_key(*id)?;
                }
                EditOp::SetTrackProperties { track, properties } => {
                    overlay_track_mut(doc, &mut overlay, *track)?.properties = properties.clone();
                }
                _ => unreachable!("filtered track-local ops"),
            }
        }
        Ok(())
    })();

    Some(result.map(|()| {
        let dirty: BTreeSet<TrackId> = overlay.keys().copied().collect();
        StatePatch::from_track_entries(dirty, overlay.into_iter().collect())
    }))
}

fn apply_modifier_op(curve: &mut CurveTrack, op: &EditOp) -> Result<()> {
    match op {
        EditOp::AddCurveModifier { modifier, .. } => {
            curve.add_modifier(*modifier)?;
        }
        EditOp::UpdateCurveModifier {
            index, modifier, ..
        } => curve.update_modifier(*index, *modifier)?,
        EditOp::RemoveCurveModifier { index, .. } => {
            curve.remove_modifier(*index)?;
        }
        EditOp::ReorderCurveModifiers { order, .. } => curve.reorder_modifiers(order)?,
        EditOp::SetCurveModifiers { modifiers, .. } => curve.set_modifiers(modifiers.clone())?,
        _ => unreachable!("modifier operation"),
    }
    Ok(())
}

impl<'a> Staging<'a> {
    fn new(doc: &'a TimelineDoc, ops: &[EditOp]) -> Self {
        let mut needs_full_track_arena = false;
        let mut needs_markers = false;
        let mut needs_channels = false;
        let mut needs_timebase = false;
        let mut needed_key_tracks = BTreeSet::new();

        for op in ops {
            match op {
                EditOp::AddTrack { .. }
                | EditOp::RemoveTrack { .. }
                | EditOp::ReparentTrack { .. }
                | EditOp::MoveTrack { .. } => {
                    needs_full_track_arena = true;
                    needs_channels = true;
                }
                EditOp::SetTimebase { .. } => {
                    needs_full_track_arena = true;
                    needs_timebase = true;
                }
                EditOp::AddChannelGroup { group } => {
                    needs_channels = true;
                    needed_key_tracks.extend(group.tracks().iter().copied());
                }
                EditOp::RemoveChannelGroup { id } => {
                    needs_channels = true;
                    if let Some(group) = doc.channel_group(*id) {
                        needed_key_tracks.extend(group.tracks().iter().copied());
                    }
                }
                EditOp::AddMarker { .. }
                | EditOp::ReplaceMarker { .. }
                | EditOp::RemoveMarker { .. } => {
                    needs_markers = true;
                }
                EditOp::InsertCurveKey { track, .. }
                | EditOp::UpdateCurveKey { track, .. }
                | EditOp::UpdateCurveKeys { track, .. }
                | EditOp::RemoveCurveKey { track, .. }
                | EditOp::SetCurveTrackKeys { track, .. }
                | EditOp::ReplaceCurveRange { track, .. }
                | EditOp::SetCurveSettings { track, .. }
                | EditOp::SetCurveDefaultValue { track, .. }
                | EditOp::AddCurveModifier { track, .. }
                | EditOp::UpdateCurveModifier { track, .. }
                | EditOp::RemoveCurveModifier { track, .. }
                | EditOp::ReorderCurveModifiers { track, .. }
                | EditOp::SetCurveModifiers { track, .. }
                | EditOp::InsertQuatHermiteKey { track, .. }
                | EditOp::UpdateQuatHermiteKey { track, .. }
                | EditOp::InsertQuatKey { track, .. }
                | EditOp::UpdateQuatKey { track, .. }
                | EditOp::RemoveQuatKey { track, .. }
                | EditOp::InsertDiscreteKey { track, .. }
                | EditOp::UpdateDiscreteKey { track, .. }
                | EditOp::RemoveDiscreteKey { track, .. }
                | EditOp::SetTrackProperties { track, .. } => {
                    needed_key_tracks.insert(*track);
                }
                EditOp::AddClip { clip, .. } | EditOp::ReplaceClip { clip, .. } => {
                    if let ClipTimeWarp::Curve(ScalarCurveRef(warp)) = clip.time_warp {
                        needed_key_tracks.insert(warp);
                    }
                }
                _ => {}
            }
        }

        let tracks = if needs_full_track_arena {
            doc.tracks.clone()
        } else {
            // Elide cloning untouched heavy key tracks (e.g., 100k-key mocap curves) that are
            // neither mutated nor referenced by any clip time warp. Because `changes.track_arena`
            // remains `false`, `StatePatch::from_staged` only extracts `dirty` tracks and discards
            // all untouched placeholders.
            doc.tracks.clone_with(|id, entry| match &entry.kind {
                TrackKind::Curve(_)
                    if !needed_key_tracks.contains(&id)
                        && !doc.warp_dependents.contains_key(&id) =>
                {
                    TrackEntry {
                        kind: TrackKind::Curve(CurveTrack::default()),
                        properties: entry.properties.clone(),
                        revision: entry.revision,
                        parent: entry.parent,
                        children: Vec::new(),
                    }
                }
                TrackKind::Quat(_) if !needed_key_tracks.contains(&id) => TrackEntry {
                    kind: TrackKind::Quat(QuatTrack::default()),
                    properties: entry.properties.clone(),
                    revision: entry.revision,
                    parent: entry.parent,
                    children: Vec::new(),
                },
                TrackKind::Discrete(_) if !needed_key_tracks.contains(&id) => TrackEntry {
                    kind: TrackKind::Discrete(DiscreteTrack::default()),
                    properties: entry.properties.clone(),
                    revision: entry.revision,
                    parent: entry.parent,
                    children: Vec::new(),
                },
                _ => entry.clone(),
            })
        };

        Self {
            original: doc,
            doc: TimelineDoc {
                timebase: if needs_timebase {
                    doc.timebase.clone()
                } else {
                    Timebase::default()
                },
                tracks,
                solo_track_count: doc.solo_track_count,
                layer_order_policy: doc.layer_order_policy,
                layer_stack_direction: doc.layer_stack_direction,
                explicit_layer_order: if needs_full_track_arena {
                    doc.explicit_layer_order.clone()
                } else {
                    Vec::new()
                },
                root_tracks: if needs_full_track_arena {
                    doc.root_tracks.clone()
                } else {
                    Vec::new()
                },
                clips: doc.clips.clone(),
                clip_owners: doc.clip_owners.clone(),
                transitions: doc.transitions.clone(),
                marker_owners: if needs_markers {
                    doc.marker_owners.clone()
                } else {
                    Vec::new()
                },
                markers: if needs_markers {
                    doc.markers.clone()
                } else {
                    SlotArena::new()
                },
                link_groups: doc.link_groups.clone(),
                channel_groups: if needs_channels {
                    doc.channel_groups.clone()
                } else {
                    SlotArena::new()
                },
                warp_dependents: doc.warp_dependents.clone(),
                transitions_by_pair: doc.transitions_by_pair.clone(),
                vacancies: doc.vacancies.clone(),
                ..TimelineDoc::new(doc.doc_id)
            },
            changes: Changes::default(),
            dirty: BTreeSet::new(),
            clip_indexes: BTreeSet::new(),
            edited_warps: BTreeSet::new(),
            related_clips: BTreeSet::new(),
            related_groups: BTreeSet::new(),
            transition_updates: Vec::new(),
        }
    }

    fn run(&mut self, op: &EditOp) -> Result<()> {
        match op {
            EditOp::InsertCurveKey { track, key } => {
                self.curve(*track)?.insert_key(*key)?;
            }
            EditOp::UpdateCurveKey { track, id, key } => {
                self.curve(*track)?.update_key(*id, *key)?;
            }
            EditOp::RemoveCurveKey { track, id } => {
                self.curve(*track)?.remove_key(*id)?;
            }
            EditOp::UpdateCurveKeys { track, changes } => {
                update_curve_keys(self.curve(*track)?, changes)?;
            }
            EditOp::SetCurveTrackKeys { track, keys } => set_curve_keys(self.curve(*track)?, keys)?,
            EditOp::ReplaceCurveRange {
                track,
                min_tick,
                max_tick,
                keys,
            } => {
                self.curve(*track)?
                    .replace_range(*min_tick, *max_tick, keys)?;
            }
            EditOp::SetCurveSettings {
                track,
                smooth_mode,
                pre_extrapolation,
                post_extrapolation,
                cyclic_handles,
            } => {
                let curve = self.curve(*track)?;
                curve.smooth_mode = *smooth_mode;
                curve.pre_extrapolation = *pre_extrapolation;
                curve.post_extrapolation = *post_extrapolation;
                curve.cyclic_handles = *cyclic_handles;
            }
            EditOp::SetCurveDefaultValue { track, value } => {
                self.curve(*track)?.set_default_value(*value)?;
            }
            EditOp::AddCurveModifier { track, .. }
            | EditOp::UpdateCurveModifier { track, .. }
            | EditOp::RemoveCurveModifier { track, .. }
            | EditOp::ReorderCurveModifiers { track, .. }
            | EditOp::SetCurveModifiers { track, .. } => {
                // Modifier-only edits do not change a clip's raw scalar warp.
                let TrackKind::Curve(curve) = self.track_kind(*track)? else {
                    return Err(CoreError::TrackKindMismatch { track: *track });
                };
                apply_modifier_op(curve, op)?;
            }
            EditOp::InsertQuatHermiteKey {
                track,
                tick,
                quat,
                interp,
                in_tangent,
                out_tangent,
            } => {
                self.quat(*track)?.write_authored_key(
                    None,
                    *tick,
                    *quat,
                    *interp,
                    *in_tangent,
                    *out_tangent,
                )?;
            }
            EditOp::UpdateQuatHermiteKey {
                track,
                id,
                tick,
                quat,
                interp,
                in_tangent,
                out_tangent,
            } => {
                self.quat(*track)?.write_authored_key(
                    Some(*id),
                    *tick,
                    *quat,
                    *interp,
                    *in_tangent,
                    *out_tangent,
                )?;
            }
            EditOp::InsertQuatKey {
                track,
                tick,
                quat,
                interp,
            } => {
                self.quat(*track)?.insert_key(*tick, *quat, *interp)?;
            }
            EditOp::UpdateQuatKey {
                track,
                id,
                tick,
                quat,
                interp,
            } => {
                self.quat(*track)?.update_key(*id, *tick, *quat, *interp)?;
            }
            EditOp::RemoveQuatKey { track, id } => {
                self.quat(*track)?.remove_key(*id)?;
            }
            EditOp::InsertDiscreteKey {
                track,
                tick,
                payload,
            } => {
                self.discrete(*track)?.insert_key(*tick, *payload)?;
            }
            EditOp::UpdateDiscreteKey {
                track,
                id,
                tick,
                payload,
            } => {
                self.discrete(*track)?.update_key(*id, *tick, *payload)?;
            }
            EditOp::RemoveDiscreteKey { track, id } => {
                self.discrete(*track)?.remove_key(*id)?;
            }
            EditOp::AddMarker { track, marker } => {
                self.doc.add_marker(*track, marker.clone())?;
                self.mark_markers(*track);
            }
            EditOp::ReplaceMarker { track, id, marker } => {
                self.doc.replace_marker(*track, *id, marker.clone())?;
                self.mark_markers(*track);
            }
            EditOp::RemoveMarker { track, id } => {
                self.doc.remove_marker(*track, *id)?;
                self.mark_markers(*track);
            }
            EditOp::AddClip { track, clip } => self.add_clip(*track, clip.clone())?,
            EditOp::ReplaceClip { track, id, clip } => {
                self.replace_clip(*track, *id, clip.clone())?;
            }
            EditOp::RemoveClip { track, id } => self.remove_clip(*track, *id)?,
            EditOp::SetClipPolicy { track, policy } => {
                self.clip_track_mut(*track)?.policy = *policy;
                self.clip_indexes.insert(*track);
                self.dirty.insert(*track);
            }
            EditOp::SetClipFades { clip, fades } => {
                fades.validate()?;
                let track = self
                    .doc
                    .clip_owner(*clip)
                    .ok_or(CoreError::InvalidHandle("clip"))?;
                self.doc
                    .clips
                    .get_mut(*clip)
                    .ok_or(CoreError::InvalidHandle("clip"))?
                    .fades = *fades;
                self.changes.clips = true;
                self.dirty.insert(track);
            }
            EditOp::SetTransitionEnvelope {
                transition,
                envelope,
            } => self
                .transition_updates
                .push(TransitionUpdate::Envelope(*transition, *envelope)),
            EditOp::SetTransitionCurve { id, curve } => self
                .transition_updates
                .push(TransitionUpdate::Curve(*id, *curve)),
            EditOp::SetCrossfadeCurve {
                track,
                left,
                right,
                curve,
            } => self
                .transition_updates
                .push(TransitionUpdate::Pair(*track, *left, *right, *curve)),
            EditOp::AddLinkGroup { clips } => {
                self.doc.add_link_group(clips)?;
                self.mark_links(clips.iter().copied());
            }
            EditOp::ReplaceLinkGroup { id, clips } => self.replace_link(*id, clips)?,
            EditOp::RemoveLinkGroup { id } => {
                let group = self.doc.remove_link_group(*id)?;
                self.mark_links(group.clips);
            }
            EditOp::AddTrack { parent, kind } => {
                let track = self.doc.add_track(*parent, kind.clone())?;
                self.mark_hierarchy(track, *parent, true);
            }
            EditOp::RemoveTrack { track } => {
                if self.clip_indexes.remove(track) {
                    self.rebuild_clip_index(*track)?;
                }
                let removed = self.doc.remove_track(*track)?;
                self.mark_hierarchy(*track, removed.parent(), true);
            }
            EditOp::ReparentTrack { track, parent } => {
                let old = self.doc.require_track(*track)?.parent();
                if old == *parent {
                    return Ok(());
                }
                self.doc.reparent_track(*track, *parent)?;
                self.mark_hierarchy(*track, old, false);
                self.mark_hierarchy(*track, *parent, false);
            }
            EditOp::MoveTrack {
                track,
                parent,
                insert_before,
            } => {
                let old = self.doc.require_track(*track)?.parent();
                let before = self.doc.history_head();
                self.doc.move_track(*track, *parent, *insert_before)?;
                if before == self.doc.history_head() {
                    return Ok(());
                }
                self.mark_hierarchy(*track, old, false);
                self.mark_hierarchy(*track, *parent, false);
            }
            EditOp::SetTrackProperties { track, properties } => {
                self.doc.set_track_properties(*track, properties.clone())?;
                self.dirty.insert(*track);
            }
            EditOp::SetTimebase { timebase } => {
                self.doc.set_timebase(timebase.clone())?;
                self.changes.timebase = true;
                self.dirty.extend(self.doc.tracks().map(|(id, _)| id));
            }
            EditOp::AddChannelGroup { group } => {
                self.doc.add_channel_group(*group)?;
                self.changes.channels = true;
                self.dirty.extend(group.tracks());
            }
            EditOp::RemoveChannelGroup { id } => {
                let group = self.doc.remove_channel_group(*id)?;
                self.changes.channels = true;
                self.dirty.extend(group.tracks());
            }
            EditOp::Restore(_) => {
                return Err(CoreError::EditRejected("restore must be a standalone edit"));
            }
        }
        Ok(())
    }

    fn track_kind(&mut self, track: TrackId) -> Result<&mut TrackKind> {
        self.dirty.insert(track);
        let entry = self
            .doc
            .tracks
            .get_mut(track)
            .ok_or(CoreError::InvalidHandle("track"))?;
        Ok(&mut entry.kind)
    }

    fn curve(&mut self, track: TrackId) -> Result<&mut CurveTrack> {
        self.edited_warps.insert(track);
        match self.track_kind(track)? {
            TrackKind::Curve(curve) => Ok(curve),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }

    fn quat(&mut self, track: TrackId) -> Result<&mut QuatTrack> {
        match self.track_kind(track)? {
            TrackKind::Quat(quat) => Ok(quat),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }

    fn discrete(&mut self, track: TrackId) -> Result<&mut DiscreteTrack> {
        match self.track_kind(track)? {
            TrackKind::Discrete(keys) => Ok(keys),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }

    fn clip_track_mut(&mut self, track: TrackId) -> Result<&mut ClipTrack> {
        match self.track_kind(track)? {
            TrackKind::Clip(track) => Ok(track),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }

    fn add_clip(&mut self, track: TrackId, mut clip: Clip) -> Result<()> {
        self.doc.clip_track(track)?;
        self.validate_clip(&clip)?;
        clip.id = self.doc.vacancies.clips.next(&self.doc.clips)?;
        let id = clip.id;
        self.update_clip_refs(None, Some(&clip));
        self.doc.vacancies.clips.insert(&mut self.doc.clips, clip);
        self.doc
            .clip_owners
            .resize(self.doc.clips.slot_count(), None);
        self.doc.clip_owners[id.index() as usize] = Some(track);
        self.clip_track_mut(track)?.clips.push(id);
        self.clip_indexes.insert(track);
        Ok(())
    }

    fn replace_clip(&mut self, track: TrackId, id: ClipId, mut clip: Clip) -> Result<()> {
        let old = self.doc.clip_on_track(track, id)?.clone();
        self.validate_clip(&clip)?;
        clip.id = id;
        self.update_clip_refs(Some(&old), Some(&clip));
        *self.doc.clips.get_mut(id).expect("validated clip") = clip;
        self.clip_indexes.insert(track);
        Ok(())
    }

    fn remove_clip(&mut self, track: TrackId, id: ClipId) -> Result<()> {
        self.doc.clip_on_track(track, id)?;
        let clip = self
            .doc
            .vacancies
            .clips
            .remove(&mut self.doc.clips, id)
            .expect("validated clip");
        self.update_clip_refs(Some(&clip), None);
        self.doc.clip_owners[id.index() as usize] = None;
        self.clip_track_mut(track)?.clips.retain(|&clip| clip != id);
        self.clip_indexes.insert(track);
        Ok(())
    }

    fn validate_clip(&self, clip: &Clip) -> Result<()> {
        clip.validate_placement()?;
        self.doc.validate_link(clip.link_group)?;
        self.doc.resolve_warp(clip.time_warp)?;
        if matches!(clip.time_warp, ClipTimeWarp::Linear(speed) if !speed.is_finite()) {
            return Err(CoreError::NonFiniteOrOutOfDomain("clip speed"));
        }
        if clip.available_range.is_some_and(TickRange::is_empty) {
            return Err(CoreError::EditRejected("empty available media range"));
        }
        Ok(())
    }

    fn update_clip_refs(&mut self, old: Option<&Clip>, new: Option<&Clip>) {
        self.changes.clips = true;
        let from = old.and_then(|clip| clip.link_group);
        let to = new.and_then(|clip| clip.link_group);
        if from != to {
            self.changes.links = true;
            for group in from.into_iter().chain(to) {
                if self.related_groups.insert(group) {
                    self.related_clips
                        .extend(self.doc.link_group(group).expect("validated group").clips());
                }
            }
        }
        self.doc.update_clip_refs(old, new);
    }

    fn replace_link(&mut self, id: LinkGroupId, members: &[ClipId]) -> Result<()> {
        self.doc.validate_link(Some(id))?;
        let mut clips = members.to_vec();
        clips.sort_unstable();
        if clips.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(CoreError::EditRejected("duplicate clip in link group"));
        }
        for &clip in &clips {
            if self
                .doc
                .require_clip(clip)?
                .link_group
                .is_some_and(|group| group != id)
            {
                return Err(CoreError::EditRejected(
                    "clip already belongs to a link group",
                ));
            }
        }
        let group = self
            .doc
            .link_groups
            .get_mut(id)
            .expect("validated link group");
        let old = core::mem::replace(&mut group.clips, clips);
        for &clip in &old {
            self.doc
                .clips
                .get_mut(clip)
                .expect("live linked clip")
                .link_group = None;
        }
        for &clip in members {
            self.doc
                .clips
                .get_mut(clip)
                .expect("validated member")
                .link_group = Some(id);
        }
        self.mark_links(old.into_iter().chain(members.iter().copied()));
        Ok(())
    }

    fn mark_links(&mut self, clips: impl IntoIterator<Item = ClipId>) {
        self.changes.clips = true;
        self.changes.links = true;
        self.related_clips.extend(clips);
    }

    fn mark_markers(&mut self, track: TrackId) {
        self.changes.markers = true;
        self.dirty.insert(track);
    }

    fn mark_hierarchy(&mut self, track: TrackId, parent: Option<TrackId>, arena: bool) {
        self.changes.track_arena |= arena;
        self.changes.roots |= parent.is_none();
        self.dirty.insert(track);
        self.dirty.extend(parent);
    }

    fn rebuild_clip_index(&mut self, track: TrackId) -> Result<()> {
        let policy = self.doc.clip_track(track)?.policy;
        let mut plan = self
            .doc
            .plan_clip_index(self.original, track, policy, None, None)?;
        let mut reversed = BTreeSet::new();
        plan.added.retain(|&(left, right)| {
            let pair = (track, right, left);
            if let Some(id) = self.doc.transitions_by_pair.remove(&pair) {
                let edge = self
                    .doc
                    .transitions
                    .get_mut(id)
                    .expect("indexed transition");
                edge.left_clip = left;
                edge.right_clip = right;
                self.doc
                    .transitions_by_pair
                    .insert((track, left, right), id);
                reversed.insert(pair);
                false
            } else {
                true
            }
        });
        plan.removed.retain(|(pair, _)| !reversed.contains(pair));
        self.doc.publish_clip_index(track, plan);
        self.changes.transitions = true;
        self.dirty.insert(track);
        Ok(())
    }

    fn finish(mut self) -> Result<StatePatch> {
        let indexes = core::mem::take(&mut self.clip_indexes);
        let mut media_tracks = indexes.clone();
        for track in indexes {
            self.rebuild_clip_index(track)?;
        }
        let dependents: BTreeSet<_> = self
            .edited_warps
            .iter()
            .flat_map(|&id| self.doc.warp_dependents(id))
            .collect();
        if !dependents.is_empty() || !self.related_clips.is_empty() {
            for (id, entry) in self.doc.tracks() {
                if let TrackKind::Clip(track) = entry.kind() {
                    if track.clips().iter().any(|clip| dependents.contains(clip)) {
                        media_tracks.insert(id);
                    }
                    if track
                        .clips()
                        .iter()
                        .any(|clip| self.related_clips.contains(clip))
                    {
                        self.dirty.insert(id);
                    }
                }
            }
        }
        for track in media_tracks {
            validate_media(&self.doc, track)?;
            self.dirty.insert(track);
        }
        for update in self.transition_updates {
            let id = match update {
                TransitionUpdate::Curve(id, curve) => {
                    self.doc.set_transition_curve(id, curve)?;
                    id
                }
                TransitionUpdate::Pair(track, left, right, curve) => {
                    let id = self
                        .doc
                        .crossfade(track, left, right)
                        .ok_or(CoreError::InvalidHandle("transition"))?
                        .id;
                    self.doc.set_transition_curve(id, curve)?;
                    id
                }
                TransitionUpdate::Envelope(id, envelope) => {
                    self.doc.set_transition_envelope(id, envelope)?;
                    id
                }
            };
            self.dirty
                .insert(self.doc.transition(id).expect("validated transition").track);
            self.changes.transitions = true;
        }
        Ok(StatePatch::from_staged(self.doc, self.changes, self.dirty))
    }
}

fn update_curve_keys(curve: &mut CurveTrack, changes: &[(KeyId, CurveKey)]) -> Result<()> {
    let mut ordered: Vec<_> = curve
        .dense_to_key()
        .iter()
        .enumerate()
        .map(|(index, &id)| (id, curve.key_at(index)))
        .collect();
    let mut seen = BTreeSet::new();
    for &(id, key) in changes {
        if !seen.insert(id) {
            return Err(CoreError::EditRejected("duplicate key in batch"));
        }
        ordered[curve.keys.require(id)?].1 = key;
    }
    ordered.sort_unstable_by_key(|(_, key)| key.tick);
    curve.replace_keys_in_order(&ordered)
}

fn set_curve_keys(curve: &mut CurveTrack, keys: &[(KeyId, CurveKey)]) -> Result<()> {
    if keys.len() == curve.times().len() {
        return curve.replace_keys_in_order(keys);
    }
    let index = &mut curve.keys;
    let mut retained = alloc::vec![false; index.dense_to_key.len()];
    for &(id, _) in keys {
        if core::mem::replace(&mut retained[index.require(id)?], true) {
            return Err(CoreError::EditRejected("duplicate key in batch"));
        }
    }
    let mut keep = retained.into_iter();
    index.dense_to_key.retain(|&id| {
        let keep = keep.next().expect("one decision per original key");
        if !keep {
            index.vacancies.remove(&mut index.key_slots, id);
        }
        keep
    });
    index.remap_from(0);
    curve.times.truncate(keys.len());
    curve.values.truncate(keys.len());
    curve.tangents.truncate(keys.len());
    curve.replace_keys_in_order(keys)
}

fn validate_media(doc: &TimelineDoc, track: TrackId) -> Result<()> {
    for &id in doc.clip_track(track)?.clips() {
        let clip = doc.require_clip(id)?;
        doc.validate_clip_source_bounds(clip)?;
    }
    let first = ClipId::from_raw(0, 0);
    for (&(owner, left_id, right_id), _) in doc.transitions_by_pair.range((track, first, first)..) {
        if owner != track {
            break;
        }
        let left = doc.require_clip(left_id)?;
        let right = doc.require_clip(right_id)?;
        doc.validate_crossfade_pair(left, right, None)?;
    }
    Ok(())
}
