use super::{
    CurvePrimitiveRanges, SegmentEndpointFlags as End, SegmentEndpoints,
    SegmentOriginFlags as Origin, VisibleM4Span, VisibleM4Strip,
};
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::ops::Range;

use crate::curve::{
    CurveModifier, Extrapolation, Interpolation, KeyTangent, SpanValueBounds,
    bezier_parameter_at_real, de_casteljau_split_at_u, eval_easing, map_extrapolation,
    modifier::next_range_boundary, monotone_span_handles,
};
use crate::error::{CoreError, Result};
use crate::eval::evaluate_curve_at_view;
use crate::id::{KeyId, TrackId};
use crate::model::{
    CurveSamples, TimelineDoc, UnitTag,
    preview::{ReadView, ResolvedCurveTrack},
};
use crate::time::{Tick, TickReal};

use super::bezier_clip::{self, Cubic, CurveStyle, PixelRect, Point, PolylineWriter};
use super::snapshot::{ProjectionInput, finite_pixel};
use super::{
    TangentSide, TimelineViewSnapshot, TrackNormalizationRange, ValueAxis, VisibleCurveSegment,
    VisibleGraphKey, VisibleTangentHandle, YAxisMode,
};

#[derive(Clone, Copy, Debug)]
pub(super) struct CurveRange {
    track: TrackId,
    unit: UnitTag,
    // Segment, polyline point, strip, M4 point, key and envelope lengths in flat output order.
    sizes: [usize; 6],
    tail: Option<[usize; 6]>,
    dense: bool,
    key_lod_alpha: u8,
    selection: [usize; 2],
}

pub(super) fn project(
    doc: &mut TimelineDoc,
    input: ProjectionInput<'_>,
    requested_mode: YAxisMode,
    viewport_bounds: [f64; 2],
    (top, bottom): (f32, f32),
    out: &mut TimelineViewSnapshot,
    partial: bool,
) -> Result<(ValueAxis, bool)> {
    if !partial {
        out.scratch_curve_ranges
            .extend(
                input
                    .rows
                    .filter
                    .visible_curves()
                    .iter()
                    .map(|&track| CurveRange {
                        track,
                        unit: doc.track(track).expect("indexed curve").properties().unit,
                        sizes: [0; 6],
                        tail: None,
                        dense: false,
                        key_lod_alpha: 255,
                        selection: [0; 2],
                    }),
            );
    }
    let unit = out.scratch_curve_ranges.first().map(|curve| curve.unit);
    let mixed = !partial
        && out
            .scratch_curve_ranges
            .iter()
            .any(|curve| Some(curve.unit) != unit);
    let mode = if partial {
        out.y_axis_info.effective_mode
    } else if mixed && requested_mode == YAxisMode::GroupedByUnit {
        YAxisMode::Normalized
    } else {
        requested_mode
    };
    let lock = input.overlay.extremum_lock.map(|(a, b)| [a, b]);
    if lock.is_some_and(|[a, b]| !a.is_finite() || !b.is_finite() || a > b) {
        return Err(CoreError::NonFiniteOrOutOfDomain("view extremum lock"));
    }
    if !partial
        && input
            .overlay
            .track_extremum_locks
            .iter()
            .any(|&(_, a, b)| !a.is_finite() || !b.is_finite() || a > b)
    {
        return Err(CoreError::NonFiniteOrOutOfDomain(
            "view track extremum lock",
        ));
    }
    let normalized = mode == YAxisMode::Normalized;
    let bounds = if normalized {
        [-1.0, 1.0]
    } else {
        lock.unwrap_or(viewport_bounds)
    };
    let axis = ValueAxis::new(top, bottom, bounds[0], bounds[1])?;
    out.y_axis_info.effective_mode = mode;
    if !partial {
        out.y_axis_info.unit = if mixed || normalized { None } else { unit };
    }
    [out.y_axis_info.min_label, out.y_axis_info.max_label] = bounds;
    let mut storage_rebased = !partial;
    let mut resized = 0;
    let mut last = 0;
    let count = if partial {
        out.dirty_tracks.len()
    } else {
        out.scratch_curve_ranges.len()
    };
    for n in 0..count {
        let index = if partial {
            let Some(i) = out.curve_index(out.dirty_tracks[n]) else {
                continue;
            };
            i
        } else {
            n
        };
        let CurveRange {
            track: track_id,
            sizes: old,
            ..
        } = out.scratch_curve_ranges[index];
        let scale = if normalized {
            let range = if let Some((a, b)) = input.overlay.track_extremum_lock(track_id) {
                [a, b]
            } else if let Some(bounds) = lock {
                bounds
            } else {
                normalization_range(doc, input, track_id)?
            };
            let record = TrackNormalizationRange {
                track_id,
                min: range[0],
                max: range[1],
            };
            if partial {
                out.y_axis_info.normalization_ranges[index] = record;
            } else {
                out.y_axis_info.normalization_ranges.push(record);
            }
            axis.with_range(range)
        } else {
            axis
        };
        let style = CurveStyle::authored(track_id);
        let before = out.graph_sizes();
        let cull = scale.min_value() < scale.max_value()
            && (!normalized
                || lock.is_some()
                || input.overlay.track_extremum_lock(track_id).is_some());
        #[cfg(test)]
        let cull = cull && !out.disable_culling;
        let (dense, key_lod_alpha) = project_curve(
            doc,
            GraphCurve {
                input,
                axis: scale,
                style,
            },
            out,
            cull,
        )?;
        out.segment_spans.resize(out.curve_segments.len(), None);
        let after = out.graph_sizes();
        let added = core::array::from_fn(|i| after[i] - before[i]);
        let curve = &mut out.scratch_curve_ranges[index];
        curve.dense = dense;
        curve.key_lod_alpha = key_lod_alpha;
        curve.sizes = added;
        if let Some(slot) = out.curve_key_lod_alpha.get_mut(index) {
            *slot = key_lod_alpha;
        }
        if partial {
            if added == old {
                out.overwrite_curve(index, before);
            } else {
                resized += 1;
                last = index;
                curve.tail = Some(before);
                storage_rebased = true;
            }
        }
    }
    if storage_rebased {
        if resized == 1 {
            out.replace_curve(last);
        } else if partial {
            out.merge_graph();
        }
        out.refresh_curve_offsets(doc.track_slot_count());
        out.curve_key_lod_alpha.clear();
        out.curve_key_lod_alpha
            .extend(out.scratch_curve_ranges.iter().map(|c| c.key_lod_alpha));
    }
    Ok((axis, storage_rebased))
}

