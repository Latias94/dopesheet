//! Authoritative document state and atomic committed mutations.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::{CoreError, Result};
use crate::id::{
    ChannelGroupId, ClipId, DocId, DocumentStamp, HistoryHeadId, InstanceId, LinkGroupId, MarkerId,
    PublicationStamp, ScalarCurveRef, SlotArena, TrackId, TransitionId,
};
use crate::time::{FrameRate, TempoPoint, Tick, TickRange, TickReal, Timebase};

#[cfg(feature = "edit")]
use super::preview::PreviewWorkspace;
#[cfg(feature = "edit")]
#[path = "../transaction/staging.rs"]
pub(crate) mod edit;
use super::{
    ChannelGroup, ChannelRole, Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CrossfadeEdge,
    CurveTrack, DiscreteTrack, LinkGroup, Marker, PayloadMeta, PayloadMetaKey, PayloadMetaTable,
    QuatTrack, TrackEntry, TrackFlags, TrackKind, TrackProperties, TrackTree, TransitionCurve,
    TransitionEnvelope, arena::Vacancies,
};

pub(super) type TransitionPair = (TrackId, ClipId, ClipId);

/// Closed time extent. A single point is a valid content bound.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TimeBounds {
    pub min: TickReal,
    pub max: TickReal,
}

impl TimeBounds {
    pub const fn new(min: TickReal, max: TickReal) -> Self {
        Self { min, max }
    }
    pub const fn from_tick_range(range: TickRange) -> Self {
        Self::new(
            TickReal::from_tick(range.start()),
            TickReal::from_tick(range.end()),
        )
    }
    pub const fn is_valid(self) -> bool {
        self.min.0 <= self.max.0
    }
    pub const fn contains(self, time: TickReal) -> bool {
        self.min.0 <= time.0 && time.0 <= self.max.0
    }
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self::new(self.min.min(other.min), self.max.max(other.max))
    }
}

impl TimelineDoc {
    /// Committed extent across all tracks, including hidden content. O(tracks).
    pub fn content_bounds(&self) -> Option<TimeBounds> {
        self.tracks()
            .filter_map(|(_, entry)| self.track_bounds(entry.kind()))
            .reduce(TimeBounds::union)
    }

    pub(crate) fn track_bounds(&self, kind: &TrackKind) -> Option<TimeBounds> {
        let endpoints = |times: &[Tick]| Some((*times.first()?, *times.last()?));
        let (min, max) = match kind {
            TrackKind::Group => return None,
            TrackKind::Curve(c) => endpoints(c.times())?,
            TrackKind::Quat(q) => endpoints(q.times())?,
            TrackKind::Discrete(d) => endpoints(d.times())?,
            TrackKind::Clip(c) => (self.clip(*c.clips().first()?)?.start, *c.max_end().last()?),
            TrackKind::Marker(m) => (
                self.marker(*m.markers().first()?)?.range.start(),
                *m.max_end().last()?,
            ),
        };
        Some(TimeBounds::new(min.into(), max.into()))
    }
}

/// Runtime watermarks. Each affected tier receives the publication revision, including on restore.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocumentRevisions {
    pub structure: u64,
    pub data: u64,
    pub timebase: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Effects {
    structure: bool,
    data: bool,
    timebase: bool,
}
impl Effects {
    const STRUCTURE: Self = Self {
        structure: true,
        data: false,
        timebase: false,
    };
    const DATA: Self = Self {
        structure: false,
        data: true,
        timebase: false,
    };
    const TIMEBASE: Self = Self {
        structure: false,
        data: false,
        timebase: true,
    };
}

/// Layer discovery order for composition.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LayerOrderPolicy {
    #[default]
    TrackTreePreorder,
    Explicit,
    LegacySlotOrder,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LayerStackDirection {
    /// Later layers override earlier layers.
    #[default]
    TopDown,
    BottomUp,
}

/// The canonical state of one logical document. All writes publish through document methods.
#[derive(Debug)]
pub struct TimelineDoc {
    pub(super) doc_id: DocId,
    instance_id: InstanceId,
    pub(super) history_head: HistoryHeadId,
    // An exact restore identifies its canonical contents separately from its publication head.
    #[cfg(feature = "edit")]
    restored_from: Option<HistoryHeadId>,
    pub(super) revisions: DocumentRevisions,
    pub(super) publish_rev: u64,
    pub(super) preview_seq: u64,
    pub(super) timebase: Timebase,
    pub(super) tracks: SlotArena<TrackId, TrackEntry>,
    pub(super) solo_track_count: u32,
    pub(super) layer_order_policy: LayerOrderPolicy,
    layer_stack_direction: LayerStackDirection,
    explicit_layer_order: Vec<TrackId>,
    pub(super) root_tracks: Vec<TrackId>,
    pub(super) clip_owners: Vec<Option<TrackId>>,
    pub(super) clips: SlotArena<ClipId, Clip>,
    pub(super) transitions: SlotArena<TransitionId, CrossfadeEdge>,
    pub(super) marker_owners: Vec<Option<TrackId>>,
    pub(super) markers: SlotArena<MarkerId, Marker>,
    pub(super) link_groups: SlotArena<LinkGroupId, LinkGroup>,
    pub(super) channel_groups: SlotArena<ChannelGroupId, ChannelGroup>,
    pub(super) payload_meta: PayloadMetaTable,
    pub(super) warp_dependents: BTreeMap<TrackId, BTreeSet<ClipId>>,
    pub(super) transitions_by_pair: BTreeMap<TransitionPair, TransitionId>,
    pub(super) vacancies: DocVacancies,
    #[cfg(feature = "edit")]
    pub(super) preview: PreviewWorkspace,
}

#[derive(Clone, Debug, Default)]
pub(super) struct DocVacancies {
    pub tracks: Vacancies<TrackId>,
    pub clips: Vacancies<ClipId>,
    pub transitions: Vacancies<TransitionId>,
    pub markers: Vacancies<MarkerId>,
    pub link_groups: Vacancies<LinkGroupId>,
    pub channel_groups: Vacancies<ChannelGroupId>,
}

