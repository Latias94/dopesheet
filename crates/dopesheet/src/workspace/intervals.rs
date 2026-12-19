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