/// Reused only for batches that change the length of at least one curve.
#[derive(Debug, Default)]
pub(super) struct GraphBuffers {
    hover: HoverControls,
    handle_starts: Vec<usize>,
    changed: Vec<TrackId>,
    handles: Vec<VisibleTangentHandle>,
    dense: Vec<VisibleGraphKey>,
    curve_segments: Vec<VisibleCurveSegment>,
    segment_spans: Vec<Option<NonZeroUsize>>,
    polyline_points: Vec<[f32; 2]>,
    m4_strips: Vec<VisibleM4Strip>,
    m4_points: Vec<[f32; 2]>,
    graph_keys: Vec<VisibleGraphKey>,
    m4_spans: Vec<VisibleM4Span>,
}
impl CurvePrimitiveRanges {
    fn starts(&self) -> [usize; 6] {
        [
            self.curve_segments.start,
            self.polyline_points.start,
            self.m4_strips.start,
            self.m4_points.start,
            self.graph_keys.start,
            self.m4_spans.start,
        ]
    }
}
fn rebase(
    segments: &mut [VisibleCurveSegment],
    strips: &mut [VisibleM4Strip],
    src: [usize; 6],
    dst: [usize; 6],
) {
    for segment in segments {
        if let VisibleCurveSegment::Polyline { point_start, .. } = segment {
            *point_start = *point_start - src[1] + dst[1];
        }
    }
    for strip in strips {
        strip.point_start = strip.point_start - src[3] + dst[3];
    }
}
impl TimelineViewSnapshot {
    fn curve_index(&self, id: TrackId) -> Option<usize> {
        let i = *self.curve_by_slot.get(id.index() as usize)?;
        (self.curve_offsets.get(i)?.track_id == id).then_some(i)
    }
    fn graph_sizes(&self) -> [usize; 6] {
        [
            self.curve_segments.len(),
            self.polyline_points.len(),
            self.m4_strips.len(),
            self.m4_points.len(),
            self.graph_keys.len(),
            self.m4_spans.len(),
        ]
    }
    fn overwrite_curve(&mut self, index: usize, src: [usize; 6]) {
        fn overwrite<T: Copy>(v: &mut Vec<T>, from: usize, to: usize) {
            v.copy_within(from.., to);
            v.truncate(from);
        }
        let dst = self.curve_offsets[index].starts();
        rebase(
            &mut self.curve_segments[src[0]..],
            &mut self.m4_strips[src[2]..],
            src,
            dst,
        );
        overwrite(&mut self.curve_segments, src[0], dst[0]);
        overwrite(&mut self.polyline_points, src[1], dst[1]);
        overwrite(&mut self.m4_strips, src[2], dst[2]);
        overwrite(&mut self.m4_points, src[3], dst[3]);
        overwrite(&mut self.graph_keys, src[4], dst[4]);
        overwrite(&mut self.m4_spans, src[5], dst[5]);
        overwrite(&mut self.segment_spans, src[0], dst[0]);
    }
    // A single resize can reuse the existing flat allocation even on the first collision.
    fn replace_curve(&mut self, index: usize) {
        use super::snapshot::replace_tail;
        let old = &self.curve_offsets[index];
        let dst = old.starts();
        let curve = &mut self.scratch_curve_ranges[index];
        let src = curve.tail.take().expect("resized curve");
        rebase(
            &mut self.curve_segments[src[0]..],
            &mut self.m4_strips[src[2]..],
            src,
            dst,
        );
        if old.polyline_points.len() != curve.sizes[1] || old.m4_points.len() != curve.sizes[3] {
            let mut prev = dst;
            prev[1] = old.polyline_points.end;
            prev[3] = old.m4_points.end;
            let mut next = dst;
            next[1] += curve.sizes[1];
            next[3] += curve.sizes[3];
            rebase(
                &mut self.curve_segments[old.curve_segments.end..src[0]],
                &mut self.m4_strips[old.m4_strips.end..src[2]],
                prev,
                next,
            );
        }
        replace_tail(
            &mut self.curve_segments,
            dst[0],
            old.curve_segments.len(),
            src[0],
        );
        replace_tail(
            &mut self.polyline_points,
            dst[1],
            old.polyline_points.len(),
            src[1],
        );
        replace_tail(&mut self.m4_strips, dst[2], old.m4_strips.len(), src[2]);
        replace_tail(&mut self.m4_points, dst[3], old.m4_points.len(), src[3]);
        replace_tail(&mut self.graph_keys, dst[4], old.graph_keys.len(), src[4]);
        replace_tail(&mut self.m4_spans, dst[5], old.m4_spans.len(), src[5]);
        replace_tail(
            &mut self.segment_spans,
            dst[0],
            old.curve_segments.len(),
            src[0],
        );
    }
    fn merge_graph(&mut self) {
        fn publish<T>(v: &mut Vec<T>, scratch: &mut Vec<T>) {
            core::mem::swap(v, scratch);
            scratch.clear();
        }
        let buf = &mut self.scratch_graph;
        let mut dst = [0; 6];
        for (curve, old) in self
            .scratch_curve_ranges
            .iter_mut()
            .zip(&self.curve_offsets)
        {
            let src = curve.tail.take().unwrap_or_else(|| old.starts());
            let sizes = curve.sizes;
            let ranges: [Range<usize>; 6] = core::array::from_fn(|i| src[i]..src[i] + sizes[i]);
            buf.curve_segments
                .extend_from_slice(&self.curve_segments[ranges[0].clone()]);
            buf.polyline_points
                .extend_from_slice(&self.polyline_points[ranges[1].clone()]);
            buf.m4_strips
                .extend_from_slice(&self.m4_strips[ranges[2].clone()]);
            buf.m4_points
                .extend_from_slice(&self.m4_points[ranges[3].clone()]);
            buf.graph_keys
                .extend_from_slice(&self.graph_keys[ranges[4].clone()]);
            buf.m4_spans
                .extend_from_slice(&self.m4_spans[ranges[5].clone()]);
            buf.segment_spans
                .extend_from_slice(&self.segment_spans[ranges[0].clone()]);

            rebase(
                &mut buf.curve_segments[dst[0]..],
                &mut buf.m4_strips[dst[2]..],
                src,
                dst,
            );
            for (d, n) in dst.iter_mut().zip(sizes) {
                *d += n;
            }
        }
        publish(&mut self.curve_segments, &mut buf.curve_segments);
        publish(&mut self.polyline_points, &mut buf.polyline_points);
        publish(&mut self.m4_strips, &mut buf.m4_strips);
        publish(&mut self.m4_points, &mut buf.m4_points);
        publish(&mut self.graph_keys, &mut buf.graph_keys);
        publish(&mut self.m4_spans, &mut buf.m4_spans);
        publish(&mut self.segment_spans, &mut buf.segment_spans);
    }
}

fn normalization_range(
    doc: &mut TimelineDoc,
    input: ProjectionInput<'_>,
    id: TrackId,
) -> Result<[f64; 2]> {
    let window = input.window;
    let authored = doc.query_curve_range_bounds(id, input.read_view, window.min, window.max)?;
    curve_normalization_bounds(doc, id, input.read_view, window.min, window.max, authored)
}

/// Shared visible Y-axis normalization bounds used by both `GraphEditor` projection and
/// `interaction` hit-testing so dual-valued boundary knots and cyclic extrapolations
/// map to the exact same vertical axis.
pub(crate) fn curve_normalization_bounds(
    doc: &TimelineDoc,
    id: TrackId,
    read_view: ReadView,
    min: TickReal,
    max: TickReal,
    authored: Option<SpanValueBounds>,
) -> Result<[f64; 2]> {
    let first = evaluate_curve_at_view(doc, id, read_view, min, None)?;
    let last = evaluate_curve_at_view(doc, id, read_view, max, None)?;
    let mut lo = first.min(last);
    let mut hi = first.max(last);
    if let Some(bounds) = authored {
        lo = lo.min(bounds.min_v);
        hi = hi.max(bounds.max_v);
    }
    let committed = doc.curve_track(id)?;
    if !committed.modifiers().is_empty() {
        // The modified bounds query includes stepped time mapping and extrapolated tails.
        return Ok([lo, hi]);
    }
    let resolved = doc.resolve_curve_track(id, read_view)?;
    let samples = resolved.samples();
    let times = samples.times();
    if times.len() >= 2 {
        let first_t = times[0];
        let last_t = times[times.len() - 1];
        let period = last_t.diff_i128(first_t);
        if period > 0 {
            let cycle_delta = samples.values()[times.len() - 1] - samples.values()[0];
            let mut include_cyclic = |mode: Extrapolation,
                                      side_min: TickReal,
                                      side_max: TickReal| {
                if side_min >= side_max
                    || !matches!(
                        mode,
                        Extrapolation::Cycle
                            | Extrapolation::CycleWithOffset
                            | Extrapolation::PingPong
                    )
                {
                    return;
                }
                let k_start = side_min.floor_tick().diff_i128(first_t).div_euclid(period);
                let k_end = side_max.floor_tick().diff_i128(first_t).div_euclid(period);
                let spans_full_period =
                    side_max.diff_f64(side_min) >= period as f64 || k_end - k_start >= 2;
                let (m_lo, m_hi) = if spans_full_period {
                    (TickReal::from_tick(first_t), TickReal::from_tick(last_t))
                } else {
                    let a = map_extrapolation(side_min, first_t, last_t, mode, mode, 0.0, [0.0; 2])
                        .mapped_time;
                    let b = map_extrapolation(side_max, first_t, last_t, mode, mode, 0.0, [0.0; 2])
                        .mapped_time;
                    if k_start == k_end {
                        (a.min(b), a.max(b))
                    } else {
                        (TickReal::from_tick(first_t), TickReal::from_tick(last_t))
                    }
                };
                if let Some(ext) = samples.span_range_bounds(m_lo, m_hi) {
                    if mode == Extrapolation::CycleWithOffset {
                        let o0 = k_start as f64 * cycle_delta;
                        let o1 = k_end as f64 * cycle_delta;
                        lo = lo.min(ext.min_v + o0.min(o1));
                        hi = hi.max(ext.max_v + o0.max(o1));
                    } else {
                        lo = lo.min(ext.min_v);
                        hi = hi.max(ext.max_v);
                    }
                }
            };
            let first_real = TickReal::from_tick(first_t);
            let last_real = TickReal::from_tick(last_t);
            if min < first_real {
                include_cyclic(committed.pre_extrapolation, min, max.min(first_real));
            }
            if max > last_real {
                include_cyclic(committed.post_extrapolation, min.max(last_real), max);
            }
        }
    }
    Ok([lo, hi])
}

