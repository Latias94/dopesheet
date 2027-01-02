//! Canonical timeline state, stable handles, and document-owned edit previews.

use alloc::{string::String, vec::Vec};

use crate::error::{CoreError, Result};
use crate::id::{KeyId, PayloadId, TrackId};
use crate::time::Tick;

mod arena;
pub mod clip_track;
pub mod curve_track;
pub mod discrete_track;
pub mod doc;
pub mod fade;
pub mod marker_track;
pub mod quat_track;
mod samples;
mod scale;
pub mod topology;
pub mod track;

pub mod dto;
#[cfg(feature = "edit")]
pub mod envelope;
#[cfg(feature = "edit")]
pub mod preview;
#[cfg(not(feature = "edit"))]
pub mod preview {
    pub use super::ReadView;
}
mod read_view;
pub use read_view::ReadView;

pub use clip_track::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CrossfadeEdge,
    FoldedMediaSample, LinkGroup, TransitionCurve, fold_media_tick,
};
pub use curve_track::{CurveKey, CurveTrack};
pub use discrete_track::DiscreteTrack;
pub use doc::{DocumentRevisions, LayerOrderPolicy, LayerStackDirection, TimeBounds, TimelineDoc};
pub use fade::{ClipFades, FadeCurve, FadeEnvelope, TransitionEnvelope};
pub use marker_track::{Marker, MarkerTrack};
pub use quat_track::QuatTrack;
pub use samples::{CurveSamples, PreValues};
pub use topology::{TopologyIndex, TopologyNode};
pub use track::{
    ChannelGroup, ChannelRole, TargetBinding, TrackEntry, TrackFlags, TrackKind, TrackProperties,
    TrackTree, UnitTag,
};

/// Visual and authoring classification of a keyframe (orthogonal to evaluation math, Blender model).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum KeyframeType {
    /// Standard authored keyframe (default; omitted from sparse storage).
    #[default]
    Keyframe = 0,
    /// In-between / passing pose breakdown.
    Breakdown = 1,
    /// Peak / contact extreme pose.
    Extreme = 2,
    /// Jitter / baked noise cleanup marker.
    Jitter = 3,
    /// Subtle moving-hold pose.
    MovingHold = 4,
}

impl KeyframeType {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Keyframe),
            1 => Some(Self::Breakdown),
            2 => Some(Self::Extreme),
            3 => Some(Self::Jitter),
            4 => Some(Self::MovingHold),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Semantic interpretation hint for a [`DiscreteTrack`]'s opaque [`PayloadId`] values.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiscreteKind {
    /// Uninterpreted host `PayloadId(u64)` (default).
    #[default]
    Opaque = 0,
    /// Boolean latched track (`PayloadId(0)` = false, non-zero = true).
    Bool = 1,
    /// Enumerated state track with optional display metadata.
    Enum = 2,
    /// String / label state track backed by payload metadata or host resolver.
    String = 3,
}

impl DiscreteKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Opaque),
            1 => Some(Self::Bool),
            2 => Some(Self::Enum),
            3 => Some(Self::String),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Namespace key for [`PayloadMetaTable`]: global across the document or scoped to one track.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PayloadMetaKey {
    Global(PayloadId),
    Track(TrackId, PayloadId),
}

/// Display label and semantic color token attached to a [`PayloadId`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PayloadMeta {
    pub label: String,
    pub color_token: u32,
}

/// Flat sorted lookup table for discrete payload labels and colors (`O(log N)` lookup,
/// `try_reserve_exact`-friendly for bounded `.dsbin` decoding).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PayloadMetaTable {
    entries: Vec<(PayloadMetaKey, PayloadMeta)>,
}

impl PayloadMetaTable {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn entries(&self) -> &[(PayloadMetaKey, PayloadMeta)] {
        &self.entries
    }

    pub fn get(&self, key: PayloadMetaKey) -> Option<&PayloadMeta> {
        self.entries
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()
            .map(|i| &self.entries[i].1)
    }

    /// Resolves track-scoped metadata first, falling back to document-global metadata.
    pub fn resolve(&self, track: TrackId, payload: PayloadId) -> Option<&PayloadMeta> {
        self.get(PayloadMetaKey::Track(track, payload))
            .or_else(|| self.get(PayloadMetaKey::Global(payload)))
    }

    pub fn upsert(&mut self, key: PayloadMetaKey, meta: PayloadMeta) -> Option<PayloadMeta> {
        match self.entries.binary_search_by_key(&key, |&(k, _)| k) {
            Ok(i) => Some(core::mem::replace(&mut self.entries[i].1, meta)),
            Err(i) => {
                self.entries.insert(i, (key, meta));
                None
            }
        }
    }

    pub fn remove(&mut self, key: PayloadMetaKey) -> Option<PayloadMeta> {
        self.entries
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()
            .map(|i| self.entries.remove(i).1)
    }

    pub(crate) fn remove_track(&mut self, track: TrackId) {
        self.entries
            .retain(|(k, _)| !matches!(k, PayloadMetaKey::Track(t, _) if *t == track));
    }

    pub(crate) fn from_sorted_unique(entries: Vec<(PayloadMetaKey, PayloadMeta)>) -> Self {
        Self { entries }
    }

    #[cfg(feature = "edit")]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.entries.capacity() * core::mem::size_of::<(PayloadMetaKey, PayloadMeta)>()
            + self
                .entries
                .iter()
                .map(|(_, m)| m.label.capacity())
                .sum::<usize>()
    }
}

pub(super) fn read_key_type(table: &[(KeyId, KeyframeType)], key: KeyId) -> KeyframeType {
    table
        .binary_search_by_key(&key, |&(id, _)| id)
        .ok()
        .map_or(KeyframeType::Keyframe, |i| table[i].1)
}

pub(super) fn write_key_type(
    table: &mut Vec<(KeyId, KeyframeType)>,
    key: KeyId,
    kind: KeyframeType,
) {
    match (table.binary_search_by_key(&key, |&(id, _)| id), kind) {
        (Ok(i), KeyframeType::Keyframe) => {
            table.remove(i);
        }
        (Ok(i), k) => table[i].1 = k,
        (Err(i), k) if k != KeyframeType::Keyframe => table.insert(i, (key, k)),
        (Err(_), _) => {}
    }
}

fn insertion_index(times: &[Tick], tick: Tick) -> Result<usize> {
    match times.binary_search(&tick) {
        Ok(_) => Err(CoreError::EditRejected("a key already occupies this tick")),
        Err(index) => Ok(index),
    }
}

fn update_index(times: &[Tick], old: usize, tick: Tick) -> Result<usize> {
    if times[old] == tick {
        return Ok(old);
    }
    let index = insertion_index(times, tick)?;
    Ok(index - usize::from(index > old))
}

#[cfg(test)]
mod tests;
