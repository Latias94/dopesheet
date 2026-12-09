//! Lazy 4-ary min/max pyramid for scalar curves.

use alloc::vec::Vec;

use crate::curve::{KeyTangent, SpanValueBounds};
use crate::time::{Tick, TickReal};

use super::CurveTrack;
use super::samples::{CurveSamples, PreValues, bounds_of, union};

/// Each leaf owns 64 spans by the index of their left key.
pub const LEAF_SPAN_COUNT: usize = 64;
const ARITY: usize = 4;

#[derive(Clone, Debug, Default)]
struct Level {
    bounds: Vec<Option<SpanValueBounds>>,
}

/// Bounds cached by full leaf and by each parent. Empty entries are dirty nodes.
#[derive(Clone, Debug, Default)]
pub struct CurveEnvelopeTree {
    levels: Vec<Level>,
    span_count: usize,
}

impl CurveEnvelopeTree {
    /// Reserves pyramid storage for a curve of at most `keys` keys.
    pub fn prewarm(&mut self, keys: usize) {
        let mut count = keys.saturating_sub(1).div_ceil(LEAF_SPAN_COUNT);
        let mut level = 0;
        while count > 0 {
            if level == self.levels.len() {
                self.levels.push(Level::default());
            }
            let nodes = &mut self.levels[level].bounds;
            if nodes.capacity() < count {
                nodes.reserve(count - nodes.len());
            }
            if count == 1 {
                break;
            }
            count = count.div_ceil(ARITY);
            level += 1;
        }
    }

    /// Marks all leaves from the first changed span onward dirty after a structural edit.
    pub fn invalidate_from(&mut self, first_span: usize) {
        self.invalidate_spans(first_span, self.span_count.saturating_sub(1));
    }

    /// Marks the leaves and ancestors that own the inclusive span-index range dirty.
    pub fn invalidate_spans(&mut self, first_span: usize, last_span: usize) {
        if first_span > last_span {
            return;
        }
        let mut first = first_span / LEAF_SPAN_COUNT;
        let mut last = last_span / LEAF_SPAN_COUNT;
        for level in &mut self.levels {
            if first < level.bounds.len() {
                let end = last.saturating_add(1).min(level.bounds.len());
                level.bounds[first..end].fill(None);
            }
            first /= ARITY;
            last /= ARITY;
        }
    }

    /// Queries the authored curve inside a closed viewport, including clipped boundary spans.
    ///
    /// Samples must be strictly ordered. Call an invalidation method after modifying cached samples.
    pub fn query_range_bounds(
        &mut self,
        times: &[Tick],
        values: &[f64],
        pre_values: PreValues<'_>,
        tangents: &[KeyTangent],
        min_t: impl Into<TickReal>,
        max_t: impl Into<TickReal>,
    ) -> Option<SpanValueBounds> {
        if times.len() != values.len() || times.len() != tangents.len() {
            return None;
        }
        let min = min_t.into();
        let max = max_t.into();
        let first = TickReal::from_tick(*times.first()?);
        let last = TickReal::from_tick(*times.last()?);
        if min > max || min > last || max < first {
            return None;
        }
        if times.len() == 1 {
            return Some(bounds_of(values[0], values[0]));
        }
        let samples = CurveSamples::new(times, values, pre_values, tangents);
        let spans = times.len() - 1;
        let top = self.resize(spans);
        let query = Query { samples, min, max };
        self.query_node(top, 0, LEAF_SPAN_COUNT * ARITY.pow(top as u32), query)
    }

    /// Read-only query matching [`Self::query_range_bounds`] bit-for-bit while reusing
    /// any already-populated cached pyramid nodes (falling back to span scans only for
    /// uncached leaves or an uninitialized cache).
    pub fn query_range_bounds_cached(
        &self,
        samples: CurveSamples<'_>,
        min: TickReal,
        max: TickReal,
    ) -> Option<SpanValueBounds> {
        let times = samples.times();
        let first = TickReal::from_tick(*times.first()?);
        let last = TickReal::from_tick(*times.last()?);
        if min > max || min > last || max < first {
            return None;
        }
        if times.len() == 1 {
            let v = samples.values()[0];
            return Some(bounds_of(v, v));
        }
        let spans = times.len() - 1;
        if self.span_count != spans || self.levels.is_empty() {
            return samples.span_range_bounds(min, max);
        }
        let Some(top) = self
            .levels
            .iter()
            .rposition(|level| !level.bounds.is_empty())
        else {
            return samples.span_range_bounds(min, max);
        };
        if self.levels[top].bounds.len() != 1 {
            return samples.span_range_bounds(min, max);
        }
        let query = Query { samples, min, max };
        self.query_node_cached(top, 0, LEAF_SPAN_COUNT * ARITY.pow(top as u32), query)
    }