#[derive(Clone, Copy)]
pub(super) struct GraphCurve<'a> {
    pub input: ProjectionInput<'a>,
    pub axis: ValueAxis,
    pub style: CurveStyle,
}

impl GraphCurve<'_> {
    pub(super) fn rect(self) -> PixelRect {
        PixelRect {
            width: self.input.window.width_px,
            top: self.axis.top_px(),
            bottom: self.axis.bottom_px(),
        }
    }
    fn point(self, time: TickReal, value: f64) -> Point {
        [self.input.window.x(time), self.axis.value_to_y(value)]
    }
}

// Keep a rounding margin at the scale of both the axis and the source values.
fn outside(axis: ValueAxis, b: SpanValueBounds) -> bool {
    let scale = axis
        .min_value()
        .abs()
        .max(axis.max_value().abs())
        .max(b.min_v.abs())
        .max(b.max_v.abs())
        .max(f64::MIN_POSITIVE);
    let margin = scale * (64.0 * f64::EPSILON);
    b.max_v + margin < axis.min_value() || b.min_v - margin > axis.max_value()
}

fn curve_key_lod_alpha(spans_len: usize, width_px: f64, dense: bool) -> u8 {
    if dense || !width_px.is_finite() || width_px <= 0.0 {
        return 0;
    }
    let density = spans_len as f64 / width_px;
    if density <= 0.8 {
        255
    } else if density >= 1.8 {
        0
    } else {
        let t = (1.8 - density) / (1.8 - 0.8);
        let smooth = t * t * (3.0 - 2.0 * t);
        libm::round(smooth * 255.0).clamp(0.0, 255.0) as u8
    }
}

fn project_curve(
    doc: &mut TimelineDoc,
    graph: GraphCurve<'_>,
    out: &mut TimelineViewSnapshot,
    cull: bool,
) -> Result<(bool, u8)> {
    let GraphCurve { input, axis, style } = graph;
    let track_id = style.track_id;
    let curve = doc.resolve_curve_track(track_id, input.read_view)?;
    let samples = curve.samples();
    let times = samples.times();
    let window = input.window;
    let spans = span_indices(times, window.min, window.max);
    let dense = spans.len() as f64 > window.width_px * super::m4::DENSE_SPANS_PER_PX;
    let key_lod_alpha = curve_key_lod_alpha(spans.len(), window.width_px, dense);
    let committed = doc.curve_track(track_id)?;
    let tree = match curve {
        ResolvedCurveTrack::Committed(c) => c.envelope(),
        ResolvedCurveTrack::Preview(c) => c.projected().envelope(),
    };
    let count = times.len().saturating_sub(1);
    let root = tree.cached_full_bounds(count).filter(|_| cull);
    let authored_controls_visible = root.is_none_or(|b| !outside(axis, b));
    // Each node includes the outgoing key at both ends. A skipped run can also
    // bypass static key projection, while its last key still starts the next span.
    let skip_block = |index: usize, start: usize| {
        if cull && count >= 64 && index < count {
            for (level, width) in [(1, 256), (0, 64)] {
                if (index == start || index.is_multiple_of(width))
                    && tree
                        .cached_block(count, index / width, level)
                        .is_some_and(|b| outside(axis, b))
                {
                    return width - index % width;
                }
            }
        }
        0
    };
    if !dense && authored_controls_visible {
        let visible = window.key_indices(times);
        let mut index = visible.start;
        while index < visible.end {
            let skip = skip_block(index, visible.start);
            if skip == 0
                && let Some(key) = graph.key(doc, curve, index)
            {
                out.graph_keys.push(key);
            }
            index += skip.max(1);
        }
    }
    if let Some(raw) = root {
        let base = |lo, hi| {
            if lo >= times[0].into() && hi <= times[count].into() {
                return Some(raw);
            }
            crate::model::envelope::base_bounds_with_extrapolation(
                samples,
                curve.default_value(),
                [committed.pre_extrapolation, committed.post_extrapolation],
                lo,
                hi,
                |_, _| Some(raw),
            )
        };
        let evaluated_curve_visible = crate::curve::range_bounds_with_modifiers(
            samples,
            curve.default_value(),
            committed.modifiers(),
            window.min,
            window.max,
            base,
        )
        .is_none_or(|b| !outside(axis, b));
        // The first incoming value is outside the authored span tree. A linear
        // tail can cross the viewport at the jump even when its last sample misses.
        let first_jump_visible = committed.modifiers().is_empty()
            && window.min < times[0].into()
            && window.max >= times[0].into()
            && matches!(
                committed.pre_extrapolation,
                Extrapolation::Hold | Extrapolation::Linear
            )
            && samples.right_in_value(0).is_some_and(|incoming| {
                let outgoing = samples.values()[0];
                !outside(
                    axis,
                    SpanValueBounds {
                        min_v: incoming.min(outgoing),
                        max_v: incoming.max(outgoing),
                    },
                )
            });
        if !evaluated_curve_visible && !first_jump_visible {
            return Ok((dense, key_lod_alpha));
        }
    }
    if !committed.modifiers().is_empty() {
        project_modified_curve(doc, graph, committed.modifiers(), out)?;
        return Ok((dense, key_lod_alpha));
    }
    if times.len() < 2 {
        let y = axis.value_to_y(samples.held_value_at(window.min, curve.default_value()));
        bezier_clip::emit_line(
            [[0., y], [window.width_px, y]],
            graph.rect(),
            style.exterior(false, false),
            &mut out.curve_segments,
        );
        return Ok((dense, key_lod_alpha));
    }
    project_exterior(doc, graph, samples, out)?;
    if dense {
        super::m4::project(doc, graph, out)?;
        return Ok((true, 0));
    }
    out.segment_spans.resize(out.curve_segments.len(), None);
    let mut index = spans.start;
    while index < spans.end {
        let skip = skip_block(index, spans.start);
        if skip > 0 {
            index += skip;
            continue;
        }
        project_span(graph, &CurveSpan::new(samples, index), out, cull);
        out.segment_spans
            .resize(out.curve_segments.len(), NonZeroUsize::new(index + 1));
        index += 1;
    }
    Ok((false, key_lod_alpha))
}

