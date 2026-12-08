//! Stages canonical changes with the model's private indices and publishes one revision.

use alloc::{collections::BTreeSet, sync::Arc, vec::Vec};

use crate::error::{CoreError, Result};
use crate::id::{
    ClipId, DocId, HistoryHeadId, KeyId, LinkGroupId, RawSlotId, SlotArena, SlotKey, TrackId,
    TransitionId,
};
use crate::model::{
    Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, DiscreteTrack,
    QuatTrack, TrackKind, TransitionCurve,
};
use crate::time::{Tick, TickRange};
use crate::transaction::EditOp;

use super::{TimelineDoc, Vacancies};

#[path = "restore.rs"]
mod restore;
use restore::{Changes, StatePatch};

/// An opaque, exact restore of the canonical storage changed by an edit.
/// Its source state may have been reached by undoing later edits at fresh publication heads.
#[derive(Clone, Debug)]
pub struct RestoreEdit {
    doc_id: DocId,
    from: HistoryHeadId,
    to: HistoryHeadId,
    patch: Arc<StatePatch>,
}

pub(crate) fn apply(
    doc: &mut TimelineDoc,
    ops: &[EditOp],
    dirty_hint: &[TrackId],
) -> Result<(RestoreEdit, Vec<TrackId>)> {
    let from = doc.restored_from.unwrap_or(doc.history_head);
    let (patch, restored_from) = if let [EditOp::Restore(restore)] = ops {
        if restore.doc_id != doc.doc_id {
            return Err(CoreError::DocumentMismatch {
                expected: doc.doc_id,
                actual: restore.doc_id,
            });
        }
        if restore.from != from {
            return Err(CoreError::HistoryHeadMismatch {
                expected: from,
                actual: restore.from,
            });
        }
        ((*restore.patch).clone(), Some(restore.to))
    } else if ops.is_empty() {
        (StatePatch::empty(), Some(from))
    } else {
        let mut staged = Staging::new(doc);
        for op in ops {
            staged.run(op)?;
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
    doc.publish()?;
    doc.restored_from = restored_from;
    let inverse = patch.exchange(doc);
    for &id in &dirty {
        if let Some(track) = doc.tracks.get_mut(id) {
            track.revision = doc.publish_rev;
        }
    }
    Ok((
        RestoreEdit {
            doc_id: doc.doc_id,
            from: restored_from.unwrap_or(doc.history_head),
            to: from,
            patch: Arc::new(inverse),
        },
        dirty,
    ))
}

pub(crate) fn clip_id_at(doc: &TimelineDoc, index: usize) -> Result<ClipId> {
    next_id(&doc.clips, &doc.vacancies.clips, index)
}

pub(crate) fn link_id_at(doc: &TimelineDoc, index: usize) -> Result<LinkGroupId> {
    next_id(&doc.link_groups, &doc.vacancies.link_groups, index)
}

fn next_id<K: SlotKey, T>(
    arena: &SlotArena<K, T>,
    vacancies: &Vacancies<K>,
    index: usize,
) -> Result<K> {
    if index == 0 {
        return vacancies.next(arena);
    }
    let raw = if index < vacancies.0.len() {
        let old = vacancies.0[vacancies.0.len() - 1 - index].into_raw_slot();
        RawSlotId::new(old.index, old.generation.wrapping_add(1).max(1))
    } else {
        let slot = arena
            .slot_count()
            .checked_add(index - vacancies.0.len())
            .and_then(|slot| u32::try_from(slot).ok())
            .ok_or(CoreError::ArithmeticOverflow)?;
        RawSlotId::new(slot, 1)
    };
    Ok(K::from_raw_slot(raw))
}

pub(crate) fn clip_overlaps(
    policy: ClipPlacementPolicy,
    intervals: Vec<(ClipId, TickRange)>,
) -> Result<Vec<(ClipId, ClipId)>> {
    ClipTrack::rebuild(policy, intervals).map(|(_, pairs)| pairs)
}

struct Staging {
    doc: TimelineDoc,
    changes: Changes,
    dirty: BTreeSet<TrackId>,
    clip_indexes: BTreeSet<TrackId>,
    edited_warps: BTreeSet<TrackId>,
    related_clips: BTreeSet<ClipId>,
    transition_curves: Vec<(TransitionId, TransitionCurve)>,
}

impl Staging {
    fn new(doc: &TimelineDoc) -> Self {
        Self {
            doc: TimelineDoc {
                timebase: doc.timebase.clone(),
                tracks: doc.tracks.clone(),
                root_tracks: doc.root_tracks.clone(),
                clips: doc.clips.clone(),
                transitions: doc.transitions.clone(),
                markers: doc.markers.clone(),
                link_groups: doc.link_groups.clone(),
                channel_groups: doc.channel_groups.clone(),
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
            transition_curves: Vec::new(),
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
            EditOp::SetCurveTrackKeys { track, keys } => set_curve_keys(self.curve(*track)?, keys)?,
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
            EditOp::SetTransitionCurve { id, curve } => self.transition_curves.push((*id, *curve)),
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
                self.doc.reparent_track(*track, *parent)?;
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
        for clip in old.into_iter().chain(new) {
            if let Some(group) = clip.link_group {
                self.changes.links = true;
                self.related_clips
                    .extend(self.doc.link_group(group).expect("validated group").clips());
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
        let mut plan = self.doc.plan_clip_index(track, policy, None, None)?;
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
        for (id, curve) in self.transition_curves {
            self.doc.set_transition_curve(id, curve)?;
            self.dirty
                .insert(self.doc.transition(id).expect("validated transition").track);
            self.changes.transitions = true;
        }
        Ok(StatePatch::from_staged(self.doc, self.changes, self.dirty))
    }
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
        let overlap = left
            .range()?
            .intersection(right.range()?)
            .ok_or(CoreError::InvariantViolation("transition without overlap"))?
            .duration();
        let tail = left
            .duration
            .checked_add(overlap)
            .ok_or(CoreError::ArithmeticOverflow)?;
        left.validate_source_window(Tick::ZERO, tail, doc.resolve_warp(left.time_warp)?)?;
        right.validate_source_window(
            Tick(-overlap.0),
            right.duration,
            doc.resolve_warp(right.time_warp)?,
        )?;
    }
    Ok(())
}