    fn query_node_cached(
        &self,
        level: usize,
        index: usize,
        width: usize,
        query: Query<'_>,
    ) -> Option<SpanValueBounds> {
        let start = index * width;
        let end = (start + width).min(self.span_count);
        let times = query.samples.times();
        let left = TickReal::from_tick(times[start]);
        let right = TickReal::from_tick(times[end]);
        if right < query.min || left > query.max {
            return None;
        }
        if query.min <= left
            && right <= query.max
            && let Some(cached) = self.levels[level].bounds[index]
        {
            return Some(cached);
        }
        if level == 0 {
            return (start..end)
                .filter(|&i| {
                    TickReal::from_tick(times[i]) <= query.max
                        && TickReal::from_tick(times[i + 1]) >= query.min
                })
                .map(|i| query.samples.span_bounds(i, query.min, query.max))
                .reduce(union);
        }
        let children =
            index * ARITY..(index * ARITY + ARITY).min(self.levels[level - 1].bounds.len());
        children
            .filter_map(|child| self.query_node_cached(level - 1, child, width / ARITY, query))
            .reduce(union)
    }

    fn resize(&mut self, spans: usize) -> usize {
        let mut leaves = spans.div_ceil(LEAF_SPAN_COUNT);
        let mut top = 0;
        if self.span_count != spans {
            // The previously last leaf may now own a different number of spans.
            self.invalidate_from(spans.min(self.span_count).saturating_sub(1));
        }
        self.prewarm(spans + 1);
        loop {
            self.levels[top].bounds.resize(leaves, None);
            if leaves == 1 {
                break;
            }
            leaves = leaves.div_ceil(ARITY);
            top += 1;
        }
        for level in &mut self.levels[top + 1..] {
            level.bounds.clear();
        }
        self.span_count = spans;
        top
    }

    fn query_node(
        &mut self,
        level: usize,
        index: usize,
        width: usize,
        query: Query<'_>,
    ) -> Option<SpanValueBounds> {
        let start = index * width;
        let end = (start + width).min(self.span_count);
        let times = query.samples.times();
        let left = TickReal::from_tick(times[start]);
        let right = TickReal::from_tick(times[end]);
        if right < query.min || left > query.max {
            return None;
        }
        if query.min <= left && right <= query.max {
            return Some(self.rebuild_node(level, index, query.samples));
        }
        if level == 0 {
            return (start..end)
                .filter(|&i| {
                    TickReal::from_tick(times[i]) <= query.max
                        && TickReal::from_tick(times[i + 1]) >= query.min
                })
                .map(|i| query.samples.span_bounds(i, query.min, query.max))
                .reduce(union);
        }
        let children =
            index * ARITY..(index * ARITY + ARITY).min(self.levels[level - 1].bounds.len());
        children
            .filter_map(|child| self.query_node(level - 1, child, width / ARITY, query))
            .reduce(union)
    }

    fn rebuild_node(
        &mut self,
        level: usize,
        index: usize,
        samples: CurveSamples<'_>,
    ) -> SpanValueBounds {
        if let Some(bounds) = self.levels[level].bounds[index] {
            return bounds;
        }
        let bounds = if level == 0 {
            let start = index * LEAF_SPAN_COUNT;
            let end = (start + LEAF_SPAN_COUNT).min(self.span_count);
            (start..end)
                .map(|i| {
                    samples.span_bounds(
                        i,
                        TickReal::from_tick(samples.times()[i]),
                        TickReal::from_tick(samples.times()[i + 1]),
                    )
                })
                .reduce(union)
        } else {
            let children =
                index * ARITY..(index * ARITY + ARITY).min(self.levels[level - 1].bounds.len());
            children
                .map(|child| self.rebuild_node(level - 1, child, samples))
                .reduce(union)
        }
        .expect("nonempty envelope node");
        self.levels[level].bounds[index] = Some(bounds);
        bounds
    }
}

#[derive(Clone, Copy)]
struct Query<'a> {
    samples: CurveSamples<'a>,
    min: TickReal,
    max: TickReal,
}

impl CurveTrack {
    /// Queries and lazily refreshes this track's envelope cache.
    pub fn query_range_bounds(
        &mut self,
        min_t: impl Into<TickReal>,
        max_t: impl Into<TickReal>,
    ) -> Option<SpanValueBounds> {
        self.envelope.query_range_bounds(
            &self.times,
            &self.values,
            PreValues::new(&self.keys.dense_to_key, &self.pre_values),
            &self.tangents,
            min_t,
            max_t,
        )
    }
}