/// Projects the modified scalar result at pixel-scale intervals. Authored keys and
/// their handles remain editable controls. Normalization uses the analytic bounds.
fn project_modified_curve(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    modifiers: &[CurveModifier],
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    let window = graph.input.window;
    let times = doc
        .resolve_curve_track(graph.style.track_id, graph.input.read_view)?
        .samples()
        .times();
    let first = times.first().copied().map(TickReal::from_tick);
    let last = times.last().copied().map(TickReal::from_tick);
    let mut start = window.min;
    for end in [first, last, Some(window.max)].into_iter().flatten() {
        if end <= start || end > window.max {
            continue;
        }
        let knot = |t: TickReal| {
            times
                .binary_search_by_key(&t, |time| TickReal::from_tick(*time))
                .is_ok()
        };
        let mut style = graph.style.trimmed(!knot(start), !knot(end));
        if first.is_none_or(|t| start < t) || last.is_none_or(|t| end > t) {
            style.origin |= Origin::EXTRAPOLATED;
        }
        project_modified_interval(doc, graph, modifiers, out, style, start, end)?;
        start = end;
    }
    Ok(())
}

fn project_modified_interval(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    modifiers: &[CurveModifier],
    out: &mut TimelineViewSnapshot,
    style: CurveStyle,
    start: TickReal,
    end: TickReal,
) -> Result<()> {
    let window = graph.input.window;
    let steps = libm::ceil((window.x(end) - window.x(start)) * 2.0).clamp(2.0, 4096.0) as u128;
    let extent = end.0.abs_diff(start.0);
    let whole = extent / steps;
    let remainder = extent % steps;
    let mut writer = PolylineWriter::new(&mut out.polyline_points, graph.rect(), style.endpoints);
    let sampler =
        crate::eval::curve_eval::resolved_sampler(doc, style.track_id, graph.input.read_view)?;
    let mut cursor = crate::eval::EvalCursor::new();
    let mut previous = None;
    let mut append = |time| {
        if previous.is_some_and(|(prior, _)| prior >= time) {
            return;
        }
        let value = sampler.sample(time, Some(&mut cursor));
        let point = graph.point(time, value);
        if let Some((_, a)) = previous
            && let Some((range, endpoints)) = writer.line(a, point)
        {
            out.curve_segments.push(VisibleCurveSegment::Polyline {
                track_id: style.track_id,
                color_token: style.color_token,
                point_start: range.start,
                point_len: range.len(),
                endpoints,
                origin: style.origin | Origin::SAMPLED,
            });
        }
        previous = Some((time, point));
    };
    let mut boundary = next_range_boundary(modifiers, start, end);
    for step in 0..=steps {
        // Unsigned local interpolation spans even opposite i64 extremes without
        // conversion of the absolute coordinate to floating point.
        let offset = whole * step + remainder * step / steps;
        let time = TickReal(start.0.wrapping_add(offset as i128));
        while let Some(edge) = boundary.filter(|&edge| edge <= time) {
            // Sample both sides even when a whole modifier range fits between
            // adjacent pixel samples. The boundary owns the outgoing value.
            append(TickReal(edge.0 - 1));
            append(edge);
            boundary = next_range_boundary(modifiers, edge, end);
        }
        append(time);
    }
    if let Some((range, endpoints)) = writer.finish() {
        out.curve_segments.push(VisibleCurveSegment::Polyline {
            track_id: style.track_id,
            color_token: style.color_token,
            point_start: range.start,
            point_len: range.len(),
            endpoints,
            origin: style.origin | Origin::SAMPLED,
        });
    }
    Ok(())
}

/// Projects held, linear, and cyclic/ping-pong tails adjoining the authored spans.
fn project_exterior(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    samples: CurveSamples<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    let window = graph.input.window;
    let id = graph.style.track_id;
    let committed = doc.curve_track(id)?;
    let times = samples.times();
    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    let sample = |t| evaluate_curve_at_view(doc, id, graph.input.read_view, t, None);
    if window.min < first {
        let end = window.max.min(first);
        match committed.pre_extrapolation {
            Extrapolation::Hold | Extrapolation::Linear => {
                let incoming = samples.right_in_value(0).expect("first curve key");
                let value = if end == first { incoming } else { sample(end)? };
                bezier_clip::emit_line(
                    [
                        graph.point(window.min, sample(window.min)?),
                        graph.point(end, value),
                    ],
                    graph.rect(),
                    graph.style.exterior(false, end == first),
                    &mut out.curve_segments,
                );
                if window.contains(first) {
                    bezier_clip::emit_line(
                        [
                            graph.point(first, incoming),
                            graph.point(first, samples.values()[0]),
                        ],
                        graph.rect(),
                        graph.style.exterior(true, true).jump(End::AUTHORED_KNOT),
                        &mut out.curve_segments,
                    );
                }
            }
            mode => project_exterior_cyclic(doc, graph, samples, mode, window.min, end, out)?,
        }
    }
    if window.max > last {
        let start = window.min.max(last);
        match committed.post_extrapolation {
            Extrapolation::Hold | Extrapolation::Linear => {
                bezier_clip::emit_line(
                    [
                        graph.point(start, sample(start)?),
                        graph.point(window.max, sample(window.max)?),
                    ],
                    graph.rect(),
                    graph.style.exterior(start == last, false),
                    &mut out.curve_segments,
                );
            }
            mode => project_exterior_cyclic(doc, graph, samples, mode, start, window.max, out)?,
        }
    }
    Ok(())
}

fn tick_i128_diff_f64(tick: i128, origin: TickReal) -> f64 {
    let whole = tick - i128::from(origin.floor_tick().0);
    let frac =
        (origin.raw_q64_64() & ((1_i128 << TickReal::FRAC_BITS) - 1)) as f64 * libm::exp2(-64.0);
    whole as f64 - frac
}

