use super::{
    CurveIsolationMode, CurvePrimitiveRanges, CurveVisualFlags, ExtrapolationVisibility,
    GhostCurveSnapshot, GraphSeriesKind, QuatDiscontinuityKind, QuatGraphMode,
    SegmentEndpointFlags as End, SegmentEndpoints, SegmentOriginFlags as Origin, VisibleM4Span,
    VisibleM4Strip, VisibleQuatDiscontinuity,
};
use alloc::vec::Vec;
use core::f64::consts::PI;
use core::num::NonZeroUsize;
use core::ops::Range;

use crate::curve::{
    CurveModifier, Extrapolation, Interpolation, KeyTangent, QuatInterp, SpanValueBounds,
    bezier_parameter_at_real, de_casteljau_split_at_u, eval_easing, eval_modifier_time,
    eval_modifier_value, eval_span_at_real, extrapolation_endpoint_slope, map_extrapolation,
    modifier::next_range_boundary, monotone_span_handles, quat_conj, quat_dot, quat_mul,
};
use crate::error::{CoreError, Result};
use crate::eval::{EvalCursor, evaluate_curve_at_view, evaluate_quat_at_view};
use crate::id::{KeyId, TrackId};
use crate::model::{
    CurveSamples, QuatTrack, TimelineDoc, UnitTag,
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
    series_kind: GraphSeriesKind,
    unit: UnitTag,
    // Segment, polyline point, strip, M4 point, key and envelope lengths in flat output order.
    sizes: [usize; 6],
    tail: Option<[usize; 6]>,
    dense: bool,
    key_lod_alpha: u8,
    selection: [usize; 2],
}

#[inline]
fn show_extrapolation(vis: ExtrapolationVisibility, mode: Extrapolation) -> bool {
    match vis {
        ExtrapolationVisibility::Hidden => false,
        ExtrapolationVisibility::NonHoldOnly => mode != Extrapolation::Hold,
        ExtrapolationVisibility::Always => true,
    }
}

#[inline]
fn quat_interpolation(interp: QuatInterp) -> Interpolation {
    match interp {
        QuatInterp::Constant => Interpolation::Constant,
        QuatInterp::Slerp => Interpolation::Linear,
        QuatInterp::Squad | QuatInterp::CubicHermite => Interpolation::CubicBezier,
    }
}

