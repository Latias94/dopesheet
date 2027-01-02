//! Generational handles, document/history identity types, and reusable `SlotArena`.

use alloc::{collections::BTreeSet, vec::Vec};
use core::fmt;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU64, Ordering};

/// Unique logical identity of a [`crate::model::TimelineDoc`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DocId(pub u64);

/// Process-local identity of one runtime document instance, excluded from archives.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct InstanceId(u64);

impl InstanceId {
    /// Issues a fresh identity. The counter never wraps and reissues an identity.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(next_identity(&NEXT).expect("document instance identities exhausted"))
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Monotonic, never-reused history head identifier for branch-safe Undo/Redo and delta replay.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HistoryHeadId(pub u64);

/// Unique identity of an editor view session attached to a document.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SessionId(pub u64);

#[cfg(feature = "edit")]
impl SessionId {
    /// Issues a process-unique identity for a managed editor pane.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(2);
        Self(next_identity(&NEXT).expect("view session identities exhausted"))
    }
}

pub(crate) fn next_identity(counter: &AtomicU64) -> Option<u64> {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1)?;
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(id) => return Some(id),
            Err(actual) => current = actual,
        }
    }
}

/// Process-local publication identity. Never persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DocumentStamp {
    pub instance_id: InstanceId,
    pub doc_id: DocId,
    pub history_head: HistoryHeadId,
}

impl DocumentStamp {
    pub(crate) fn validate(self, actual: Self) -> crate::Result<()> {
        use crate::CoreError;
        if self.doc_id != actual.doc_id {
            return Err(CoreError::DocumentMismatch {
                expected: self.doc_id,
                actual: actual.doc_id,
            });
        }
        if self.instance_id != actual.instance_id {
            return Err(CoreError::InstanceMismatch {
                expected: self.instance_id,
                actual: actual.instance_id,
            });
        }
        if self.history_head != actual.history_head {
            return Err(CoreError::HistoryHeadMismatch {
                expected: self.history_head,
                actual: actual.history_head,
            });
        }
        Ok(())
    }
}

/// The exact committed publication used to compile a playback plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PublicationStamp {
    pub document: DocumentStamp,
    pub publish_rev: u64,
}

impl PublicationStamp {
    /// Checks an observed publication against this expected binding.
    pub fn validate(self, actual: Self) -> crate::Result<()> {
        self.document.validate(actual.document)?;
        if self.publish_rev != actual.publish_rev {
            return Err(crate::CoreError::HistoryHeadMismatch {
                expected: self.document.history_head,
                actual: actual.document.history_head,
            });
        }
        Ok(())
    }
}

/// One specific live update of a document-owned preview lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreviewStamp {
    pub lease: LeaseId,
    pub preview_seq: u64,
}

/// Process-local identity of an immutable compilation, shared by its clones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlanId(u64);

impl PlanId {
    pub(crate) fn next() -> crate::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        next_identity(&NEXT)
            .map(Self)
            .ok_or(crate::CoreError::ArithmeticOverflow)
    }
}

/// Identity token for a document-owned preview edit lease (ADR-0003).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct LeaseId {
    pub instance_id: InstanceId,
    pub doc_id: DocId,
    pub owner: SessionId,
    pub lease_seq: u64,
    pub base_head: HistoryHeadId,
}

/// Raw generational slot key `(index, generation)` shared across typed handles.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RawSlotId {
    pub index: u32,
    pub generation: u32,
}

impl RawSlotId {
    #[inline]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }
}

impl fmt::Debug for RawSlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}v{}", self.index, self.generation)
    }
}

macro_rules! define_slot_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name(pub RawSlotId);

        impl $name {
            #[inline]
            pub const fn from_raw(index: u32, generation: u32) -> Self {
                Self(RawSlotId::new(index, generation))
            }

            #[inline]
            pub const fn index(self) -> u32 {
                self.0.index
            }

            #[inline]
            pub const fn generation(self) -> u32 {
                self.0.generation
            }

            #[inline]
            pub const fn raw(self) -> RawSlotId {
                self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:?})", stringify!($name), self.0)
            }
        }
    };
}

define_slot_id!(
    /// Generational handle to a track or group in [`crate::model::TimelineDoc`].
    TrackId
);

