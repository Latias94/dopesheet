use crate::id::{DocId, TrackId};
use crate::time::{Tick, TickReal};

/// Playback position last observed by an evaluator, before any extrapolation mapping.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CursorState {
    #[default]
    Unstarted,
    At(TickReal),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CursorBinding {
    pub doc_id: DocId,
    pub track_id: TrackId,
    pub track_rev: u64,
    // Zero identifies a committed read. A projected preview starts at sequence one.
    pub preview_seq: u64,
}

/// A caller-owned cache of the last evaluated span. Any track or view can reuse it.
#[derive(Clone, Copy, Debug)]
pub struct EvalCursor {
    binding: CursorBinding,
    seg_idx: u32,
    state: CursorState,
}

impl Default for EvalCursor {
    fn default() -> Self {
        Self::new()
    }
}

impl EvalCursor {
    const NO_SPAN: u32 = u32::MAX;

    pub const fn new() -> Self {
        Self {
            binding: CursorBinding {
                doc_id: DocId(0),
                track_id: TrackId::from_raw(0, 0),
                track_rev: 0,
                preview_seq: 0,
            },
            seg_idx: Self::NO_SPAN,
            state: CursorState::Unstarted,
        }
    }

    pub const fn state(&self) -> CursorState {
        self.state
    }

    /// Starts a new playback sequence and clears the cached span.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Discards the span cache while retaining the last observed playback position.
    pub fn invalidate(&mut self) {
        self.seg_idx = Self::NO_SPAN;
    }

    pub(super) fn record_sample(&mut self, binding: CursorBinding, time: TickReal) {
        self.binding = binding;
        self.state = CursorState::At(time);
        self.invalidate();
    }
}

/// Finds the owning span for `times[0] <= mapped < times[last]`.
#[inline]
pub(super) fn find_span(
    times: &[Tick],
    mapped: TickReal,
    time: TickReal,
    binding: CursorBinding,
    cursor: Option<&mut EvalCursor>,
) -> usize {
    // `TickReal::from_tick(t) <= mapped` iff `t <= mapped.floor_tick()`, and
    // `mapped < TickReal::from_tick(t)` iff `mapped.floor_tick() < t`.
    let floor = mapped.floor_tick();
    let search = || times.partition_point(|&tick| tick <= floor) - 1;
    let Some(cursor) = cursor else {
        return search();
    };
    let last_span = times.len() - 2;
    let in_span =
        |index: usize| index <= last_span && times[index] <= floor && floor < times[index + 1];
    let index = if cursor.binding == binding && cursor.seg_idx != EvalCursor::NO_SPAN {
        let cached = cursor.seg_idx as usize;
        if in_span(cached) {
            cached
        } else if in_span(cached + 1) {
            cached + 1
        } else if cached + 2 <= last_span && times[cached + 2] <= floor {
            // Forward exponential gallop: handles multi-span steps (e.g. 60 Hz playback over
            // 100 Hz / 1 kHz mocap) in L1 cache without a full-array binary search.
            let mut lo = cached + 2;
            let mut step = 1_usize;
            while lo + step <= last_span && times[lo + step] <= floor {
                lo += step;
                step <<= 1;
            }
            let hi = (lo + step).min(last_span + 1);
            lo + times[lo..hi].partition_point(|&tick| tick <= floor) - 1
        } else if cached > 0 && floor < times[cached] {
            if in_span(cached - 1) {
                cached - 1
            } else {
                let mut hi = cached - 1;
                let mut step = 1_usize;
                while step <= hi && floor < times[hi - step] {
                    hi -= step;
                    step <<= 1;
                }
                let lo = hi.saturating_sub(step);
                lo + times[lo..=hi].partition_point(|&tick| tick <= floor) - 1
            }
        } else {
            search()
        }
    } else {
        search()
    };
    cursor.binding = binding;
    cursor.state = CursorState::At(time);
    cursor.seg_idx = u32::try_from(index).unwrap_or(EvalCursor::NO_SPAN);
    index
}
