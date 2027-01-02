use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use core::mem;

use crate::id::{
    ChannelGroupId, ClipId, LinkGroupId, MarkerId, SlotArena, SlotKey, TrackId, TransitionId,
};
use crate::model::{
    ChannelGroup, Clip, CrossfadeEdge, DiscreteKind, KeyframeType, LinkGroup, Marker, PayloadMeta,
    PayloadMetaKey, PayloadMetaTable, TrackEntry, TrackFlags,
};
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
    pub payload_meta: bool,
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
    Arena(Arena<TrackId, TrackEntry>, BTreeSet<TrackId>),
    Entries(Vec<(TrackId, TrackEntry)>),
}

/// Carries the allocator state with each changed arena so undo also restores vacancy order.
/// Key tracks retain exact `SoA` values, including already-normalized quaternion components.
#[derive(Clone, Debug)]
pub(super) struct StatePatch {
    tracks: Tracks,
    roots: Option<Vec<TrackId>>,
    layer_order: Option<Vec<TrackId>>,
    clips: Option<Clips>,
    markers: Option<OwnedArena<MarkerId, Marker>>,
    transitions: Option<Transitions>,
    links: Option<Arena<LinkGroupId, LinkGroup>>,
    channels: Option<Arena<ChannelGroupId, ChannelGroup>>,
    payload_meta: Option<PayloadMetaTable>,
    timebase: Option<Timebase>,
}

impl StatePatch {
    // A placement edit can replace the clip index and transitions together.
    // Adjacent full swaps of exactly the same storage cancel the intermediate
    // state. Track arena swaps have partial ownership and must stay ordered.
    fn same_storage(&self, next: &Self) -> bool {
        matches!((&self.tracks, &next.tracks), (Tracks::Entries(a), Tracks::Entries(b))
            if a.iter().map(|e| e.0).eq(b.iter().map(|e| e.0)))
            && self.roots.is_some() == next.roots.is_some()
            && self.layer_order.is_some() == next.layer_order.is_some()
            && self.clips.is_some() == next.clips.is_some()
            && self.markers.is_some() == next.markers.is_some()
            && self.transitions.is_some() == next.transitions.is_some()
            && self.links.is_some() == next.links.is_some()
            && self.channels.is_some() == next.channels.is_some()
            && self.payload_meta.is_some() == next.payload_meta.is_some()
            && self.timebase.is_some() == next.timebase.is_some()
    }

    pub fn from_track_entries(entries: Vec<(TrackId, TrackEntry)>) -> Self {
        Self {
            tracks: Tracks::Entries(entries),
            roots: None,
            layer_order: None,
            clips: None,
            markers: None,
            transitions: None,
            links: None,
            channels: None,
            payload_meta: None,
            timebase: None,
        }
    }

    pub fn from_staged(
        mut doc: TimelineDoc,
        changes: Changes,
        owned: &BTreeSet<TrackId>,
        dirty: &BTreeSet<TrackId>,
    ) -> Self {
        let tracks = if changes.track_arena {
            Tracks::Arena((doc.tracks, doc.vacancies.tracks), owned.clone())
        } else {
            // Only snapshot tracks that were both cloned into staging and actually mutated.
            // Read-only dependencies (e.g. clip warp curves read during media validation)
            // must not bloat Undo records or roll back monotonic TrackEntry revisions.
            Tracks::Entries(
                owned
                    .intersection(dirty)
                    .filter_map(|&id| doc.tracks.remove(id).map(|entry| (id, entry)))
                    .collect(),
            )
        };
        Self {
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
            payload_meta: changes.payload_meta.then_some(doc.payload_meta),
            timebase: changes.timebase.then_some(doc.timebase),
        }
    }