impl Clone for TimelineDoc {
    /// Clones the committed document into a new runtime instance with an empty preview workspace.
    fn clone(&self) -> Self {
        Self {
            doc_id: self.doc_id,
            instance_id: InstanceId::next(),
            history_head: self.history_head,
            #[cfg(feature = "edit")]
            restored_from: self.restored_from,
            revisions: self.revisions,
            publish_rev: self.publish_rev,
            preview_seq: self.preview_seq,
            timebase: self.timebase.clone(),
            tracks: self.tracks.clone(),
            solo_track_count: self.solo_track_count,
            layer_order_policy: self.layer_order_policy,
            layer_stack_direction: self.layer_stack_direction,
            explicit_layer_order: self.explicit_layer_order.clone(),
            root_tracks: self.root_tracks.clone(),
            clip_owners: self.clip_owners.clone(),
            clips: self.clips.clone(),
            transitions: self.transitions.clone(),
            marker_owners: self.marker_owners.clone(),
            markers: self.markers.clone(),
            link_groups: self.link_groups.clone(),
            channel_groups: self.channel_groups.clone(),
            payload_meta: self.payload_meta.clone(),
            warp_dependents: self.warp_dependents.clone(),
            transitions_by_pair: self.transitions_by_pair.clone(),
            vacancies: self.vacancies.clone(),
            #[cfg(feature = "edit")]
            preview: PreviewWorkspace::default(),
        }
    }
}

impl TimelineDoc {
    /// Creates a document with an identity supplied by the host and the default timebase.
    pub fn new(doc_id: DocId) -> Self {
        Self {
            doc_id,
            instance_id: InstanceId::next(),
            history_head: HistoryHeadId(0),
            #[cfg(feature = "edit")]
            restored_from: None,
            revisions: DocumentRevisions::default(),
            publish_rev: 0,
            preview_seq: 0,
            timebase: Timebase::default(),
            tracks: SlotArena::new(),
            solo_track_count: 0,
            layer_order_policy: LayerOrderPolicy::default(),
            layer_stack_direction: LayerStackDirection::default(),
            explicit_layer_order: Vec::new(),
            root_tracks: Vec::new(),
            clip_owners: Vec::new(),
            clips: SlotArena::new(),
            transitions: SlotArena::new(),
            marker_owners: Vec::new(),
            markers: SlotArena::new(),
            link_groups: SlotArena::new(),
            channel_groups: SlotArena::new(),
            payload_meta: PayloadMetaTable::new(),
            warp_dependents: BTreeMap::new(),
            transitions_by_pair: BTreeMap::new(),
            vacancies: DocVacancies::default(),
            #[cfg(feature = "edit")]
            preview: PreviewWorkspace::default(),
        }
    }

    pub const fn doc_id(&self) -> DocId {
        self.doc_id
    }

    pub const fn stamp(&self) -> DocumentStamp {
        DocumentStamp {
            instance_id: self.instance_id,
            doc_id: self.doc_id,
            history_head: self.history_head,
        }
    }

    pub const fn publication_stamp(&self) -> PublicationStamp {
        PublicationStamp {
            document: self.stamp(),
            publish_rev: self.publish_rev,
        }
    }

    pub fn validate_stamp(&self, stamp: DocumentStamp) -> Result<()> {
        self.stamp().validate(stamp)
    }

    /// The nearest lock, starting at the track itself and walking towards the root.
    pub fn locking_track(&self, track: TrackId) -> Result<Option<TrackId>> {
        self.require_track(track)?;
        Ok(core::iter::once(track)
            .chain(self.ancestors_of(track))
            .find(|&id| {
                self.track(id)
                    .is_some_and(|entry| entry.properties().flags.contains(TrackFlags::LOCKED))
            }))
    }

    pub fn ensure_track_editable(&self, track: TrackId) -> Result<()> {
        if let Some(id) = self.locking_track(track)? {
            return Err(CoreError::LockedTrack(id));
        }
        Ok(())
    }

    pub const fn instance_id(&self) -> InstanceId {
        self.instance_id
    }

    pub const fn history_head(&self) -> HistoryHeadId {
        self.history_head
    }

    pub const fn revisions(&self) -> DocumentRevisions {
        self.revisions
    }

    pub const fn publish_rev(&self) -> u64 {
        self.publish_rev
    }

    pub const fn preview_seq(&self) -> u64 {
        self.preview_seq
    }

    pub const fn timebase(&self) -> &Timebase {
        &self.timebase
    }

    pub fn set_timebase(&mut self, timebase: Timebase) -> Result<()> {
        validate_timebase(&timebase)?;
        self.publish(Effects::TIMEBASE)?;
        self.timebase = timebase;
        Ok(())
    }

    pub const fn layer_order_policy(&self) -> LayerOrderPolicy {
        self.layer_order_policy
    }

    pub const fn layer_stack_direction(&self) -> LayerStackDirection {
        self.layer_stack_direction
    }

    pub fn explicit_layer_order(&self) -> &[TrackId] {
        &self.explicit_layer_order
    }

    pub fn set_layer_stack_direction(&mut self, direction: LayerStackDirection) -> Result<()> {
        if self.layer_stack_direction != direction {
            self.publish(Effects::STRUCTURE)?;
            self.layer_stack_direction = direction;
        }
        Ok(())
    }

    /// Use this to return to automatic ordering. Enter explicit mode with
    /// [`Self::set_explicit_layer_order`] when the document contains tracks.
    pub fn set_layer_order_policy(&mut self, policy: LayerOrderPolicy) -> Result<()> {
        if policy == self.layer_order_policy {
            return Ok(());
        }
        if policy == LayerOrderPolicy::Explicit && !self.tracks.is_empty() {
            return Err(CoreError::EditRejected("explicit layer order required"));
        }
        self.publish(Effects::STRUCTURE)?;
        self.layer_order_policy = policy;
        self.explicit_layer_order.clear();
        Ok(())
    }

    /// Installs a permutation of all live tracks and selects explicit ordering.
    /// New tracks append to the order. Removing a track removes its entry.
    pub fn set_explicit_layer_order(&mut self, order: Vec<TrackId>) -> Result<()> {
        if order.len() != self.tracks.len() {
            return Err(CoreError::EditRejected("incomplete layer order"));
        }
        let mut seen = BTreeSet::new();
        for &track in &order {
            self.require_track(track)?;
            if !seen.insert(track) {
                return Err(CoreError::EditRejected("duplicate layer"));
            }
        }
        if self.layer_order_policy != LayerOrderPolicy::Explicit
            || order != self.explicit_layer_order
        {
            self.publish(Effects::STRUCTURE)?;
            self.layer_order_policy = LayerOrderPolicy::Explicit;
            self.explicit_layer_order = order;
        }
        Ok(())
    }