#[allow(clippy::float_cmp)]
fn project_exterior_cyclic(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    samples: CurveSamples<'_>,
    mode: Extrapolation,
    side_min: TickReal,
    side_max: TickReal,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    if side_min >= side_max {
        return Ok(());
    }
    let window = graph.input.window;
    let times = samples.times();
    let first = times[0];
    let last = times[times.len() - 1];
    let period = last.diff_i128(first);
    if period <= 0 {
        return Ok(());
    }
    let k_start = side_min.floor_tick().diff_i128(first).div_euclid(period);
    let k_end = side_max.floor_tick().diff_i128(first).div_euclid(period);
    let cycle_count = (k_end - k_start + 1).max(0) as u128;
    let authored_spans = (times.len() - 1) as u128;
    let max_spans = (window.width_px * super::m4::DENSE_SPANS_PER_PX).max(256.0) as u128;
    let rect = graph.rect();
    let style = graph.style.exterior(true, true);

    // Extreme zoom-out guard: sample densely across the exterior pixel span instead of
    // iterating thousands of sub-pixel cycles.
    if cycle_count.saturating_mul(authored_spans) > max_spans {
        let seam = End::AUTHORED_KNOT | End::CYCLE_SEAM;
        let mut style = style.trimmed(true, true);
        let is_seam = |t: TickReal| {
            t.raw_q64_64() as u64 == 0 && t.floor_tick().diff_i128(first).rem_euclid(period) == 0
        };
        if is_seam(side_min) {
            style.endpoints.start = seam;
        }
        if is_seam(side_max) {
            style.endpoints.end = seam;
        }
        if mode == Extrapolation::PingPong
            && k_start & 1 != 0
            && (k_start == k_end || (k_end == k_start + 1 && is_seam(side_max)))
        {
            style.origin |= Origin::REVERSED;
        }
        let x0 = window.x(side_min);
        let x1 = window.x(side_max);
        let steps = libm::ceil(x1 - x0).clamp(2.0, 2048.0) as usize;
        let span = side_max.diff_f64(side_min);
        let sampler =
            crate::eval::curve_eval::resolved_sampler(doc, style.track_id, graph.input.read_view)?;
        let mut writer = PolylineWriter::new(&mut out.polyline_points, rect, style.endpoints);
        let mut prev: Option<Point> = None;
        for step in 0..=steps {
            let frac = step as f64 / steps as f64;
            let time = if step == 0 {
                side_min
            } else if step == steps {
                side_max
            } else {
                TickReal::try_from_f64(span * frac)
                    .ok()
                    .and_then(|dt| side_min.checked_add(dt))
                    .unwrap_or(side_max)
                    .clamp(side_min, side_max)
            };
            let value = sampler.sample(time, None);
            let point = graph.point(time, value);
            if let Some(a) = prev
                && let Some((range, endpoints)) = writer.line(a, point)
            {
                out.curve_segments.push(VisibleCurveSegment::Polyline {
                    track_id: style.track_id,
                    color_token: style.color_token,
                    point_start: range.start,
                    point_len: range.len(),
                    endpoints,
                    origin: style.origin | Origin::SAMPLED,
                });
            }
            prev = Some(point);
        }
        if let Some((range, endpoints)) = writer.finish() {
            out.curve_segments.push(VisibleCurveSegment::Polyline {
                track_id: style.track_id,
                color_token: style.color_token,
                point_start: range.start,
                point_len: range.len(),
                endpoints,
                origin: style.origin | Origin::SAMPLED,
            });
        }
        return Ok(());
    }

    let cycle_delta = samples.values()[times.len() - 1] - samples.values()[0];
    let lo_off = side_min.diff_f64(window.min);
    let hi_off = side_max.diff_f64(window.min);
    for k in k_start..=k_end {
        let reversed = mode == Extrapolation::PingPong && (k & 1) != 0;
        let y_offset = if mode == Extrapolation::CycleWithOffset {
            k as f64 * cycle_delta
        } else {
            0.0
        };
        let cycle_start = i128::from(first.0) + k * period;
        for index in 0..times.len() - 1 {
            let span = CurveSpan::new(samples, index);
            let span_len = span.len();
            if span_len <= 0.0 {
                continue;
            }
            let (s0, s1) = if reversed {
                (
                    cycle_start + last.diff_i128(span.times[1]),
                    cycle_start + last.diff_i128(span.times[0]),
                )
            } else {
                (
                    cycle_start + span.times[0].diff_i128(first),
                    cycle_start + span.times[1].diff_i128(first),
                )
            };
            let s0_off = tick_i128_diff_f64(s0, window.min);
            let s1_off = tick_i128_diff_f64(s1, window.min);
            if s1_off < lo_off || s0_off > hi_off {
                continue;
            }
            let c0 = s0_off.max(lo_off);
            let c1 = s1_off.min(hi_off);
            let mut style = style;
            if index == 0 {
                style.endpoints.start |= End::CYCLE_SEAM;
            }
            if index + 2 == times.len() {
                style.endpoints.end |= End::CYCLE_SEAM;
            }
            if span.discontinuous() {
                style.endpoints.end |= End::DISCONTINUITY;
            }
            if reversed {
                style.origin |= Origin::REVERSED;
                core::mem::swap(&mut style.endpoints.start, &mut style.endpoints.end);
            }
            let style = style.trimmed(c0 > s0_off, c1 < s1_off);
            let v0 = span.values[0] + y_offset;
            let v1 = span.values[1] + y_offset;
            let [left_v, right_v] = if reversed { [v1, v0] } else { [v0, v1] };
            if c0 < c1 {
                match span.tangents[0].interpolation {
                    Interpolation::Constant => {
                        let y = graph.axis.value_to_y(v0);
                        bezier_clip::emit_line(
                            [[c0 * window.px_per_tick, y], [c1 * window.px_per_tick, y]],
                            rect,
                            style,
                            &mut out.curve_segments,
                        );
                    }
                    Interpolation::Linear => {
                        let at = |off: f64| {
                            let d0 = off - s0_off;
                            let d1 = s1_off - off;
                            let diff = right_v - left_v;
                            let y = if !diff.is_finite() {
                                graph.axis.value_to_y(
                                    left_v * (d1 / span_len) + right_v * (d0 / span_len),
                                )
                            } else if d0 <= d1 {
                                graph.axis.value_to_y_offset(left_v, diff * (d0 / span_len))
                            } else {
                                graph
                                    .axis
                                    .value_to_y_offset(right_v, -diff * (d1 / span_len))
                            };
                            [off * window.px_per_tick, y]
                        };
                        bezier_clip::emit_line(
                            [at(c0), at(c1)],
                            rect,
                            style,
                            &mut out.curve_segments,
                        );
                    }
                    Interpolation::CubicBezier => {
                        let ((out_t, out_v), (in_t, in_v)) = span.corrected_handles();
                        let mut controls = if reversed {
                            [
                                [s0_off * window.px_per_tick, graph.axis.value_to_y(v1)],
                                [
                                    (s0_off - in_t) * window.px_per_tick,
                                    graph.axis.value_to_y_offset(v1, in_v),
                                ],
                                [
                                    (s1_off - out_t) * window.px_per_tick,
                                    graph.axis.value_to_y_offset(v0, out_v),
                                ],
                                [s1_off * window.px_per_tick, graph.axis.value_to_y(v0)],
                            ]
                        } else {
                            [
                                [s0_off * window.px_per_tick, graph.axis.value_to_y(v0)],
                                [
                                    (s0_off + out_t) * window.px_per_tick,
                                    graph.axis.value_to_y_offset(v0, out_v),
                                ],
                                [
                                    (s1_off + in_t) * window.px_per_tick,
                                    graph.axis.value_to_y_offset(v1, in_v),
                                ],
                                [s1_off * window.px_per_tick, graph.axis.value_to_y(v1)],
                            ]
                        };
                        let param_at = |target_real: TickReal| -> f64 {
                            let mapped = map_extrapolation(
                                target_real,
                                first,
                                last,
                                mode,
                                mode,
                                0.0,
                                [0.0; 2],
                            )
                            .mapped_time;
                            let u = bezier_parameter_at_real(
                                span.times[0],
                                &span.tangents[0],
                                span.times[1],
                                &span.tangents[1],
                                mapped,
                            );
                            if reversed { 1.0 - u } else { u }
                        };
                        let u0 = if c0 > s0_off { param_at(side_min) } else { 0.0 };
                        let mut u1 = if c1 < s1_off { param_at(side_max) } else { 1.0 };
                        if u0 > 0.0 && u0 < 1.0 {
                            let (_, right_half) = de_casteljau_split_at_u(controls, u0);
                            controls = right_half;
                            u1 = ((u1 - u0) / (1.0 - u0)).clamp(0.0, 1.0);
                        }
                        if u1 > 0.0 && u1 < 1.0 {
                            let (left_half, _) = de_casteljau_split_at_u(controls, u1);
                            controls = left_half;
                        }
                        bezier_clip::emit_cubic(controls, rect, style, &mut out.curve_segments);
                    }
                    Interpolation::Easing(spec) => {
                        let s_lo = ((c0 - s0_off) / span_len).clamp(0.0, 1.0);
                        let s_hi = ((c1 - s0_off) / span_len).clamp(0.0, 1.0);
                        let (e_lo, e_hi) = if reversed {
                            (1.0 - s_hi, 1.0 - s_lo)
                        } else {
                            (s_lo, s_hi)
                        };
                        let x0 = c0 * window.px_per_tick;
                        let x1 = c1 * window.px_per_tick;
                        let dv = v1 - v0;
                        let mut writer =
                            PolylineWriter::new(&mut out.polyline_points, rect, style.endpoints);
                        let mut emit = |range: Range<usize>, endpoints: SegmentEndpoints| {
                            out.curve_segments.push(VisibleCurveSegment::Polyline {
                                track_id: style.track_id,
                                color_token: style.color_token,
                                point_start: range.start,
                                point_len: range.len(),
                                endpoints,
                                origin: style.origin | Origin::SAMPLED,
                            });
                        };
                        if e_lo < e_hi {
                            bezier_clip::easing_polyline(
                                spec,
                                [0., 1.],
                                |f, _| {
                                    let u = if reversed {
                                        e_hi - f * (e_hi - e_lo)
                                    } else {
                                        e_lo + f * (e_hi - e_lo)
                                    };
                                    let factor = eval_easing(spec, u);
                                    let y = if dv.is_finite() {
                                        graph.axis.value_to_y_offset(v0, dv * factor)
                                    } else {
                                        graph.axis.value_to_y((1.0 - factor) * v0 + factor * v1)
                                    };
                                    [x0 + f * (x1 - x0), y]
                                },
                                |a, b| {
                                    if let Some((range, endpoints)) = writer.line(a, b) {
                                        emit(range, endpoints);
                                    }
                                },
                            );
                        } else {
                            let factor = eval_easing(spec, e_lo);
                            let y = if dv.is_finite() {
                                graph.axis.value_to_y_offset(v0, dv * factor)
                            } else {
                                graph.axis.value_to_y((1.0 - factor) * v0 + factor * v1)
                            };
                            if let Some((range, endpoints)) = writer.line([x0, y], [x1, y]) {
                                emit(range, endpoints);
                            }
                        }
                        if let Some((range, endpoints)) = writer.finish() {
                            emit(range, endpoints);
                        }
                    }
                }
            }
            let exact_right = span.exact_right + y_offset;
            let jump = if reversed { s0_off } else { s1_off };
            let incoming = if span.tangents[0].interpolation == Interpolation::Constant {
                v0
            } else {
                v1
            };
            if jump >= lo_off && jump <= hi_off && incoming != exact_right && k != 0 {
                let mut points = [incoming, exact_right]
                    .map(|v| [jump * window.px_per_tick, graph.axis.value_to_y(v)]);
                if reversed {
                    points.reverse();
                }
                let edge = if reversed {
                    style.endpoints.start
                } else {
                    style.endpoints.end
                };
                bezier_clip::emit_line(points, rect, style.jump(edge), &mut out.curve_segments);
            }
        }
        // Connect vertical cycle seams when Cycle wraps between unequal endpoints.
        if mode == Extrapolation::Cycle && samples.values()[0] != samples.values()[times.len() - 1]
        {
            let seam_off = tick_i128_diff_f64(cycle_start, window.min);
            if seam_off >= lo_off && seam_off <= hi_off {
                let x = seam_off * window.px_per_tick;
                bezier_clip::emit_line(
                    [
                        [x, graph.axis.value_to_y(samples.values()[times.len() - 1])],
                        [x, graph.axis.value_to_y(samples.values()[0])],
                    ],
                    rect,
                    style.jump(End::CYCLE_SEAM | End::AUTHORED_KNOT),
                    &mut out.curve_segments,
                );
            }
        }
    }
    Ok(())
}