    fn exchange(&mut self, doc: &mut TimelineDoc) {
        match &mut self.tracks {
            Tracks::Arena(arena, owned) => {
                for (id, entry) in arena.0.iter_mut() {
                    if let Some(current) = doc.tracks.get_mut(id) {
                        if !owned.contains(&id) {
                            mem::swap(&mut current.kind, &mut entry.kind);
                            entry.revision = current.revision;
                            continue;
                        }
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
                    let prev_revision = current.revision;
                    mem::swap(entry, current);
                    current.revision = prev_revision;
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
        if let Some(meta) = &mut self.payload_meta {
            mem::swap(meta, &mut doc.payload_meta);
        }
        if let Some(timebase) = &mut self.timebase {
            mem::swap(timebase, &mut doc.timebase);
        }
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

use crate::Tick;
use crate::curve::{CurveModifier, CurveSmoothMode, Extrapolation, QuatInterp};
use crate::id::{KeyId, PayloadId};
use crate::model::{CurveKey, TrackKind, TrackProperties, TransitionEnvelope};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub smooth: CurveSmoothMode,
    pub pre: Extrapolation,
    pub post: Extrapolation,
    pub cyclic: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct QuatPoint {
    pub tick: Tick,
    pub quat: [f64; 4],
    pub interp: QuatInterp,
    pub derivatives: Option<[[f64; 4]; 2]>,
}

impl QuatPoint {
    pub fn read(track: &crate::model::QuatTrack, i: usize) -> Self {
        Self {
            tick: track.times[i],
            quat: track.quats[i],
            interp: track.interps[i],
            derivatives: track
                .in_tangents
                .get(i)
                .map(|&v| [v, track.out_tangents[i]]),
        }
    }

    fn exchange(&mut self, track: &mut crate::model::QuatTrack, id: KeyId) {
        let i = track.dense_index(id).expect("validated key");
        let old = Self::read(track, i);
        let to = restore_index(&track.times, i, self.tick);
        if i == to {
            track.times[i] = self.tick;
            track.quats[i] = self.quat;
            track.interps[i] = self.interp;
        } else {
            track.times.remove(i);
            track.quats.remove(i);
            track.interps.remove(i);
            track.times.insert(to, self.tick);
            track.quats.insert(to, self.quat);
            track.interps.insert(to, self.interp);
            track.keys.move_key(id, i, to);
        }
        if let Some([incoming, outgoing]) = self.derivatives {
            if track.in_tangents.is_empty() {
                track.in_tangents.resize(track.times.len(), [0.; 4]);
                track.out_tangents.resize(track.times.len(), [0.; 4]);
            }
            if i == to {
                track.in_tangents[i] = incoming;
                track.out_tangents[i] = outgoing;
            } else {
                track.in_tangents.remove(i);
                track.out_tangents.remove(i);
                track.in_tangents.insert(to, incoming);
                track.out_tangents.insert(to, outgoing);
            }
        } else {
            track.in_tangents.clear();
            track.out_tangents.clear();
        }
        *self = old;
    }
}

/// Each record holds the values to install. Exchange turns it into the inverse.
#[derive(Clone, Debug)]
pub(super) enum RestoreBatch {
    CurvePoints(TrackId, Vec<(usize, CurveKey)>),
    CurveSettings(TrackId, Settings),
    CurveDefault(TrackId, f64),
    ModifierSplice(TrackId, usize, usize, Vec<CurveModifier>),
    QuatPoints(TrackId, KeyId, QuatPoint),
    DiscretePoints(TrackId, KeyId, Tick, PayloadId),
    KeyTypes(TrackId, Vec<(KeyId, KeyframeType)>),
    DiscreteKind(TrackId, DiscreteKind),
    PayloadMetaEntry(PayloadMetaKey, Option<PayloadMeta>),
    TrackProperties(TrackId, TrackProperties),
    TrackFlags(TrackId, TrackFlags),
    SiblingMove(Option<TrackId>, usize, usize),
    Reparent(TrackId, Option<TrackId>, usize, Option<TrackId>, usize),
    MarkerValue(Marker),
    MarkerPlacement(TrackId, Marker),
    ClipFields(Clip),
    ClipSource(Clip),
    TransitionValue(TransitionId, TransitionEnvelope),
    LinkMembership(LinkGroupId, Option<LinkGroup>),
    ChannelGroupSlot(ChannelGroupId, Option<ChannelGroup>),
    TimebaseSwap(Timebase),
    Snapshot(alloc::boxed::Box<StatePatch>),
}

fn swap_slot<K: SlotKey, T>(
    arena: &mut SlotArena<K, T>,
    vacancies: &mut Vacancies<K>,
    id: K,
    value: &mut Option<T>,
) {
    if let Some(current) = arena.get_mut(id)
        && let Some(next) = value
    {
        mem::swap(current, next);
    } else if let Some(next) = value.take() {
        if let Some(i) = vacancies
            .0
            .iter()
            .position(|&k| k.into_raw_slot().index == id.into_raw_slot().index)
        {
            vacancies.0.remove(i);
        }
        assert!(arena.insert_at(id, next));
    } else {
        *value = vacancies.remove(arena, id);
    }
}

fn entry(doc: &mut TimelineDoc, id: TrackId) -> &mut TrackEntry {
    doc.tracks.get_mut(id).expect("validated restore track")
}

fn curve(doc: &mut TimelineDoc, id: TrackId) -> &mut crate::model::CurveTrack {
    let TrackKind::Curve(c) = &mut entry(doc, id).kind else {
        unreachable!("validated scalar track")
    };
    c
}

// A coalesced permutation can temporarily place two handles at the same
// tick. Only the final, already validated ordering is observable.
fn restore_index(times: &[Tick], from: usize, tick: Tick) -> usize {
    times.partition_point(|&t| t < tick) - usize::from(times[from] < tick)
}

impl RestoreBatch {
    /// Prepend a later inverse. Dense curve indices identify the same keys
    /// until a structural record changes the layout.
    pub(super) fn prepend(patch: &mut Vec<Self>, mut newer: Self) {
        use RestoreBatch as B;
        if let (B::Snapshot(next), Some(B::Snapshot(old))) = (&newer, patch.first())
            && old.same_storage(next)
        {
            return;
        }
        for old in patch.iter_mut() {
            match (&mut newer, &mut *old) {
                (B::Snapshot(_) | B::LinkMembership(..), _)
                | (_, B::Snapshot(_) | B::LinkMembership(..)) => break,
                (B::CurvePoints(a, points), B::CurvePoints(b, saved)) if a == b => {
                    points.retain(|p| saved.binary_search_by_key(&p.0, |s| s.0).is_err());
                    if !points.is_empty() {
                        saved.append(points);
                        saved.sort_unstable_by_key(|p| p.0);
                    }
                    return;
                }
                (B::QuatPoints(a, x, point), B::QuatPoints(b, y, _)) if a == b => {
                    if x == y {
                        return;
                    }
                    // The earliest point restores whether the whole track had
                    // derivative arrays. Earlier exchanges must preserve the
                    // other handles' derivatives until they have been captured.
                    point.derivatives.get_or_insert([[0.; 4]; 2]);
                }
                (B::DiscretePoints(a, x, ..), B::DiscretePoints(b, y, ..)) if a == b && x == y => {
                    return;
                }
                (B::ClipFields(a) | B::ClipSource(a), B::ClipFields(b) | B::ClipSource(b))
                    if a.id == b.id =>
                {
                    return;
                }
                (B::MarkerValue(a) | B::MarkerPlacement(_, a), B::MarkerPlacement(_, b))
                | (B::MarkerValue(a), B::MarkerValue(b))
                    if a.id == b.id =>
                {
                    return;
                }
                (B::MarkerPlacement(track, a), slot @ B::MarkerValue(_)) => {
                    if let B::MarkerValue(b) = slot
                        && a.id == b.id
                    {
                        *slot = B::MarkerPlacement(*track, b.clone());
                        return;
                    }
                }
                (B::TrackFlags(a, _), B::TrackFlags(b, _) | B::TrackProperties(b, _))
                | (B::TrackProperties(a, _), B::TrackProperties(b, _))
                | (B::CurveDefault(a, _), B::CurveDefault(b, _))
                | (B::CurveSettings(a, _), B::CurveSettings(b, _))
                | (B::DiscreteKind(a, _), B::DiscreteKind(b, _))
                    if a == b =>
                {
                    return;
                }
                (B::KeyTypes(a, next_entries), B::KeyTypes(b, saved)) if a == b => {
                    next_entries.retain(|&(k, _)| saved.binary_search_by_key(&k, |s| s.0).is_err());
                    if !next_entries.is_empty() {
                        saved.append(next_entries);
                        saved.sort_unstable_by_key(|s| s.0);
                    }
                    return;
                }
                (B::PayloadMetaEntry(a, _), B::PayloadMetaEntry(b, _)) if a == b => {
                    return;
                }
                (B::TrackProperties(a, props), B::TrackFlags(b, flags)) if a == b => {
                    props.flags = *flags;
                    *old = newer;
                    return;
                }
                (B::TransitionValue(a, _), B::TransitionValue(b, _)) if a == b => return,
                (
                    B::ModifierSplice(track, index, len, next),
                    B::ModifierSplice(other, start, count, saved),
                ) if track == other => {
                    // Inserts, removals and overlapping replacements change the
                    // correspondence between slots on either side of this edit.
                    if *len != next.len() || *count != saved.len() {
                        break;
                    }
                    if index == start && len == count {
                        return;
                    }
                    if *index < *start + *count && *start < *index + *len {
                        break;
                    }
                }
                (B::TimebaseSwap(_), B::TimebaseSwap(_)) => return,
                _ => {}
            }
        }
        patch.insert(0, newer);
    }

    pub fn exchange(&mut self, doc: &mut TimelineDoc) {
        match self {
            Self::Snapshot(patch) => patch.exchange(doc),
            Self::CurvePoints(track, points) => {
                let c = curve(doc, *track);
                for (index, key) in points {
                    let i = *index;
                    mem::swap(&mut c.times[i], &mut key.tick);
                    mem::swap(&mut c.values[i], &mut key.value);
                    mem::swap(&mut c.tangents[i], &mut key.tangent);
                    if let Some(v) = &mut key.pre_value {
                        let id = c.keys.dense_to_key[i];
                        let j = c
                            .pre_values
                            .binary_search_by_key(&id, |p| p.0)
                            .expect("stable incoming value");
                        mem::swap(v, &mut c.pre_values[j].1);
                    }
                    c.envelope.invalidate_spans(i.saturating_sub(1), i);
                }
            }
            Self::CurveDefault(track, value) => {
                mem::swap(&mut curve(doc, *track).default_value, value);
            }
            Self::CurveSettings(track, settings) => {
                let c = curve(doc, *track);
                mem::swap(&mut c.smooth_mode, &mut settings.smooth);
                mem::swap(&mut c.pre_extrapolation, &mut settings.pre);
                mem::swap(&mut c.post_extrapolation, &mut settings.post);
                mem::swap(&mut c.cyclic_handles, &mut settings.cyclic);
            }
            Self::ModifierSplice(track, index, len, values) => {
                let modifiers = &mut curve(doc, *track).modifiers;
                let end = *index + *len;
                *len = values.len();
                *values = modifiers.splice(*index..end, mem::take(values)).collect();
            }
            Self::QuatPoints(track, id, key) => {
                let TrackKind::Quat(q) = &mut entry(doc, *track).kind else {
                    unreachable!()
                };
                key.exchange(q, *id);
            }
            Self::DiscretePoints(track, id, tick, payload) => {
                let TrackKind::Discrete(d) = &mut entry(doc, *track).kind else {
                    unreachable!()
                };
                let i = d.dense_index(*id).expect("validated key");
                let old = (d.times[i], d.payloads[i]);
                let to = restore_index(&d.times, i, *tick);
                if to == i {
                    d.times[i] = *tick;
                    d.payloads[i] = *payload;
                } else {
                    d.times.remove(i);
                    d.payloads.remove(i);
                    d.times.insert(to, *tick);
                    d.payloads.insert(to, *payload);
                    d.keys.move_key(*id, i, to);
                }
                (*tick, *payload) = old;
            }
            Self::KeyTypes(track, entries) => {
                let kind = &mut entry(doc, *track).kind;
                for (id, next) in entries {
                    let prev = match kind {
                        TrackKind::Curve(c) => {
                            let old = c.key_type(*id);
                            c.set_key_type(*id, *next).expect("validated key");
                            old
                        }
                        TrackKind::Quat(q) => {
                            let old = q.key_type(*id);
                            q.set_key_type(*id, *next).expect("validated key");
                            old
                        }
                        TrackKind::Discrete(d) => {
                            let old = d.key_type(*id);
                            d.set_key_type(*id, *next).expect("validated key");
                            old
                        }
                        _ => unreachable!("validated keyed track"),
                    };
                    *next = prev;
                }
            }
            Self::DiscreteKind(track, kind) => {
                let TrackKind::Discrete(d) = &mut entry(doc, *track).kind else {
                    unreachable!("validated discrete track")
                };
                mem::swap(&mut d.kind, kind);
            }
            Self::PayloadMetaEntry(key, value) => {
                let prev = match value.take() {
                    Some(next) => doc.payload_meta.upsert(*key, next),
                    None => doc.payload_meta.remove(*key),
                };
                *value = prev;
            }
            Self::TrackFlags(track, _) | Self::TrackProperties(track, _) => {
                let props = &mut entry(doc, *track).properties;
                let old = props.flags.contains(TrackFlags::SOLO);
                match self {
                    Self::TrackProperties(_, p) => mem::swap(props, p),
                    Self::TrackFlags(_, flags) => mem::swap(&mut props.flags, flags),
                    _ => unreachable!(),
                }
                let new = props.flags.contains(TrackFlags::SOLO);
                doc.solo_track_count = doc.solo_track_count - u32::from(old) + u32::from(new);
            }
            Self::SiblingMove(parent, from, to) => {
                let siblings = doc.siblings_mut(*parent);
                let id = siblings.remove(*from);
                siblings.insert(*to, id);
                mem::swap(from, to);
            }
            Self::Reparent(id, old, from, new, to) => {
                doc.siblings_mut(*old).remove(*from);
                doc.siblings_mut(*new).insert(*to, *id);
                entry(doc, *id).parent = *new;
                mem::swap(old, new);
                mem::swap(from, to);
            }
            Self::MarkerValue(marker) => {
                mem::swap(doc.markers.get_mut(marker.id).expect("live marker"), marker);
            }
            Self::MarkerPlacement(track, marker) => {
                let id = marker.id;
                mem::swap(doc.markers.get_mut(id).expect("live marker"), marker);
                let TrackKind::Marker(index) =
                    &mut doc.tracks.get_mut(*track).expect("live track").kind
                else {
                    unreachable!()
                };
                let range = |key: MarkerId| doc.markers.get(key).expect("live marker").range;
                index.markers.retain(|&k| k != id);
                let pos = index
                    .markers
                    .partition_point(|&k| (range(k).start(), k) < (range(id).start(), id));
                index.markers.insert(pos, id);
                let mut end = Tick::MIN;
                index.has_ranges = false;
                for (&key, bound) in index.markers.iter().zip(&mut index.max_end) {
                    let r = range(key);
                    end = end.max(r.end());
                    *bound = end;
                    index.has_ranges |= !r.is_empty();
                }
            }
            Self::ClipFields(clip) | Self::ClipSource(clip) => {
                let old = doc.require_clip(clip.id).expect("live clip").clone();
                if old.time_warp != clip.time_warp || old.link_group != clip.link_group {
                    doc.update_clip_refs(Some(&old), Some(clip));
                }
                mem::swap(doc.clips.get_mut(clip.id).expect("live clip"), clip);
            }
            Self::TransitionValue(id, envelope) => mem::swap(
                &mut doc.transitions.get_mut(*id).expect("live edge").envelope,
                envelope,
            ),
            Self::LinkMembership(id, group) => {
                if let Some(old) = doc.link_groups.get(*id) {
                    for &clip in &old.clips {
                        doc.clips.get_mut(clip).expect("member").link_group = None;
                    }
                }
                if let Some(new) = group.as_ref() {
                    for &clip in &new.clips {
                        doc.clips.get_mut(clip).expect("member").link_group = Some(*id);
                    }
                }
                swap_slot(
                    &mut doc.link_groups,
                    &mut doc.vacancies.link_groups,
                    *id,
                    group,
                );
            }
            Self::ChannelGroupSlot(id, group) => swap_slot(
                &mut doc.channel_groups,
                &mut doc.vacancies.channel_groups,
                *id,
                group,
            ),
            Self::TimebaseSwap(timebase) => mem::swap(&mut doc.timebase, timebase),
        }
    }
}

/// Owned heap storage only. Private arena and tree buffers are estimated
/// from their logical slot counts, including vacancies and secondary indices.
pub(super) trait HeapFootprint {
    fn heap_bytes(&self) -> usize;
}

impl<T> HeapFootprint for Vec<T> {
    fn heap_bytes(&self) -> usize {
        self.capacity() * size_of::<T>()
    }
}

impl<K: SlotKey, T> HeapFootprint for SlotArena<K, T> {
    fn heap_bytes(&self) -> usize {
        self.slot_count() * size_of::<(u32, u32, Option<T>)>()
            + self.free_count() * size_of::<u32>()
    }
}

impl<K: SlotKey, T> HeapFootprint for Arena<K, T> {
    fn heap_bytes(&self) -> usize {
        self.0.heap_bytes() + self.1.0.heap_bytes()
    }
}

impl HeapFootprint for crate::model::arena::KeyIndex {
    fn heap_bytes(&self) -> usize {
        self.dense_to_key.heap_bytes() + self.key_slots.heap_bytes() + self.vacancies.0.heap_bytes()
    }
}

impl HeapFootprint for TrackEntry {
    fn heap_bytes(&self) -> usize {
        self.properties.name.capacity()
            + self.children.heap_bytes()
            + match &self.kind {
                TrackKind::Group => 0,
                TrackKind::Curve(c) => {
                    c.keys.heap_bytes()
                        + c.times.heap_bytes()
                        + c.values.heap_bytes()
                        + c.tangents.heap_bytes()
                        + c.pre_values.heap_bytes()
                        + c.key_types.heap_bytes()
                        + c.modifiers.heap_bytes()
                        + c.envelope.retained_bytes()
                }
                TrackKind::Quat(q) => {
                    q.keys.heap_bytes()
                        + q.times.heap_bytes()
                        + q.quats.heap_bytes()
                        + q.interps.heap_bytes()
                        + q.in_tangents.heap_bytes()
                        + q.out_tangents.heap_bytes()
                        + q.key_types.heap_bytes()
                }
                TrackKind::Discrete(d) => {
                    d.keys.heap_bytes()
                        + d.times.heap_bytes()
                        + d.payloads.heap_bytes()
                        + d.key_types.heap_bytes()
                }
                TrackKind::Clip(c) => {
                    c.clips.heap_bytes()
                        + c.starts.heap_bytes()
                        + c.ends.heap_bytes()
                        + c.max_end.heap_bytes()
                }
                TrackKind::Marker(m) => m.markers.heap_bytes() + m.max_end.heap_bytes(),
            }
    }
}

impl HeapFootprint for Timebase {
    fn heap_bytes(&self) -> usize {
        // Tempo segments and meter prefixes are built once per authored point.
        let tempo = self.tempo_map.points();
        let meter = self.time_sig_map.changes();
        size_of_val(tempo)
            + tempo.len() * size_of::<(crate::TickReal, Option<[f64; 3]>)>()
            + size_of_val(meter)
            + meter.len()
                * (size_of::<(i128, i128)>() + size_of::<f64>() + size_of::<(i128, f64)>())
    }
}

impl HeapFootprint for StatePatch {
    fn heap_bytes(&self) -> usize {
        let mut bytes = match &self.tracks {
            Tracks::Entries(entries) => {
                entries.heap_bytes() + entries.iter().map(|(_, e)| e.heap_bytes()).sum::<usize>()
            }
            Tracks::Arena(arena, owned) => {
                arena.heap_bytes()
                    + owned.len() * size_of::<TrackId>()
                    + arena.0.iter().map(|(_, e)| e.heap_bytes()).sum::<usize>()
            }
        };
        for ids in [&self.roots, &self.layer_order].into_iter().flatten() {
            bytes += ids.heap_bytes();
        }
        if let Some(((arena, owners), dependents)) = &self.clips {
            bytes += arena.heap_bytes()
                + owners.heap_bytes()
                + dependents.len() * size_of::<(TrackId, BTreeSet<ClipId>)>()
                + dependents
                    .values()
                    .map(|ids| ids.len() * size_of::<ClipId>())
                    .sum::<usize>();
        }
        if let Some((arena, owners)) = &self.markers {
            bytes += arena.heap_bytes()
                + owners.heap_bytes()
                + arena
                    .0
                    .iter()
                    .map(|(_, m)| m.label.capacity())
                    .sum::<usize>();
        }
        if let Some((arena, pairs)) = &self.transitions {
            bytes += arena.heap_bytes() + pairs.len() * size_of::<(TransitionPair, TransitionId)>();
        }
        if let Some(arena) = &self.links {
            bytes += arena.heap_bytes()
                + arena
                    .0
                    .iter()
                    .map(|(_, g)| g.clips.heap_bytes())
                    .sum::<usize>();
        }
        bytes
            + self.channels.as_ref().map_or(0, HeapFootprint::heap_bytes)
            + self
                .payload_meta
                .as_ref()
                .map_or(0, crate::model::PayloadMetaTable::retained_bytes)
            + self.timebase.as_ref().map_or(0, HeapFootprint::heap_bytes)
    }
}

impl HeapFootprint for RestoreBatch {
    fn heap_bytes(&self) -> usize {
        match self {
            Self::CurvePoints(_, points) => points.heap_bytes(),
            Self::KeyTypes(_, entries) => entries.heap_bytes(),
            Self::PayloadMetaEntry(_, Some(meta)) => meta.label.capacity(),
            Self::ModifierSplice(_, _, _, values) => values.heap_bytes(),
            Self::TrackProperties(_, properties) => properties.name.capacity(),
            Self::MarkerValue(marker) | Self::MarkerPlacement(_, marker) => marker.label.capacity(),
            Self::LinkMembership(_, Some(group)) => group.clips.heap_bytes(),
            Self::TimebaseSwap(timebase) => timebase.heap_bytes(),
            Self::Snapshot(state) => size_of::<StatePatch>() + state.heap_bytes(),
            _ => 0,
        }
    }
}