    pub fn track_tree(&self) -> TrackTree<'_> {
        TrackTree {
            tracks: &self.tracks,
            roots: &self.root_tracks,
        }
    }

    pub fn track(&self, id: TrackId) -> Option<&TrackEntry> {
        self.tracks.get(id)
    }

    #[inline]
    pub(crate) const fn has_solo_track(&self) -> bool {
        self.solo_track_count != 0
    }

    #[inline]
    pub(crate) fn track_slot_count(&self) -> usize {
        self.tracks.slot_count()
    }

    #[inline]
    pub(crate) fn track_by_slot(&self, slot_index: usize) -> Option<&TrackEntry> {
        self.tracks.get_slot_value(slot_index)
    }

    pub(crate) fn recompute_solo_track_count(&mut self) {
        let count = self
            .tracks
            .iter()
            .filter(|(_, entry)| entry.properties.flags.contains(TrackFlags::SOLO))
            .count();
        self.solo_track_count = u32::try_from(count).expect("track count fits in u32");
    }

    pub fn tracks(&self) -> impl Iterator<Item = (TrackId, &TrackEntry)> {
        self.tracks.iter()
    }

    pub fn root_tracks(&self) -> &[TrackId] {
        &self.root_tracks
    }

    pub fn children_of(&self, id: TrackId) -> Option<&[TrackId]> {
        self.track_tree().children_of(id)
    }

    pub fn ancestors_of(&self, id: TrackId) -> impl Iterator<Item = TrackId> + '_ {
        self.track_tree().ancestors_of(id)
    }

    pub fn add_track(&mut self, parent: Option<TrackId>, kind: TrackKind) -> Result<TrackId> {
        self.validate_parent(parent)?;
        if matches!(&kind, TrackKind::Clip(track) if !track.clips.is_empty())
            || matches!(&kind, TrackKind::Marker(track) if !track.markers.is_empty())
        {
            return Err(CoreError::EditRejected(
                "add document-owned clips and markers after adding the track",
            ));
        }
        self.vacancies.tracks.next(&self.tracks)?;
        self.publish(Effects::STRUCTURE)?;
        let entry = TrackEntry {
            kind,
            parent,
            properties: TrackProperties::default(),
            revision: self.publish_rev,
            children: Vec::new(),
        };
        let id = self.vacancies.tracks.insert(&mut self.tracks, entry);
        self.siblings_mut(parent).push(id);
        if self.layer_order_policy == LayerOrderPolicy::Explicit {
            self.explicit_layer_order.push(id);
        }
        Ok(id)
    }

    /// Removes an unreferenced leaf or empty group. Move or remove owned contents first.
    pub fn remove_track(&mut self, id: TrackId) -> Result<TrackEntry> {
        let entry = self.require_track(id)?;
        let parent = entry.parent;
        let was_solo = entry.properties.flags.contains(TrackFlags::SOLO);
        if !entry.children.is_empty()
            || self.warp_dependents.contains_key(&id)
            || self
                .channel_groups
                .iter()
                .any(|(_, group)| group.tracks().contains(&id))
            || matches!(&entry.kind, TrackKind::Clip(track) if !track.clips.is_empty())
            || matches!(&entry.kind, TrackKind::Marker(track) if !track.markers.is_empty())
        {
            return Err(CoreError::EditRejected(
                "track still owns contents or is referenced",
            ));
        }
        self.publish(Effects::STRUCTURE)?;
        self.siblings_mut(parent).retain(|&child| child != id);
        self.explicit_layer_order.retain(|&track| track != id);
        self.payload_meta.remove_track(id);
        if was_solo {
            self.solo_track_count = self.solo_track_count.saturating_sub(1);
        }
        Ok(self
            .vacancies
            .tracks
            .remove(&mut self.tracks, id)
            .expect("validated track"))
    }

    pub fn reparent_track(&mut self, id: TrackId, parent: Option<TrackId>) -> Result<()> {
        if self.require_track(id)?.parent == parent {
            return Ok(());
        }
        self.move_track(id, parent, None)
    }

    /// Moves a track before a sibling of `new_parent`, or appends it when `insert_before` is `None`.
    /// Passing `None` as the parent moves the track among the document's roots.
    pub fn move_track(
        &mut self,
        track: TrackId,
        new_parent: Option<TrackId>,
        insert_before: Option<TrackId>,
    ) -> Result<()> {
        let (old_parent, old_index, new_index) =
            self.move_indices(track, new_parent, insert_before)?;
        if old_parent == new_parent && old_index == new_index {
            return Ok(());
        }
        self.publish(Effects::STRUCTURE)?;
        self.siblings_mut(old_parent).remove(old_index);
        self.siblings_mut(new_parent).insert(new_index, track);
        self.changed_track(track).parent = new_parent;
        Ok(())
    }

    fn move_indices(
        &self,
        track: TrackId,
        new_parent: Option<TrackId>,
        insert_before: Option<TrackId>,
    ) -> Result<(Option<TrackId>, usize, usize)> {
        let old_parent = self.require_track(track)?.parent;
        self.validate_move_parent(track, new_parent)?;
        if let Some(anchor) = insert_before
            && (anchor == track || self.require_track(anchor)?.parent != new_parent)
        {
            return Err(CoreError::EditRejected("invalid track insertion anchor"));
        }
        let old_index = self
            .siblings(old_parent)
            .iter()
            .position(|&id| id == track)
            .expect("validated track hierarchy");
        let siblings = self.siblings(new_parent);
        let mut new_index = insert_before.map_or(siblings.len(), |anchor| {
            siblings
                .iter()
                .position(|&id| id == anchor)
                .expect("validated sibling anchor")
        });
        let same_parent = old_parent == new_parent;
        if same_parent && old_index < new_index {
            new_index -= 1;
        }
        Ok((old_parent, old_index, new_index))
    }

    pub fn set_track_properties(
        &mut self,
        track: TrackId,
        properties: TrackProperties,
    ) -> Result<()> {
        let old_solo = self
            .require_track(track)?
            .properties
            .flags
            .contains(TrackFlags::SOLO);
        let new_solo = properties.flags.contains(TrackFlags::SOLO);
        self.publish(Effects::STRUCTURE)?;
        self.changed_track(track).properties = properties;
        match (old_solo, new_solo) {
            (false, true) => self.solo_track_count += 1,
            (true, false) => self.solo_track_count = self.solo_track_count.saturating_sub(1),
            _ => {}
        }
        Ok(())
    }

    pub fn curve_track(&self, id: TrackId) -> Result<&CurveTrack> {
        match self.require_track(id)?.kind() {
            TrackKind::Curve(curve) => Ok(curve),
            _ => Err(CoreError::TrackKindMismatch { track: id }),
        }
    }

    /// Stages a scalar edit and checks every dependent clip before publishing it.
    pub fn edit_curve_track<T>(
        &mut self,
        track: TrackId,
        edit: impl FnOnce(&mut CurveTrack) -> Result<T>,
    ) -> Result<T> {
        let mut candidate = self.curve_track(track)?.clone();
        let result = edit(&mut candidate)?;
        for dependent in self.warp_dependents(track) {
            self.require_clip(dependent)?
                .validate_clip_source_bounds(Some(&candidate))?;
        }
        for &(_, left_id, right_id) in self.transitions_by_pair.keys() {
            let left = self.require_clip(left_id)?;
            let right = self.require_clip(right_id)?;
            let touches = matches!(left.time_warp, ClipTimeWarp::Curve(ScalarCurveRef(id)) if id == track)
                || matches!(right.time_warp, ClipTimeWarp::Curve(ScalarCurveRef(id)) if id == track);
            if touches {
                self.validate_crossfade_pair(left, right, Some((track, &candidate)))?;
            }
        }
        self.publish(Effects::DATA)?;
        self.changed_track(track).kind = TrackKind::Curve(candidate);
        Ok(result)
    }

    pub fn edit_quat_track<T>(
        &mut self,
        track: TrackId,
        edit: impl FnOnce(&mut QuatTrack) -> Result<T>,
    ) -> Result<T> {
        let TrackKind::Quat(quats) = self.require_track(track)?.kind() else {
            return Err(CoreError::TrackKindMismatch { track });
        };
        let mut quats = quats.clone();
        let result = edit(&mut quats)?;
        self.publish(Effects::DATA)?;
        self.changed_track(track).kind = TrackKind::Quat(quats);
        Ok(result)
    }

    pub fn edit_discrete_track<T>(
        &mut self,
        track: TrackId,
        edit: impl FnOnce(&mut DiscreteTrack) -> Result<T>,
    ) -> Result<T> {
        let TrackKind::Discrete(keys) = self.require_track(track)?.kind() else {
            return Err(CoreError::TrackKindMismatch { track });
        };
        let mut keys = keys.clone();
        let result = edit(&mut keys)?;
        self.publish(Effects::DATA)?;
        self.changed_track(track).kind = TrackKind::Discrete(keys);
        Ok(result)
    }

    /// Check the generation before indexing the owner table.
    pub fn clip_owner(&self, id: ClipId) -> Option<TrackId> {
        self.clip(id)?;
        self.clip_owners[id.index() as usize]
    }

    pub fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.clips.get(id)
    }

    pub fn clip_track(&self, id: TrackId) -> Result<&ClipTrack> {
        match self.require_track(id)?.kind() {
            TrackKind::Clip(track) => Ok(track),
            _ => Err(CoreError::TrackKindMismatch { track: id }),
        }
    }

    pub fn clip_source_tick_at(&self, id: ClipId, local: TickReal) -> Result<TickReal> {
        let clip = self.require_clip(id)?;
        clip.source_tick_at(local, self.resolve_warp(clip.time_warp)?)
    }

    pub fn warp_dependents(&self, track: TrackId) -> impl Iterator<Item = ClipId> + '_ {
        self.warp_dependents
            .get(&track)
            .into_iter()
            .flatten()
            .copied()
    }

    pub fn validate_clip_source_bounds(&self, clip: &Clip) -> Result<()> {
        clip.validate_clip_source_bounds(self.resolve_warp(clip.time_warp)?)
    }

    /// Validates that both clips in an overlapping crossfade have valid source handles across
    /// the overlap handle margins (ADR-0004). Shared by direct edits, DTO restore, and transactions.
    pub(crate) fn validate_crossfade_pair(
        &self,
        left: &Clip,
        right: &Clip,
        override_warp: Option<(TrackId, &CurveTrack)>,
    ) -> Result<()> {
        let overlap = left
            .range()?
            .intersection(right.range()?)
            .ok_or(CoreError::InvariantViolation("transition without overlap"))?
            .duration();
        let tail = left
            .duration
            .checked_add(overlap)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let resolve = |warp: ClipTimeWarp| -> Result<Option<&CurveTrack>> {
            match (warp, override_warp) {
                (ClipTimeWarp::Curve(ScalarCurveRef(id)), Some((target, curve)))
                    if id == target =>
                {
                    Ok(Some(curve))
                }
                _ => self.resolve_warp(warp),
            }
        };
        left.validate_source_window(Tick::ZERO, tail, resolve(left.time_warp)?)?;
        right.validate_source_window(
            Tick(-overlap.0),
            right.duration,
            resolve(right.time_warp)?,
        )?;
        Ok(())
    }

    pub fn add_clip(&mut self, track: TrackId, mut clip: Clip) -> Result<ClipId> {
        self.validate_clip_source_bounds(&clip)?;
        self.validate_link(clip.link_group)?;
        let id = self.vacancies.clips.next(&self.clips)?;
        clip.id = id;
        let policy = self.clip_track(track)?.policy;
        let plan = self.plan_clip_index(self, track, policy, Some(id), Some(&clip))?;
        self.publish(Effects::DATA)?;
        self.update_clip_refs(None, Some(&clip));
        self.vacancies.clips.insert(&mut self.clips, clip);
        self.clip_owners.resize(self.clips.slot_count(), None);
        self.clip_owners[id.index() as usize] = Some(track);
        self.publish_clip_index(track, plan);
        Ok(id)
    }

    fn replacement_index(&self, track: TrackId, id: ClipId, clip: &Clip) -> Result<ClipIndexPlan> {
        self.clip_on_track(track, id)?;
        self.validate_clip_source_bounds(clip)?;
        self.validate_link(clip.link_group)?;
        self.plan_clip_index(
            self,
            track,
            self.clip_track(track)?.policy,
            Some(id),
            Some(clip),
        )
    }

    #[cfg(feature = "edit")]
    pub(crate) fn validate_clip_replacement(
        &self,
        track: TrackId,
        id: ClipId,
        clip: &Clip,
    ) -> Result<()> {
        self.replacement_index(track, id, clip).map(|_| ())
    }

    pub fn replace_clip(&mut self, track: TrackId, id: ClipId, mut clip: Clip) -> Result<()> {
        clip.id = id;
        let plan = self.replacement_index(track, id, &clip)?;
        let old = self.require_clip(id)?.clone();
        self.publish(Effects::DATA)?;
        self.update_clip_refs(Some(&old), Some(&clip));
        *self.clips.get_mut(id).expect("validated clip") = clip;
        self.publish_clip_index(track, plan);
        Ok(())
    }

    pub fn remove_clip(&mut self, track: TrackId, id: ClipId) -> Result<Clip> {
        self.clip_on_track(track, id)?;
        let policy = self.clip_track(track)?.policy;
        let plan = self.plan_clip_index(self, track, policy, Some(id), None)?;
        self.publish(Effects::DATA)?;
        self.clip_owners[id.index() as usize] = None;
        let clip = self
            .vacancies
            .clips
            .remove(&mut self.clips, id)
            .expect("validated clip");
        self.update_clip_refs(Some(&clip), None);
        self.publish_clip_index(track, plan);
        Ok(clip)
    }

    pub fn set_clip_placement_policy(
        &mut self,
        track: TrackId,
        policy: ClipPlacementPolicy,
    ) -> Result<()> {
        let plan = self.plan_clip_index(self, track, policy, None, None)?;
        self.publish(Effects::DATA)?;
        self.publish_clip_index(track, plan);
        Ok(())
    }

    pub fn transition(&self, id: TransitionId) -> Option<&CrossfadeEdge> {
        self.transitions.get(id)
    }

    pub fn crossfade(&self, track: TrackId, left: ClipId, right: ClipId) -> Option<&CrossfadeEdge> {
        self.transition(*self.transitions_by_pair.get(&(track, left, right))?)
    }

    pub fn set_transition_curve(&mut self, id: TransitionId, curve: TransitionCurve) -> Result<()> {
        let edge = self
            .transition(id)
            .ok_or(CoreError::InvalidHandle("transition"))?;
        let mut envelope = edge.envelope;
        envelope.phase.curve = curve.into();
        self.set_transition_envelope(id, envelope)
    }

    pub fn set_transition_envelope(
        &mut self,
        id: TransitionId,
        envelope: TransitionEnvelope,
    ) -> Result<()> {
        let edge = self
            .transition(id)
            .ok_or(CoreError::InvalidHandle("transition"))?;
        if envelope.rising_clip != edge.left_clip && envelope.rising_clip != edge.right_clip {
            return Err(CoreError::EditRejected(
                "rising clip must belong to the transition",
            ));
        }
        envelope.phase.validate()?;
        let track = edge.track;
        self.publish(Effects::DATA)?;
        self.transitions
            .get_mut(id)
            .expect("validated transition")
            .envelope = envelope;
        self.changed_track(track);
        Ok(())
    }

    pub(super) fn overlap_duration(&self, left: ClipId, right: ClipId) -> Result<Tick> {
        self.require_clip(left)?
            .range()?
            .intersection(self.require_clip(right)?.range()?)
            .map(TickRange::duration)
            .ok_or(CoreError::InvariantViolation("transition without overlap"))
    }

    pub fn marker_owner(&self, id: MarkerId) -> Option<TrackId> {
        self.marker(id)?;
        self.marker_owners[id.index() as usize]
    }

    pub fn marker(&self, id: MarkerId) -> Option<&Marker> {
        self.markers.get(id)
    }

    pub fn add_marker(&mut self, track: TrackId, mut marker: Marker) -> Result<MarkerId> {
        let id = self.vacancies.markers.next(&self.markers)?;
        marker.id = id;
        let planned = self.plan_markers(track, id, Some(&marker))?;
        self.publish(Effects::DATA)?;
        self.vacancies.markers.insert(&mut self.markers, marker);
        self.marker_owners.resize(self.markers.slot_count(), None);
        self.marker_owners[id.index() as usize] = Some(track);
        self.changed_track(track).kind = TrackKind::Marker(planned);
        Ok(id)
    }

    pub fn replace_marker(
        &mut self,
        track: TrackId,
        id: MarkerId,
        mut marker: Marker,
    ) -> Result<()> {
        self.require_marker_on_track(track, id)?;
        marker.id = id;
        let planned = self.plan_markers(track, id, Some(&marker))?;
        self.publish(Effects::DATA)?;
        *self.markers.get_mut(id).expect("validated marker") = marker;
        self.changed_track(track).kind = TrackKind::Marker(planned);
        Ok(())
    }

    pub fn remove_marker(&mut self, track: TrackId, id: MarkerId) -> Result<Marker> {
        self.require_marker_on_track(track, id)?;
        let planned = self.plan_markers(track, id, None)?;
        self.publish(Effects::DATA)?;
        self.marker_owners[id.index() as usize] = None;
        self.changed_track(track).kind = TrackKind::Marker(planned);
        Ok(self
            .vacancies
            .markers
            .remove(&mut self.markers, id)
            .expect("validated marker"))
    }

    pub fn link_group(&self, id: LinkGroupId) -> Option<&LinkGroup> {
        self.link_groups.get(id)
    }

    pub fn add_link_group(&mut self, members: &[ClipId]) -> Result<LinkGroupId> {
        let mut members = members.to_vec();
        members.sort_unstable();
        if members.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(CoreError::EditRejected("duplicate clip in link group"));
        }
        for &id in &members {
            if self.require_clip(id)?.link_group.is_some() {
                return Err(CoreError::EditRejected(
                    "clip already belongs to a link group",
                ));
            }
        }
        let id = self.vacancies.link_groups.next(&self.link_groups)?;
        self.publish(Effects::DATA)?;
        for &member in &members {
            self.clips
                .get_mut(member)
                .expect("validated member")
                .link_group = Some(id);
        }
        self.vacancies
            .link_groups
            .insert(&mut self.link_groups, LinkGroup { clips: members });
        Ok(id)
    }

    pub fn remove_link_group(&mut self, id: LinkGroupId) -> Result<LinkGroup> {
        self.validate_link(Some(id))?;
        self.publish(Effects::DATA)?;
        let group = self
            .vacancies
            .link_groups
            .remove(&mut self.link_groups, id)
            .expect("validated link group");
        for &member in &group.clips {
            self.clips
                .get_mut(member)
                .expect("live linked clip")
                .link_group = None;
        }
        Ok(group)
    }

    pub fn channel_group(&self, id: ChannelGroupId) -> Option<&ChannelGroup> {
        self.channel_groups.get(id)
    }

    /// Iterates all live `(ChannelGroupId, &ChannelGroup)` pairs in this document.
    pub fn channel_groups(&self) -> impl Iterator<Item = (ChannelGroupId, &ChannelGroup)> + '_ {
        self.channel_groups.iter()
    }

    /// Iterates every live channel group that references `track`.
    pub fn channel_groups_for_track(
        &self,
        track: TrackId,
    ) -> impl Iterator<Item = (ChannelGroupId, &ChannelGroup)> + '_ {
        self.channel_groups
            .iter()
            .filter(move |(_, group)| group.tracks().contains(&track))
    }

    /// Looks up the sparse [`super::KeyframeType`] of a committed key on any keyed track.
    pub fn key_type(&self, track: TrackId, key: crate::id::KeyId) -> super::KeyframeType {
        match self.track(track).map(TrackEntry::kind) {
            Some(TrackKind::Curve(c)) => c.key_type(key),
            Some(TrackKind::Quat(q)) => q.key_type(key),
            Some(TrackKind::Discrete(d)) => d.key_type(key),
            _ => super::KeyframeType::Keyframe,
        }
    }

    /// Document-level discrete payload display metadata table.
    pub fn payload_meta(&self) -> &PayloadMetaTable {
        &self.payload_meta
    }

    /// Resolves track-scoped payload metadata first, falling back to document-global metadata.
    pub fn resolve_payload_meta(
        &self,
        track: TrackId,
        payload: crate::id::PayloadId,
    ) -> Option<&PayloadMeta> {
        self.payload_meta.resolve(track, payload)
    }

    /// Inserts or updates a discrete payload metadata entry and publishes a data revision.
    pub fn upsert_payload_meta(
        &mut self,
        key: PayloadMetaKey,
        meta: PayloadMeta,
    ) -> Result<Option<PayloadMeta>> {
        if let PayloadMetaKey::Track(track, _) = key
            && !matches!(self.require_track(track)?.kind(), TrackKind::Discrete(_))
        {
            return Err(CoreError::TrackKindMismatch { track });
        }
        if self.payload_meta.get(key) == Some(&meta) {
            return Ok(Some(meta));
        }
        self.publish(Effects::DATA)?;
        Ok(self.payload_meta.upsert(key, meta))
    }

    /// Removes a discrete payload metadata entry if present and publishes a data revision.
    pub fn remove_payload_meta(&mut self, key: PayloadMetaKey) -> Result<Option<PayloadMeta>> {
        if self.payload_meta.get(key).is_none() {
            return Ok(None);
        }
        self.publish(Effects::DATA)?;
        Ok(self.payload_meta.remove(key))
    }

    /// Returns the unambiguous semantic [`ChannelRole`] of `track` if it belongs to channel
    /// groups that agree on a single role; returns `None` when absent or ambiguous across groups.
    pub fn channel_role(&self, track: TrackId) -> Option<ChannelRole> {
        if self.channel_groups.is_empty() {
            return None;
        }
        let mut found: Option<ChannelRole> = None;
        for (_, group) in self.channel_groups.iter() {
            if let Some(role) = group.role_of(track) {
                if let Some(previous) = found {
                    if previous != role {
                        return None;
                    }
                } else {
                    found = Some(role);
                }
            }
        }
        found
    }

    /// Returns `(inherited_muted, solo_eligible)` for `track` by walking self and ancestors.
    #[cfg(feature = "edit")]
    pub(crate) fn effective_mix_flags(&self, track: TrackId) -> (bool, bool) {
        let Some(entry) = self.track(track) else {
            return (false, false);
        };
        let flags = entry.properties().flags;
        let mut muted = flags.contains(TrackFlags::MUTE);
        let mut solo = flags.contains(TrackFlags::SOLO);
        for ancestor in self.ancestors_of(track) {
            if let Some(parent) = self.track(ancestor) {
                let pflags = parent.properties().flags;
                muted |= pflags.contains(TrackFlags::MUTE);
                solo |= pflags.contains(TrackFlags::SOLO);
            }
        }
        (muted, solo)
    }

    /// Iterates live channel groups in this document.
    #[cfg(feature = "edit")]
    pub(crate) fn channel_groups_iter(&self) -> impl Iterator<Item = &ChannelGroup> + '_ {
        self.channel_groups.iter().map(|(_, group)| group)
    }

    /// True when at least one non-muted leaf track is effectively solo-eligible under
    /// `EvalPolicy::playback()`'s `SoloActivation::Effective` + `SelfAndAncestors` rules.
    #[cfg(feature = "edit")]
    pub(crate) fn has_effective_solo(&self) -> bool {
        if !self.has_solo_track() {
            return false;
        }
        self.tracks().any(|(id, entry)| {
            if matches!(entry.kind(), TrackKind::Group) {
                return false;
            }
            let (muted, solo) = self.effective_mix_flags(id);
            solo && !muted
        })
    }

    pub fn add_channel_group(&mut self, group: ChannelGroup) -> Result<ChannelGroupId> {
        self.validate_channel_group(&group)?;
        self.vacancies.channel_groups.next(&self.channel_groups)?;
        self.publish(Effects::DATA)?;
        Ok(self
            .vacancies
            .channel_groups
            .insert(&mut self.channel_groups, group))
    }

    pub fn remove_channel_group(&mut self, id: ChannelGroupId) -> Result<ChannelGroup> {
        if !self.channel_groups.contains(id) {
            return Err(CoreError::InvalidHandle("channel group"));
        }
        self.publish(Effects::DATA)?;
        Ok(self
            .vacancies
            .channel_groups
            .remove(&mut self.channel_groups, id)
            .expect("validated channel group"))
    }

    pub(super) fn validate_channel_group(&self, group: &ChannelGroup) -> Result<()> {
        for (index, &track) in group.tracks().iter().enumerate() {
            self.curve_track(track)?;
            if group.tracks()[..index].contains(&track) {
                return Err(CoreError::EditRejected("duplicate curve in channel group"));
            }
        }
        Ok(())
    }

    pub(super) fn require_track(&self, track: TrackId) -> Result<&TrackEntry> {
        self.track(track).ok_or(CoreError::InvalidHandle("track"))
    }

    pub(crate) fn validate_move_parent(
        &self,
        track: TrackId,
        new_parent: Option<TrackId>,
    ) -> Result<()> {
        self.validate_parent(new_parent)?;
        if let Some(parent) = new_parent
            && (parent == track || self.ancestors_of(parent).any(|ancestor| ancestor == track))
        {
            return Err(CoreError::EditRejected("track hierarchy cycle"));
        }
        Ok(())
    }

    fn validate_parent(&self, parent: Option<TrackId>) -> Result<()> {
        if let Some(track) = parent
            && !matches!(self.require_track(track)?.kind(), TrackKind::Group)
        {
            return Err(CoreError::TrackKindMismatch { track });
        }
        Ok(())
    }

    pub(crate) fn siblings(&self, parent: Option<TrackId>) -> &[TrackId] {
        parent.map_or_else(
            || self.root_tracks(),
            |id| self.children_of(id).expect("validated track parent"),
        )
    }

    fn siblings_mut(&mut self, parent: Option<TrackId>) -> &mut Vec<TrackId> {
        if let Some(parent) = parent {
            &mut self.changed_track(parent).children
        } else {
            &mut self.root_tracks
        }
    }

    fn changed_track(&mut self, track: TrackId) -> &mut TrackEntry {
        let entry = self.tracks.get_mut(track).expect("validated track");
        entry.revision = self.publish_rev;
        entry
    }

    fn require_clip(&self, id: ClipId) -> Result<&Clip> {
        self.clip(id).ok_or(CoreError::InvalidHandle("clip"))
    }

    fn clip_on_track(&self, track: TrackId, id: ClipId) -> Result<&Clip> {
        self.clip_track(track)?;
        if self.clip_owner(id) != Some(track) {
            return Err(CoreError::InvalidHandle("clip on track"));
        }
        self.require_clip(id)
    }

    pub(crate) fn resolve_warp(&self, warp: ClipTimeWarp) -> Result<Option<&CurveTrack>> {
        match warp {
            ClipTimeWarp::Linear(_) => Ok(None),
            ClipTimeWarp::Curve(reference) => self.curve_track(reference.track_id()).map(Some),
        }
    }

    fn validate_link(&self, group: Option<LinkGroupId>) -> Result<()> {
        if group.is_some_and(|id| !self.link_groups.contains(id)) {
            return Err(CoreError::InvalidHandle("link group"));
        }
        Ok(())
    }

    fn update_clip_refs(&mut self, old: Option<&Clip>, new: Option<&Clip>) {
        let relink = old.and_then(|c| c.link_group) != new.and_then(|c| c.link_group);
        if let Some(clip) = old {
            if let ClipTimeWarp::Curve(ScalarCurveRef(track)) = clip.time_warp {
                let dependents = self
                    .warp_dependents
                    .get_mut(&track)
                    .expect("registered warp dependency");
                dependents.remove(&clip.id);
                if dependents.is_empty() {
                    self.warp_dependents.remove(&track);
                }
            }
            if let Some(group) = clip.link_group.filter(|_| relink) {
                self.link_groups
                    .get_mut(group)
                    .expect("live link group")
                    .clips
                    .retain(|&id| id != clip.id);
            }
        }
        if let Some(clip) = new {
            if let ClipTimeWarp::Curve(ScalarCurveRef(track)) = clip.time_warp {
                self.warp_dependents
                    .entry(track)
                    .or_default()
                    .insert(clip.id);
            }
            if let Some(group) = clip.link_group.filter(|_| relink) {
                let members = &mut self
                    .link_groups
                    .get_mut(group)
                    .expect("validated link group")
                    .clips;
                let index = members.partition_point(|&id| id < clip.id);
                members.insert(index, clip.id);
            }
        }
    }

    fn plan_clip_index(
        &self,
        original: &TimelineDoc,
        track: TrackId,
        policy: ClipPlacementPolicy,
        remove: Option<ClipId>,
        add: Option<&Clip>,
    ) -> Result<ClipIndexPlan> {
        let existing = self.clip_track(track)?;
        let mut intervals = Vec::with_capacity(existing.clips.len() + usize::from(add.is_some()));
        for &id in &existing.clips {
            if Some(id) != remove {
                intervals.push((id, self.require_clip(id)?.range()?));
            }
        }
        if let Some(clip) = add {
            intervals.push((clip.id, clip.range()?));
        }
        let (index, pairs) = ClipTrack::rebuild(policy, intervals)?;
        let mut refitted = Vec::new();
        for &(left_id, right_id) in &pairs {
            let resolve_clip = |id: ClipId| -> Result<&Clip> {
                if let Some(clip) = add.filter(|clip| clip.id == id) {
                    Ok(clip)
                } else {
                    self.require_clip(id)
                }
            };
            let left = resolve_clip(left_id)?;
            let right = resolve_clip(right_id)?;
            self.validate_crossfade_pair(left, right, None)?;
            // V1 curves stretch with the overlap. Leave independently authored domains intact.
            if let Some(edge) = original
                .crossfade(track, left_id, right_id)
                .or_else(|| original.crossfade(track, right_id, left_id))
                && edge.has_legacy_envelope(original.overlap_duration(left_id, right_id)?)
            {
                let duration = left
                    .range()?
                    .intersection(right.range()?)
                    .expect("validated overlap")
                    .duration();
                if duration != edge.envelope.phase.duration {
                    refitted.push((edge.id, duration));
                }
            }
        }
        let mut reversed = Vec::new();
        let removed: Vec<_> = self
            .transitions_by_pair
            .iter()
            .filter_map(|(&(owner, left, right), &id)| {
                if owner != track || pairs.binary_search(&(left, right)).is_ok() {
                    return None;
                }
                if pairs.binary_search(&(right, left)).is_ok() {
                    reversed.push(id);
                    return None;
                }
                Some(((owner, left, right), id))
            })
            .collect();
        let added: Vec<_> = pairs
            .into_iter()
            .filter(|&(left, right)| {
                !self.transitions_by_pair.contains_key(&(track, left, right))
                    && !self.transitions_by_pair.contains_key(&(track, right, left))
            })
            .collect();
        let reusable = removed
            .iter()
            .filter(|(_, id)| self.transitions.can_reuse_slot(*id))
            .count();
        let needed = added
            .len()
            .saturating_sub(reusable + self.transitions.free_count());
        if self.transitions.slot_count() as u64 + needed as u64 > u64::from(u32::MAX) + 1 {
            return Err(CoreError::ArithmeticOverflow);
        }
        Ok(ClipIndexPlan {
            reversed,
            refitted,
            index,
            removed,
            added,
        })
    }

    fn publish_clip_index(&mut self, track: TrackId, plan: ClipIndexPlan) {
        self.changed_track(track).kind = TrackKind::Clip(plan.index);
        for id in plan.reversed {
            let edge = self.transitions.get_mut(id).expect("retained transition");
            self.transitions_by_pair
                .remove(&(track, edge.left_clip, edge.right_clip));
            core::mem::swap(&mut edge.left_clip, &mut edge.right_clip);
            self.transitions_by_pair
                .insert((track, edge.left_clip, edge.right_clip), id);
        }
        for (id, duration) in plan.refitted {
            self.transitions
                .get_mut(id)
                .expect("retained transition")
                .envelope
                .phase
                .duration = duration;
        }
        for (pair, id) in plan.removed {
            self.transitions_by_pair.remove(&pair);
            self.vacancies.transitions.remove(&mut self.transitions, id);
        }
        for (left_clip, right_clip) in plan.added {
            let id = self
                .vacancies
                .transitions
                .next(&self.transitions)
                .expect("prevalidated transition capacity");
            let edge = CrossfadeEdge {
                id,
                track,
                left_clip,
                right_clip,
                envelope: TransitionEnvelope::from_legacy_curve(
                    self.overlap_duration(left_clip, right_clip)
                        .expect("validated overlap"),
                    TransitionCurve::Linear,
                    right_clip,
                )
                .expect("positive overlap"),
            };
            self.vacancies
                .transitions
                .insert(&mut self.transitions, edge);
            self.transitions_by_pair
                .insert((track, left_clip, right_clip), id);
        }
    }

    fn marker_ids(&self, track: TrackId) -> Result<&[MarkerId]> {
        match self.require_track(track)?.kind() {
            TrackKind::Marker(track) => Ok(&track.markers),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }

    fn require_marker_on_track(&self, track: TrackId, marker: MarkerId) -> Result<()> {
        self.marker_ids(track)?;
        if self.marker_owner(marker) == Some(track) {
            Ok(())
        } else {
            Err(CoreError::InvalidHandle("marker on track"))
        }
    }

    fn plan_markers(
        &self,
        track: TrackId,
        id: MarkerId,
        marker: Option<&Marker>,
    ) -> Result<super::MarkerTrack> {
        let mut markers = self.marker_ids(track)?.to_vec();
        markers.retain(|&key| key != id);
        if let Some(marker) = marker {
            TickRange::try_new(marker.range.start(), marker.range.duration())?;
            let position = markers.partition_point(|&key| {
                let existing = self.markers.get(key).expect("live marker");
                (existing.range.start(), key) < (marker.range.start(), id)
            });
            markers.insert(position, id);
        }
        let mut max_end = Vec::with_capacity(markers.len());
        let mut running = Tick::MIN;
        let mut has_ranges = false;
        for &key in &markers {
            let range = if key == id {
                marker.expect("inserted marker").range
            } else {
                self.markers.get(key).expect("live marker").range
            };
            has_ranges |= !range.is_empty();
            running = running.max(range.end());
            max_end.push(running);
        }
        Ok(super::MarkerTrack {
            markers,
            max_end,
            has_ranges,
        })
    }

    fn publish(&mut self, effects: Effects) -> Result<()> {
        let head = self
            .history_head
            .0
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let revision = self
            .publish_rev
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        self.invalidate_preview()?;
        self.history_head = HistoryHeadId(head);
        #[cfg(feature = "edit")]
        {
            self.restored_from = None;
        }
        self.publish_rev = revision;
        if effects.structure {
            self.revisions.structure = revision;
        }
        if effects.data {
            self.revisions.data = revision;
        }
        if effects.timebase {
            self.revisions.timebase = revision;
        }
        Ok(())
    }

    /// Invalidates the active lease and versioned preview caches.
    pub fn invalidate_preview(&mut self) -> Result<()> {
        let next = self
            .preview_seq
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        #[cfg(feature = "edit")]
        self.preview.invalidate();
        self.preview_seq = next;
        Ok(())
    }
}