/// Includes the span crossing the left edge and the left limit of a jump at that edge.
pub(super) fn span_indices(times: &[Tick], min: TickReal, max: TickReal) -> Range<usize> {
    let first = times
        .partition_point(|&t| TickReal::from_tick(t) < min)
        .saturating_sub(1);
    let end = times
        .partition_point(|&t| TickReal::from_tick(t) < max)
        .min(times.len().saturating_sub(1));
    first..end
}

#[derive(Clone, Copy)]
pub(super) struct CurveSpan {
    pub times: [Tick; 2],
    pub values: [f64; 2],
    pub exact_right: f64,
    pub tangents: [KeyTangent; 2],
}

impl CurveSpan {
    pub fn new(curve: CurveSamples<'_>, index: usize) -> Self {
        let right = index + 1;
        Self {
            times: [curve.times()[index], curve.times()[right]],
            values: [
                curve.values()[index],
                curve.right_in_value(right).unwrap_or(curve.values()[right]),
            ],
            exact_right: curve.values()[right],
            tangents: [curve.tangents()[index], curve.tangents()[right]],
        }
    }

    #[allow(clippy::float_cmp)]
    fn discontinuous(&self) -> bool {
        let incoming = if self.tangents[0].interpolation == Interpolation::Constant {
            self.values[0]
        } else {
            self.values[1]
        };
        incoming != self.exact_right
    }
    fn outside(&self, axis: ValueAxis) -> bool {
        let [a, b] = self.values;
        let mut lo = a.min(self.exact_right);
        let mut hi = a.max(self.exact_right);
        match self.tangents[0].interpolation {
            Interpolation::Easing(_) => return false,
            Interpolation::Constant => {}
            Interpolation::Linear => {
                lo = lo.min(b);
                hi = hi.max(b);
            }
            Interpolation::CubicBezier => {
                for v in [a + self.tangents[0].out_dv, b + self.tangents[1].in_dv, b] {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
        }
        outside(
            axis,
            SpanValueBounds {
                min_v: lo,
                max_v: hi,
            },
        )
    }
    pub fn len(&self) -> f64 {
        self.times[1].diff_i128(self.times[0]) as f64
    }

    pub fn corrected_handles(&self) -> ((f64, f64), (f64, f64)) {
        monotone_span_handles(self.len(), &self.tangents[0], &self.tangents[1])
    }

    fn controls(&self, graph: GraphCurve<'_>) -> Cubic {
        let ((out_t, out_v), (in_t, in_v)) = self.corrected_handles();
        let window = graph.input.window;
        let left = TickReal::from_tick(self.times[0]);
        let right = TickReal::from_tick(self.times[1]);
        let [v0, v1] = self.values;
        [
            graph.point(left, v0),
            [
                (left.diff_f64(window.min) + out_t) * window.px_per_tick,
                graph.axis.value_to_y_offset(v0, out_v),
            ],
            [
                (right.diff_f64(window.min) + in_t) * window.px_per_tick,
                graph.axis.value_to_y_offset(v1, in_v),
            ],
            graph.point(right, v1),
        ]
    }
}

#[allow(clippy::float_cmp)]
fn project_span(
    graph: GraphCurve<'_>,
    span: &CurveSpan,
    out: &mut TimelineViewSnapshot,
    cull: bool,
) {
    if cull && span.outside(graph.axis) {
        return;
    }
    let GraphCurve { input, axis, style } = graph;
    let [left, right] = span.times.map(TickReal::from_tick);
    let [v0, v1] = span.values;
    let mut style = style;
    if span.discontinuous() {
        style.endpoints.end |= End::DISCONTINUITY;
    }
    let style = style.trimmed(left < input.window.min, right > input.window.max);
    let p0 = graph.point(left, v0);
    let p1 = graph.point(right, v1);
    let exact = graph.point(right, span.exact_right);
    let rect = graph.rect();
    match span.tangents[0].interpolation {
        Interpolation::Constant => {
            bezier_clip::emit_step(p0, exact, rect, style, &mut out.curve_segments);
            return;
        }
        Interpolation::Linear => {
            let at = |time: TickReal| {
                let d0 = time.diff_f64(left);
                let d1 = right.diff_f64(time);
                let diff = v1 - v0;
                let y = if !diff.is_finite() {
                    axis.value_to_y(v0 * (d1 / span.len()) + v1 * (d0 / span.len()))
                } else if d0 <= d1 {
                    axis.value_to_y_offset(v0, diff * (d0 / span.len()))
                } else {
                    axis.value_to_y_offset(v1, -diff * (d1 / span.len()))
                };
                [input.window.x(time), y]
            };
            bezier_clip::emit_line(
                [
                    at(left.max(input.window.min)),
                    at(right.min(input.window.max)),
                ],
                rect,
                style,
                &mut out.curve_segments,
            );
        }
        Interpolation::CubicBezier => {
            bezier_clip::emit_cubic(span.controls(graph), rect, style, &mut out.curve_segments);
        }
        Interpolation::Easing(spec) => {
            let start = left.max(input.window.min);
            let end = right.min(input.window.max);
            let lo = start.ratio_in_span(span.times[0], span.times[1]);
            let hi = end.ratio_in_span(span.times[0], span.times[1]);
            let x0 = input.window.x(start);
            let x1 = input.window.x(end);
            let mut writer = PolylineWriter::new(&mut out.polyline_points, rect, style.endpoints);
            let mut emit = |range: Range<usize>, endpoints: SegmentEndpoints| {
                out.curve_segments.push(VisibleCurveSegment::Polyline {
                    track_id: style.track_id,
                    color_token: style.color_token,
                    point_start: range.start,
                    point_len: range.len(),
                    endpoints,
                    origin: style.origin | Origin::SAMPLED,
                });
            };
            let dv = v1 - v0;
            if lo < hi {
                bezier_clip::easing_polyline(
                    spec,
                    [lo, hi],
                    |u, factor| {
                        let f = (u - lo) / (hi - lo);
                        let y = if dv.is_finite() {
                            axis.value_to_y_offset(v0, dv * factor)
                        } else {
                            axis.value_to_y((1.0 - factor) * v0 + factor * v1)
                        };
                        [x0 + f * (x1 - x0), y]
                    },
                    |a, b| {
                        if let Some((range, endpoints)) = writer.line(a, b) {
                            emit(range, endpoints);
                        }
                    },
                );
            } else if start < end {
                let factor = crate::curve::eval_easing(spec, lo);
                let y = if dv.is_finite() {
                    axis.value_to_y_offset(v0, dv * factor)
                } else {
                    axis.value_to_y((1.0 - factor) * v0 + factor * v1)
                };
                if let Some((range, endpoints)) = writer.line([x0, y], [x1, y]) {
                    emit(range, endpoints);
                }
            }
            if let Some((range, endpoints)) = writer.finish() {
                emit(range, endpoints);
            }
        }
    }
    if input.window.contains(right) && p1 != exact {
        bezier_clip::emit_line(
            [p1, exact],
            rect,
            style.jump(End::AUTHORED_KNOT),
            &mut out.curve_segments,
        );
    }
}

fn dense_index(curve: ResolvedCurveTrack<'_>, key: KeyId) -> Option<usize> {
    match curve {
        ResolvedCurveTrack::Committed(c) => c.dense_index(key),
        ResolvedCurveTrack::Preview(c) => c.projected().dense_index(key),
    }
}
fn key_id(curve: ResolvedCurveTrack<'_>, i: usize) -> KeyId {
    match curve {
        ResolvedCurveTrack::Committed(c) => c.dense_to_key()[i],
        ResolvedCurveTrack::Preview(c) => c.projected().dense_to_key()[i],
    }
}
impl GraphCurve<'_> {
    fn key(
        self,
        doc: &TimelineDoc,
        curve: ResolvedCurveTrack<'_>,
        i: usize,
    ) -> Option<VisibleGraphKey> {
        let samples = curve.samples();
        let tick = samples.times()[i];
        let value = samples.values()[i];
        let p = self.point(tick.into(), value);
        let key = key_id(curve, i);
        let key_type = match curve {
            ResolvedCurveTrack::Committed(c) => c.key_type(key),
            ResolvedCurveTrack::Preview(_) => doc.key_type(self.style.track_id, key),
        };
        self.rect().contains(p).then(|| VisibleGraphKey {
            track_id: self.style.track_id,
            key_id: key,
            tick,
            value,
            position_px: p.map(finite_pixel),
            interpolation: samples.tangents()[i].interpolation,
            key_type,
        })
    }
}

/// Resolve collision survivors once per selection. Hover reuses this sparse index.
pub(super) fn select(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    for &(i, _) in &out.active_keys {
        if let Some(range) = out.scratch_curve_ranges.get_mut(i) {
            range.selection = [0; 2];
        }
    }
    out.active_keys.clear();
    for group in input.keys.chunk_by(|a, b| a.0 == b.0) {
        let track = group[0].0;
        let Some(i) = out.curve_index(track) else {
            continue;
        };
        let curve = doc.resolve_curve_track(track, input.read_view)?;
        out.active_keys.extend(
            group
                .iter()
                .filter_map(|&(_, k)| Some((i, dense_index(curve, k)?))),
        );
    }
    out.active_keys.sort_unstable();
    out.active_keys.dedup();
    for &track in input.overlay.selected_tracks {
        if let Some(r) = out.curve_ranges_for_track(track) {
            let range = r.curve_segments.clone();
            out.interaction
                .selected_curve_segments
                .extend(range.map(|j| j as u32));
        }
    }
    let mut offset = 0;
    for keys in out.active_keys.chunk_by(|a, b| a.0 == b.0) {
        let i = keys[0].0;
        out.scratch_curve_ranges[i].selection = [offset, offset + keys.len()];
        offset += keys.len();
        let r = &out.curve_offsets[i];
        let curve = doc.resolve_curve_track(r.track_id, input.read_view)?;
        let selected = |index| keys.binary_search(&(i, index)).is_ok();
        for j in r.graph_keys.clone() {
            if dense_index(curve, out.graph_keys[j].key_id).is_some_and(selected) {
                out.interaction.selected_graph_keys.push(j as u32);
            }
        }
        for j in r.curve_segments.clone() {
            if out.segment_spans[j]
                .is_some_and(|span| selected(span.get() - 1) || selected(span.get()))
            {
                out.interaction.selected_curve_segments.push(j as u32);
            }
        }
    }
    out.interaction.selected_curve_segments.sort_unstable();
    out.interaction.selected_curve_segments.dedup();
    Ok(())
}

fn append_controls(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    axis: Option<ValueAxis>,
    out: &mut TimelineViewSnapshot,
    (i, index): (usize, usize),
    selected: bool,
) -> Result<()> {
    let Some(axis) = axis else {
        return Ok(());
    };
    let state = &mut out.interaction;
    let range = &out.scratch_curve_ranges[i];
    let track_id = range.track;
    let axis = out
        .y_axis_info
        .normalization_ranges
        .get(i)
        .map_or(axis, |r| axis.with_range([r.min, r.max]));
    let graph = GraphCurve {
        input,
        axis,
        style: CurveStyle::authored(track_id),
    };
    let curve = doc.resolve_curve_track(track_id, input.read_view)?;
    let samples = curve.samples();
    if !input.window.contains(samples.times()[index].into()) {
        return Ok(());
    }
    if range.dense
        && let Some(key) = graph.key(doc, curve, index)
    {
        state.dense_graph_keys.push(key);
    }
    let key_id = key_id(curve, index);
    for (left, side) in [
        (index.checked_sub(1), TangentSide::Incoming),
        (
            (index + 1 < samples.times().len()).then_some(index),
            TangentSide::Outgoing,
        ),
    ] {
        let Some(left) = left else {
            continue;
        };
        if samples.tangents()[left].interpolation != Interpolation::CubicBezier {
            continue;
        }
        let [p0, p1, p2, p3] = CurveSpan::new(samples, left).controls(graph);
        let (knot, handle) = match side {
            TangentSide::Incoming => (p3, p2),
            TangentSide::Outgoing => (p0, p1),
        };
        if !graph.rect().contains(knot)
            || handle
                .iter()
                .any(|p| !p.is_finite() || p.abs() > f64::from(f32::MAX))
        {
            continue;
        }
        let hovered = !selected
            && matches!(input.overlay.hovered,Some(super::HoverTarget::TangentHandle{side:s,..}) if s==side);
        let weighted = samples.tangents()[index]
            .flags
            .contains(crate::curve::TangentFlags::WEIGHTED);
        state.tangent_handles.push(VisibleTangentHandle {
            track_id,
            key_id,
            side,
            tangent_mode: samples.tangents()[index].tangent_mode,
            flags: super::TangentHandleFlags::new(selected, hovered, weighted),
            knot_px: knot.map(finite_pixel),
            handle_px: handle.map(finite_pixel),
        });
    }
    Ok(())
}

// Selected controls occupy a stable prefix. The only transient storage is the
// hovered key and its two handles, or one highlight within the selected prefix.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct HoverControls {
    highlighted: Option<usize>,
    extra_handles: usize,
    extra_dense: bool,
    track: Option<TrackId>,
}