impl Default for TrackId {
    fn default() -> Self {
        Self::from_raw(0, 0)
    }
}
define_slot_id!(
    /// Generational handle to a keyframe within a track (stable across time re-sorts).
    KeyId
);
define_slot_id!(
    /// Generational handle to a clip in [`crate::model::TimelineDoc`].
    ClipId
);
define_slot_id!(
    /// Generational handle to a marker in [`crate::model::TimelineDoc`].
    MarkerId
);
define_slot_id!(
    /// Generational handle to an explicit crossfade edge between two clips.
    TransitionId
);
define_slot_id!(
    /// Generational handle to a multi-track clip link group (e.g. synchronized A/V pair).
    LinkGroupId
);
define_slot_id!(
    /// Generational handle to a semantic channel group (`Vec3`, `Euler`, `ColorRgba`).
    ChannelGroupId
);

/// Typed handle restricted to a scalar leaf `CurveTrack` (prevents recursive clip time-warp cycles).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScalarCurveRef(pub TrackId);

impl ScalarCurveRef {
    #[inline]
    pub const fn track_id(self) -> TrackId {
        self.0
    }
}

/// Opaque multi-target binding slot (Blender 4.4 / UE Sequencer actor indirection).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BindingSlotId(pub u32);

/// Opaque host channel path identifier within a [`BindingSlotId`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChannelPathId(pub u32);

/// Opaque host payload identifier attached to clips, discrete keys, or markers.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PayloadId(pub u64);

/// Host-resolved reference to a child sequence in a logical document's scope.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SubSequenceRef {
    pub scope_doc_id: DocId,
    pub target_key: PayloadId,
}

/// Maps a child track to a destination mixer slot.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SubSequenceBinding {
    pub child_track: TrackId,
    pub output_slot: usize,
}

/// Match a reference in its parent scope or one exact root-relative clip path.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum InstanceSelector {
    Asset(SubSequenceRef),
    InstancePath(Vec<ClipId>),
    AnyInstance,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChannelSelector {
    TargetBinding(crate::model::TargetBinding),
    ScopedTrack { doc: DocId, track: TrackId },
    LegacyTrack(TrackId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LogicalSubSequenceBinding {
    pub instance: InstanceSelector,
    pub channel: ChannelSelector,
    pub output_slot: usize,
}

impl From<SubSequenceBinding> for LogicalSubSequenceBinding {
    fn from(binding: SubSequenceBinding) -> Self {
        Self {
            instance: InstanceSelector::AnyInstance,
            channel: ChannelSelector::LegacyTrack(binding.child_track),
            output_slot: binding.output_slot,
        }
    }
}

/// Full generational path. Identity survives recompilation and sibling reordering.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct InstancePathId {
    pub root: DocId,
    clips: [ClipId; 16],
    depth: u8,
}

impl InstancePathId {
    pub const fn new(root: DocId) -> Self {
        Self {
            root,
            clips: [ClipId::from_raw(0, 0); 16],
            depth: 0,
        }
    }

    pub const fn try_child(mut self, clip: ClipId) -> Option<Self> {
        let depth = self.depth as usize;
        if depth >= self.clips.len() {
            return None;
        }
        self.clips[depth] = clip;
        self.depth += 1;
        Some(self)
    }

    pub(crate) fn child(self, clip: ClipId) -> Self {
        self.try_child(clip).expect("instance path depth exceeded")
    }

    pub fn clips(&self) -> &[ClipId] {
        &self.clips[..usize::from(self.depth)]
    }
}

/// Limits recursive sequence evaluation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SubSequenceConfig {
    pub max_depth: u8,
}

impl Default for SubSequenceConfig {
    fn default() -> Self {
        Self { max_depth: 8 }
    }
}

pub trait SubSequenceResolver {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&crate::model::TimelineDoc>;
}

/// Trait implemented by typed generational slot handles stored in [`SlotArena`].
pub trait SlotKey: Copy + Eq {
    fn from_raw_slot(raw: RawSlotId) -> Self;
    fn into_raw_slot(self) -> RawSlotId;
}

macro_rules! impl_slot_key {
    ($($name:ident),* $(,)?) => {
        $(
            impl SlotKey for $name {
                #[inline]
                fn from_raw_slot(raw: RawSlotId) -> Self {
                    Self(raw)
                }

                #[inline]
                fn into_raw_slot(self) -> RawSlotId {
                    self.0
                }
            }
        )*
    };
}

impl_slot_key!(
    TrackId,
    KeyId,
    ClipId,
    MarkerId,
    TransitionId,
    LinkGroupId,
    ChannelGroupId
);

#[derive(Clone, Debug)]
struct ArenaSlot<T> {
    generation: u32,
    /// Monotonic high-water generation ever issued for this slot across all history branches.
    max_generation: u32,
    value: Option<T>,
}

