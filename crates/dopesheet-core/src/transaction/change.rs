//! Owned publication damage and its borrowed view.

use alloc::{collections::BTreeMap, vec::Vec};
use core::ops::{BitAnd, BitOr, BitOrAssign};

use super::{EditOp, SelectionRemap};
use crate::{
    PublicationStamp, Tick, TickRange, TrackId,
    model::{TimelineDoc, TrackEntry},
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
    pub const ALL: Self = Self((1 << 13) - 1);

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

impl ChangeSet {
    pub(crate) fn before_edit(
        doc: &TimelineDoc,
        ops: &[EditOp],
        dirty: &[TrackId],
        structure: bool,
        timebase_changed: bool,
    ) -> Self {
        use TrackChangeMask as Mask;
        let keys = Mask::KEY_TIME | Mask::KEY_VALUE | Mask::TANGENT | Mask::INTERPOLATION;
        let mut masks = BTreeMap::<TrackId, Mask>::new();
        let mut hierarchy = false;
        for op in ops {
            let (track, mask) = match op {
                EditOp::InsertCurveKey { track, .. }
                | EditOp::UpdateCurveKey { track, .. }
                | EditOp::UpdateCurveKeys { track, .. }
                | EditOp::RemoveCurveKey { track, .. }
                | EditOp::SetCurveTrackKeys { track, .. }
                | EditOp::ReplaceCurveRange { track, .. }
                | EditOp::InsertQuatKey { track, .. }
                | EditOp::UpdateQuatKey { track, .. }
                | EditOp::InsertQuatHermiteKey { track, .. }
                | EditOp::UpdateQuatHermiteKey { track, .. }
                | EditOp::RemoveQuatKey { track, .. } => (Some(*track), keys),
                EditOp::InsertDiscreteKey { track, .. }
                | EditOp::UpdateDiscreteKey { track, .. }
                | EditOp::RemoveDiscreteKey { track, .. } => {
                    (Some(*track), Mask::KEY_TIME | Mask::KEY_VALUE)
                }
                EditOp::SetCurveDefaultValue { track, .. } => (Some(*track), Mask::KEY_VALUE),
                EditOp::SetCurveSettings { track, .. } => {
                    (Some(*track), Mask::TANGENT | Mask::INTERPOLATION)
                }
                EditOp::AddCurveModifier { track, .. }
                | EditOp::UpdateCurveModifier { track, .. }
                | EditOp::RemoveCurveModifier { track, .. }
                | EditOp::ReorderCurveModifiers { track, .. }
                | EditOp::SetCurveModifiers { track, .. } => (Some(*track), Mask::MODIFIERS),
                EditOp::AddMarker { track, .. }
                | EditOp::ReplaceMarker { track, .. }
                | EditOp::RemoveMarker { track, .. } => (Some(*track), Mask::MARKER),
                EditOp::AddClip { track, .. }
                | EditOp::ReplaceClip { track, .. }
                | EditOp::RemoveClip { track, .. }
                | EditOp::SetClipPolicy { track, .. } => (
                    Some(*track),
                    Mask::CLIP_PLACEMENT | Mask::MEDIA_MAPPING | Mask::TRANSITION,
                ),
                EditOp::SetClipFades { clip, .. } => (
                    doc.clip_owner(*clip),
                    Mask::MEDIA_MAPPING | Mask::TRANSITION,
                ),
                EditOp::SetTransitionCurve { id, .. }
                | EditOp::SetTransitionEnvelope { transition: id, .. } => {
                    (doc.transition(*id).map(|edge| edge.track), Mask::TRANSITION)
                }
                EditOp::SetCrossfadeCurve { track, .. } => (Some(*track), Mask::TRANSITION),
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
                        mask |= Mask::MEDIA_MAPPING;
                    }
                    (Some(*track), mask)
                }
                EditOp::AddTrack { .. }
                | EditOp::RemoveTrack { .. }
                | EditOp::MoveTrack { .. }
                | EditOp::ReparentTrack { .. }
                | EditOp::Restore(_) => {
                    hierarchy = structure;
                    continue;
                }
                // Dependencies and arena edits without direct track operands use full damage.
                _ => continue,
            };
            if let Some(track) = track {
                *masks.entry(track).or_default() |= mask;
            }
        }
        let mut changes = Self {
            timebase_changed,
            ..Self::default()
        };
        for &track in dirty {
            let mut mask = masks.get(&track).copied().unwrap_or(Mask::ALL);
            if hierarchy {
                let (old_parent, old_index) = position(doc, track);
                changes.rows.push(RowDelta {
                    track,
                    old_parent,
                    old_index,
                    new_parent: None,
                    new_index: None,
                });
                mask |= Mask::HIERARCHY;
            }
            let before = if doc.track(track).is_some() {
                TimeDamage::WholeTrack
            } else {
                TimeDamage::None
            };
            changes.tracks.push(TrackChange {
                track,
                mask,
                before,
                after: TimeDamage::None,
            });
        }
        changes
    }

    pub(crate) fn after_edit(&mut self, doc: &TimelineDoc) {
        for change in &mut self.tracks {
            if doc.track(change.track).is_some() {
                change.after = TimeDamage::WholeTrack;
            }
        }
        self.rows.retain_mut(|row| {
            (row.new_parent, row.new_index) = position(doc, row.track);
            row.old_parent != row.new_parent || row.old_index != row.new_index
        });
    }
}
