//! Lazy 4-ary min/max pyramid for scalar curves.

use alloc::vec::Vec;

use crate::curve::{
    Extrapolation, KeyTangent, SpanValueBounds, extrapolation_endpoint_slope, map_extrapolation,
    modifier::finite, range_bounds_with_modifiers,
};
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
    root_level: usize,
}

impl CurveEnvelopeTree {
    /// Reads a clean root without allocating or rebuilding any nodes.
    pub fn cached_full_bounds(&self, expected_spans: usize) -> Option<SpanValueBounds> {
        if self.span_count != expected_spans {
            return None;
        }
        *self.levels.get(self.root_level)?.bounds.first()?
    }
    #[cfg(feature = "edit")]
    pub(crate) fn cached_block(
        &self,
        expected_spans: usize,
        index: usize,
        level: usize,
    ) -> Option<SpanValueBounds> {
        if self.span_count != expected_spans {
            return None;
        }
        *self.levels.get(level)?.bounds.get(index)?
    }
    /// Heap storage retained by the level array and its node buffers.
    pub fn retained_bytes(&self) -> usize {
        self.levels.capacity() * size_of::<Level>()
            + self
                .levels
                .iter()
                .map(|level| level.bounds.capacity() * size_of::<Option<SpanValueBounds>>())
                .sum::<usize>()
    }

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
        self.root_level = top;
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
            samples.unclipped_range_bounds(start, end)
        } else {
            let children =
                index * ARITY..(index * ARITY + ARITY).min(self.levels[level - 1].bounds.len());
            children
                .map(|child| self.rebuild_node(level - 1, child, samples))
                .reduce(union)
                .expect("nonempty envelope node")
        };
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
        let min = min_t.into();
        let max = max_t.into();
        let samples = CurveSamples::new(
            &self.times,
            &self.values,
            PreValues::new(&self.keys.dense_to_key, &self.pre_values),
            &self.tangents,
        );
        let mut query = |lo, hi| {
            self.envelope.query_range_bounds(
                samples.times(),
                samples.values(),
                samples.pre_values(),
                samples.tangents(),
                lo,
                hi,
            )
        };
        if self.modifiers.is_empty() {
            return query(min, max);
        }
        range_bounds_with_modifiers(
            samples,
            self.default_value,
            &self.modifiers,
            min,
            max,
            |lo, hi| {
                base_bounds_with_extrapolation(
                    samples,
                    self.default_value,
                    [self.pre_extrapolation, self.post_extrapolation],
                    lo,
                    hi,
                    &mut query,
                )
            },
        )
    }
}

/// Includes the curve's raw extrapolated values when a stepped modifier maps a
/// visible interval beyond the authored spans. The callback queries authored bounds.
pub(crate) fn base_bounds_with_extrapolation(
    samples: CurveSamples<'_>,
    default_value: f64,
    extrapolation: [Extrapolation; 2],
    min: TickReal,
    max: TickReal,
    mut query: impl FnMut(TickReal, TickReal) -> Option<SpanValueBounds>,
) -> Option<SpanValueBounds> {
    if min > max || samples.times().len() < 2 {
        return samples.held_range_bounds(min, max, default_value);
    }
    let times = samples.times();
    let last_index = times.len() - 1;
    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[last_index]);
    let mut query = |lo, hi| {
        if lo > hi {
            return None;
        }
        // The base envelope's clipped parameters may round to a knot on a
        // wide span. Include the evaluator's endpoint-anchored samples as well.
        let endpoints = bounds_of(
            samples.held_value_at(lo, default_value),
            samples.held_value_at(hi, default_value),
        );
        Some(query(lo, hi).map_or(endpoints, |bounds| union(bounds, endpoints)))
    };
    let mut bounds = query(min.max(first), max.min(last));
    for (before, mode) in [true, false].into_iter().zip(extrapolation) {
        let (lo, hi, endpoint, index, value) = if before && min < first {
            (
                min,
                max.min(TickReal(first.0 - 1)),
                first,
                0,
                samples.right_in_value(0)?,
            )
        } else if !before && max > last {
            (
                min.max(TickReal(last.0 + 1)),
                max,
                last,
                last_index,
                samples.values()[last_index],
            )
        } else {
            continue;
        };
        let exterior = match mode {
            Extrapolation::Hold => bounds_of(value, value),
            Extrapolation::Linear => {
                let tangent = samples.tangents()[index];
                let (left, handle) = if before {
                    (0, (tangent.in_dt, tangent.in_dv))
                } else {
                    (last_index - 1, (tangent.out_dt, tangent.out_dv))
                };
                let slope = extrapolation_endpoint_slope(
                    Some(handle),
                    (times[left], samples.values()[left]),
                    (times[left + 1], samples.right_in_value(left + 1)?),
                );
                let at = |t: TickReal| finite(value + slope * t.diff_f64(endpoint));
                bounds_of(at(lo), at(hi))
            }
            mode => cyclic_bounds(samples, mode, lo, hi, &mut query)?,
        };
        bounds = Some(bounds.map_or(exterior, |b| union(b, exterior)));
    }
    bounds
}

fn cyclic_bounds(
    samples: CurveSamples<'_>,
    mode: Extrapolation,
    lo: TickReal,
    hi: TickReal,
    query: &mut impl FnMut(TickReal, TickReal) -> Option<SpanValueBounds>,
) -> Option<SpanValueBounds> {
    let times = samples.times();
    let first = times[0];
    let last = *times.last()?;
    let period = last.diff_i128(first);
    let lap = |t: TickReal| t.floor_tick().diff_i128(first).div_euclid(period);
    let k0 = lap(lo);
    let k1 = lap(hi);
    let delta = if mode == Extrapolation::CycleWithOffset {
        *samples.values().last()? - samples.values()[0]
    } else {
        0.0
    };
    let map = |t| map_extrapolation(t, first, last, mode, mode, 0.0, [0.0; 2]);
    let a = map(lo);
    let b = map(hi);
    let mut part = |x: TickReal, y: TickReal, min_lap: i128, max_lap: i128| {
        let b = query(x.min(y), x.max(y))?;
        let offsets = bounds_of(min_lap as f64 * delta, max_lap as f64 * delta);
        Some(SpanValueBounds {
            min_v: finite(b.min_v + offsets.min_v),
            max_v: finite(b.max_v + offsets.max_v),
        })
    };
    if k0 == k1 {
        return part(a.mapped_time, b.mapped_time, k0, k0);
    }
    let end = if a.reversed { first } else { last };
    let start = if b.reversed { last } else { first };
    let mut bounds = union(
        part(a.mapped_time, end.into(), k0, k0)?,
        part(start.into(), b.mapped_time, k1, k1)?,
    );
    if k1 > k0 + 1 {
        bounds = union(bounds, part(first.into(), last.into(), k0 + 1, k1 - 1)?);
    }
    Some(bounds)
}