fn apply_hover(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    axis: Option<ValueAxis>,
    out: &mut TimelineViewSnapshot,
) -> Result<HoverControls> {
    let mut result = HoverControls::default();
    let Some((track, key)) = input.overlay.hovered_key() else {
        return Ok(result);
    };
    let Some(i) = out.curve_index(track) else {
        return Ok(result);
    };
    let Some(index) = dense_index(doc.resolve_curve_track(track, input.read_view)?, key) else {
        return Ok(result);
    };
    let [start, end] = out.scratch_curve_ranges[i].selection;
    if let Ok(offset) = out.active_keys[start..end].binary_search(&(i, index)) {
        if let Some(super::HoverTarget::TangentHandle { side, .. }) = input.overlay.hovered {
            let positions = &out.scratch_graph.handle_starts;
            let first = positions[start + offset];
            let handles =
                &mut out.interaction.tangent_handles[first..positions[start + offset + 1]];
            for (local, handle) in handles.iter_mut().enumerate() {
                if handle.side == side {
                    handle.set_hovered(true);
                    result.highlighted = Some(first + local);
                    result.track = Some(track);
                }
            }
        }
    } else {
        let handles = out.interaction.tangent_handles.len();
        let dense = out.interaction.dense_graph_keys.len();
        append_controls(doc, input, axis, out, (i, index), false)?;
        result.extra_handles = out.interaction.tangent_handles.len() - handles;
        result.extra_dense = out.interaction.dense_graph_keys.len() != dense;
        if result.extra_handles != 0 || result.extra_dense {
            result.track = Some(track);
        }
    }
    Ok(result)
}