pub(super) fn refresh_curve_flags(input: ProjectionInput<'_>, out: &mut TimelineViewSnapshot) {
    out.curve_flags.clear();
    let dim_unpinned = input.overlay.curve_isolation == CurveIsolationMode::DimUnpinned
        && !input.overlay.pinned_curves.is_empty();
    let has_effective_solo = input.rows.topology.has_effective_solo();
    for range in &out.curve_offsets {
        let track_id = range.track_id;
        let is_pinned = input.overlay.pinned_curves.contains(&track_id);
        let mut flags = CurveVisualFlags::empty();
        if is_pinned {
            flags |= CurveVisualFlags::PINNED;
        }
        if dim_unpinned && !is_pinned {
            flags |= CurveVisualFlags::ISOLATION_DIMMED;
        }
        if let Some(node) = input.rows.topology.get(track_id) {
            if node.inherited_muted {
                flags |= CurveVisualFlags::MUTED;
            } else if has_effective_solo && !node.solo_eligible {
                flags |= CurveVisualFlags::SOLO_DIMMED;
            }
        }
        out.curve_flags.push(flags);
    }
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
                        series_kind: GraphSeriesKind::ScalarCurve,
                        unit: doc.track(track).expect("indexed curve").properties().unit,
                        sizes: [0; 6],
                        tail: None,
                        dense: false,
                        key_lod_alpha: 255,
                        selection: [0; 2],
                    }),
            );
        for &track in input.rows.filter.visible_quats() {
            match input.quat_graph_mode {
                QuatGraphMode::ComponentsXyzw => {
                    for comp in 0..4u8 {
                        out.scratch_curve_ranges.push(CurveRange {
                            track,
                            series_kind: GraphSeriesKind::QuatComponent(comp),
                            unit: UnitTag::Unitless,
                            sizes: [0; 6],
                            tail: None,
                            dense: false,
                            key_lod_alpha: 255,
                            selection: [0; 2],
                        });
                    }
                }
                QuatGraphMode::AngularVelocityDeg => {
                    out.scratch_curve_ranges.push(CurveRange {
                        track,
                        series_kind: GraphSeriesKind::QuatAngularVelocity,
                        unit: UnitTag::Degrees,
                        sizes: [0; 6],
                        tail: None,
                        dense: false,
                        key_lod_alpha: 255,
                        selection: [0; 2],
                    });
                }
                QuatGraphMode::AngularVelocityRad => {
                    out.scratch_curve_ranges.push(CurveRange {
                        track,
                        series_kind: GraphSeriesKind::QuatAngularVelocity,
                        unit: UnitTag::Radians,
                        sizes: [0; 6],
                        tail: None,
                        dense: false,
                        key_lod_alpha: 255,
                        selection: [0; 2],
                    });
                }
            }
        }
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
    let mut project_series = |doc: &mut TimelineDoc,
                              out: &mut TimelineViewSnapshot,
                              index: usize|
     -> Result<()> {
        let CurveRange {
            track: track_id,
            series_kind,
            sizes: old,
            ..
        } = out.scratch_curve_ranges[index];
        let scale = if normalized {
            let range = if let Some((a, b)) = input.overlay.track_extremum_lock(track_id) {
                [a, b]
            } else if let Some(bounds) = lock {
                bounds
            } else {
                match series_kind {
                    GraphSeriesKind::ScalarCurve => normalization_range(doc, input, track_id)?,
                    GraphSeriesKind::QuatComponent(comp) => {
                        quat_component_normalization_range(doc, input, track_id, comp)?
                    }
                    GraphSeriesKind::QuatAngularVelocity => quat_velocity_normalization_range(
                        doc,
                        input,
                        track_id,
                        input.quat_graph_mode == QuatGraphMode::AngularVelocityDeg,
                    )?,
                }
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
        let graph = GraphCurve {
            input,
            axis: scale,
            style,
        };
        let (dense, key_lod_alpha) = match series_kind {
            GraphSeriesKind::ScalarCurve => project_curve(doc, graph, out, cull)?,
            GraphSeriesKind::QuatComponent(comp) => project_quat_component(doc, graph, comp, out)?,
            GraphSeriesKind::QuatAngularVelocity => project_quat_angular_velocity(
                doc,
                graph,
                input.quat_graph_mode == QuatGraphMode::AngularVelocityDeg,
                out,
            )?,
        };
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
        Ok(())
    };
    if partial {
        for n in 0..out.dirty_tracks.len() {
            let dirty_track = out.dirty_tracks[n];
            let Some(mut index) = out.curve_index(dirty_track) else {
                continue;
            };
            while index < out.scratch_curve_ranges.len()
                && out.scratch_curve_ranges[index].track == dirty_track
            {
                project_series(doc, out, index)?;
                index += 1;
            }
        }
    } else {
        for index in 0..out.scratch_curve_ranges.len() {
            project_series(doc, out, index)?;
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
    if !input.rows.filter.visible_quats().is_empty() || !out.quat_discontinuities.is_empty() {
        refresh_quat_discontinuities(doc, input, out)?;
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
            && show_extrapolation(input.extrapolation_visibility, committed.pre_extrapolation)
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
        let vis = input.extrapolation_visibility;
        let show_pre = show_extrapolation(vis, committed.pre_extrapolation);
        let show_post = show_extrapolation(vis, committed.post_extrapolation);
        if times.is_empty() {
            if show_pre || show_post {
                let y = axis.value_to_y(curve.default_value());
                bezier_clip::emit_line(
                    [[0., y], [window.width_px, y]],
                    graph.rect(),
                    style.exterior(false, false),
                    &mut out.curve_segments,
                );
            }
        } else {
            let t0 = TickReal::from_tick(times[0]);
            let incoming = samples.right_in_value(0).unwrap_or(samples.values()[0]);
            let outgoing = samples.values()[0];
            if incoming.to_bits() == outgoing.to_bits() {
                let y = axis.value_to_y(outgoing);
                if show_pre && show_post {
                    bezier_clip::emit_line(
                        [[0., y], [window.width_px, y]],
                        graph.rect(),
                        style.exterior(false, false),
                        &mut out.curve_segments,
                    );
                } else if show_pre && window.min < t0 {
                    let end = window.max.min(t0);
                    bezier_clip::emit_line(
                        [[0., y], [window.x(end), y]],
                        graph.rect(),
                        style.exterior(false, end == t0),
                        &mut out.curve_segments,
                    );
                } else if show_post && window.max > t0 {
                    let start = window.min.max(t0);
                    bezier_clip::emit_line(
                        [[window.x(start), y], [window.width_px, y]],
                        graph.rect(),
                        style.exterior(start == t0, false),
                        &mut out.curve_segments,
                    );
                }
            } else {
                let y_in = axis.value_to_y(incoming);
                let y_out = axis.value_to_y(outgoing);
                if show_pre && window.min < t0 {
                    let end = window.max.min(t0);
                    bezier_clip::emit_line(
                        [[0., y_in], [window.x(end), y_in]],
                        graph.rect(),
                        style.exterior(false, end == t0),
                        &mut out.curve_segments,
                    );
                }
                if show_pre && window.contains(t0) {
                    let x0 = window.x(t0);
                    bezier_clip::emit_line(
                        [[x0, y_in], [x0, y_out]],
                        graph.rect(),
                        style.exterior(true, true).jump(End::AUTHORED_KNOT),
                        &mut out.curve_segments,
                    );
                }
                if show_post && window.max > t0 {
                    let start = window.min.max(t0);
                    bezier_clip::emit_line(
                        [[window.x(start), y_out], [window.width_px, y_out]],
                        graph.rect(),
                        style.exterior(start == t0, false),
                        &mut out.curve_segments,
                    );
                }
            }
        }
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
    let vis = graph.input.extrapolation_visibility;
    let committed = doc.curve_track(graph.style.track_id)?;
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
        let is_pre = first.is_some_and(|f| end <= f);
        let is_post = last.is_some_and(|l| start >= l);
        let is_empty = first.is_none();
        if (is_pre && !show_extrapolation(vis, committed.pre_extrapolation))
            || (is_post && !show_extrapolation(vis, committed.post_extrapolation))
            || (is_empty
                && !show_extrapolation(vis, committed.pre_extrapolation)
                && !show_extrapolation(vis, committed.post_extrapolation))
        {
            start = end;
            continue;
        }
        let knot = |t: TickReal| {
            times
                .binary_search_by_key(&t, |time| TickReal::from_tick(*time))
                .is_ok()
        };
        let mut style = graph.style.trimmed(!knot(start), !knot(end));
        if is_empty || is_pre || is_post {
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
    let vis = graph.input.extrapolation_visibility;
    let id = graph.style.track_id;
    let committed = doc.curve_track(id)?;
    let times = samples.times();
    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    let sample = |t| evaluate_curve_at_view(doc, id, graph.input.read_view, t, None);
    if window.min < first && show_extrapolation(vis, committed.pre_extrapolation) {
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
    if window.max > last && show_extrapolation(vis, committed.post_extrapolation) {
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
        if out.curve_offsets[i].series_kind != GraphSeriesKind::ScalarCurve {
            let mut series_idx = i;
            while series_idx < out.curve_offsets.len()
                && out.curve_offsets[series_idx].track_id == track
            {
                let range = out.curve_offsets[series_idx].graph_keys.clone();
                for j in range {
                    let key_id = out.graph_keys[j].key_id;
                    if group.binary_search(&(track, key_id)).is_ok() {
                        out.interaction.selected_graph_keys.push(j as u32);
                    }
                }
                series_idx += 1;
            }
            continue;
        }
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
        if let Some(mut series_idx) = out.curve_index(track) {
            while series_idx < out.curve_offsets.len()
                && out.curve_offsets[series_idx].track_id == track
            {
                let range = out.curve_offsets[series_idx].curve_segments.clone();
                out.interaction
                    .selected_curve_segments
                    .extend(range.map(|j| j as u32));
                series_idx += 1;
            }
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
    out.interaction.selected_graph_keys.sort_unstable();
    out.interaction.selected_graph_keys.dedup();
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
    if range.series_kind != GraphSeriesKind::ScalarCurve {
        return Ok(());
    }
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
    if out.scratch_curve_ranges[i].series_kind != GraphSeriesKind::ScalarCurve {
        return Ok(result);
    }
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
        self.curve_by_slot.clear();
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
            let slot = curve.track.index() as usize;
            if self.curve_by_slot[slot] == usize::MAX {
                self.curve_by_slot[slot] = self.curve_offsets.len();
            }
            self.curve_offsets.push(super::CurvePrimitiveRanges {
                track_id: curve.track,
                series_kind: curve.series_kind,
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

fn quat_component_normalization_range(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    track_id: TrackId,
    comp: u8,
) -> Result<[f64; 2]> {
    let c = usize::from(comp.min(3));
    let window = input.window;
    let first = evaluate_quat_at_view(doc, track_id, window.min, input.read_view, None)?[c];
    let last = evaluate_quat_at_view(doc, track_id, window.max, input.read_view, None)?[c];
    let mut lo = first.min(last);
    let mut hi = first.max(last);
    let track = doc.resolve_quat_track(track_id, input.read_view)?;
    let visible = window.key_indices(track.times());
    for i in visible {
        let v = track.quats()[i][c];
        lo = lo.min(v);
        hi = hi.max(v);
    }
    Ok([lo, hi])
}

#[inline]
fn quat_angle_between(a: [f64; 4], b: [f64; 4]) -> f64 {
    let rel = quat_mul(quat_conj(a), b);
    let v_norm = libm::hypot(libm::hypot(rel[0], rel[1]), rel[2]);
    2.0 * libm::atan2(v_norm, rel[3].abs())
}

fn quat_hermite_angular_speed_rad_s(
    track: &QuatTrack,
    index: usize,
    u: f64,
    dt_ticks: f64,
    ticks_per_sec: f64,
) -> f64 {
    if dt_ticks <= 0.0 || ticks_per_sec <= 0.0 {
        return 0.0;
    }
    let u = u.clamp(0.0, 1.0);
    let v = 1.0 - u;
    let q0 = track.quats()[index];
    let q1 = track.quats()[index + 1];
    let out_t0 = track.out_tangents()[index];
    let in_t1 = track.in_tangents()[index + 1];
    let h00 = (1.0 + 2.0 * u) * v * v;
    let h01 = (1.0 + 2.0 * v) * u * u;
    let h10 = u * v * v;
    let h11 = -u * u * v;
    let dh00 = -6.0 * u * v;
    let dh01 = 6.0 * u * v;
    let dh10 = v * (1.0 - 3.0 * u);
    let dh11 = u * (3.0 * u - 2.0);
    let p: [f64; 4] = core::array::from_fn(|i| {
        h00 * q0[i] + h01 * q1[i] + dt_ticks * (h10 * out_t0[i] + h11 * in_t1[i])
    });
    let dp: [f64; 4] = core::array::from_fn(|i| {
        dh00 * q0[i] + dh01 * q1[i] + dt_ticks * (dh10 * out_t0[i] + dh11 * in_t1[i])
    });
    let norm_sq = quat_dot(p, p);
    let dt_sec = dt_ticks / ticks_per_sec;
    if norm_sq >= 1e-24 && norm_sq.is_finite() {
        let dot_p_dp = quat_dot(p, dp);
        let proj = dot_p_dp / norm_sq;
        let inv_norm = 1.0 / libm::sqrt(norm_sq);
        let dq: [f64; 4] = core::array::from_fn(|i| (dp[i] - proj * p[i]) * inv_norm);
        let dq_norm = libm::sqrt(quat_dot(dq, dq).max(0.0));
        let speed = 2.0 * dq_norm / dt_sec;
        if speed.is_finite() {
            return speed;
        }
    }
    quat_angle_between(q0, q1) / dt_sec
}

#[allow(clippy::too_many_arguments)]
fn quat_angular_speed_at(
    doc: &TimelineDoc,
    track: &QuatTrack,
    track_id: TrackId,
    read_view: ReadView,
    time: TickReal,
    ticks_per_sec: f64,
    degrees: bool,
    segment_idx: Option<usize>,
    cursor: &mut EvalCursor,
) -> Result<f64> {
    let times = track.times();
    if times.len() < 2 || ticks_per_sec <= 0.0 {
        return Ok(0.0);
    }
    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    if time < first || time > last {
        return Ok(0.0);
    }
    let idx = if let Some(explicit) = segment_idx {
        explicit.min(times.len() - 2)
    } else if time == last {
        times.len() - 2
    } else {
        times
            .partition_point(|&t| TickReal::from_tick(t) <= time)
            .saturating_sub(1)
            .min(times.len() - 2)
    };
    let t0 = times[idx];
    let t1 = times[idx + 1];
    let dt_ticks = t1.diff_i128(t0) as f64;
    if dt_ticks <= 0.0 {
        return Ok(0.0);
    }
    let rad_s = match track.interps()[idx] {
        QuatInterp::Constant => 0.0,
        QuatInterp::Slerp => {
            let dt_sec = dt_ticks / ticks_per_sec;
            quat_angle_between(track.quats()[idx], track.quats()[idx + 1]) / dt_sec
        }
        QuatInterp::CubicHermite => {
            let u = time.ratio_in_span(t0, t1);
            quat_hermite_angular_speed_rad_s(track, idx, u, dt_ticks, ticks_per_sec)
        }
        QuatInterp::Squad => {
            let hi = (dt_ticks * 0.25).max(1e-6);
            let lo = 1.0_f64.min(hi);
            let eps_ticks = (dt_ticks * 1e-4).clamp(lo, hi);
            let eps = TickReal::try_from_f64(eps_ticks).unwrap_or(TickReal::from_tick(Tick(1)));
            let r0 = TickReal::from_tick(t0);
            let r1 = TickReal::from_tick(t1);
            let (ta, tb) = if let Some(next) = time.checked_add(eps)
                && next <= r1
            {
                (time, next)
            } else if let Some(prev) = time.checked_sub(eps)
                && prev >= r0
            {
                (prev, time)
            } else {
                (r0, r1)
            };
            let actual_dt = tb.diff_f64(ta);
            if actual_dt <= 0.0 {
                0.0
            } else {
                let qa = evaluate_quat_at_view(doc, track_id, ta, read_view, Some(cursor))?;
                let qb = evaluate_quat_at_view(doc, track_id, tb, read_view, Some(cursor))?;
                quat_angle_between(qa, qb) / (actual_dt / ticks_per_sec)
            }
        }
    };
    let value = if degrees { rad_s * (180.0 / PI) } else { rad_s };
    Ok(if value.is_finite() { value } else { 0.0 })
}

fn quat_velocity_normalization_range(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    track_id: TrackId,
    degrees: bool,
) -> Result<[f64; 2]> {
    let track = doc.resolve_quat_track(track_id, input.read_view)?;
    let ticks_per_sec = doc.timebase().ticks_per_second as f64;
    let window = input.window;
    let mut cursor = EvalCursor::new();
    let mut lo = 0.0_f64;
    let mut hi = 0.0_f64;
    let steps = 32usize;
    let extent = window.max.0.abs_diff(window.min.0);
    let whole = extent / steps as u128;
    let rem = extent % steps as u128;
    for step in 0..=steps {
        let offset = whole * step as u128 + rem * step as u128 / steps as u128;
        let t = TickReal(window.min.0.wrapping_add(offset as i128));
        let v = quat_angular_speed_at(
            doc,
            track,
            track_id,
            input.read_view,
            t,
            ticks_per_sec,
            degrees,
            None,
            &mut cursor,
        )?;
        lo = lo.min(v);
        hi = hi.max(v);
    }
    Ok([lo, hi])
}

#[allow(clippy::too_many_arguments)]
fn emit_sampled_polyline_interval(
    graph: GraphCurve<'_>,
    style: CurveStyle,
    start: TickReal,
    end: TickReal,
    steps: u128,
    mut sample_fn: impl FnMut(TickReal) -> Result<f64>,
    out_segments: &mut Vec<VisibleCurveSegment>,
    out_points: &mut Vec<[f32; 2]>,
) -> Result<()> {
    if start >= end || steps == 0 {
        return Ok(());
    }
    let extent = end.0.abs_diff(start.0);
    let whole = extent / steps;
    let rem = extent % steps;
    let mut writer = PolylineWriter::new(out_points, graph.rect(), style.endpoints);
    let mut prev: Option<Point> = None;
    for step in 0..=steps {
        let t = if step == 0 {
            start
        } else if step == steps {
            end
        } else {
            let offset = whole * step + rem * step / steps;
            TickReal(start.0.wrapping_add(offset as i128))
        };
        let value = sample_fn(t)?;
        let point = graph.point(t, value);
        if let Some(a) = prev
            && let Some((range, endpoints)) = writer.line(a, point)
        {
            out_segments.push(VisibleCurveSegment::Polyline {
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
        out_segments.push(VisibleCurveSegment::Polyline {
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

fn project_quat_component(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    comp: u8,
    out: &mut TimelineViewSnapshot,
) -> Result<(bool, u8)> {
    let c = usize::from(comp.min(3));
    let track_id = graph.style.track_id;
    let window = graph.input.window;
    let vis = graph.input.extrapolation_visibility;
    let track = doc.resolve_quat_track(track_id, graph.input.read_view)?;
    let times = track.times();
    let quats = track.quats();
    let interps = track.interps();
    let ids = track.dense_to_key();
    let spans = span_indices(times, window.min, window.max);
    let dense = spans.len() as f64 > window.width_px * super::m4::DENSE_SPANS_PER_PX;
    let key_lod_alpha = curve_key_lod_alpha(spans.len(), window.width_px, dense);

    if !dense {
        for i in window.key_indices(times) {
            let tick = times[i];
            let value = quats[i][c];
            let p = graph.point(tick.into(), value);
            if graph.rect().contains(p) {
                let key_id = ids[i];
                out.graph_keys.push(VisibleGraphKey {
                    track_id,
                    key_id,
                    tick,
                    value,
                    position_px: p.map(finite_pixel),
                    interpolation: quat_interpolation(interps[i]),
                    key_type: track.key_type(key_id),
                });
            }
        }
    }

    if times.is_empty() {
        if show_extrapolation(vis, Extrapolation::Hold) {
            let y = graph.axis.value_to_y(if c == 3 { 1.0 } else { 0.0 });
            bezier_clip::emit_line(
                [[0., y], [window.width_px, y]],
                graph.rect(),
                graph.style.exterior(false, false),
                &mut out.curve_segments,
            );
        }
        return Ok((dense, key_lod_alpha));
    }
    if times.len() == 1 {
        if show_extrapolation(vis, Extrapolation::Hold) {
            let y = graph.axis.value_to_y(quats[0][c]);
            bezier_clip::emit_line(
                [[0., y], [window.width_px, y]],
                graph.rect(),
                graph.style.exterior(false, false),
                &mut out.curve_segments,
            );
        }
        return Ok((dense, key_lod_alpha));
    }

    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    if show_extrapolation(vis, Extrapolation::Hold) {
        if window.min < first {
            let end = window.max.min(first);
            let y = graph.axis.value_to_y(quats[0][c]);
            bezier_clip::emit_line(
                [[0., y], [window.x(end), y]],
                graph.rect(),
                graph.style.exterior(false, end == first),
                &mut out.curve_segments,
            );
        }
        if window.max > last {
            let start = window.min.max(last);
            let y = graph.axis.value_to_y(quats[times.len() - 1][c]);
            bezier_clip::emit_line(
                [[window.x(start), y], [window.width_px, y]],
                graph.rect(),
                graph.style.exterior(start == last, false),
                &mut out.curve_segments,
            );
        }
    }

    let mut cursor = EvalCursor::new();
    if dense {
        let lo = window.min.max(first);
        let hi = window.max.min(last);
        if lo < hi {
            let steps = libm::ceil(window.x(hi) - window.x(lo)).clamp(2.0, 1024.0) as u128;
            let style = graph.style.trimmed(lo > first, hi < last);
            emit_sampled_polyline_interval(
                graph,
                style,
                lo,
                hi,
                steps,
                |t| {
                    Ok(evaluate_quat_at_view(
                        doc,
                        track_id,
                        t,
                        graph.input.read_view,
                        Some(&mut cursor),
                    )?[c])
                },
                &mut out.curve_segments,
                &mut out.polyline_points,
            )?;
        }
        return Ok((true, 0));
    }

    for idx in spans {
        let left = TickReal::from_tick(times[idx]);
        let right = TickReal::from_tick(times[idx + 1]);
        let style = graph.style.trimmed(left < window.min, right > window.max);
        if interps[idx] == QuatInterp::Constant {
            let p0 = graph.point(left, quats[idx][c]);
            let p2 = graph.point(right, quats[idx + 1][c]);
            bezier_clip::emit_step(p0, p2, graph.rect(), style, &mut out.curve_segments);
        } else {
            let lo = left.max(window.min);
            let hi = right.min(window.max);
            if lo < hi {
                let steps =
                    libm::ceil((window.x(hi) - window.x(lo)) * 0.5).clamp(2.0, 128.0) as u128;
                emit_sampled_polyline_interval(
                    graph,
                    style,
                    lo,
                    hi,
                    steps,
                    |t| {
                        Ok(evaluate_quat_at_view(
                            doc,
                            track_id,
                            t,
                            graph.input.read_view,
                            Some(&mut cursor),
                        )?[c])
                    },
                    &mut out.curve_segments,
                    &mut out.polyline_points,
                )?;
            }
        }
    }
    Ok((false, key_lod_alpha))
}

fn project_quat_angular_velocity(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    degrees: bool,
    out: &mut TimelineViewSnapshot,
) -> Result<(bool, u8)> {
    let track_id = graph.style.track_id;
    let window = graph.input.window;
    let vis = graph.input.extrapolation_visibility;
    let track = doc.resolve_quat_track(track_id, graph.input.read_view)?;
    let times = track.times();
    let interps = track.interps();
    let ids = track.dense_to_key();
    let ticks_per_sec = doc.timebase().ticks_per_second as f64;
    let spans = span_indices(times, window.min, window.max);
    let dense = spans.len() as f64 > window.width_px * super::m4::DENSE_SPANS_PER_PX;
    let key_lod_alpha = curve_key_lod_alpha(spans.len(), window.width_px, dense);
    let mut cursor = EvalCursor::new();

    if !dense {
        for i in window.key_indices(times) {
            let tick = times[i];
            let value = quat_angular_speed_at(
                doc,
                track,
                track_id,
                graph.input.read_view,
                tick.into(),
                ticks_per_sec,
                degrees,
                None,
                &mut cursor,
            )?;
            let p = graph.point(tick.into(), value);
            if graph.rect().contains(p) {
                let key_id = ids[i];
                out.graph_keys.push(VisibleGraphKey {
                    track_id,
                    key_id,
                    tick,
                    value,
                    position_px: p.map(finite_pixel),
                    interpolation: quat_interpolation(interps[i]),
                    key_type: track.key_type(key_id),
                });
            }
        }
    }

    if times.len() < 2 {
        if show_extrapolation(vis, Extrapolation::Hold) {
            let y = graph.axis.value_to_y(0.0);
            bezier_clip::emit_line(
                [[0., y], [window.width_px, y]],
                graph.rect(),
                graph.style.exterior(false, false),
                &mut out.curve_segments,
            );
        }
        return Ok((dense, key_lod_alpha));
    }

    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    if show_extrapolation(vis, Extrapolation::Hold) {
        let y0 = graph.axis.value_to_y(0.0);
        if window.min < first {
            let end = window.max.min(first);
            bezier_clip::emit_line(
                [[0., y0], [window.x(end), y0]],
                graph.rect(),
                graph.style.exterior(false, end == first),
                &mut out.curve_segments,
            );
        }
        if window.max > last {
            let start = window.min.max(last);
            bezier_clip::emit_line(
                [[window.x(start), y0], [window.width_px, y0]],
                graph.rect(),
                graph.style.exterior(start == last, false),
                &mut out.curve_segments,
            );
        }
    }

    let lo = window.min.max(first);
    let hi = window.max.min(last);
    if lo < hi {
        if dense {
            let steps = libm::ceil(window.x(hi) - window.x(lo)).clamp(2.0, 1024.0) as u128;
            let style = graph.style.trimmed(lo > first, hi < last);
            emit_sampled_polyline_interval(
                graph,
                style,
                lo,
                hi,
                steps,
                |t| {
                    quat_angular_speed_at(
                        doc,
                        track,
                        track_id,
                        graph.input.read_view,
                        t,
                        ticks_per_sec,
                        degrees,
                        None,
                        &mut cursor,
                    )
                },
                &mut out.curve_segments,
                &mut out.polyline_points,
            )?;
            return Ok((true, 0));
        }
        for idx in spans {
            let left = TickReal::from_tick(times[idx]);
            let right = TickReal::from_tick(times[idx + 1]);
            let s_lo = left.max(window.min);
            let s_hi = right.min(window.max);
            if s_lo >= s_hi {
                continue;
            }
            let style = graph.style.trimmed(left < window.min, right > window.max);
            match interps[idx] {
                QuatInterp::Constant => {
                    let y = graph.axis.value_to_y(0.0);
                    bezier_clip::emit_line(
                        [[window.x(s_lo), y], [window.x(s_hi), y]],
                        graph.rect(),
                        style,
                        &mut out.curve_segments,
                    );
                }
                QuatInterp::Slerp => {
                    let dt_sec = times[idx + 1].diff_i128(times[idx]) as f64 / ticks_per_sec;
                    let rad_s = if dt_sec > 0.0 {
                        quat_angle_between(track.quats()[idx], track.quats()[idx + 1]) / dt_sec
                    } else {
                        0.0
                    };
                    let val = if degrees { rad_s * (180.0 / PI) } else { rad_s };
                    let y = graph.axis.value_to_y(val);
                    bezier_clip::emit_line(
                        [[window.x(s_lo), y], [window.x(s_hi), y]],
                        graph.rect(),
                        style,
                        &mut out.curve_segments,
                    );
                }
                QuatInterp::Squad | QuatInterp::CubicHermite => {
                    let steps = libm::ceil((window.x(s_hi) - window.x(s_lo)) * 0.5)
                        .clamp(2.0, 128.0) as u128;
                    emit_sampled_polyline_interval(
                        graph,
                        style,
                        s_lo,
                        s_hi,
                        steps,
                        |t| {
                            quat_angular_speed_at(
                                doc,
                                track,
                                track_id,
                                graph.input.read_view,
                                t,
                                ticks_per_sec,
                                degrees,
                                Some(idx),
                                &mut cursor,
                            )
                        },
                        &mut out.curve_segments,
                        &mut out.polyline_points,
                    )?;
                }
            }
        }
    }
    Ok((false, key_lod_alpha))
}

fn refresh_quat_discontinuities(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    out.quat_discontinuities.clear();
    let window = input.window;
    for &track_id in input.rows.filter.visible_quats() {
        let track = doc.resolve_quat_track(track_id, input.read_view)?;
        let times = track.times();
        let quats = track.quats();
        let interps = track.interps();
        let ids = track.dense_to_key();
        let visible = window.key_indices(times);
        for i in visible.start.max(1)..visible.end {
            if quat_dot(quats[i - 1], quats[i]) < 0.0 {
                let kind = if interps[i - 1] == QuatInterp::CubicHermite {
                    QuatDiscontinuityKind::DoubleCoverHermiteFlip
                } else {
                    QuatDiscontinuityKind::DoubleCoverAutoAligned
                };
                out.quat_discontinuities.push(VisibleQuatDiscontinuity {
                    track_id,
                    key_id: ids[i],
                    x_px: window.visible_x(times[i].into()),
                    kind,
                });
            }
        }
    }
    Ok(())
}

#[inline]
fn ghost_pre_value(ghost: &GhostCurveSnapshot, index: usize) -> Option<f64> {
    ghost
        .pre_values
        .binary_search_by_key(&index, |&(i, _)| i)
        .ok()
        .map(|pos| ghost.pre_values[pos].1)
}

#[inline]
fn ghost_incoming(ghost: &GhostCurveSnapshot, index: usize) -> f64 {
    ghost_pre_value(ghost, index).unwrap_or(ghost.values[index])
}

fn sample_ghost_base(ghost: &GhostCurveSnapshot, time: TickReal) -> f64 {
    let times = &ghost.times;
    let len = times.len();
    if len == 0 {
        return ghost.default_value;
    }
    if len == 1 {
        return if time < TickReal::from_tick(times[0]) {
            ghost_incoming(ghost, 0)
        } else {
            ghost.values[0]
        };
    }
    let first = times[0];
    let last_idx = len - 1;
    let last = times[last_idx];
    if time < TickReal::from_tick(first) || time > TickReal::from_tick(last) {
        let before = time < TickReal::from_tick(first);
        let mode = if before {
            ghost.pre_extrapolation
        } else {
            ghost.post_extrapolation
        };
        let slopes = if mode == Extrapolation::Linear {
            if before {
                let t = ghost.tangents[0];
                [
                    extrapolation_endpoint_slope(
                        Some((t.in_dt, t.in_dv)),
                        (first, ghost.values[0]),
                        (times[1], ghost_incoming(ghost, 1)),
                    ),
                    0.0,
                ]
            } else {
                let t = ghost.tangents[last_idx];
                [
                    0.0,
                    extrapolation_endpoint_slope(
                        Some((t.out_dt, t.out_dv)),
                        (times[last_idx - 1], ghost.values[last_idx - 1]),
                        (last, ghost_incoming(ghost, last_idx)),
                    ),
                ]
            }
        } else {
            [0.0; 2]
        };
        let mapped = map_extrapolation(
            time,
            first,
            last,
            ghost.pre_extrapolation,
            ghost.post_extrapolation,
            ghost.values[last_idx] - ghost.values[0],
            slopes,
        );
        if mode == Extrapolation::Hold || mode == Extrapolation::Linear {
            let anchor = if before {
                ghost_incoming(ghost, 0)
            } else {
                ghost.values[last_idx]
            };
            return mapped.linear_slope.map_or(anchor, |slope| {
                anchor + slope * time.diff_f64(mapped.mapped_time)
            });
        }
        return sample_ghost_authored(ghost, mapped.mapped_time) + mapped.value_offset;
    }
    sample_ghost_authored(ghost, time)
}

fn sample_ghost_authored(ghost: &GhostCurveSnapshot, time: TickReal) -> f64 {
    let times = &ghost.times;
    let last_idx = times.len() - 1;
    if time <= TickReal::from_tick(times[0]) {
        return ghost.values[0];
    }
    if time >= TickReal::from_tick(times[last_idx]) {
        return ghost.values[last_idx];
    }
    let left = times
        .partition_point(|&t| TickReal::from_tick(t) <= time)
        .saturating_sub(1)
        .min(last_idx - 1);
    let right = left + 1;
    if time == TickReal::from_tick(times[left]) {
        return ghost.values[left];
    }
    eval_span_at_real(
        times[left],
        ghost.values[left],
        &ghost.tangents[left],
        times[right],
        ghost_incoming(ghost, right),
        &ghost.tangents[right],
        time,
    )
}

fn sample_ghost(ghost: &GhostCurveSnapshot, time: TickReal) -> f64 {
    if ghost.modifiers.is_empty() {
        return sample_ghost_base(ghost, time);
    }
    let mapped = eval_modifier_time(&ghost.modifiers, time);
    let base = sample_ghost_base(ghost, mapped);
    eval_modifier_value(&ghost.modifiers, time, base)
}

/// Projects one ephemeral [`GhostCurveSnapshot`] in the Overlay pass without heap allocations.
pub(super) fn project_ghost_curve(
    ghost: &GhostCurveSnapshot,
    input: ProjectionInput<'_>,
    axis: ValueAxis,
    out_segments: &mut Vec<VisibleCurveSegment>,
    out_points: &mut Vec<[f32; 2]>,
) {
    let n = ghost.times.len();
    if ghost.values.len() != n || ghost.tangents.len() != n {
        return;
    }
    let mut style = CurveStyle::authored(ghost.track_id);
    style.origin |= Origin::GHOST_REFERENCE;
    let graph = GraphCurve { input, axis, style };
    let window = input.window;
    let vis = input.extrapolation_visibility;
    let rect = graph.rect();

    if !ghost.modifiers.is_empty() {
        let first = ghost.times.first().copied().map(TickReal::from_tick);
        let last = ghost.times.last().copied().map(TickReal::from_tick);
        let mut start = window.min;
        for end in [first, last, Some(window.max)].into_iter().flatten() {
            if end <= start || end > window.max {
                continue;
            }
            let is_pre = first.is_some_and(|f| end <= f);
            let is_post = last.is_some_and(|l| start >= l);
            let is_empty = first.is_none();
            if (is_pre && !show_extrapolation(vis, ghost.pre_extrapolation))
                || (is_post && !show_extrapolation(vis, ghost.post_extrapolation))
                || (is_empty
                    && !show_extrapolation(vis, ghost.pre_extrapolation)
                    && !show_extrapolation(vis, ghost.post_extrapolation))
            {
                start = end;
                continue;
            }
            let mut seg_style = style.trimmed(start == window.min, end == window.max);
            if is_empty || is_pre || is_post {
                seg_style.origin |= Origin::EXTRAPOLATED;
            }
            let steps =
                libm::ceil((window.x(end) - window.x(start)) * 2.0).clamp(2.0, 2048.0) as u128;
            let _ = emit_sampled_polyline_interval(
                graph,
                seg_style,
                start,
                end,
                steps,
                |t| Ok(sample_ghost(ghost, t)),
                out_segments,
                out_points,
            );
            start = end;
        }
        return;
    }

    if n < 2 {
        let show_pre = show_extrapolation(vis, ghost.pre_extrapolation);
        let show_post = show_extrapolation(vis, ghost.post_extrapolation);
        if n == 0 {
            if show_pre || show_post {
                let y = axis.value_to_y(ghost.default_value);
                bezier_clip::emit_line(
                    [[0., y], [window.width_px, y]],
                    rect,
                    style.exterior(false, false),
                    out_segments,
                );
            }
        } else {
            let t0 = TickReal::from_tick(ghost.times[0]);
            let incoming = ghost_incoming(ghost, 0);
            let outgoing = ghost.values[0];
            if incoming.to_bits() == outgoing.to_bits() {
                let y = axis.value_to_y(outgoing);
                if show_pre && show_post {
                    bezier_clip::emit_line(
                        [[0., y], [window.width_px, y]],
                        rect,
                        style.exterior(false, false),
                        out_segments,
                    );
                } else if show_pre && window.min < t0 {
                    let end = window.max.min(t0);
                    bezier_clip::emit_line(
                        [[0., y], [window.x(end), y]],
                        rect,
                        style.exterior(false, end == t0),
                        out_segments,
                    );
                } else if show_post && window.max > t0 {
                    let start = window.min.max(t0);
                    bezier_clip::emit_line(
                        [[window.x(start), y], [window.width_px, y]],
                        rect,
                        style.exterior(start == t0, false),
                        out_segments,
                    );
                }
            } else {
                let y_in = axis.value_to_y(incoming);
                let y_out = axis.value_to_y(outgoing);
                if show_pre && window.min < t0 {
                    let end = window.max.min(t0);
                    bezier_clip::emit_line(
                        [[0., y_in], [window.x(end), y_in]],
                        rect,
                        style.exterior(false, end == t0),
                        out_segments,
                    );
                }
                if show_pre && window.contains(t0) {
                    let x0 = window.x(t0);
                    bezier_clip::emit_line(
                        [[x0, y_in], [x0, y_out]],
                        rect,
                        style.exterior(true, true).jump(End::AUTHORED_KNOT),
                        out_segments,
                    );
                }
                if show_post && window.max > t0 {
                    let start = window.min.max(t0);
                    bezier_clip::emit_line(
                        [[window.x(start), y_out], [window.width_px, y_out]],
                        rect,
                        style.exterior(start == t0, false),
                        out_segments,
                    );
                }
            }
        }
        return;
    }

    let first = TickReal::from_tick(ghost.times[0]);
    let last = TickReal::from_tick(ghost.times[n - 1]);
    if window.min < first && show_extrapolation(vis, ghost.pre_extrapolation) {
        let end = window.max.min(first);
        match ghost.pre_extrapolation {
            Extrapolation::Hold | Extrapolation::Linear => {
                let incoming = ghost_incoming(ghost, 0);
                let val_end = if end == first {
                    incoming
                } else {
                    sample_ghost_base(ghost, end)
                };
                bezier_clip::emit_line(
                    [
                        graph.point(window.min, sample_ghost_base(ghost, window.min)),
                        graph.point(end, val_end),
                    ],
                    rect,
                    style.exterior(false, end == first),
                    out_segments,
                );
                if window.contains(first) && incoming.to_bits() != ghost.values[0].to_bits() {
                    bezier_clip::emit_line(
                        [
                            graph.point(first, incoming),
                            graph.point(first, ghost.values[0]),
                        ],
                        rect,
                        style.exterior(true, true).jump(End::AUTHORED_KNOT),
                        out_segments,
                    );
                }
            }
            _ => {
                let steps = libm::ceil(window.x(end)).clamp(2.0, 1024.0) as u128;
                let _ = emit_sampled_polyline_interval(
                    graph,
                    style.exterior(false, end == first),
                    window.min,
                    end,
                    steps,
                    |t| Ok(sample_ghost_base(ghost, t)),
                    out_segments,
                    out_points,
                );
            }
        }
    }
    if window.max > last && show_extrapolation(vis, ghost.post_extrapolation) {
        let start = window.min.max(last);
        match ghost.post_extrapolation {
            Extrapolation::Hold | Extrapolation::Linear => {
                bezier_clip::emit_line(
                    [
                        graph.point(start, sample_ghost_base(ghost, start)),
                        graph.point(window.max, sample_ghost_base(ghost, window.max)),
                    ],
                    rect,
                    style.exterior(start == last, false),
                    out_segments,
                );
            }
            _ => {
                let steps =
                    libm::ceil(window.width_px - window.x(start)).clamp(2.0, 1024.0) as u128;
                let _ = emit_sampled_polyline_interval(
                    graph,
                    style.exterior(start == last, false),
                    start,
                    window.max,
                    steps,
                    |t| Ok(sample_ghost_base(ghost, t)),
                    out_segments,
                    out_points,
                );
            }
        }
    }

    let spans = span_indices(&ghost.times, window.min, window.max);
    if spans.len() as f64 > window.width_px * super::m4::DENSE_SPANS_PER_PX {
        let lo = window.min.max(first);
        let hi = window.max.min(last);
        if lo < hi {
            let steps = libm::ceil(window.x(hi) - window.x(lo)).clamp(2.0, 1024.0) as u128;
            let _ = emit_sampled_polyline_interval(
                graph,
                style.trimmed(lo > first, hi < last),
                lo,
                hi,
                steps,
                |t| Ok(sample_ghost_base(ghost, t)),
                out_segments,
                out_points,
            );
        }
        return;
    }

    for idx in spans {
        let right = idx + 1;
        let span = CurveSpan {
            times: [ghost.times[idx], ghost.times[right]],
            values: [ghost.values[idx], ghost_incoming(ghost, right)],
            exact_right: ghost.values[right],
            tangents: [ghost.tangents[idx], ghost.tangents[right]],
        };
        let [left_t, right_t] = span.times.map(TickReal::from_tick);
        let [v0, v1] = span.values;
        let mut span_style = style;
        if span.discontinuous() {
            span_style.endpoints.end |= End::DISCONTINUITY;
        }
        let span_style = span_style.trimmed(left_t < window.min, right_t > window.max);
        let p0 = graph.point(left_t, v0);
        let p1 = graph.point(right_t, v1);
        let exact = graph.point(right_t, span.exact_right);
        match span.tangents[0].interpolation {
            Interpolation::Constant => {
                bezier_clip::emit_step(p0, exact, rect, span_style, out_segments);
                continue;
            }
            Interpolation::Linear => {
                let at = |time: TickReal| {
                    let d0 = time.diff_f64(left_t);
                    let d1 = right_t.diff_f64(time);
                    let diff = v1 - v0;
                    let y = if !diff.is_finite() {
                        axis.value_to_y(v0 * (d1 / span.len()) + v1 * (d0 / span.len()))
                    } else if d0 <= d1 {
                        axis.value_to_y_offset(v0, diff * (d0 / span.len()))
                    } else {
                        axis.value_to_y_offset(v1, -diff * (d1 / span.len()))
                    };
                    [window.x(time), y]
                };
                bezier_clip::emit_line(
                    [at(left_t.max(window.min)), at(right_t.min(window.max))],
                    rect,
                    span_style,
                    out_segments,
                );
            }
            Interpolation::CubicBezier => {
                bezier_clip::emit_cubic(span.controls(graph), rect, span_style, out_segments);
            }
            Interpolation::Easing(spec) => {
                let start = left_t.max(window.min);
                let end = right_t.min(window.max);
                let lo = start.ratio_in_span(span.times[0], span.times[1]);
                let hi = end.ratio_in_span(span.times[0], span.times[1]);
                let x0 = window.x(start);
                let x1 = window.x(end);
                let mut writer = PolylineWriter::new(out_points, rect, span_style.endpoints);
                let mut emit = |range: Range<usize>, endpoints: SegmentEndpoints| {
                    out_segments.push(VisibleCurveSegment::Polyline {
                        track_id: span_style.track_id,
                        color_token: span_style.color_token,
                        point_start: range.start,
                        point_len: range.len(),
                        endpoints,
                        origin: span_style.origin | Origin::SAMPLED,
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
                    let factor = eval_easing(spec, lo);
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
        if window.contains(right_t)
            && (p1[0].to_bits() != exact[0].to_bits() || p1[1].to_bits() != exact[1].to_bits())
        {
            bezier_clip::emit_line(
                [p1, exact],
                rect,
                span_style.jump(End::AUTHORED_KNOT),
                out_segments,
            );
        }
    }
}
