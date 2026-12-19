//! Retained publication history and optional links between timeline panes.
use crate::PublicationStamp;
use crate::transaction::{ApplyReceipt, ChangeScope, ChangeSet};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingPaneChanges<'a> {
    UpToDate,
    Incremental(&'a [ChangeSet]),
    FullRebuild,
}

/// Parallel contiguous storage keeps borrowed ranges valid across wraparound.
#[derive(Debug)]
pub struct PublicationLog {
    capacity: usize,
    stamps: Vec<(PublicationStamp, PublicationStamp)>,
    changes: Vec<ChangeSet>,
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
            stamps: Vec::new(),
            changes: Vec::new(),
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
            .last()
            .is_some_and(|&(_, after)| after != receipt.before_stamp)
        {
            self.clear();
        }
        if self.len() == self.capacity {
            self.stamps.remove(0);
            self.changes.remove(0);
        }
        self.stamps
            .push((receipt.before_stamp, receipt.after_stamp));
        self.changes.push(receipt.changes.clone());
    }
    pub(crate) fn pending(&self, rev: u64, head: PublicationStamp) -> PendingPaneChanges<'_> {
        if rev == head.publish_rev {
            return PendingPaneChanges::UpToDate;
        }
        if self.stamps.last().is_some_and(|&(_, after)| after == head)
            && let Some(index) = self
                .stamps
                .iter()
                .position(|(before, _)| before.publish_rev == rev)
        {
            return PendingPaneChanges::Incremental(&self.changes[index..]);
        }
        PendingPaneChanges::FullRebuild
    }
    pub(crate) fn scopes(&self, count: usize) -> impl Iterator<Item = ChangeScope<'_>> {
        self.stamps
            .iter()
            .zip(&self.changes)
            .skip(self.len() - count)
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