fn update_hover(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    axis: Option<ValueAxis>,
    out: &mut TimelineViewSnapshot,
) -> Result<bool> {
    let old = out.scratch_graph.hover;
    let state = &mut out.interaction;
    if let Some(j) = old.highlighted {
        state.tangent_handles[j].set_hovered(false);
    }
    let start = state.tangent_handles.len() - old.extra_handles;
    let handles = [
        state.tangent_handles.get(start).copied(),
        state.tangent_handles.get(start + 1).copied(),
    ];
    state.tangent_handles.truncate(start);
    let dense = if old.extra_dense {
        state.dense_graph_keys.pop()
    } else {
        None
    };
    let next = apply_hover(doc, input, axis, out)?;
    out.scratch_graph.hover = next;
    let state = &out.interaction;
    let next_handles = [
        state.tangent_handles.get(start).copied(),
        state.tangent_handles.get(start + 1).copied(),
    ];
    let next_dense = state
        .dense_graph_keys
        .get(state.selected_dense_graph_keys.len())
        .copied();
    if old != next || handles != next_handles || dense != next_dense {
        for id in [old.track, next.track.filter(|id| Some(*id) != old.track)]
            .into_iter()
            .flatten()
        {
            out.damage.push(super::ProjectionDamage::Handles(id));
        }
    }
    let identity = |h: VisibleTangentHandle| (h.track_id, h.key_id, h.side);
    Ok(dense != next_dense
        || handles.map(|h| h.map(identity)) != next_handles.map(|h| h.map(identity)))
}

pub(super) fn controls(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    axis: Option<ValueAxis>,
    out: &mut TimelineViewSnapshot,
    hover_only: bool,
) -> Result<bool> {
    if hover_only {
        return update_hover(doc, input, axis, out);
    }
    let state = &mut out.interaction;
    let old = &mut out.scratch_graph;
    old.handles.clone_from(&state.tangent_handles);
    old.dense.clone_from(&state.dense_graph_keys);
    let old_hover = old.hover;
    let old_selected = old
        .dense
        .len()
        .saturating_sub(usize::from(old.hover.extra_dense));
    state.tangent_handles.clear();
    state.dense_graph_keys.clear();
    state.selected_dense_graph_keys.clear();
    old.handle_starts.clear();
    for j in 0..out.active_keys.len() {
        let key = out.active_keys[j];
        out.scratch_graph
            .handle_starts
            .push(out.interaction.tangent_handles.len());
        append_controls(doc, input, axis, out, key, true)?;
    }
    out.scratch_graph
        .handle_starts
        .push(out.interaction.tangent_handles.len());
    let state = &mut out.interaction;
    state
        .selected_dense_graph_keys
        .extend((0..state.dense_graph_keys.len()).map(|i| i as u32));
    out.scratch_graph.hover = apply_hover(doc, input, axis, out)?;
    let state = &out.interaction;
    let old = &mut out.scratch_graph;
    let handles = |h: &VisibleTangentHandle| (h.track_id, h.key_id, h.side);
    let keys = |k: &VisibleGraphKey| (k.track_id, k.key_id);
    let rebased = !old
        .handles
        .iter()
        .map(handles)
        .eq(state.tangent_handles.iter().map(handles))
        || !old
            .dense
            .iter()
            .map(keys)
            .eq(state.dense_graph_keys.iter().map(keys));
    if out.damage.contains(&super::ProjectionDamage::Styles) {
        let changed = &mut old.changed;
        changed.clear();
        let old_handles = old.handles.len().saturating_sub(old_hover.extra_handles);
        let new_handles = state.tangent_handles.len() - old.hover.extra_handles;
        let new_selected = state.selected_dense_graph_keys.len();
        changed_tracks(
            &old.handles[..old_handles],
            &state.tangent_handles[..new_handles],
            |h| h.track_id,
            &out.curve_by_slot,
            changed,
        );
        changed_tracks(
            &old.dense[..old_selected],
            &state.dense_graph_keys[..new_selected],
            |k| k.track_id,
            &out.curve_by_slot,
            changed,
        );
        if old.handles[old_handles..] != state.tangent_handles[new_handles..]
            || old.dense[old_selected..] != state.dense_graph_keys[new_selected..]
        {
            changed.extend(old_hover.track);
            changed.extend(old.hover.track);
        }
        changed.sort_unstable();
        changed.dedup();
        out.damage.extend(
            changed
                .iter()
                .copied()
                .map(super::ProjectionDamage::Handles),
        );
    }
    Ok(rebased)
}

// Compare per-track runs, ignoring shifts caused by inserts on earlier tracks.
fn changed_tracks<T: PartialEq>(
    old: &[T],
    new: &[T],
    track: impl Fn(&T) -> TrackId,
    slots: &[usize],
    changed: &mut Vec<TrackId>,
) {
    let order = |id: TrackId| {
        slots
            .get(id.index() as usize)
            .copied()
            .unwrap_or(usize::MAX)
    };
    let mut a = old.chunk_by(|x, y| track(x) == track(y)).peekable();
    let mut b = new.chunk_by(|x, y| track(x) == track(y)).peekable();
    while let Some((x, y)) = a.peek().zip(b.peek()) {
        let left = track(&x[0]);
        let right = track(&y[0]);
        if left == right {
            if x != y {
                changed.push(left);
            }
            a.next();
            b.next();
        } else if order(right) < order(left) {
            changed.push(right);
            b.next();
        } else {
            changed.push(left);
            a.next();
        }
    }
    changed.extend(a.chain(b).map(|run| track(&run[0])));
}

impl TimelineViewSnapshot {
    fn refresh_curve_offsets(&mut self, slots: usize) {
        self.curve_offsets.clear();
        self.curve_by_slot.resize(slots, usize::MAX);
        let mut offsets = [0; 6];
        for curve in &self.scratch_curve_ranges {
            let ranges: [Range<usize>; 6] = core::array::from_fn(|i| {
                let start = offsets[i];
                offsets[i] += curve.sizes[i];
                start..offsets[i]
            });
            let [
                curve_segments,
                polyline_points,
                m4_strips,
                m4_points,
                graph_keys,
                m4_spans,
            ] = ranges;
            self.curve_by_slot[curve.track.index() as usize] = self.curve_offsets.len();
            self.curve_offsets.push(super::CurvePrimitiveRanges {
                track_id: curve.track,
                series_kind: super::GraphSeriesKind::ScalarCurve,
                unit: curve.unit,
                curve_segments,
                polyline_points,
                m4_strips,
                m4_points,
                graph_keys,
                m4_spans,
            });
        }
    }
}
