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
    Clip, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, DiscreteTrack, QuatTrack, TrackEntry,
    TrackKind, TransitionCurve,
};
use crate::time::{TickRange, Timebase};
use crate::transaction::{ChangeSet, EditOp};

use super::{Effects, TimelineDoc};

#[path = "restore.rs"]
mod restore;
use crate::transaction::same_key;
use alloc::boxed::Box;
use restore::{Changes, QuatPoint, RestoreBatch, Settings, StatePatch};

/// An opaque, exact restore of the canonical storage changed by an edit.
/// Its source state may have been reached by undoing later edits at fresh publication heads.
#[derive(Clone, Debug)]
pub struct RestoreEdit {
    stamp: DocumentStamp,
    to: HistoryHeadId,
    patch: Arc<Vec<RestoreBatch>>,
    changes: ChangeSet,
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
            | EditOp::RemoveChannelGroup { .. }
            | EditOp::SetKeyTypes { .. }
            | EditOp::SetDiscreteKind { .. }
            | EditOp::UpsertPayloadMeta { .. }
            | EditOp::RemovePayloadMeta { .. } => effects.data = true,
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
                    .all(|(&(id, key), &current)| {
                        id == current && curve.key(id).is_some_and(|old| same_key(old, key))
                    })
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

#[derive(Debug)]
pub(crate) struct StagedEdit {
    patch: Arc<Vec<RestoreBatch>>,
    changes: ChangeSet,
    effects: Effects,
    to: Option<HistoryHeadId>,
}

fn validate_restore(doc: &TimelineDoc, restore: &RestoreEdit) -> Result<()> {
    DocumentStamp {
        history_head: doc.restored_from.unwrap_or(doc.history_head),
        ..doc.stamp()
    }
    .validate(restore.stamp)
}

fn preflight(doc: &TimelineDoc) -> Result<()> {
    if [doc.history_head.0, doc.publish_rev, doc.preview_seq].contains(&u64::MAX) {
        return Err(CoreError::ArithmeticOverflow);
    }
    Ok(())
}

pub(crate) fn prepare(
    doc: &TimelineDoc,
    ops: &[EditOp],
    dirty_hint: &[TrackId],
) -> Result<Option<StagedEdit>> {
    if ops.iter().all(|op| unchanged_curve_op(doc, op)) {
        return Ok(None);
    }
    if let [EditOp::Restore(restore)] = ops {
        validate_restore(doc, restore)?;
        preflight(doc)?;
        return Ok(Some(StagedEdit::from_restore(restore.clone())));
    }
    let mut dirty = BTreeSet::new();
    let mut hierarchy = false;
    let mut patch = Vec::new();
    if !stage_sparse(doc, ops, &mut patch, &mut dirty, &mut hierarchy)? {
        dirty.clear();
        patch.clear();
        if let Some(result) = try_apply_track_local(doc, ops) {
            let (state, tracks) = result?;
            dirty = tracks;
            if !dirty.is_empty() {
                patch.push(RestoreBatch::Snapshot(Box::new(state)));
            }
        } else {
            let Some((state, tracks)) = stage_full(doc, ops, &mut hierarchy)? else {
                return Ok(None);
            };
            dirty = tracks;
            patch.push(RestoreBatch::Snapshot(Box::new(state)));
        }
    }
    if patch.is_empty() {
        return Ok(None);
    }
    preflight(doc)?;
    dirty.extend(dirty_hint);
    let dirty: Vec<_> = dirty.into_iter().collect();
    let effects = publication_effects(ops, hierarchy);
    let changes = ChangeSet::before_edit(doc, ops, &dirty, effects.structure, effects.timebase);
    Ok(Some(StagedEdit {
        patch: Arc::new(patch),
        changes,
        effects,
        to: None,
    }))
}

#[inline(never)]
fn stage_full(
    doc: &TimelineDoc,
    ops: &[EditOp],
    hierarchy: &mut bool,
) -> Result<Option<(StatePatch, BTreeSet<TrackId>)>> {
    let mut staged = Staging::new(doc, ops);
    for op in ops {
        staged.run(op)?;
    }
    *hierarchy = staged.doc.revisions().structure != 0;
    if !*hierarchy
        && ops.iter().all(|op| {
            matches!(op, EditOp::MoveTrack { .. } | EditOp::ReparentTrack { .. })
                || unchanged_curve_op(doc, op)
        })
    {
        return Ok(None);
    }
    staged.finish()
}

impl StagedEdit {
    fn from_restore(restore: RestoreEdit) -> Self {
        Self {
            patch: restore.patch,
            changes: restore.changes,
            effects: restore.effects,
            to: Some(restore.to),
        }
    }

