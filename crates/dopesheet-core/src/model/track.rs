//! Track hierarchy, metadata, and semantic groups of scalar channels.

use alloc::{string::String, vec::Vec};
use core::ops::{BitAnd, BitOr, BitOrAssign};

use crate::curve::{AngleUnit, EulerOrder};
use crate::id::{BindingSlotId, ChannelPathId, SlotArena, TrackId};

use super::{ClipTrack, CurveTrack, DiscreteTrack, MarkerTrack, QuatTrack};

/// Independent track flags, including flags unknown to the current host.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct TrackFlags(u32);

impl TrackFlags {
    pub const MUTE: Self = Self(1 << 0);
    pub const SOLO: Self = Self(1 << 1);
    pub const LOCKED: Self = Self(1 << 2);
    pub const HIDDEN: Self = Self(1 << 3);
    /// Pins a [`TrackKind::Marker`] track's range sections onto the ruler header ribbon.
    pub const RULER_PINNED: Self = Self(1 << 4);

    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, flags: Self) -> bool {
        (self.0 & flags.0) == flags.0
    }

    pub fn set(&mut self, flags: Self, enabled: bool) {
        if enabled {
            *self |= flags;
        } else {
            self.0 &= !flags.0;
        }
    }
}

impl BitOr for TrackFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for TrackFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for TrackFlags {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum UnitTag {
    #[default]
    Unitless,
    Meters,
    Degrees,
    Radians,
    Normalized01,
    Seconds,
    Pixels,
    Custom(u32),
}

/// Host-owned binding slot and channel path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TargetBinding {
    pub slot: BindingSlotId,
    pub channel: ChannelPathId,
}

#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackProperties {
    pub name: String,
    pub flags: TrackFlags,
    pub unit: UnitTag,
    pub binding: Option<TargetBinding>,
}

#[derive(Clone, Debug)]
pub enum TrackKind {
    Group,
    Curve(CurveTrack),
    Quat(QuatTrack),
    Clip(ClipTrack),
    Discrete(DiscreteTrack),
    Marker(MarkerTrack),
}

/// Semantic axis or color channel role derived unambiguously from a [`ChannelGroup`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChannelRole {
    AxisX,
    AxisY,
    AxisZ,
    AxisW,
    ColorR,
    ColorG,
    ColorB,
    ColorA,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChannelGroup {
    Vec2([TrackId; 2]),
    Vec3([TrackId; 3]),
    Vec4([TrackId; 4]),
    ColorRgba([TrackId; 4]),
    Euler {
        tracks: [TrackId; 3],
        order: EulerOrder,
        unit: AngleUnit,
    },
}

impl ChannelGroup {
    pub fn tracks(&self) -> &[TrackId] {
        match self {
            Self::Vec2(tracks) => tracks,
            Self::Vec3(tracks) | Self::Euler { tracks, .. } => tracks,
            Self::Vec4(tracks) | Self::ColorRgba(tracks) => tracks,
        }
    }

    pub fn role_of(&self, track: TrackId) -> Option<ChannelRole> {
        let index = self.tracks().iter().position(|&id| id == track)?;
        Some(match self {
            Self::Vec2(_) | Self::Vec3(_) | Self::Vec4(_) | Self::Euler { .. } => match index {
                0 => ChannelRole::AxisX,
                1 => ChannelRole::AxisY,
                2 => ChannelRole::AxisZ,
                3 => ChannelRole::AxisW,
                _ => return None,
            },
            Self::ColorRgba(_) => match index {
                0 => ChannelRole::ColorR,
                1 => ChannelRole::ColorG,
                2 => ChannelRole::ColorB,
                3 => ChannelRole::ColorA,
                _ => return None,
            },
        })
    }
}

/// A track's content and its position within the document hierarchy.
#[derive(Clone, Debug)]
pub struct TrackEntry {
    pub(super) kind: TrackKind,
    pub(super) properties: TrackProperties,
    pub(super) revision: u64,
    pub(super) parent: Option<TrackId>,
    pub(super) children: Vec<TrackId>,
}

impl TrackEntry {
    pub const fn kind(&self) -> &TrackKind {
        &self.kind
    }

    pub const fn properties(&self) -> &TrackProperties {
        &self.properties
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub const fn parent(&self) -> Option<TrackId> {
        self.parent
    }

    pub fn children(&self) -> &[TrackId] {
        &self.children
    }
}

/// Borrowed view of the document's rooted track hierarchy.
#[derive(Clone, Copy, Debug)]
pub struct TrackTree<'a> {
    pub(super) tracks: &'a SlotArena<TrackId, TrackEntry>,
    pub(super) roots: &'a [TrackId],
}

impl<'a> TrackTree<'a> {
    pub const fn roots(self) -> &'a [TrackId] {
        self.roots
    }

    pub fn get(self, id: TrackId) -> Option<&'a TrackEntry> {
        self.tracks.get(id)
    }

    pub fn children_of(self, id: TrackId) -> Option<&'a [TrackId]> {
        self.get(id).map(TrackEntry::children)
    }

    /// Yields parents nearest first. A stale or root handle yields an empty iterator.
    pub fn ancestors_of(self, id: TrackId) -> impl Iterator<Item = TrackId> + 'a {
        core::iter::successors(self.get(id).and_then(TrackEntry::parent), move |&parent| {
            self.get(parent).and_then(TrackEntry::parent)
        })
    }
}
