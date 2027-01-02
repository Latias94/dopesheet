//! Owned publication damage and its borrowed view.

use alloc::{collections::BTreeMap, vec::Vec};
use core::ops::{BitAnd, BitOr, BitOrAssign};

use super::{EditOp, SelectionRemap};
use crate::{
    PublicationStamp, Tick, TickRange, TrackId,
    model::{Clip, CrossfadeEdge, CurveKey, TimelineDoc, TrackEntry, TrackKind},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrackChangeMask(u32);

impl TrackChangeMask {
    pub const NAME: Self = Self(1 << 0);
    pub const FLAGS: Self = Self(1 << 1);
    pub const UNIT: Self = Self(1 << 2);
    pub const HIERARCHY: Self = Self(1 << 3);
    pub const KEY_TIME: Self = Self(1 << 4);
    pub const KEY_VALUE: Self = Self(1 << 5);
    pub const TANGENT: Self = Self(1 << 6);
    pub const INTERPOLATION: Self = Self(1 << 7);
    pub const MODIFIERS: Self = Self(1 << 8);
    pub const CLIP_PLACEMENT: Self = Self(1 << 9);
    pub const MEDIA_MAPPING: Self = Self(1 << 10);
    pub const TRANSITION: Self = Self(1 << 11);
    pub const MARKER: Self = Self(1 << 12);
    pub const LINK_MEMBERSHIP: Self = Self(1 << 13);
    pub const CHANNEL_GROUP: Self = Self(1 << 14);
    pub const BINDING: Self = Self(1 << 15);
    pub const KEY_METADATA: Self = Self(1 << 16);
    pub const ALL: Self = Self((1 << 17) - 1);

    pub const fn empty() -> Self {
        Self(0)
    }
    pub const fn bits(self) -> u32 {
        self.0
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub const fn contains(self, mask: Self) -> bool {
        self.0 & mask.0 == mask.0
    }
    pub const fn intersects(self, mask: Self) -> bool {
        self.0 & mask.0 != 0
    }
}

impl BitOr for TrackChangeMask {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for TrackChangeMask {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for TrackChangeMask {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimeDamage {
    #[default]
    None,
    Point(Tick),
    Range(TickRange),
    WholeTrack,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackChange {
    pub track: TrackId,
    pub mask: TrackChangeMask,
    pub before: TimeDamage,
    pub after: TimeDamage,
}

/// Indices are sibling positions. A missing index denotes an absent track.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RowDelta {
    pub track: TrackId,
    pub old_parent: Option<TrackId>,
    pub new_parent: Option<TrackId>,
    pub old_index: Option<usize>,
    pub new_index: Option<usize>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChangeSet {
    pub tracks: Vec<TrackChange>,
    pub rows: Vec<RowDelta>,
    pub selection: SelectionRemap,
    pub timebase_changed: bool,
    pub payload_meta_changed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangeScope<'a> {
    pub before: PublicationStamp,
    pub after: PublicationStamp,
    pub changes: &'a ChangeSet,
}

fn position(doc: &TimelineDoc, track: TrackId) -> (Option<TrackId>, Option<usize>) {
    let Some(entry) = doc.track(track) else {
        return (None, None);
    };
    let parent = entry.parent();
    (
        parent,
        doc.siblings(parent).iter().position(|&id| id == track),
    )
}

impl From<TickRange> for TimeDamage {
    fn from(range: TickRange) -> Self {
        if range.is_empty() {
            Self::Point(range.start())
        } else {
            Self::Range(range)
        }
    }
}

impl TrackChange {
    fn merge(&mut self, mask: TrackChangeMask, before: TimeDamage, after: TimeDamage) {
        if mask.is_empty() {
            return;
        }
        self.mask |= mask;
        self.before.include(before);
        self.after.include(after);
    }

    fn curve_point(&mut self, old: CurveKey, next: CurveKey) {
        use TrackChangeMask as Mask;
        let mut mask = Mask::empty();
        if old.tick != next.tick {
            mask |= Mask::KEY_TIME;
        }
        if old.value.to_bits() != next.value.to_bits()
            || old.pre_value.map(f64::to_bits) != next.pre_value.map(f64::to_bits)
        {
            mask |= Mask::KEY_VALUE;
        }
        if old.tangent.tangent_mode != next.tangent.tangent_mode
            || old.tangent.flags != next.tangent.flags
            || super::tangent_bits(old) != super::tangent_bits(next)
        {
            mask |= Mask::TANGENT;
        }
        if old.tangent.interpolation != next.tangent.interpolation {
            mask |= Mask::INTERPOLATION;
        }
        self.merge(
            mask,
            TimeDamage::Point(old.tick),
            TimeDamage::Point(next.tick),
        );
    }
}

fn clip_damage(clip: &Clip) -> TimeDamage {
    clip.range()
        .map_or(TimeDamage::WholeTrack, TimeDamage::from)
}

fn transition_damage(doc: &TimelineDoc, edge: &CrossfadeEdge) -> TimeDamage {
    let range = |id| doc.clip(id)?.range().ok();
    range(edge.left_clip)
        .and_then(|left| left.intersection(range(edge.right_clip)?))
        .map_or(TimeDamage::WholeTrack, TimeDamage::Range)
}

impl ChangeSet {
    /// Compose inverse damage from a newer publication back to the first edit.
    pub(crate) fn prepend(&mut self, newer: Self) {
        self.timebase_changed |= newer.timebase_changed;
        self.payload_meta_changed |= newer.payload_meta_changed;
        for change in newer.tracks {
            match self.tracks.binary_search_by_key(&change.track, |c| c.track) {
                Ok(i) => self.tracks[i].merge(change.mask, change.before, change.after),
                Err(i) => self.tracks.insert(i, change),
            }
        }
        for row in newer.rows {
            if let Some(old) = self.rows.iter_mut().find(|r| r.track == row.track) {
                old.old_parent = row.old_parent;
                old.old_index = row.old_index;
            } else {
                self.rows.push(row);
            }
        }
    }

    #[inline(never)]
    pub(crate) fn before_edit(
        doc: &TimelineDoc,
        ops: &[EditOp],
        dirty: &[TrackId],
        structure: bool,
        timebase_changed: bool,
    ) -> Self {
        use TimeDamage::{Point, WholeTrack};
        use TrackChangeMask as Mask;
        let keys = Mask::KEY_TIME | Mask::KEY_VALUE | Mask::TANGENT | Mask::INTERPOLATION;
        let mut tracks = BTreeMap::<TrackId, TrackChange>::new();
        let mut hierarchy = false;
        let mut payload_meta_changed = false;
        let mut add = |track, mask, before, after| {
            tracks
                .entry(track)
                .or_insert(TrackChange {
                    track,
                    mask: Mask::empty(),
                    before: TimeDamage::None,
                    after: TimeDamage::None,
                })
                .merge(mask, before, after);
        };
        for op in ops {
            let (track, mask) = match op {
                EditOp::UpdateCurveKey { track, .. } | EditOp::UpdateCurveKeys { track, .. } => {
                    let Ok(curve) = doc.curve_track(*track) else {
                        continue;
                    };
                    let mut change = TrackChange {
                        track: *track,
                        mask: Mask::empty(),
                        before: TimeDamage::None,
                        after: TimeDamage::None,
                    };
                    let mut point = |id, key| {
                        if let Some(old) = curve.key(id) {
                            change.curve_point(old, key);
                        }
                    };
                    match op {
                        EditOp::UpdateCurveKey { id, key, .. } => point(*id, *key),
                        EditOp::UpdateCurveKeys { changes, .. } => {
                            for &(id, key) in changes {
                                point(id, key);
                            }
                        }
                        _ => unreachable!(),
                    }
                    add(*track, change.mask, change.before, change.after);
                    continue;
                }
                EditOp::InsertCurveKey { track, key } => {
                    add(*track, keys, TimeDamage::None, Point(key.tick));
                    continue;
                }
                EditOp::RemoveCurveKey { track, id } => {
                    if let Some(old) = doc.curve_track(*track).ok().and_then(|c| c.key(*id)) {
                        add(*track, keys, Point(old.tick), TimeDamage::None);
                    }
                    continue;
                }
                EditOp::SetCurveTrackKeys { track, .. }
                | EditOp::ReplaceCurveRange { track, .. } => (*track, keys),
                EditOp::InsertQuatKey { track, tick, .. }
                | EditOp::InsertQuatHermiteKey { track, tick, .. } => {
                    add(*track, keys, TimeDamage::None, Point(*tick));
                    continue;
                }
                EditOp::UpdateQuatKey {
                    track,
                    id,
                    tick,
                    quat,
                    interp,
                }
                | EditOp::UpdateQuatHermiteKey {
                    track,
                    id,
                    tick,
                    quat,
                    interp,
                    ..
                } => {
                    if let Some(TrackKind::Quat(q)) = doc.track(*track).map(TrackEntry::kind)
                        && let Some(i) = q.dense_index(*id)
                    {
                        let mut mask = Mask::empty();
                        if q.times()[i] != *tick {
                            mask |= Mask::KEY_TIME;
                        }
                        if q.quats()[i].map(f64::to_bits) != quat.map(f64::to_bits) {
                            mask |= Mask::KEY_VALUE;
                        }
                        if q.interps()[i] != *interp {
                            mask |= Mask::INTERPOLATION;
                        }
                        if let EditOp::UpdateQuatHermiteKey {
                            in_tangent,
                            out_tangent,
                            ..
                        } = op
                        {
                            let differs = |values: &[[f64; 4]], next: [f64; 4]| {
                                values.get(i).copied().unwrap_or_default().map(f64::to_bits)
                                    != next.map(f64::to_bits)
                            };
                            if differs(q.in_tangents(), *in_tangent)
                                || differs(q.out_tangents(), *out_tangent)
                            {
                                mask |= Mask::TANGENT;
                            }
                        }
                        add(*track, mask, Point(q.times()[i]), Point(*tick));
                    }
                    continue;
                }
                EditOp::RemoveQuatKey { track, id } => {
                    if let Some(TrackKind::Quat(q)) = doc.track(*track).map(TrackEntry::kind)
                        && let Some(i) = q.dense_index(*id)
                    {
                        add(*track, keys, Point(q.times()[i]), TimeDamage::None);
                    }
                    continue;
                }
                EditOp::InsertDiscreteKey { track, tick, .. } => {
                    add(
                        *track,
                        Mask::KEY_TIME | Mask::KEY_VALUE,
                        TimeDamage::None,
                        Point(*tick),
                    );
                    continue;
                }
                EditOp::UpdateDiscreteKey { track, id, .. }
                | EditOp::RemoveDiscreteKey { track, id } => {
                    if let Some(TrackKind::Discrete(d)) = doc.track(*track).map(TrackEntry::kind)
                        && let Some(i) = d.dense_index(*id)
                    {
                        let old = d.times()[i];
                        if let EditOp::UpdateDiscreteKey { tick, payload, .. } = op {
                            let mut mask = Mask::empty();
                            if old != *tick {
                                mask |= Mask::KEY_TIME;
                            }
                            if d.payloads()[i] != *payload {
                                mask |= Mask::KEY_VALUE;
                            }
                            add(*track, mask, Point(old), Point(*tick));
                        } else {
                            add(
                                *track,
                                Mask::KEY_TIME | Mask::KEY_VALUE,
                                Point(old),
                                TimeDamage::None,
                            );
                        }
                    }
                    continue;
                }
                EditOp::SetCurveDefaultValue { track, .. } => (*track, Mask::KEY_VALUE),
                EditOp::SetCurveSettings {
                    track,
                    smooth_mode,
                    cyclic_handles,
                    pre_extrapolation,
                    post_extrapolation,
                } => {
                    let Ok(curve) = doc.curve_track(*track) else {
                        continue;
                    };
                    let mut mask = Mask::empty();
                    if curve.smooth_mode != *smooth_mode || curve.cyclic_handles != *cyclic_handles
                    {
                        mask |= Mask::TANGENT;
                    }
                    if curve.pre_extrapolation != *pre_extrapolation
                        || curve.post_extrapolation != *post_extrapolation
                    {
                        mask |= Mask::INTERPOLATION;
                    }
                    (*track, mask)
                }
                EditOp::AddCurveModifier { track, .. }
                | EditOp::UpdateCurveModifier { track, .. }
                | EditOp::RemoveCurveModifier { track, .. }
                | EditOp::ReorderCurveModifiers { track, .. }
                | EditOp::SetCurveModifiers { track, .. } => (*track, Mask::MODIFIERS),
                EditOp::AddMarker { track, marker } => {
                    add(*track, Mask::MARKER, TimeDamage::None, marker.range.into());
                    continue;
                }
                EditOp::ReplaceMarker { track, id, .. } | EditOp::RemoveMarker { track, id } => {
                    if let Some(old) = doc.marker(*id) {
                        let after = if let EditOp::ReplaceMarker { marker, .. } = op {
                            marker.range.into()
                        } else {
                            TimeDamage::None
                        };
                        add(*track, Mask::MARKER, old.range.into(), after);
                    }
                    continue;
                }
                EditOp::AddClip { track, clip } => {
                    add(
                        *track,
                        Mask::CLIP_PLACEMENT | Mask::MEDIA_MAPPING,
                        TimeDamage::None,
                        clip_damage(clip),
                    );
                    continue;
                }
                EditOp::ReplaceClip { track, id, clip } => {
                    if let Some(old) = doc.clip(*id) {
                        let mut mask = Mask::empty();
                        if old.start != clip.start || old.duration != clip.duration {
                            mask |= Mask::CLIP_PLACEMENT;
                        }
                        if old.link_group != clip.link_group {
                            mask |= Mask::LINK_MEMBERSHIP;
                        }
                        let mut fields = clip.clone();
                        fields.id = *id;
                        fields.start = old.start;
                        fields.duration = old.duration;
                        fields.link_group = old.link_group;
                        if !super::edit::same_clip(old, &fields) {
                            mask |= Mask::MEDIA_MAPPING;
                        }
                        add(*track, mask, clip_damage(old), clip_damage(clip));
                    }
                    continue;
                }
                EditOp::RemoveClip { track, id } => {
                    if let Some(old) = doc.clip(*id) {
                        add(
                            *track,
                            Mask::CLIP_PLACEMENT | Mask::MEDIA_MAPPING,
                            clip_damage(old),
                            TimeDamage::None,
                        );
                    }
                    continue;
                }
                EditOp::SetClipPolicy { track, .. } => {
                    (*track, Mask::CLIP_PLACEMENT | Mask::TRANSITION)
                }
                EditOp::SetClipFades { clip, .. } => {
                    if let (Some(track), Some(old)) = (doc.clip_owner(*clip), doc.clip(*clip)) {
                        add(
                            track,
                            Mask::MEDIA_MAPPING,
                            clip_damage(old),
                            clip_damage(old),
                        );
                    }
                    continue;
                }
                EditOp::SetTransitionCurve { .. }
                | EditOp::SetTransitionEnvelope { .. }
                | EditOp::SetCrossfadeCurve { .. } => {
                    let edge = match op {
                        EditOp::SetTransitionCurve { id, .. }
                        | EditOp::SetTransitionEnvelope { transition: id, .. } => {
                            doc.transition(*id)
                        }
                        EditOp::SetCrossfadeCurve {
                            track, left, right, ..
                        } => doc.crossfade(*track, *left, *right),
                        _ => unreachable!(),
                    };
                    if let Some(edge) = edge {
                        let damage = transition_damage(doc, edge);
                        add(edge.track, Mask::TRANSITION, damage, damage);
                    }
                    continue;
                }
                EditOp::SetTrackProperties { track, properties } => {
                    let Some(original) = doc.track(*track).map(TrackEntry::properties) else {
                        continue;
                    };
                    let mut mask = Mask::empty();
                    if original.name != properties.name {
                        mask |= Mask::NAME;
                    }
                    if original.flags != properties.flags {
                        mask |= Mask::FLAGS;
                    }
                    if original.unit != properties.unit {
                        mask |= Mask::UNIT;
                    }
                    if original.binding != properties.binding {
                        mask |= Mask::BINDING;
                    }
                    add(*track, mask, TimeDamage::None, TimeDamage::None);
                    continue;
                }
                EditOp::RemoveTrack { track } => {
                    hierarchy = structure;
                    if doc.payload_meta().entries().iter().any(|(k, _)| {
                        matches!(k, crate::model::PayloadMetaKey::Track(t, _) if *t == *track)
                    }) {
                        payload_meta_changed = true;
                    }
                    continue;
                }
                EditOp::AddTrack { .. }
                | EditOp::MoveTrack { .. }
                | EditOp::ReparentTrack { .. } => {
                    hierarchy = structure;
                    continue;
                }
                EditOp::AddLinkGroup { .. }
                | EditOp::ReplaceLinkGroup { .. }
                | EditOp::RemoveLinkGroup { .. } => {
                    let old = match op {
                        EditOp::ReplaceLinkGroup { id, .. } | EditOp::RemoveLinkGroup { id } => doc
                            .link_group(*id)
                            .map_or(&[][..], crate::model::LinkGroup::clips),
                        _ => &[],
                    };
                    let new = match op {
                        EditOp::AddLinkGroup { clips } | EditOp::ReplaceLinkGroup { clips, .. } => {
                            clips.as_slice()
                        }
                        _ => &[],
                    };
                    for &id in old.iter().chain(new) {
                        if let (Some(track), Some(clip)) = (doc.clip_owner(id), doc.clip(id)) {
                            add(
                                track,
                                Mask::LINK_MEMBERSHIP,
                                clip_damage(clip),
                                clip_damage(clip),
                            );
                        }
                    }
                    continue;
                }
                EditOp::AddChannelGroup { group } => {
                    for &id in group.tracks() {
                        add(id, Mask::CHANNEL_GROUP, TimeDamage::None, TimeDamage::None);
                    }
                    continue;
                }
                EditOp::RemoveChannelGroup { id } => {
                    if let Some(group) = doc.channel_group(*id) {
                        for &id in group.tracks() {
                            add(id, Mask::CHANNEL_GROUP, TimeDamage::None, TimeDamage::None);
                        }
                    }
                    continue;
                }
                EditOp::SetKeyTypes { track, entries } => {
                    let mut damage = TimeDamage::None;
                    if let Some(entry) = doc.track(*track) {
                        for &(id, _) in entries {
                            let tick = match entry.kind() {
                                TrackKind::Curve(c) => c.key(id).map(|k| k.tick),
                                TrackKind::Quat(q) => q.dense_index(id).map(|i| q.times()[i]),
                                TrackKind::Discrete(d) => d.dense_index(id).map(|i| d.times()[i]),
                                _ => None,
                            };
                            if let Some(t) = tick {
                                damage.include(Point(t));
                            }
                        }
                    }
                    add(*track, Mask::KEY_METADATA, damage, damage);
                    continue;
                }
                EditOp::SetDiscreteKind { track, .. } => {
                    add(*track, Mask::KEY_METADATA, WholeTrack, WholeTrack);
                    continue;
                }
                EditOp::UpsertPayloadMeta { key, .. } | EditOp::RemovePayloadMeta { key } => {
                    payload_meta_changed = true;
                    match *key {
                        crate::model::PayloadMetaKey::Track(track, _) => {
                            add(track, Mask::KEY_METADATA, WholeTrack, WholeTrack);
                        }
                        crate::model::PayloadMetaKey::Global(_) => {
                            for (tid, entry) in doc.tracks() {
                                if matches!(entry.kind(), TrackKind::Discrete(_)) {
                                    add(tid, Mask::KEY_METADATA, WholeTrack, WholeTrack);
                                }
                            }
                        }
                    }
                    continue;
                }
                EditOp::SetTimebase { .. } | EditOp::Restore(_) => continue,
            };
            add(track, mask, WholeTrack, WholeTrack);
        }
        let mut changes = Self {
            timebase_changed,
            payload_meta_changed,
            ..Self::default()
        };
        for &track in dirty {
            let mut change = tracks.remove(&track).unwrap_or(TrackChange {
                track,
                mask: Mask::empty(),
                before: TimeDamage::None,
                after: TimeDamage::None,
            });
            if hierarchy {
                let (old_parent, old_index) = position(doc, track);
                changes.rows.push(RowDelta {
                    track,
                    old_parent,
                    old_index,
                    new_parent: None,
                    new_index: None,
                });
                let removed = ops
                    .iter()
                    .any(|op| matches!(op, EditOp::RemoveTrack {track: id} if *id == track));
                let moved = ops.iter().any(|op| matches!(op,
                    EditOp::MoveTrack { track: id, .. } | EditOp::ReparentTrack { track: id, .. } if *id == track
                ));
                if old_index.is_none() || removed {
                    change.merge(Mask::ALL, WholeTrack, WholeTrack);
                } else if change.mask.is_empty() || moved {
                    change.mask |= Mask::HIERARCHY;
                }
            }
            if change.mask.is_empty() || timebase_changed {
                change.merge(Mask::ALL, WholeTrack, WholeTrack);
            }
            if doc.track(track).is_none() {
                change.before = TimeDamage::None;
            }
            changes.tracks.push(change);
        }
        changes
    }

    pub(crate) fn after_edit(&mut self, doc: &TimelineDoc) {
        for change in &mut self.tracks {
            if doc.track(change.track).is_none() {
                change.after = TimeDamage::None;
            }
        }
        self.rows.retain_mut(|row| {
            (row.new_parent, row.new_index) = position(doc, row.track);
            row.old_parent != row.new_parent || row.old_index != row.new_index
        });
    }
}

impl TimeDamage {
    /// Smallest representable half-open hull. A single point can also
    /// represent `Tick::MAX`, which has no representable exclusive end.
    pub fn include(&mut self, other: Self) {
        use TimeDamage::{None, Point, Range, WholeTrack};
        let bounds = |damage| match damage {
            Point(tick) => (tick.0, i128::from(tick.0) + 1),
            Range(range) => (range.start().0, i128::from(range.end().0)),
            _ => unreachable!(),
        };
        *self = match (*self, other) {
            (None, value) | (value, None) => value,
            (WholeTrack, _) | (_, WholeTrack) => WholeTrack,
            (a, b) if a == b => a,
            (a, b) => {
                let (left, end_a) = bounds(a);
                let (right, end_b) = bounds(b);
                let start = left.min(right);
                let duration = end_a.max(end_b) - i128::from(start);
                i64::try_from(duration)
                    .ok()
                    .and_then(|ticks| TickRange::try_new(Tick(start), Tick(ticks)).ok())
                    .map_or(WholeTrack, Range)
            }
        };
    }
}

impl ChangeSet {
    pub(crate) fn reversed(&self) -> Self {
        let mut inverse = self.clone();
        for track in &mut inverse.tracks {
            core::mem::swap(&mut track.before, &mut track.after);
        }
        for row in &mut inverse.rows {
            core::mem::swap(&mut row.old_index, &mut row.new_index);
            core::mem::swap(&mut row.old_parent, &mut row.new_parent);
        }
        inverse
    }
}