    pub(crate) fn publish(
        self,
        doc: &mut TimelineDoc,
        mirror: bool,
    ) -> Result<(RestoreEdit, ChangeSet)> {
        let from = doc.restored_from.unwrap_or(doc.history_head);
        let mut changes = self.changes;
        let mut patch = Arc::try_unwrap(self.patch).unwrap_or_else(|shared| (*shared).clone());
        preflight(doc)?;
        if mirror {
            doc.preview.mark_publishing(doc.publish_rev + 1);
        }
        doc.publish(self.effects)?;
        doc.restored_from = self.to;
        for record in &mut patch {
            record.exchange(doc);
        }
        patch.reverse();
        if self.to.is_none() {
            changes.after_edit(doc);
        }
        for change in &changes.tracks {
            if let Some(track) = doc.tracks.get_mut(change.track) {
                track.revision = doc.publish_rev;
            }
        }
        let inverse = RestoreEdit {
            stamp: DocumentStamp {
                history_head: self.to.unwrap_or(doc.history_head),
                ..doc.stamp()
            },
            to: from,
            patch: Arc::new(patch),
            effects: self.effects,
            changes: changes.reversed(),
        };
        Ok((inverse, changes))
    }
}

impl RestoreEdit {
    // Moving another sibling can change the recorded index of the first.
    pub(crate) fn compatible_rows(&self, newer: &Self) -> bool {
        match (self.changes.rows.as_slice(), newer.changes.rows.as_slice()) {
            ([], _) | (_, []) => true,
            ([a], [b]) => {
                a.track == b.track && a.old_parent == b.new_parent && a.old_index == b.new_index
            }
            _ => false,
        }
    }
    /// The patch exchanges values with the live document. Keeping the earliest
    /// inverse therefore captures the final authored bits on the first undo.
    pub(crate) fn coalesce(&mut self, newer: Self) {
        self.stamp = newer.stamp;
        self.effects.structure |= newer.effects.structure;
        self.effects.data |= newer.effects.data;
        self.effects.timebase |= newer.effects.timebase;
        self.changes.prepend(newer.changes);
        let patch = Arc::make_mut(&mut self.patch);
        for batch in Arc::unwrap_or_clone(newer.patch).into_iter().rev() {
            RestoreBatch::prepend(patch, batch);
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        use restore::HeapFootprint;
        size_of::<Vec<RestoreBatch>>()
            + 2 * size_of::<usize>()
            + self.patch.heap_bytes()
            + self
                .patch
                .iter()
                .map(HeapFootprint::heap_bytes)
                .sum::<usize>()
            + self.changes.tracks.heap_bytes()
            + self.changes.rows.heap_bytes()
            + self.changes.selection.replaced_keys.heap_bytes()
            + self.changes.selection.initiating_view.heap_bytes()
    }
    pub(crate) fn check(&self, doc: &TimelineDoc) -> Result<()> {
        validate_restore(doc, self)?;
        preflight(doc)
    }

    // History checks every fallible condition before detaching its sole Arc.
    pub(crate) fn replay(self, doc: &mut TimelineDoc) -> (Self, ChangeSet) {
        StagedEdit::from_restore(self)
            .publish(doc, false)
            .expect("preflighted restore")
    }
}

#[cfg(feature = "nle")]
pub(crate) fn clip_id_at(doc: &TimelineDoc, index: usize) -> Result<ClipId> {
    next_id(&doc.clips, index)
}

#[cfg(feature = "nle")]
pub(crate) fn link_id_at(doc: &TimelineDoc, index: usize) -> Result<LinkGroupId> {
    next_id(&doc.link_groups, index)
}

#[cfg(feature = "nle")]
fn next_id<K: SlotKey, T>(arena: &SlotArena<K, T>, index: usize) -> Result<K> {
    arena
        .peek_next_key_at(index)
        .ok_or(CoreError::ArithmeticOverflow)
}

#[cfg(feature = "nle")]
pub(crate) fn clip_overlaps(
    policy: crate::model::ClipPlacementPolicy,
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
    owned: BTreeSet<TrackId>,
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

// Only raw curve edits affect warp dependents. Modifier-only writes stay track-local.
#[derive(Clone, Copy)]
enum Domain {
    Curve(TrackId),
    Modifiers(TrackId),
    Quat(TrackId),
    Discrete(TrackId),
    KeyMetadata(TrackId),
    Properties(TrackId),
    ClipMarker,
    Hierarchy,
}

impl Domain {
    fn of(op: &EditOp) -> Self {
        match op {
            EditOp::InsertCurveKey { track, .. }
            | EditOp::UpdateCurveKey { track, .. }
            | EditOp::UpdateCurveKeys { track, .. }
            | EditOp::RemoveCurveKey { track, .. }
            | EditOp::SetCurveTrackKeys { track, .. }
            | EditOp::ReplaceCurveRange { track, .. }
            | EditOp::SetCurveSettings { track, .. }
            | EditOp::SetCurveDefaultValue { track, .. } => Self::Curve(*track),
            EditOp::AddCurveModifier { track, .. }
            | EditOp::UpdateCurveModifier { track, .. }
            | EditOp::RemoveCurveModifier { track, .. }
            | EditOp::ReorderCurveModifiers { track, .. }
            | EditOp::SetCurveModifiers { track, .. } => Self::Modifiers(*track),
            EditOp::InsertQuatHermiteKey { track, .. }
            | EditOp::UpdateQuatHermiteKey { track, .. }
            | EditOp::InsertQuatKey { track, .. }
            | EditOp::UpdateQuatKey { track, .. }
            | EditOp::RemoveQuatKey { track, .. } => Self::Quat(*track),
            EditOp::InsertDiscreteKey { track, .. }
            | EditOp::UpdateDiscreteKey { track, .. }
            | EditOp::RemoveDiscreteKey { track, .. }
            | EditOp::SetDiscreteKind { track, .. } => Self::Discrete(*track),
            EditOp::SetKeyTypes { track, .. } => Self::KeyMetadata(*track),
            EditOp::SetTrackProperties { track, .. } => Self::Properties(*track),
            EditOp::AddMarker { .. }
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
            | EditOp::RemoveLinkGroup { .. } => Self::ClipMarker,
            EditOp::AddTrack { .. }
            | EditOp::RemoveTrack { .. }
            | EditOp::ReparentTrack { .. }
            | EditOp::MoveTrack { .. }
            | EditOp::SetTimebase { .. }
            | EditOp::AddChannelGroup { .. }
            | EditOp::RemoveChannelGroup { .. }
            | EditOp::UpsertPayloadMeta { .. }
            | EditOp::RemovePayloadMeta { .. }
            | EditOp::Restore(_) => Self::Hierarchy,
        }
    }

    fn local_track(self) -> Option<TrackId> {
        match self {
            Self::Curve(t)
            | Self::Modifiers(t)
            | Self::Quat(t)
            | Self::Discrete(t)
            | Self::KeyMetadata(t)
            | Self::Properties(t) => Some(t),
            Self::ClipMarker | Self::Hierarchy => None,
        }
    }
}

/// Fast `O(dirty)` copy-on-write path for transactions that only mutate track-local keys,
/// curve settings, or track properties without touching clip warp dependents or document arenas.
///
/// Avoids cloning untouched tracks (e.g., dense 100k-key mocap curves) and all secondary arenas.
#[inline(never)]
fn try_apply_track_local(
    doc: &TimelineDoc,
    ops: &[EditOp],
) -> Option<Result<(StatePatch, BTreeSet<TrackId>)>> {
    // Decide eligibility before validating any write. A later structural edit can
    // require final-layout validation even when the first operation is local.
    for op in ops {
        let domain = Domain::of(op);
        let track = domain.local_track()?;
        if matches!(domain, Domain::Curve(_)) && doc.warp_dependents.contains_key(&track) {
            return None;
        }
    }
    let mut overlay = BTreeMap::new();
    let result = ops.iter().try_for_each(|op| {
        let domain = Domain::of(op);
        let track = domain
            .local_track()
            .expect("preflighted track-local operation");
        let entry = overlay_track_mut(doc, &mut overlay, track)?;
        if let EditOp::SetTrackProperties { properties, .. } = op {
            entry.properties = properties.clone();
            Ok(())
        } else {
            run_key_op(domain, track, &mut entry.kind, op)
        }
    });
    Some(result.map(|()| {
        overlay.retain(|id, entry| !same_track(doc.track(*id).expect("live track"), entry));
        let dirty: BTreeSet<TrackId> = overlay.keys().copied().collect();
        (
            StatePatch::from_track_entries(overlay.into_iter().collect()),
            dirty,
        )
    }))
}

fn run_key_op(domain: Domain, track: TrackId, kind: &mut TrackKind, op: &EditOp) -> Result<()> {
    match (domain, kind) {
        (Domain::Curve(_), TrackKind::Curve(curve)) => run_curve_op(curve, op),
        (Domain::Modifiers(_), TrackKind::Curve(curve)) => apply_modifier_op(curve, op),
        (Domain::Quat(_), TrackKind::Quat(quat)) => run_quat_op(quat, op),
        (Domain::Discrete(_), TrackKind::Discrete(keys)) => run_discrete_op(keys, op),
        (Domain::KeyMetadata(_), kind) => run_key_metadata_op(track, kind, op),
        _ => Err(CoreError::TrackKindMismatch { track }),
    }
}

fn run_key_metadata_op(track: TrackId, kind: &mut TrackKind, op: &EditOp) -> Result<()> {
    let EditOp::SetKeyTypes { entries, .. } = op else {
        unreachable!("classified key metadata operation");
    };
    let mut seen = BTreeSet::new();
    for &(id, _) in entries {
        if !seen.insert(id) {
            return Err(CoreError::EditRejected("duplicate key in SetKeyTypes"));
        }
    }
    match kind {
        TrackKind::Curve(c) => {
            for &(id, kt) in entries {
                c.set_key_type(id, kt)?;
            }
        }
        TrackKind::Quat(q) => {
            for &(id, kt) in entries {
                q.set_key_type(id, kt)?;
            }
        }
        TrackKind::Discrete(d) => {
            for &(id, kt) in entries {
                d.set_key_type(id, kt)?;
            }
        }
        _ => return Err(CoreError::TrackKindMismatch { track }),
    }
    Ok(())
}

#[inline(never)]
fn run_curve_op(curve: &mut CurveTrack, op: &EditOp) -> Result<()> {
    match op {
        EditOp::InsertCurveKey { key, .. } => {
            curve.insert_key(*key)?;
        }
        EditOp::UpdateCurveKey { id, key, .. } => {
            curve.update_key(*id, *key)?;
        }
        EditOp::RemoveCurveKey { id, .. } => {
            curve.remove_key(*id)?;
        }
        EditOp::UpdateCurveKeys { changes, .. } => {
            update_curve_keys(curve, changes)?;
        }
        EditOp::SetCurveTrackKeys { keys, .. } => set_curve_keys(curve, keys)?,
        EditOp::ReplaceCurveRange {
            min_tick,
            max_tick,
            keys,
            ..
        } => {
            curve.replace_range(*min_tick, *max_tick, keys)?;
        }
        EditOp::SetCurveSettings {
            smooth_mode,
            pre_extrapolation,
            post_extrapolation,
            cyclic_handles,
            ..
        } => {
            curve.smooth_mode = *smooth_mode;
            curve.pre_extrapolation = *pre_extrapolation;
            curve.post_extrapolation = *post_extrapolation;
            curve.cyclic_handles = *cyclic_handles;
        }
        EditOp::SetCurveDefaultValue { value, .. } => {
            curve.set_default_value(*value)?;
        }
        _ => unreachable!("classified key operation"),
    }
    Ok(())
}

#[inline(never)]
fn run_quat_op(keys: &mut QuatTrack, op: &EditOp) -> Result<()> {
    match op {
        EditOp::InsertQuatHermiteKey {
            tick,
            quat,
            interp,
            in_tangent,
            out_tangent,
            ..
        } => {
            keys.write_authored_key(None, *tick, *quat, *interp, *in_tangent, *out_tangent)?;
        }
        EditOp::UpdateQuatHermiteKey {
            id,
            tick,
            quat,
            interp,
            in_tangent,
            out_tangent,
            ..
        } => {
            keys.write_authored_key(Some(*id), *tick, *quat, *interp, *in_tangent, *out_tangent)?;
        }
        EditOp::InsertQuatKey {
            tick, quat, interp, ..
        } => {
            keys.insert_key(*tick, *quat, *interp)?;
        }
        EditOp::UpdateQuatKey {
            id,
            tick,
            quat,
            interp,
            ..
        } => {
            keys.update_key(*id, *tick, *quat, *interp)?;
        }
        EditOp::RemoveQuatKey { id, .. } => {
            keys.remove_key(*id)?;
        }
        _ => unreachable!("classified key operation"),
    }
    Ok(())
}

#[inline(never)]
fn run_discrete_op(discrete: &mut DiscreteTrack, op: &EditOp) -> Result<()> {
    match op {
        EditOp::InsertDiscreteKey { tick, payload, .. } => {
            discrete.insert_key(*tick, *payload)?;
        }
        EditOp::UpdateDiscreteKey {
            id, tick, payload, ..
        } => {
            discrete.update_key(*id, *tick, *payload)?;
        }
        EditOp::RemoveDiscreteKey { id, .. } => {
            discrete.remove_key(*id)?;
        }
        EditOp::SetDiscreteKind { kind, .. } => {
            discrete.set_kind(*kind);
        }
        _ => unreachable!("classified key operation"),
    }
    Ok(())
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
        let mut needs_payload_meta = false;
        let mut needs_timebase = false;
        let mut needed_key_tracks = BTreeSet::new();

        for op in ops {
            if let Some(track) = Domain::of(op).local_track() {
                needed_key_tracks.insert(track);
                continue;
            }
            match op {
                EditOp::RemoveTrack { .. } => {
                    needs_full_track_arena = true;
                    needs_channels = true;
                    needs_payload_meta = true;
                }
                EditOp::AddTrack { .. }
                | EditOp::ReparentTrack { .. }
                | EditOp::MoveTrack { .. } => {
                    if let EditOp::MoveTrack { track, .. } | EditOp::ReparentTrack { track, .. } =
                        op
                    {
                        needed_key_tracks.insert(*track);
                    }
                    needs_full_track_arena = true;
                    needs_channels = true;
                }
                EditOp::UpsertPayloadMeta { .. } | EditOp::RemovePayloadMeta { .. } => {
                    needs_payload_meta = true;
                }
                EditOp::SetTimebase { .. } => {
                    needs_timebase = true;
                }
                EditOp::AddChannelGroup { .. } => {
                    needs_channels = true;
                }
                EditOp::RemoveChannelGroup { .. } => needs_channels = true,
                EditOp::AddMarker { .. }
                | EditOp::ReplaceMarker { .. }
                | EditOp::RemoveMarker { .. } => {
                    needs_markers = true;
                }
                EditOp::AddClip { clip, .. } | EditOp::ReplaceClip { clip, .. } => {
                    if let ClipTimeWarp::Curve(ScalarCurveRef(warp)) = clip.time_warp {
                        needed_key_tracks.insert(warp);
                    }
                }
                _ => {}
            }
        }

        // Structural snapshots carry placeholders for unrelated keyed tracks.
        // Exchange moves their live payloads across the arena swap in both directions.
        let tracks = doc.tracks.clone_with(|id, entry| match &entry.kind {
            TrackKind::Curve(_)
                if !needed_key_tracks.contains(&id) && !doc.warp_dependents.contains_key(&id) =>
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
        });

        Self {
            owned: needed_key_tracks,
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
                payload_meta: if needs_payload_meta {
                    doc.payload_meta.clone()
                } else {
                    crate::model::PayloadMetaTable::new()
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
        let domain = Domain::of(op);
        match domain {
            Domain::ClipMarker => self.run_clip_marker_op(op),
            Domain::Hierarchy | Domain::Properties(_) => self.run_hierarchy_op(op),
            Domain::Curve(track)
            | Domain::Modifiers(track)
            | Domain::Quat(track)
            | Domain::Discrete(track)
            | Domain::KeyMetadata(track) => {
                if matches!(domain, Domain::Curve(_)) {
                    self.edited_warps.insert(track);
                }
                run_key_op(domain, track, self.track_kind(track)?, op)
            }
        }
    }

    #[inline(never)]
    fn run_clip_marker_op(&mut self, op: &EditOp) -> Result<()> {
        match op {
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
            _ => unreachable!("classified clip or marker operation"),
        }
        Ok(())
    }

    #[inline(never)]
    fn run_hierarchy_op(&mut self, op: &EditOp) -> Result<()> {
        match op {
            EditOp::AddTrack { parent, kind } => {
                let track = self.doc.add_track(*parent, kind.clone())?;
                self.mark_hierarchy(track, *parent, true);
            }
            EditOp::RemoveTrack { track } => {
                if self.clip_indexes.remove(track) {
                    self.rebuild_clip_index(*track)?;
                }
                let had_meta = self.doc.payload_meta.entries().iter().any(
                    |(k, _)| matches!(k, crate::model::PayloadMetaKey::Track(t, _) if t == track),
                );
                let removed = self.doc.remove_track(*track)?;
                if had_meta {
                    self.changes.payload_meta = true;
                }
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
            EditOp::UpsertPayloadMeta { key, meta } => {
                if self.doc.payload_meta.get(*key) != Some(meta) {
                    self.doc.upsert_payload_meta(*key, meta.clone())?;
                    self.changes.payload_meta = true;
                    match *key {
                        crate::model::PayloadMetaKey::Track(track, _) => {
                            self.dirty.insert(track);
                        }
                        crate::model::PayloadMetaKey::Global(_) => {
                            for (tid, entry) in self.doc.tracks() {
                                if matches!(entry.kind(), TrackKind::Discrete(_)) {
                                    self.dirty.insert(tid);
                                }
                            }
                        }
                    }
                } else if let crate::model::PayloadMetaKey::Track(track, _) = *key
                    && !matches!(
                        self.doc.require_track(track)?.kind(),
                        TrackKind::Discrete(_)
                    )
                {
                    return Err(CoreError::TrackKindMismatch { track });
                }
            }
            EditOp::RemovePayloadMeta { key } => {
                if self.doc.remove_payload_meta(*key)?.is_some() {
                    self.changes.payload_meta = true;
                    match *key {
                        crate::model::PayloadMetaKey::Track(track, _) => {
                            self.dirty.insert(track);
                        }
                        crate::model::PayloadMetaKey::Global(_) => {
                            for (tid, entry) in self.doc.tracks() {
                                if matches!(entry.kind(), TrackKind::Discrete(_)) {
                                    self.dirty.insert(tid);
                                }
                            }
                        }
                    }
                }
            }
            EditOp::Restore(_) => {
                return Err(CoreError::EditRejected("restore must be a standalone edit"));
            }
            _ => unreachable!("classified document operation"),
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
        self.owned.insert(track);
        self.changes.markers = true;
        self.dirty.insert(track);
    }

    fn mark_hierarchy(&mut self, track: TrackId, parent: Option<TrackId>, arena: bool) {
        self.owned.insert(track);
        self.owned.extend(parent);
        self.changes.track_arena |= arena;
        self.changes.roots |= parent.is_none();
        self.dirty.insert(track);
        self.dirty.extend(parent);
    }

    fn rebuild_clip_index(&mut self, track: TrackId) -> Result<()> {
        let policy = self.doc.clip_track(track)?.policy;
        let plan = self
            .doc
            .plan_clip_index(self.original, track, policy, None, None)?;
        self.doc.publish_clip_index(track, plan);
        self.changes.transitions = true;
        self.owned.insert(track);
        self.dirty.insert(track);
        Ok(())
    }

    // Compare the validated final state, including writes that cancel each
    // other and operations routed here for cross-track media validation.
    fn unchanged(&self) -> bool {
        let old = self.original;
        let next = &self.doc;
        let changes = self.changes;
        if changes.roots && old.root_tracks != next.root_tracks
            || changes.track_arena && old.explicit_layer_order != next.explicit_layer_order
            || changes.timebase && !same_timebase(&old.timebase, &next.timebase)
            || changes.payload_meta && old.payload_meta != next.payload_meta
        {
            return false;
        }
        if self
            .owned
            .iter()
            .any(|&id| match (old.track(id), next.track(id)) {
                (Some(a), Some(b)) => !same_track(a, b),
                (None, None) => false,
                _ => true,
            })
        {
            return false;
        }
        (!changes.clips || same_arena(&old.clips, &next.clips, same_clip))
            && (!changes.markers
                || same_arena(&old.markers, &next.markers, |a, b| {
                    a.range == b.range
                        && a.label == b.label
                        && a.color_token == b.color_token
                        && a.payload == b.payload
                }))
            && (!changes.transitions
                || same_arena(&old.transitions, &next.transitions, |a, b| {
                    a.track == b.track
                        && a.left_clip == b.left_clip
                        && a.right_clip == b.right_clip
                        && a.envelope.rising_clip == b.envelope.rising_clip
                        && same_fade(Some(a.envelope.phase), Some(b.envelope.phase))
                }))
            && (!changes.links
                || same_arena(&old.link_groups, &next.link_groups, |a, b| {
                    a.clips == b.clips
                }))
            && (!changes.channels
                || same_arena(&old.channel_groups, &next.channel_groups, PartialEq::eq))
    }

    fn finish(mut self) -> Result<Option<(StatePatch, BTreeSet<TrackId>)>> {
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
        for update in self.transition_updates.drain(..) {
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
        if self.unchanged() {
            return Ok(None);
        }
        Ok(Some((
            StatePatch::from_staged(self.doc, self.changes, &self.owned, &self.dirty),
            self.dirty,
        )))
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
    if !curve.key_types.is_empty() {
        curve
            .key_types
            .retain(|&(id, _)| curve.keys.key_slots.get(id).is_some());
    }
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

fn same_arena<K: SlotKey, T>(
    a: &SlotArena<K, T>,
    b: &SlotArena<K, T>,
    same: impl Fn(&T, &T) -> bool,
) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(id, old)| b.get(id).is_some_and(|next| same(old, next)))
}

fn same_timebase(a: &Timebase, b: &Timebase) -> bool {
    a == b
        && a.tempo_map
            .points()
            .iter()
            .zip(b.tempo_map.points())
            .all(|(x, y)| {
                x.beat.to_bits() == y.beat.to_bits() && x.bpm.to_bits() == y.bpm.to_bits()
            })
}

pub(crate) fn same_modifiers(
    a: &[crate::curve::CurveModifier],
    b: &[crate::curve::CurveModifier],
) -> bool {
    use crate::curve::CurveModifier;
    fn bits(m: CurveModifier) -> [u64; 4] {
        match m {
            CurveModifier::Stepped { .. } => [0; 4],
            CurveModifier::Noise {
                scale_ticks,
                strength,
                phase_ticks,
                ..
            } => [scale_ticks, strength, phase_ticks, 0.].map(f64::to_bits),
            CurveModifier::Wave {
                period_ticks,
                amplitude,
                phase,
                offset,
                ..
            } => [period_ticks, amplitude, phase, offset].map(f64::to_bits),
            CurveModifier::Limits { min_v, max_v, .. } => [
                min_v.unwrap_or_default().to_bits(),
                max_v.unwrap_or_default().to_bits(),
                0,
                0,
            ],
        }
    }
    a == b && a.iter().zip(b).all(|(&x, &y)| bits(x) == bits(y))
}

fn same_fade(a: Option<crate::model::FadeEnvelope>, b: Option<crate::model::FadeEnvelope>) -> bool {
    let bits = |fade: crate::model::FadeEnvelope| match fade.curve {
        crate::model::FadeCurve::Exponential { exponent } => [exponent.to_bits(), 0, 0, 0],
        crate::model::FadeCurve::CubicBezier { x1, y1, x2, y2 } => {
            [x1, y1, x2, y2].map(f64::to_bits)
        }
        _ => [0; 4],
    };
    a == b && a.map(bits) == b.map(bits)
}

pub(crate) fn same_clip(a: &Clip, b: &Clip) -> bool {
    let speed = |c: &Clip| {
        if let ClipTimeWarp::Linear(v) = c.time_warp {
            Some(v.to_bits())
        } else {
            None
        }
    };
    a == b
        && speed(a) == speed(b)
        && same_fade(a.fades.incoming, b.fades.incoming)
        && same_fade(a.fades.outgoing, b.fades.outgoing)
}

fn same_settings(c: &CurveTrack) -> Settings {
    Settings {
        smooth: c.smooth_mode,
        pre: c.pre_extrapolation,
        post: c.post_extrapolation,
        cyclic: c.cyclic_handles,
    }
}

fn same_quat(a: QuatPoint, b: QuatPoint) -> bool {
    let bits = |pair: [[f64; 4]; 2]| pair.map(|v| v.map(f64::to_bits));
    a.tick == b.tick
        && a.interp == b.interp
        && a.quat.map(f64::to_bits) == b.quat.map(f64::to_bits)
        && a.derivatives.map(bits) == b.derivatives.map(bits)
}

fn same_track(a: &TrackEntry, b: &TrackEntry) -> bool {
    let (x, y) = (&a.properties, &b.properties);
    if x.name != y.name
        || x.unit != y.unit
        || x.flags != y.flags
        || x.binding != y.binding
        || a.parent != b.parent
        || a.children != b.children
    {
        return false;
    }
    match (&a.kind, &b.kind) {
        (TrackKind::Curve(x), TrackKind::Curve(y)) => {
            x.dense_to_key() == y.dense_to_key()
                && x.default_value.to_bits() == y.default_value.to_bits()
                && x.key_types() == y.key_types()
                && same_settings(x) == same_settings(y)
                && same_modifiers(&x.modifiers, &y.modifiers)
                && (0..x.times.len()).all(|i| same_key(x.key_at(i), y.key_at(i)))
        }
        (TrackKind::Quat(x), TrackKind::Quat(y)) => {
            x.dense_to_key() == y.dense_to_key()
                && x.key_types() == y.key_types()
                && (0..x.times.len())
                    .all(|i| same_quat(QuatPoint::read(x, i), QuatPoint::read(y, i)))
        }
        (TrackKind::Discrete(x), TrackKind::Discrete(y)) => {
            x.dense_to_key() == y.dense_to_key()
                && x.kind() == y.kind()
                && x.key_types() == y.key_types()
                && x.times == y.times
                && x.payloads == y.payloads
        }
        (TrackKind::Group, TrackKind::Group) => true,
        (TrackKind::Marker(x), TrackKind::Marker(y)) => x.markers == y.markers,
        (TrackKind::Clip(x), TrackKind::Clip(y)) => x.policy == y.policy && x.clips == y.clips,
        _ => false,
    }
}

fn curve_points(
    curve: &CurveTrack,
    changes: &[(KeyId, CurveKey)],
) -> Result<Option<Vec<(usize, CurveKey)>>> {
    let mut points = Vec::with_capacity(changes.len());
    for &(id, key) in changes {
        let i = curve.keys.require(id)?;
        key.validate()?;
        if key.pre_value.is_some() != curve.pre_value_by_key(id).is_some() {
            return Ok(None);
        }
        points.push((i, key));
    }
    points.sort_unstable_by_key(|p| p.0);
    for (j, &(i, key)) in points.iter().enumerate() {
        let previous = j.checked_sub(1).map(|p| points[p]);
        if previous.is_some_and(|p| p.0 == i) {
            return Err(CoreError::EditRejected("duplicate key in batch"));
        }
        let left = previous
            .filter(|p| p.0 + 1 == i)
            .map(|p| p.1.tick)
            .or_else(|| i.checked_sub(1).map(|p| curve.times[p]));
        if left.is_some_and(|t| t >= key.tick)
            || (points.get(j + 1).is_none_or(|p| p.0 != i + 1)
                && curve.times.get(i + 1).is_some_and(|&t| t <= key.tick))
        {
            return Ok(None);
        }
    }
    points.retain(|&(i, k)| !same_key(curve.key_at(i), k));
    Ok(Some(points))
}

fn authored_quat(q: &QuatTrack, index: usize, op: &EditOp) -> Result<QuatPoint> {
    use crate::curve::QuatInterp::CubicHermite;

    let old = QuatPoint::read(q, index);
    let (tick, quat, interp, explicit) = match *op {
        EditOp::UpdateQuatKey {
            tick, quat, interp, ..
        } => (tick, quat, interp, None),
        EditOp::UpdateQuatHermiteKey {
            tick,
            quat,
            interp,
            in_tangent,
            out_tangent,
            ..
        } => (tick, quat, interp, Some([in_tangent, out_tangent])),
        _ => unreachable!(),
    };
    crate::model::update_index(&q.times, index, tick)?;
    // Use the model's scale-safe normalization exactly once, on authored input.
    let quat = q.normalized_update(index, quat)?;
    let mut derivatives = explicit.or(old.derivatives);
    if derivatives
        .iter()
        .flatten()
        .flatten()
        .any(|v| !v.is_finite())
    {
        return Err(CoreError::NonFiniteOrOutOfDomain(
            "quaternion Hermite derivative",
        ));
    }
    if interp == CubicHermite {
        derivatives.get_or_insert([[0.; 4]; 2]);
    } else if (old.derivatives.is_none()
        && derivatives
            .iter()
            .flatten()
            .flatten()
            .all(|v| v.to_bits() == 0))
        || (explicit.is_none()
            && old.interp == CubicHermite
            && q.interps.iter().filter(|&&v| v == CubicHermite).count() == 1
            && q.in_tangents
                .iter()
                .chain(&q.out_tangents)
                .flatten()
                .all(|v| v.to_bits() == 0))
    {
        derivatives = None;
    }
    Ok(QuatPoint {
        tick,
        quat,
        interp,
        derivatives,
    })
}

// Independent track writes compose without building an arena overlay. Operations
// with intermediate dependencies use the general final-layout validator.
#[inline(never)]
fn stage_sparse(
    doc: &TimelineDoc,
    ops: &[EditOp],
    patch: &mut Vec<RestoreBatch>,
    dirty: &mut BTreeSet<TrackId>,
    hierarchy: &mut bool,
) -> Result<bool> {
    let mut keyed = BTreeSet::new();
    let mut key_layout = BTreeSet::new();
    let mut key_meta = BTreeSet::new();
    let mut properties = BTreeSet::new();
    for op in ops {
        if matches!(op, EditOp::UpdateCurveKeys { changes, .. } if changes.is_empty())
            && unchanged_curve_op(doc, op)
        {
            continue;
        }
        let domain = Domain::of(op);
        let preserves_key_ids = matches!(
            op,
            EditOp::UpdateCurveKey { .. }
                | EditOp::UpdateCurveKeys { .. }
                | EditOp::UpdateQuatKey { .. }
                | EditOp::UpdateDiscreteKey { .. }
                | EditOp::AddCurveModifier { .. }
                | EditOp::UpdateCurveModifier { .. }
                | EditOp::RemoveCurveModifier { .. }
                | EditOp::ReorderCurveModifiers { .. }
                | EditOp::SetDiscreteKind { .. }
        );
        // Property, key-value, and key-metadata records can coexist on a track as long as
        // key identities are preserved; repeated writes or key insertion/removal use an overlay.
        let handled = match domain {
            Domain::Properties(track) => {
                properties.insert(track)
                    && stage_sparse_hierarchy(doc, op, patch, dirty, hierarchy)?
            }
            Domain::Curve(track) | Domain::Modifiers(track) => {
                (preserves_key_ids || !key_meta.contains(&track))
                    && keyed.insert(track)
                    && (!matches!(domain, Domain::Curve(_))
                        || !doc.warp_dependents.contains_key(&track))
                    && {
                        if !preserves_key_ids {
                            key_layout.insert(track);
                        }
                        stage_sparse_curve(doc, op, patch, dirty)?
                    }
            }
            Domain::Quat(track) | Domain::Discrete(track) => {
                (preserves_key_ids || !key_meta.contains(&track)) && keyed.insert(track) && {
                    if !preserves_key_ids {
                        key_layout.insert(track);
                    }
                    stage_sparse_timed(doc, op, patch, dirty)?
                }
            }
            Domain::KeyMetadata(track) => {
                !key_layout.contains(&track)
                    && key_meta.insert(track)
                    && stage_sparse_key_metadata(doc, op, patch, dirty)?
            }
            Domain::ClipMarker if ops.len() == 1 => {
                stage_sparse_clip_marker(doc, op, patch, dirty)?
            }
            Domain::Hierarchy if ops.len() == 1 => {
                stage_sparse_hierarchy(doc, op, patch, dirty, hierarchy)?
            }
            _ => false,
        };
        if !handled {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline(never)]
fn stage_sparse_curve(
    doc: &TimelineDoc,
    op: &EditOp,
    patch: &mut Vec<RestoreBatch>,
    dirty: &mut BTreeSet<TrackId>,
) -> Result<bool> {
    use RestoreBatch as Batch;
    let (track, record) = match op {
        EditOp::UpdateCurveKey { track, .. } | EditOp::UpdateCurveKeys { track, .. } => {
            let curve = doc.curve_track(*track)?;
            let one;
            let changes = match op {
                EditOp::UpdateCurveKey { id, key, .. } => {
                    one = [(*id, *key)];
                    &one[..]
                }
                EditOp::UpdateCurveKeys { changes, .. } => changes.as_slice(),
                _ => unreachable!(),
            };
            let Some(points) = curve_points(curve, changes)? else {
                return Ok(false);
            };
            if points.is_empty() {
                return Ok(true);
            }
            (*track, Batch::CurvePoints(*track, points))
        }
        EditOp::SetCurveSettings {
            track,
            smooth_mode,
            pre_extrapolation,
            post_extrapolation,
            cyclic_handles,
        } => {
            let next = Settings {
                smooth: *smooth_mode,
                pre: *pre_extrapolation,
                post: *post_extrapolation,
                cyclic: *cyclic_handles,
            };
            if same_settings(doc.curve_track(*track)?) == next {
                return Ok(true);
            }
            (*track, Batch::CurveSettings(*track, next))
        }
        EditOp::SetCurveDefaultValue { track, value } => {
            if !value.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("curve default value"));
            }
            if doc.curve_track(*track)?.default_value.to_bits() == value.to_bits() {
                return Ok(true);
            }
            (*track, Batch::CurveDefault(*track, *value))
        }
        EditOp::AddCurveModifier { track, .. }
        | EditOp::UpdateCurveModifier { track, .. }
        | EditOp::RemoveCurveModifier { track, .. }
        | EditOp::ReorderCurveModifiers { track, .. }
        | EditOp::SetCurveModifiers { track, .. } => {
            let old = doc.curve_track(*track)?.modifiers();
            let mut temp = CurveTrack {
                modifiers: old.to_vec(),
                ..CurveTrack::default()
            };
            apply_modifier_op(&mut temp, op)?;
            let next = temp.modifiers;
            if same_modifiers(old, &next) {
                return Ok(true);
            }
            let first = old
                .iter()
                .zip(&next)
                .take_while(|(a, b)| {
                    same_modifiers(core::slice::from_ref(*a), core::slice::from_ref(*b))
                })
                .count();
            let tail = old[first..]
                .iter()
                .rev()
                .zip(next[first..].iter().rev())
                .take_while(|(a, b)| {
                    same_modifiers(core::slice::from_ref(*a), core::slice::from_ref(*b))
                })
                .count();
            (
                *track,
                Batch::ModifierSplice(
                    *track,
                    first,
                    old.len() - first - tail,
                    next[first..next.len() - tail].to_vec(),
                ),
            )
        }
        _ => return Ok(false),
    };
    dirty.insert(track);
    patch.push(record);
    Ok(true)
}

#[inline(never)]
fn stage_sparse_key_metadata(
    doc: &TimelineDoc,
    op: &EditOp,
    patch: &mut Vec<RestoreBatch>,
    dirty: &mut BTreeSet<TrackId>,
) -> Result<bool> {
    let EditOp::SetKeyTypes { track, entries } = op else {
        return Ok(false);
    };
    let kind = doc.require_track(*track)?.kind();
    let mut changed = Vec::new();
    let mut seen = BTreeSet::new();
    for &(id, next) in entries {
        let current = match kind {
            TrackKind::Curve(c) => {
                c.keys.require(id)?;
                c.key_type(id)
            }
            TrackKind::Quat(q) => {
                q.keys.require(id)?;
                q.key_type(id)
            }
            TrackKind::Discrete(d) => {
                d.keys.require(id)?;
                d.key_type(id)
            }
            _ => return Err(CoreError::TrackKindMismatch { track: *track }),
        };
        if !seen.insert(id) {
            return Err(CoreError::EditRejected("duplicate key in SetKeyTypes"));
        }
        if current != next {
            changed.push((id, next));
        }
    }
    if changed.is_empty() {
        return Ok(true);
    }
    changed.sort_unstable_by_key(|&(id, _)| id);
    dirty.insert(*track);
    patch.push(RestoreBatch::KeyTypes(*track, changed));
    Ok(true)
}

#[inline(never)]
fn stage_sparse_timed(
    doc: &TimelineDoc,
    op: &EditOp,
    patch: &mut Vec<RestoreBatch>,
    dirty: &mut BTreeSet<TrackId>,
) -> Result<bool> {
    use RestoreBatch as Batch;
    let (track, record) = match op {
        EditOp::UpdateDiscreteKey {
            track,
            id,
            tick,
            payload,
        } => {
            let TrackKind::Discrete(d) = doc.require_track(*track)?.kind() else {
                return Err(CoreError::TrackKindMismatch { track: *track });
            };
            let i = d.keys.require(*id)?;
            crate::model::update_index(&d.times, i, *tick)?;
            if d.times[i] == *tick && d.payloads[i] == *payload {
                return Ok(true);
            }
            (*track, Batch::DiscretePoints(*track, *id, *tick, *payload))
        }
        EditOp::SetDiscreteKind { track, kind } => {
            let TrackKind::Discrete(d) = doc.require_track(*track)?.kind() else {
                return Err(CoreError::TrackKindMismatch { track: *track });
            };
            if d.kind() == *kind {
                return Ok(true);
            }
            (*track, Batch::DiscreteKind(*track, *kind))
        }
        EditOp::UpdateQuatKey { track, id, .. }
        | EditOp::UpdateQuatHermiteKey { track, id, .. } => {
            let TrackKind::Quat(q) = doc.require_track(*track)?.kind() else {
                return Err(CoreError::TrackKindMismatch { track: *track });
            };
            let i = q.keys.require(*id)?;
            let point = authored_quat(q, i, op)?;
            if same_quat(QuatPoint::read(q, i), point) {
                return Ok(true);
            }
            (*track, Batch::QuatPoints(*track, *id, point))
        }
        _ => return Ok(false),
    };
    dirty.insert(track);
    patch.push(record);
    Ok(true)
}

#[inline(never)]
fn stage_sparse_clip_marker(
    doc: &TimelineDoc,
    op: &EditOp,
    patch: &mut Vec<RestoreBatch>,
    dirty: &mut BTreeSet<TrackId>,
) -> Result<bool> {
    use RestoreBatch as Batch;
    let (track, record) = match op {
        EditOp::ReplaceMarker { track, id, marker } => {
            doc.require_marker_on_track(*track, *id)?;
            let old = doc.marker(*id).expect("live marker");
            let mut next = marker.clone();
            next.id = *id;
            if old.range == next.range {
                if old.label == next.label
                    && old.color_token == next.color_token
                    && old.payload == next.payload
                {
                    return Ok(true);
                }
                (*track, Batch::MarkerValue(next))
            } else {
                TickRange::try_new(next.range.start(), next.range.duration())?;
                (*track, Batch::MarkerPlacement(*track, next))
            }
        }
        EditOp::AddLinkGroup { .. }
        | EditOp::ReplaceLinkGroup { .. }
        | EditOp::RemoveLinkGroup { .. } => {
            if let Some(change) = stage_link(doc, op, dirty)? {
                patch.push(change);
            }
            return Ok(true);
        }
        EditOp::ReplaceClip { track, id, clip } => {
            let old = doc.clip_on_track(*track, *id)?;
            if old.start != clip.start || old.duration != clip.duration {
                return Ok(false);
            }
            let mut next = clip.clone();
            next.id = *id;
            if same_clip(old, &next) {
                return Ok(true);
            }
            doc.validate_clip_replacement(*track, *id, &next)?;
            if old.link_group != next.link_group {
                for group in old.link_group.into_iter().chain(next.link_group) {
                    dirty.extend(
                        doc.link_group(group)
                            .expect("validated link")
                            .clips()
                            .iter()
                            .filter_map(|&c| doc.clip_owner(c)),
                    );
                }
            }
            (*track, Batch::ClipSource(next))
        }
        EditOp::SetClipFades { clip, fades } => {
            fades.validate()?;
            let old = doc.require_clip(*clip)?;
            let mut next = old.clone();
            next.fades = *fades;
            if same_clip(old, &next) {
                return Ok(true);
            }
            (
                doc.clip_owner(*clip).expect("live clip"),
                Batch::ClipFields(next),
            )
        }
        EditOp::SetClipPolicy { track, policy } if doc.clip_track(*track)?.policy == *policy => {
            return Ok(true);
        }
        EditOp::SetTransitionCurve { .. }
        | EditOp::SetTransitionEnvelope { .. }
        | EditOp::SetCrossfadeCurve { .. } => {
            let Some(change) = stage_transition(doc, op)? else {
                return Ok(true);
            };
            change
        }
        _ => return Ok(false),
    };
    dirty.insert(track);
    patch.push(record);
    Ok(true)
}

#[inline(never)]
fn stage_sparse_hierarchy(
    doc: &TimelineDoc,
    op: &EditOp,
    patch: &mut Vec<RestoreBatch>,
    dirty: &mut BTreeSet<TrackId>,
    hierarchy: &mut bool,
) -> Result<bool> {
    use RestoreBatch as Batch;
    let (track, record) = match op {
        EditOp::SetTrackProperties {
            track,
            properties: next,
        } => {
            let old = doc.require_track(*track)?.properties();
            let change =
                if old.name == next.name && old.unit == next.unit && old.binding == next.binding {
                    if old.flags == next.flags {
                        return Ok(true);
                    }
                    Batch::TrackFlags(*track, next.flags)
                } else {
                    Batch::TrackProperties(*track, next.clone())
                };
            (*track, change)
        }
        EditOp::MoveTrack { track, parent, .. } | EditOp::ReparentTrack { track, parent } => {
            let anchor = if let EditOp::MoveTrack { insert_before, .. } = op {
                *insert_before
            } else {
                if doc.require_track(*track)?.parent() == *parent {
                    return Ok(true);
                }
                None
            };
            let (old, from, to) = doc.move_indices(*track, *parent, anchor)?;
            if old == *parent && from == to {
                return Ok(true);
            }
            dirty.extend(old);
            dirty.extend(parent);
            *hierarchy = true;
            (
                *track,
                if old == *parent {
                    Batch::SiblingMove(old, from, to)
                } else {
                    Batch::Reparent(*track, old, from, *parent, to)
                },
            )
        }
        EditOp::SetTimebase { timebase } => {
            super::validate_timebase(timebase)?;
            if same_timebase(timebase, &doc.timebase) {
                return Ok(true);
            }
            dirty.extend(doc.tracks().map(|(id, _)| id));
            patch.push(Batch::TimebaseSwap(timebase.clone()));
            return Ok(true);
        }
        EditOp::AddChannelGroup { group } => {
            doc.validate_channel_group(group)?;
            let id = doc.vacancies.channel_groups.next(&doc.channel_groups)?;
            dirty.extend(group.tracks());
            patch.push(Batch::ChannelGroupSlot(id, Some(*group)));
            return Ok(true);
        }
        EditOp::RemoveChannelGroup { id } => {
            let group = doc
                .channel_group(*id)
                .ok_or(CoreError::InvalidHandle("channel group"))?;
            dirty.extend(group.tracks());
            patch.push(Batch::ChannelGroupSlot(*id, None));
            return Ok(true);
        }
        EditOp::UpsertPayloadMeta { key, meta } => {
            if let crate::model::PayloadMetaKey::Track(track, _) = *key
                && !matches!(doc.require_track(track)?.kind(), TrackKind::Discrete(_))
            {
                return Err(CoreError::TrackKindMismatch { track });
            }
            if doc.payload_meta.get(*key) == Some(meta) {
                return Ok(true);
            }
            match *key {
                crate::model::PayloadMetaKey::Track(track, _) => {
                    dirty.insert(track);
                }
                crate::model::PayloadMetaKey::Global(_) => {
                    for (tid, entry) in doc.tracks() {
                        if matches!(entry.kind(), TrackKind::Discrete(_)) {
                            dirty.insert(tid);
                        }
                    }
                }
            }
            patch.push(Batch::PayloadMetaEntry(*key, Some(meta.clone())));
            return Ok(true);
        }
        EditOp::RemovePayloadMeta { key } => {
            if doc.payload_meta.get(*key).is_none() {
                return Ok(true);
            }
            match *key {
                crate::model::PayloadMetaKey::Track(track, _) => {
                    dirty.insert(track);
                }
                crate::model::PayloadMetaKey::Global(_) => {
                    for (tid, entry) in doc.tracks() {
                        if matches!(entry.kind(), TrackKind::Discrete(_)) {
                            dirty.insert(tid);
                        }
                    }
                }
            }
            patch.push(Batch::PayloadMetaEntry(*key, None));
            return Ok(true);
        }
        _ => return Ok(false),
    };
    dirty.insert(track);
    patch.push(record);
    Ok(true)
}

fn stage_transition(doc: &TimelineDoc, op: &EditOp) -> Result<Option<(TrackId, RestoreBatch)>> {
    let edge = match op {
        EditOp::SetTransitionCurve { id, .. }
        | EditOp::SetTransitionEnvelope { transition: id, .. } => doc.transition(*id),
        EditOp::SetCrossfadeCurve {
            track, left, right, ..
        } => doc.crossfade(*track, *left, *right),
        _ => unreachable!(),
    }
    .ok_or(CoreError::InvalidHandle("transition"))?;
    let mut next = edge.envelope;
    match op {
        EditOp::SetTransitionEnvelope { envelope, .. } => next = *envelope,
        EditOp::SetTransitionCurve { curve, .. } | EditOp::SetCrossfadeCurve { curve, .. } => {
            next.phase.curve = (*curve).into();
        }
        _ => unreachable!(),
    }
    if next.rising_clip != edge.left_clip && next.rising_clip != edge.right_clip {
        return Err(CoreError::EditRejected(
            "rising clip must belong to the transition",
        ));
    }
    next.phase.validate()?;
    Ok((next.rising_clip != edge.envelope.rising_clip
        || !same_fade(Some(next.phase), Some(edge.envelope.phase)))
    .then_some((edge.track, RestoreBatch::TransitionValue(edge.id, next))))
}

fn stage_link(
    doc: &TimelineDoc,
    op: &EditOp,
    dirty: &mut BTreeSet<TrackId>,
) -> Result<Option<RestoreBatch>> {
    let (id, members) = match op {
        EditOp::AddLinkGroup { clips } => (
            doc.vacancies.link_groups.next(&doc.link_groups)?,
            Some(clips),
        ),
        EditOp::ReplaceLinkGroup { id, clips } => {
            doc.validate_link(Some(*id))?;
            (*id, Some(clips))
        }
        EditOp::RemoveLinkGroup { id } => {
            doc.validate_link(Some(*id))?;
            (*id, None)
        }
        _ => unreachable!(),
    };
    let old = doc.link_group(id);
    let next = if let Some(members) = members {
        let mut clips = members.clone();
        clips.sort_unstable();
        if clips.windows(2).any(|p| p[0] == p[1]) {
            return Err(CoreError::EditRejected("duplicate clip in link group"));
        }
        if old.is_some_and(|g| g.clips == clips) {
            return Ok(None);
        }
        for &clip in &clips {
            if doc.require_clip(clip)?.link_group.is_some_and(|g| g != id) {
                return Err(CoreError::EditRejected(
                    "clip already belongs to a link group",
                ));
            }
        }
        Some(crate::model::LinkGroup { clips })
    } else {
        None
    };
    for group in old.into_iter().chain(next.as_ref()) {
        dirty.extend(group.clips.iter().filter_map(|&id| doc.clip_owner(id)));
    }
    Ok(Some(RestoreBatch::LinkMembership(id, next)))
}