/// Zero-`unsafe`, generational slot-map arena with deterministic ID reuse and explicit restore support.
#[derive(Clone, Debug)]
pub struct SlotArena<K: SlotKey, T> {
    slots: Vec<ArenaSlot<T>>,
    free: Vec<u32>,
    len: usize,
    _marker: PhantomData<fn() -> K>,
}

#[cfg(feature = "edit")]
impl SlotArena<KeyId, usize> {
    pub(crate) fn reserve_preview_removals(&mut self) {
        self.free.reserve(self.len);
    }

    /// Undo a temporary collision in reverse removal order, without scanning the free list.
    /// Dense indices are remapped once after projecting all survivors.
    pub(crate) fn restore_preview_key(&mut self, id: KeyId) {
        let slot = &mut self.slots[id.index() as usize];
        debug_assert!(slot.value.is_none());
        if slot.max_generation < u32::MAX {
            let removed = self.free.pop();
            debug_assert_eq!(removed, Some(id.index()));
        }
        slot.generation = id.generation();
        slot.value = Some(0);
        self.len += 1;
    }
}

impl<K: SlotKey, T> Default for SlotArena<K, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: SlotKey, T> SlotArena<K, T> {
    /// Creates an empty arena.
    #[inline]
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            len: 0,
            _marker: PhantomData,
        }
    }

    /// Creates an arena with pre-allocated slot capacity.
    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            free: Vec::new(),
            len: 0,
            _marker: PhantomData,
        }
    }

    /// Number of currently live entries.
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if there are no live entries.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total backing slot count (including free slots).
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Number of currently vacant reusable slots.
    #[inline]
    pub fn free_count(&self) -> usize {
        self.free.len()
    }

    /// Predicts the exact generational key that the next [`Self::insert`] call will issue.
    pub fn peek_next_key(&self) -> Option<K> {
        self.peek_next_key_at(0)
    }

    /// Predicts the exact generational key that the `nth` subsequent [`Self::insert`] call
    /// (0-indexed) will issue, honoring high-water marks across vacant slots.
    pub fn peek_next_key_at(&self, nth: usize) -> Option<K> {
        if nth < self.free.len() {
            let index = self.free[self.free.len() - 1 - nth];
            let slot = &self.slots[index as usize];
            let next_gen = slot.max_generation.checked_add(1)?;
            Some(K::from_raw_slot(RawSlotId::new(index, next_gen)))
        } else {
            self.slots
                .len()
                .checked_add(nth - self.free.len())
                .and_then(|index| u32::try_from(index).ok())
                .map(|index| K::from_raw_slot(RawSlotId::new(index, 1)))
        }
    }

    /// Propagates high-water slot generations from `other` so future allocations on a
    /// branched timeline never reissue a `(index, generation)` from an undone branch,
    /// while preserving every currently live entry and its historical generation.
    pub fn sync_high_water_from(&mut self, other: &Self) {
        if self.slots.len() < other.slots.len() {
            let old_len = self.slots.len();
            self.slots.reserve(other.slots.len() - old_len);
            for (idx, src) in other.slots.iter().enumerate().skip(old_len) {
                let high = src.max_generation;
                self.slots.push(ArenaSlot {
                    generation: high.saturating_add(1),
                    max_generation: high,
                    value: None,
                });
                if high < u32::MAX {
                    self.free.push(idx as u32);
                }
            }
        }
        for (dst, src) in self.slots.iter_mut().zip(other.slots.iter()) {
            let high = src.max_generation;
            if high > dst.max_generation {
                dst.max_generation = high;
                if dst.value.is_none() {
                    dst.generation = high.saturating_add(1);
                }
            }
        }
        self.free
            .retain(|&index| self.slots[index as usize].max_generation < u32::MAX);
    }

    /// Captures only live slots whose issued generations extend beyond their restored handle.
    /// Vacant slots already carry their high-water generation in [`Self::vacant_keys`].
    pub fn capture_high_water(&self) -> Vec<(u32, u32)> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.value.is_some() && slot.max_generation > slot.generation)
            .map(|(index, slot)| (index as u32, slot.max_generation))
            .collect()
    }

    /// Validates all records before restoring generations. Existing high-water marks only advance.
    pub fn restore_high_water(&mut self, pairs: &[(u32, u32)]) -> crate::Result<()> {
        use crate::error::CoreError;

        let mut seen = BTreeSet::new();
        for &(index, high) in pairs {
            let slot = self
                .slots
                .get(index as usize)
                .ok_or(CoreError::InvariantViolation(
                    "high-water slot index out of bounds",
                ))?;
            if !seen.insert(index) || high < slot.generation {
                return Err(CoreError::InvariantViolation(
                    "invalid slot high-water generation",
                ));
            }
        }
        for &(index, high) in pairs {
            let slot = &mut self.slots[index as usize];
            slot.max_generation = slot.max_generation.max(high);
            if slot.value.is_none() {
                slot.generation = slot.max_generation.saturating_add(1);
            }
        }
        if !pairs.is_empty() {
            self.free
                .retain(|&index| self.slots[index as usize].max_generation < u32::MAX);
        }
        Ok(())
    }

    pub(crate) fn can_reuse_slot(&self, key: K) -> bool {
        self.slots[key.into_raw_slot().index as usize].max_generation < u32::MAX
    }

    /// Inserts a value and returns its fresh generational key.
    pub fn insert(&mut self, value: T) -> K {
        self.len += 1;
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            let next_gen = slot.max_generation.checked_add(1).expect("reusable slot");
            slot.generation = next_gen;
            slot.max_generation = next_gen;
            slot.value = Some(value);
            K::from_raw_slot(RawSlotId::new(index, next_gen))
        } else {
            let index = u32::try_from(self.slots.len()).expect("SlotArena exceeded u32::MAX slots");
            self.slots.push(ArenaSlot {
                generation: 1,
                max_generation: 1,
                value: Some(value),
            });
            K::from_raw_slot(RawSlotId::new(index, 1))
        }
    }

    /// Inserts or restores a value at an exact historical generational key (for deterministic Undo/Redo and deserialization).
    ///
    /// Returns `false` if the slot is currently occupied by a live entry.
    pub fn insert_at(&mut self, key: K, value: T) -> bool {
        let raw = key.into_raw_slot();
        let idx = raw.index as usize;
        if idx >= self.slots.len() {
            let old_len = self.slots.len();
            self.slots.resize_with(idx + 1, || ArenaSlot {
                generation: 0,
                max_generation: 0,
                value: None,
            });
            for gap in old_len..idx {
                self.free.push(gap as u32);
            }
        } else {
            if self.slots[idx].value.is_some() {
                return false;
            }
            if let Some(pos) = self.free.iter().position(|&f| f == raw.index) {
                self.free.swap_remove(pos);
            }
        }
        let gen_val = raw.generation.max(1);
        let prev_max = self.slots[idx].max_generation;
        self.slots[idx] = ArenaSlot {
            generation: gen_val,
            max_generation: prev_max.max(gen_val),
            value: Some(value),
        };
        self.len += 1;
        true
    }

    /// Removes and returns the value at `key`, advancing the slot's generation counter.
    pub fn remove(&mut self, key: K) -> Option<T> {
        let raw = key.into_raw_slot();
        let slot = self.slots.get_mut(raw.index as usize)?;
        if slot.generation != raw.generation || slot.value.is_none() {
            return None;
        }
        let val = slot.value.take();
        slot.max_generation = slot.max_generation.max(slot.generation);
        slot.generation = slot.max_generation.saturating_add(1);
        if slot.max_generation < u32::MAX {
            self.free.push(raw.index);
        }
        self.len -= 1;
        val
    }

    /// Returns `true` if `key` currently points to a live entry.
    #[inline]
    pub fn contains(&self, key: K) -> bool {
        self.get(key).is_some()
    }

    /// Immutably borrows the entry for `key` if live and generation matches.
    #[inline]
    pub fn get(&self, key: K) -> Option<&T> {
        let raw = key.into_raw_slot();
        let slot = self.slots.get(raw.index as usize)?;
        if slot.generation == raw.generation {
            slot.value.as_ref()
        } else {
            None
        }
    }

    /// Immutably borrows the live entry at `slot_index` without checking its generation.
    ///
    /// Callers must validate the owning document's `(instance_id, doc_id, history_head, publish_rev)`
    /// before indexing pre-validated slot indices.
    #[inline]
    pub(crate) fn get_slot_value(&self, slot_index: usize) -> Option<&T> {
        self.slots.get(slot_index)?.value.as_ref()
    }

    /// Mutably borrows the entry for `key` if live and generation matches.
    #[inline]
    pub fn get_mut(&mut self, key: K) -> Option<&mut T> {
        let raw = key.into_raw_slot();
        let slot = self.slots.get_mut(raw.index as usize)?;
        if slot.generation == raw.generation {
            slot.value.as_mut()
        } else {
            None
        }
    }

    /// Clones the arena structure and generation counters while allowing the caller to
    /// transform or elide individual live payloads (e.g., lazy copy-on-write staging).
    #[cfg(feature = "edit")]
    pub(crate) fn clone_with(&self, mut map: impl FnMut(K, &T) -> T) -> Self {
        let slots = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, slot)| ArenaSlot {
                generation: slot.generation,
                max_generation: slot.max_generation,
                value: slot.value.as_ref().map(|v| {
                    map(
                        K::from_raw_slot(RawSlotId::new(i as u32, slot.generation)),
                        v,
                    )
                }),
            })
            .collect();
        Self {
            slots,
            free: self.free.clone(),
            len: self.len,
            _marker: PhantomData,
        }
    }

    /// Iterates over vacant slots as `(index, high_water_generation)` keys for lossless archives.
    /// Exhausted slots come first in index order, followed by reusable slots in reuse order.
    pub fn vacant_keys(&self) -> impl Iterator<Item = K> + '_ {
        let retired = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.value.is_none() && slot.max_generation == u32::MAX)
            .map(|(index, _)| K::from_raw_slot(RawSlotId::new(index as u32, u32::MAX)));
        retired.chain(self.free.iter().map(|&index| {
            let high = self.slots[index as usize].max_generation.max(1);
            K::from_raw_slot(RawSlotId::new(index, high))
        }))
    }

    /// Iterates over all live `(key, &value)` pairs in deterministic slot-index order.
    pub fn iter(&self) -> impl Iterator<Item = (K, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, slot)| {
            slot.value.as_ref().map(|v| {
                (
                    K::from_raw_slot(RawSlotId::new(i as u32, slot.generation)),
                    v,
                )
            })
        })
    }

    /// Iterates mutably over all live `(key, &mut value)` pairs in deterministic slot-index order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (K, &mut T)> {
        self.slots.iter_mut().enumerate().filter_map(|(i, slot)| {
            slot.value.as_mut().map(|v| {
                (
                    K::from_raw_slot(RawSlotId::new(i as u32, slot.generation)),
                    v,
                )
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_arena_generational_aba_and_restore() {
        let mut arena: SlotArena<TrackId, u32> = SlotArena::new();
        let k1 = arena.insert(10);
        let k2 = arena.insert(20);
        assert_eq!(arena.len(), 2);
        assert_eq!(arena.get(k1), Some(&10));
        assert_eq!(arena.remove(k1), Some(10));
        assert_eq!(arena.get(k1), None);
        let k1_reused = arena.insert(30);
        assert_eq!(k1_reused.index(), k1.index());
        assert_ne!(k1_reused.generation(), k1.generation());
        assert_eq!(arena.get(k1), None);
        assert_eq!(arena.get(k1_reused), Some(&30));
        assert_eq!(arena.remove(k1_reused), Some(30));
        assert!(arena.insert_at(k1, 99));
        assert_eq!(arena.get(k1), Some(&99));
        assert_eq!(arena.get(k2), Some(&20));
    }

    #[test]
    fn high_water_restore_is_atomic_and_exhausted_slots_are_retired() {
        let mut arena = SlotArena::<TrackId, _>::new();
        let a = arena.insert(1);
        let b = arena.insert(2);
        assert_eq!(arena.capture_high_water(), [] as [(u32, u32); 0]);
        for corrupt in [
            [(a.index(), 4), (b.index(), 0)],
            [(a.index(), 4), (a.index(), 5)],
            [(a.index(), 4), (9, 5)],
        ] {
            assert!(arena.restore_high_water(&corrupt).is_err());
            assert_eq!(arena.capture_high_water(), [] as [(u32, u32); 0]);
        }
        arena.restore_high_water(&[(a.index(), u32::MAX)]).unwrap();
        assert_eq!(arena.capture_high_water(), [(a.index(), u32::MAX)]);
        assert_eq!(arena.remove(a), Some(1));
        assert_eq!(arena.free_count(), 0);
        assert_eq!(
            arena.vacant_keys().collect::<Vec<_>>(),
            [TrackId::from_raw(a.index(), u32::MAX)]
        );
        assert_eq!(arena.capture_high_water(), [] as [(u32, u32); 0]);
        let next = arena.peek_next_key().unwrap();
        assert_ne!(next.index(), a.index());
        assert_eq!(arena.insert(3), next);
    }
}