struct ClipIndexPlan {
    reversed: Vec<TransitionId>,
    refitted: Vec<(TransitionId, Tick)>,
    index: ClipTrack,
    removed: Vec<(TransitionPair, TransitionId)>,
    added: Vec<(ClipId, ClipId)>,
}

pub(super) fn validate_timebase(timebase: &Timebase) -> Result<()> {
    FrameRate::try_new(timebase.frame_rate.num(), timebase.frame_rate.den())?;
    if timebase.ticks_per_second <= 0
        || timebase.ticks_per_second != timebase.tempo_map.ticks_per_second()
    {
        return Err(CoreError::InvalidMusicalMap(
            "inconsistent ticks per second",
        ));
    }
    let points = timebase.tempo_map.points();
    let signatures = timebase.time_sig_map.changes();
    if points.is_empty()
        || points.windows(2).any(|pair| pair[0].beat >= pair[1].beat)
        || signatures.is_empty()
        || signatures.windows(2).any(|pair| pair[0].bar >= pair[1].bar)
        || signatures
            .iter()
            .any(|change| change.numerator == 0 || !change.denominator.is_power_of_two())
    {
        return Err(CoreError::InvalidMusicalMap(
            "invalid tempo or meter order/domain",
        ));
    }
    for point in points {
        TempoPoint::try_new(point.beat, point.bpm, point.curve)?;
    }
    Ok(())
}

