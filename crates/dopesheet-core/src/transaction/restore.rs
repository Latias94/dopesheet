use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use core::mem;

use crate::id::{
    ChannelGroupId, ClipId, LinkGroupId, MarkerId, SlotArena, SlotKey, TrackId, TransitionId,
};
use crate::model::{ChannelGroup, Clip, CrossfadeEdge, LinkGroup, Marker, TrackEntry, TrackFlags};
use crate::time::Timebase;

use super::super::{TimelineDoc, TransitionPair, Vacancies};

#[derive(Clone, Copy, Default)]
pub(super) struct Changes {
    pub track_arena: bool,
    pub roots: bool,
    pub clips: bool,
    pub markers: bool,
    pub transitions: bool,
    pub links: bool,
    pub channels: bool,
    pub timebase: bool,
}

type Arena<K, T> = (SlotArena<K, T>, Vacancies<K>);
type OwnedArena<K, T> = (Arena<K, T>, Vec<Option<TrackId>>);
type Clips = (
    OwnedArena<ClipId, Clip>,
    BTreeMap<TrackId, BTreeSet<ClipId>>,
);
type Transitions = (
    Arena<TransitionId, CrossfadeEdge>,
    BTreeMap<TransitionPair, TransitionId>,
);

#[derive(Clone, Debug)]
enum Tracks {
    Arena(Arena<TrackId, TrackEntry>),
    Entries(Vec<(TrackId, TrackEntry)>),
}

/// Carries the allocator state with each changed arena so undo also restores vacancy order.
/// Key tracks retain exact `SoA` values, including already-normalized quaternion components.
#[derive(Clone, Debug)]
pub(super) struct StatePatch {
    pub dirty: BTreeSet<TrackId>,
    tracks: Tracks,
    roots: Option<Vec<TrackId>>,
    layer_order: Option<Vec<TrackId>>,
    clips: Option<Clips>,
    markers: Option<OwnedArena<MarkerId, Marker>>,
    transitions: Option<Transitions>,
    links: Option<Arena<LinkGroupId, LinkGroup>>,
    channels: Option<Arena<ChannelGroupId, ChannelGroup>>,
    timebase: Option<Timebase>,
}

impl StatePatch {
    pub fn from_track_entries(
        dirty: BTreeSet<TrackId>,
        entries: Vec<(TrackId, TrackEntry)>,
    ) -> Self {
        Self {
            dirty,
            tracks: Tracks::Entries(entries),
            roots: None,
            layer_order: None,
            clips: None,
            markers: None,
            transitions: None,
            links: None,
            channels: None,
            timebase: None,
        }
    }

    pub fn from_staged(mut doc: TimelineDoc, changes: Changes, dirty: BTreeSet<TrackId>) -> Self {
        let tracks = if changes.track_arena {
            Tracks::Arena((doc.tracks, doc.vacancies.tracks))
        } else {
            Tracks::Entries(
                dirty
                    .iter()
                    .filter_map(|&id| doc.tracks.remove(id).map(|entry| (id, entry)))
                    .collect(),
            )
        };
        Self {
            dirty,
            tracks,
            layer_order: changes.track_arena.then_some(doc.explicit_layer_order),
            roots: changes.roots.then_some(doc.root_tracks),
            clips: changes.clips.then_some((
                ((doc.clips, doc.vacancies.clips), doc.clip_owners),
                doc.warp_dependents,
            )),
            markers: changes
                .markers
                .then_some(((doc.markers, doc.vacancies.markers), doc.marker_owners)),
            transitions: changes.transitions.then_some((
                (doc.transitions, doc.vacancies.transitions),
                doc.transitions_by_pair,
            )),
            links: changes
                .links
                .then_some((doc.link_groups, doc.vacancies.link_groups)),
            channels: changes
                .channels
                .then_some((doc.channel_groups, doc.vacancies.channel_groups)),
            timebase: changes.timebase.then_some(doc.timebase),
        }
    }

    pub fn exchange(mut self, doc: &mut TimelineDoc) -> Self {
        match &mut self.tracks {
            Tracks::Arena(arena) => {
                for (id, entry) in arena.0.iter_mut() {
                    if let Some(current) = doc.tracks.get(id) {
                        entry.revision = current.revision;
                        sync_track_key_high_water(entry, current);
                    }
                }
                swap_arena(arena, &mut doc.tracks, &mut doc.vacancies.tracks);
                doc.recompute_solo_track_count();
            }
            Tracks::Entries(entries) => {
                for (id, entry) in entries {
                    let current = doc.tracks.get_mut(*id).expect("validated restore track");
                    let old_solo = current.properties.flags.contains(TrackFlags::SOLO);
                    let new_solo = entry.properties.flags.contains(TrackFlags::SOLO);
                    mem::swap(entry, current);
                    sync_track_key_high_water(current, entry);
                    match (old_solo, new_solo) {
                        (false, true) => doc.solo_track_count += 1,
                        (true, false) => {
                            doc.solo_track_count = doc.solo_track_count.saturating_sub(1);
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some(order) = &mut self.layer_order {
            mem::swap(order, &mut doc.explicit_layer_order);
        }
        if let Some(roots) = &mut self.roots {
            mem::swap(roots, &mut doc.root_tracks);
        }
        if let Some(((arena, owners), dependents)) = &mut self.clips {
            mem::swap(owners, &mut doc.clip_owners);
            swap_arena(arena, &mut doc.clips, &mut doc.vacancies.clips);
            mem::swap(dependents, &mut doc.warp_dependents);
        }
        if let Some((arena, owners)) = &mut self.markers {
            mem::swap(owners, &mut doc.marker_owners);
            swap_arena(arena, &mut doc.markers, &mut doc.vacancies.markers);
        }
        if let Some((arena, pairs)) = &mut self.transitions {
            swap_arena(arena, &mut doc.transitions, &mut doc.vacancies.transitions);
            mem::swap(pairs, &mut doc.transitions_by_pair);
        }
        if let Some(arena) = &mut self.links {
            swap_arena(arena, &mut doc.link_groups, &mut doc.vacancies.link_groups);
        }
        if let Some(arena) = &mut self.channels {
            swap_arena(
                arena,
                &mut doc.channel_groups,
                &mut doc.vacancies.channel_groups,
            );
        }
        if let Some(timebase) = &mut self.timebase {
            mem::swap(timebase, &mut doc.timebase);
        }
        self
    }
}

fn sync_track_key_high_water(dst: &mut TrackEntry, src: &TrackEntry) {
    use crate::model::TrackKind;

    match (&mut dst.kind, &src.kind) {
        (TrackKind::Curve(dst_curve), TrackKind::Curve(src_curve)) => {
            dst_curve
                .keys
                .key_slots
                .sync_high_water_from(&src_curve.keys.key_slots);
        }
        (TrackKind::Quat(dst_quat), TrackKind::Quat(src_quat)) => {
            dst_quat
                .keys
                .key_slots
                .sync_high_water_from(&src_quat.keys.key_slots);
        }
        (TrackKind::Discrete(dst_disc), TrackKind::Discrete(src_disc)) => {
            dst_disc
                .keys
                .key_slots
                .sync_high_water_from(&src_disc.keys.key_slots);
        }
        _ => {}
    }
}

fn swap_arena<K: SlotKey, T>(
    patch: &mut Arena<K, T>,
    arena: &mut SlotArena<K, T>,
    vacancies: &mut Vacancies<K>,
) {
    mem::swap(&mut patch.0, arena);
    mem::swap(&mut patch.1, vacancies);
    arena.sync_high_water_from(&patch.0);
}
