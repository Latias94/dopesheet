use crate::eval::EvalInterval;
use alloc::vec::Vec;

/// Ordered frame traversals. Playback and a subsequent seek fit inline.
#[derive(Clone, Debug, Default)]
pub struct PlaybackIntervals {
    inline: [EvalInterval; 2],
    used: usize,
    overflow: Vec<EvalInterval>,
}
impl PlaybackIntervals {
    pub fn push(&mut self, interval: EvalInterval) {
        if self.used < self.inline.len() {
            self.inline[self.used] = interval;
            self.used += 1;
        } else {
            if self.overflow.is_empty() {
                self.overflow.extend_from_slice(&self.inline);
            }
            self.overflow.push(interval);
        }
    }
    pub fn as_slice(&self) -> &[EvalInterval] {
        if self.overflow.is_empty() {
            &self.inline[..self.used]
        } else {
            &self.overflow
        }
    }
}
impl core::ops::Deref for PlaybackIntervals {
    type Target = [EvalInterval];
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}
impl<'a> IntoIterator for &'a PlaybackIntervals {
    type Item = &'a EvalInterval;
    type IntoIter = core::slice::Iter<'a, EvalInterval>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl PlaybackIntervals {
    /// Clear all recorded intervals while preserving any overflow heap capacity.
    pub fn clear(&mut self) {
        self.used = 0;
        self.overflow.clear();
    }
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }
    pub fn is_empty(&self) -> bool {
        self.used == 0
    }
    pub fn capacity(&self) -> usize {
        self.inline.len().max(self.overflow.capacity())
    }
    pub fn reserve(&mut self, additional: usize) {
        let needed = self.len().saturating_add(additional);
        if needed > self.capacity() {
            self.overflow.reserve(needed - self.overflow.len());
        }
    }
    pub fn with_capacity(cap: usize) -> Self {
        let mut intervals = Self::default();
        intervals.reserve(cap);
        intervals
    }
    pub fn iter_mut(&mut self) -> core::slice::IterMut<'_, EvalInterval> {
        if self.overflow.is_empty() {
            self.inline[..self.used].iter_mut()
        } else {
            self.overflow.iter_mut()
        }
    }
}
impl Extend<EvalInterval> for PlaybackIntervals {
    fn extend<I: IntoIterator<Item = EvalInterval>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        self.reserve(iter.size_hint().0);
        for interval in iter {
            self.push(interval);
        }
    }
}
impl FromIterator<EvalInterval> for PlaybackIntervals {
    fn from_iter<I: IntoIterator<Item = EvalInterval>>(iter: I) -> Self {
        let mut intervals = Self::default();
        intervals.extend(iter);
        intervals
    }
}
impl IntoIterator for PlaybackIntervals {
    type Item = EvalInterval;
    type IntoIter = core::iter::Chain<
        core::iter::Take<core::array::IntoIter<EvalInterval, 2>>,
        alloc::vec::IntoIter<EvalInterval>,
    >;
    fn into_iter(self) -> Self::IntoIter {
        let count = if self.overflow.is_empty() {
            self.used
        } else {
            0
        };
        self.inline.into_iter().take(count).chain(self.overflow)
    }
}
impl<'a> IntoIterator for &'a mut PlaybackIntervals {
    type Item = &'a mut EvalInterval;
    type IntoIter = core::slice::IterMut<'a, EvalInterval>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// Identifier for a shared playback clock group on [`crate::MultiViewHost`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ClockGroupId(pub u64);

/// Explicit clock ownership for a pane on [`crate::MultiViewHost`], independent of
/// [`crate::PaneLinkPolicy`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ClockBinding {
    /// Driven by the host's primary shared playback clock.
    #[default]
    Shared,
    /// Driven by a private clock owned solely by this pane.
    Independent,
    /// Driven by an explicit shared clock group identified by [`ClockGroupId`].
    Group(ClockGroupId),
    /// Driven externally by the host; skipped by [`crate::MultiViewHost::step_playback`].
    External,
}

/// One pane's traversal emitted by [`crate::MultiViewHost::step_playback_into`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanePlaybackInterval {
    pub session_id: crate::SessionId,
    pub interval: EvalInterval,
}
