//! Retained publication history and optional links between timeline panes.
use crate::PublicationStamp;
use crate::transaction::{ApplyReceipt, ChangeScope, ChangeSet};
use alloc::collections::{VecDeque, vec_deque};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingPaneChanges<'a> {
    UpToDate,
    Incremental(PublicationChanges<'a>),
    FullRebuild,
}

/// Chronological borrowed changes, including ranges that straddle the ring boundary.
#[derive(Clone, Copy, Debug, Eq)]
pub struct PublicationChanges<'a> {
    ring: &'a VecDeque<ChangeSet>,
    start: usize,
}

impl<'a> PublicationChanges<'a> {
    pub fn len(&self) -> usize {
        self.ring.len() - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> vec_deque::Iter<'a, ChangeSet> {
        self.ring.range(self.start..)
    }

    pub fn get(&self, index: usize) -> Option<&'a ChangeSet> {
        self.ring.get(self.start.checked_add(index)?)
    }
}

impl PartialEq for PublicationChanges<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl core::ops::Index<usize> for PublicationChanges<'_> {
    type Output = ChangeSet;

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("publication index out of bounds")
    }
}

impl<'a> IntoIterator for PublicationChanges<'a> {
    type Item = &'a ChangeSet;
    type IntoIter = vec_deque::Iter<'a, ChangeSet>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &PublicationChanges<'a> {
    type Item = &'a ChangeSet;
    type IntoIter = vec_deque::Iter<'a, ChangeSet>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
/// Parallel rings retain the before/after identities and their change sets.
#[derive(Debug)]
pub struct PublicationLog {
    capacity: usize,
    stamps: VecDeque<(PublicationStamp, PublicationStamp)>,
    changes: VecDeque<ChangeSet>,
}

impl Default for PublicationLog {
    fn default() -> Self {
        Self::new(64)
    }
}

impl PublicationLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            stamps: VecDeque::new(),
            changes: VecDeque::new(),
        }
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn len(&self) -> usize {
        self.changes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        let drop_count = self.len().saturating_sub(capacity);
        self.stamps.drain(..drop_count);
        self.changes.drain(..drop_count);
    }
    pub(crate) fn clear(&mut self) {
        self.stamps.clear();
        self.changes.clear();
    }
    pub(crate) fn push(&mut self, receipt: &ApplyReceipt) {
        if self.capacity == 0 {
            return;
        }
        if self
            .stamps
            .back()
            .is_some_and(|&(_, after)| after != receipt.before_stamp)
        {
            self.clear();
        }
        if self.len() == self.capacity {
            self.stamps.pop_front();
            self.changes.pop_front();
        }
        self.stamps
            .push_back((receipt.before_stamp, receipt.after_stamp));
        self.changes.push_back(receipt.changes.clone());
    }
    pub(crate) fn pending(&self, rev: u64, head: PublicationStamp) -> PendingPaneChanges<'_> {
        if rev == head.publish_rev {
            return PendingPaneChanges::UpToDate;
        }
        if self.stamps.back().is_some_and(|&(_, after)| after == head)
            && let Some((base, _)) = self.stamps.front()
            && let Some(offset) = rev.checked_sub(base.publish_rev)
            && let Ok(index) = usize::try_from(offset)
            && self
                .stamps
                .get(index)
                .is_some_and(|(before, _)| before.publish_rev == rev)
        {
            return PendingPaneChanges::Incremental(PublicationChanges {
                ring: &self.changes,
                start: index,
            });
        }
        PendingPaneChanges::FullRebuild
    }
    pub(crate) fn scopes(&self, count: usize) -> impl Iterator<Item = ChangeScope<'_>> {
        let start = self.len() - count;
        self.stamps
            .range(start..)
            .zip(self.changes.range(start..))
            .map(|(&(before, after), changes)| ChangeScope {
                before,
                after,
                changes,
            })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PaneLinkPolicy(u8);
impl PaneLinkPolicy {
    pub const TIME_WINDOW: Self = Self(1);
    pub const PLAYHEAD: Self = Self(2);
    pub const SELECTION: Self = Self(4);
    pub const COLLAPSE: Self = Self(8);
    pub const FILTER: Self = Self(16);
    pub const GRAPH_Y: Self = Self(32);
    pub const FOLLOW_PREVIEW: Self = Self(64);
    pub const fn all() -> Self {
        Self(127)
    }
    pub const fn empty() -> Self {
        Self(0)
    }
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}
impl core::ops::BitOr for PaneLinkPolicy {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl core::ops::BitAnd for PaneLinkPolicy {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}
impl core::ops::BitOrAssign for PaneLinkPolicy {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}