#[cfg(feature = "edit")]
impl TimelineDoc {
    pub const fn preview_limits(&self) -> super::preview::PreviewLimits {
        self.preview.limits()
    }

    pub fn set_preview_limits(&mut self, limits: super::preview::PreviewLimits) -> Result<()> {
        self.preview.set_limits(limits)
    }

    /// Validate the current projection without ending the lease.
    pub fn prepare_lease(
        &self,
        lease: crate::id::LeaseId,
    ) -> Result<crate::transaction::EditOutcome<crate::transaction::PreparedEdit>> {
        let delta = self.preview_delta(lease)?;
        crate::transaction::prepare(
            self,
            delta,
            Some(crate::id::PreviewStamp {
                lease,
                preview_seq: self.preview_seq,
            }),
        )
    }

    /// Consume a validated edit at the publication and Live sequence that produced it.
    pub fn publish_prepared(
        &mut self,
        edit: crate::transaction::PreparedEdit,
    ) -> Result<crate::transaction::EditOutcome<crate::transaction::AppliedDelta>> {
        crate::transaction::publish(self, edit)
    }

    pub fn apply_owned(
        &mut self,
        delta: crate::transaction::EditDelta,
    ) -> Result<crate::transaction::EditOutcome<crate::transaction::AppliedDelta>> {
        match crate::transaction::prepare(self, delta, None)? {
            crate::transaction::EditOutcome::NoChange => {
                Ok(crate::transaction::EditOutcome::NoChange)
            }
            crate::transaction::EditOutcome::Changed(edit) => self.publish_prepared(edit),
        }
    }
}
