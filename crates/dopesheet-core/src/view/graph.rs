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
    // Segment, polyline point, strip, M4 point, control and handle lengths in flat output order.
    sizes: [usize; 6],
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
                    }),
            );
    }
    let unit = out.scratch_curve_ranges.first().map(|curve| curve.unit);
    let mixed = out
        .scratch_curve_ranges
        .iter()
        .any(|curve| Some(curve.unit) != unit);
    let mode = if mixed && requested_mode == YAxisMode::GroupedByUnit {
        YAxisMode::Normalized
    } else {
        requested_mode
    };
    let lock = input.overlay.extremum_lock.map(|(a, b)| [a, b]);
    if lock.is_some_and(|[a, b]| !a.is_finite() || !b.is_finite() || a > b) {
        return Err(CoreError::NonFiniteOrOutOfDomain("view extremum lock"));
    }
    if input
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
    out.y_axis_info.unit = if mixed || normalized { None } else { unit };
    [out.y_axis_info.min_label, out.y_axis_info.max_label] = bounds;
    let mut offsets = [0; 6];
    let mut storage_rebased = !partial;
    for index in 0..out.scratch_curve_ranges.len() {
        let CurveRange {
            track: track_id,
            sizes: old,
            ..
        } = out.scratch_curve_ranges[index];
        if partial && out.dirty_tracks.binary_search(&track_id).is_err() {
            for (offset, size) in offsets.iter_mut().zip(old) {
                *offset += size;
            }
            continue;
        }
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
        let style = CurveStyle {
            track_id,
            color_token: track_id.index(),
            selected: input.overlay.selected_tracks.contains(&track_id),
        };
        let sizes = |out: &TimelineViewSnapshot| {
            [
                out.curve_segments.len(),
                out.polyline_points.len(),
                out.m4_strips.len(),
                out.m4_points.len(),
                out.graph_keys.len(),
                out.tangent_handles.len(),
            ]
        };
        let before = sizes(out);
        project_curve(
            doc,
            GraphCurve {
                input,
                axis: scale,
                style,
            },
            out,
        )?;
        out.segment_spans.resize(out.curve_segments.len(), None);
        let after = sizes(out);
        let added = core::array::from_fn(|i| after[i] - before[i]);
        if partial {
            use super::snapshot::replace_tail;
            if added != old {
                storage_rebased = true;
            }
            for segment in &mut out.curve_segments[before[0]..] {
                if let VisibleCurveSegment::Polyline { point_start, .. } = segment {
                    *point_start = *point_start - before[1] + offsets[1];
                }
            }
            for strip in &mut out.m4_strips[before[2]..] {
                strip.point_start = strip.point_start - before[3] + offsets[3];
            }
            if added[1] != old[1] {
                for segment in &mut out.curve_segments[offsets[0] + old[0]..before[0]] {
                    if let VisibleCurveSegment::Polyline { point_start, .. } = segment {
                        *point_start = *point_start - old[1] + added[1];
                    }
                }
            }
            if added[3] != old[3] {
                for strip in &mut out.m4_strips[offsets[2] + old[2]..before[2]] {
                    strip.point_start = strip.point_start - old[3] + added[3];
                }
            }
            replace_tail(&mut out.curve_segments, offsets[0], old[0], before[0]);
            replace_tail(&mut out.segment_spans, offsets[0], old[0], before[0]);
            replace_tail(&mut out.polyline_points, offsets[1], old[1], before[1]);
            replace_tail(&mut out.m4_strips, offsets[2], old[2], before[2]);
            replace_tail(&mut out.m4_points, offsets[3], old[3], before[3]);
            replace_tail(&mut out.graph_keys, offsets[4], old[4], before[4]);
            replace_tail(&mut out.tangent_handles, offsets[5], old[5], before[5]);
        }
        out.scratch_curve_ranges[index].sizes = added;
        for (offset, size) in offsets.iter_mut().zip(added) {
            *offset += size;
        }
    }
    out.refresh_curve_offsets(doc.track_slot_count());
    Ok((axis, storage_rebased))
}

/// Refresh control glyphs and endpoint selection using the retained span mapping.
pub(super) fn restyle(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    axis: ValueAxis,
    out: &mut TimelineViewSnapshot,
    selection: bool,
) -> Result<bool> {
    let mut storage_rebased = false;
    out.graph_keys.clear();
    out.scratch_handles.clear();
    core::mem::swap(&mut out.tangent_handles, &mut out.scratch_handles);
    let mut segment_start = 0;
    let mut handle_start = 0;
    for i in 0..out.scratch_curve_ranges.len() {
        let CurveRange {
            track: track_id,
            sizes,
            ..
        } = out.scratch_curve_ranges[i];
        let curve = doc.resolve_curve_track(track_id, input.read_view)?;
        let style = CurveStyle {
            track_id,
            color_token: track_id.index(),
            selected: input.overlay.selected_tracks.contains(&track_id),
        };
        if selection {
            let keys = GraphKeys::new(curve);
            for j in segment_start..segment_start + sizes[0] {
                let selected = match &mut out.curve_segments[j] {
                    VisibleCurveSegment::Line { selected, .. }
                    | VisibleCurveSegment::CubicBezier { selected, .. }
                    | VisibleCurveSegment::Step { selected, .. }
                    | VisibleCurveSegment::Polyline { selected, .. } => selected,
                };
                *selected = style.selected
                    || out.segment_spans[j].is_some_and(|span| {
                        keys.selected(input, track_id, span)
                            || keys.selected(input, track_id, span + 1)
                    });
            }
        }
        segment_start += sizes[0];
        let axis = out
            .y_axis_info
            .normalization_ranges
            .get(i)
            .map_or(axis, |r| axis.with_range([r.min, r.max]));
        let window = input.window;
        let dense = span_indices(curve.samples().times(), window.min, window.max).len() as f64
            > window.width_px * super::m4::DENSE_SPANS_PER_PX;
        let keys = out.graph_keys.len();
        let handles = out.tangent_handles.len();
        project_controls(GraphCurve { input, axis, style }, curve, dense, out);
        let counts = &mut out.scratch_curve_ranges[i].sizes;
        counts[4] = out.graph_keys.len() - keys;
        counts[5] = out.tangent_handles.len() - handles;
        storage_rebased |= counts[4] != sizes[4] || counts[5] != sizes[5];
        if out.tangent_handles[handles..]
            != out.scratch_handles[handle_start..handle_start + sizes[5]]
            || (dense && counts[4] != sizes[4])
        {
            out.damage.push(super::ProjectionDamage::Handles(track_id));
        }
        handle_start += sizes[5];
    }
    out.refresh_curve_offsets(doc.track_slot_count());
    Ok(storage_rebased)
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

fn project_curve(
    doc: &mut TimelineDoc,
    graph: GraphCurve<'_>,
    out: &mut TimelineViewSnapshot,
) -> Result<()> {
    let GraphCurve { input, axis, style } = graph;
    let track_id = style.track_id;
    let curve = doc.resolve_curve_track(track_id, input.read_view)?;
    let samples = curve.samples();
    let times = samples.times();
    let window = input.window;
    let spans = span_indices(times, window.min, window.max);
    let dense = spans.len() as f64 > window.width_px * super::m4::DENSE_SPANS_PER_PX;
    project_controls(graph, curve, dense, out);
    let committed = match curve {
        ResolvedCurveTrack::Committed(curve) => curve,
        ResolvedCurveTrack::Preview(_) => doc.curve_track(track_id)?,
    };
    if !committed.modifiers().is_empty() {
        return project_modified_curve(doc, graph, committed.modifiers(), out);
    }
    if times.len() < 2 {
        let y = axis.value_to_y(samples.held_value_at(window.min, curve.default_value()));
        bezier_clip::emit_line(
            [[0.0, y], [window.width_px, y]],
            graph.rect(),
            style,
            &mut out.curve_segments,
        );
        return Ok(());
    }
    project_exterior(doc, graph, samples, out)?;
    if dense {
        return super::m4::project(doc, graph, out);
    }
    out.segment_spans.resize(out.curve_segments.len(), None);
    let keys = GraphKeys::new(curve);
    for index in spans {
        let span = CurveSpan::new(samples, index);
        let style = CurveStyle {
            selected: style.selected
                || keys.selected(input, track_id, index)
                || keys.selected(input, track_id, index + 1),
            ..style
        };
        project_span(GraphCurve { style, ..graph }, span, out);
        out.segment_spans
            .resize(out.curve_segments.len(), Some(index));
    }
    Ok(())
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
    let style = graph.style;
    let steps = libm::ceil(window.width_px * 2.0).clamp(2.0, 4096.0) as u128;
    let extent = window.max.0.abs_diff(window.min.0);
    let whole = extent / steps;
    let remainder = extent % steps;
    let mut writer = PolylineWriter::new(&mut out.polyline_points, graph.rect());
    let mut cursor = crate::eval::EvalCursor::new();
    let mut previous = None;
    let mut append = |time| -> Result<()> {
        if previous.is_some_and(|(prior, _)| prior >= time) {
            return Ok(());
        }
        let value = evaluate_curve_at_view(
            doc,
            style.track_id,
            graph.input.read_view,
            time,
            Some(&mut cursor),
        )?;
        let point = graph.point(time, value);
        if let Some((_, a)) = previous
            && let Some(range) = writer.line(a, point)
        {
            out.curve_segments.push(VisibleCurveSegment::Polyline {
                track_id: style.track_id,
                color_token: style.color_token,
                point_start: range.start,
                point_len: range.len(),
                selected: style.selected,
            });
        }
        previous = Some((time, point));
        Ok(())
    };
    let mut boundary = next_range_boundary(modifiers, window.min, window.max);
    for step in 0..=steps {
        // Unsigned local interpolation spans even opposite i64 extremes without
        // conversion of the absolute coordinate to floating point.
        let offset = whole * step + remainder * step / steps;
        let time = TickReal(window.min.0.wrapping_add(offset as i128));
        while let Some(edge) = boundary.filter(|&edge| edge <= time) {
            // Sample both sides even when a whole modifier range fits between
            // adjacent pixel samples. The boundary owns the outgoing value.
            append(TickReal(edge.0 - 1))?;
            append(edge)?;
            boundary = next_range_boundary(modifiers, edge, window.max);
        }
        append(time)?;
    }
    if let Some(range) = writer.finish() {
        out.curve_segments.push(VisibleCurveSegment::Polyline {
            track_id: style.track_id,
            color_token: style.color_token,
            point_start: range.start,
            point_len: range.len(),
            selected: style.selected,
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
                    graph.style,
                    &mut out.curve_segments,
                );
                if window.contains(first) {
                    bezier_clip::emit_line(
                        [
                            graph.point(first, incoming),
                            graph.point(first, samples.values()[0]),
                        ],
                        graph.rect(),
                        graph.style,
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
                    graph.style,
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
    let style = graph.style;

    // Extreme zoom-out guard: sample densely across the exterior pixel span instead of
    // iterating thousands of sub-pixel cycles.
    if cycle_count.saturating_mul(authored_spans) > max_spans {
        let x0 = window.x(side_min);
        let x1 = window.x(side_max);
        let steps = libm::ceil(x1 - x0).clamp(2.0, 2048.0) as usize;
        let span = side_max.diff_f64(side_min);
        let id = style.track_id;
        let mut writer = PolylineWriter::new(&mut out.polyline_points, rect);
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
            let value = evaluate_curve_at_view(doc, id, graph.input.read_view, time, None)?;
            let point = graph.point(time, value);
            if let Some(a) = prev
                && let Some(range) = writer.line(a, point)
            {
                out.curve_segments.push(VisibleCurveSegment::Polyline {
                    track_id: style.track_id,
                    color_token: style.color_token,
                    point_start: range.start,
                    point_len: range.len(),
                    selected: style.selected,
                });
            }
            prev = Some(point);
        }
        if let Some(range) = writer.finish() {
            out.curve_segments.push(VisibleCurveSegment::Polyline {
                track_id: style.track_id,
                color_token: style.color_token,
                point_start: range.start,
                point_len: range.len(),
                selected: style.selected,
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
            if s1_off <= lo_off || s0_off >= hi_off {
                continue;
            }
            let c0 = s0_off.max(lo_off);
            let c1 = s1_off.min(hi_off);
            if c0 >= c1 {
                continue;
            }
            let v0 = span.values[0] + y_offset;
            let v1 = span.values[1] + y_offset;
            let [left_v, right_v] = if reversed { [v1, v0] } else { [v0, v1] };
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
                            graph
                                .axis
                                .value_to_y(left_v * (d1 / span_len) + right_v * (d0 / span_len))
                        } else if d0 <= d1 {
                            graph.axis.value_to_y_offset(left_v, diff * (d0 / span_len))
                        } else {
                            graph
                                .axis
                                .value_to_y_offset(right_v, -diff * (d1 / span_len))
                        };
                        [off * window.px_per_tick, y]
                    };
                    bezier_clip::emit_line([at(c0), at(c1)], rect, style, &mut out.curve_segments);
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
                        let mapped =
                            map_extrapolation(target_real, first, last, mode, mode, 0.0, [0.0; 2])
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
                    let mut writer = PolylineWriter::new(&mut out.polyline_points, rect);
                    let mut emit = |range: Range<usize>| {
                        out.curve_segments.push(VisibleCurveSegment::Polyline {
                            track_id: style.track_id,
                            color_token: style.color_token,
                            point_start: range.start,
                            point_len: range.len(),
                            selected: style.selected,
                        });
                    };
                    if e_lo < e_hi {
                        bezier_clip::easing_polyline(
                            spec,
                            [e_lo, e_hi],
                            |u, factor| {
                                let f = if reversed {
                                    (e_hi - u) / (e_hi - e_lo)
                                } else {
                                    (u - e_lo) / (e_hi - e_lo)
                                };
                                let y = if dv.is_finite() {
                                    graph.axis.value_to_y_offset(v0, dv * factor)
                                } else {
                                    graph.axis.value_to_y((1.0 - factor) * v0 + factor * v1)
                                };
                                [x0 + f * (x1 - x0), y]
                            },
                            |a, b| {
                                if let Some(range) = writer.line(a, b) {
                                    emit(range);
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
                        if let Some(range) = writer.line([x0, y], [x1, y]) {
                            emit(range);
                        }
                    }
                    if let Some(range) = writer.finish() {
                        emit(range);
                    }
                }
            }
            let exact_right = span.exact_right + y_offset;
            if !reversed && s1_off >= lo_off && s1_off <= hi_off && v1 != exact_right {
                bezier_clip::emit_line(
                    [
                        [s1_off * window.px_per_tick, graph.axis.value_to_y(v1)],
                        [
                            s1_off * window.px_per_tick,
                            graph.axis.value_to_y(exact_right),
                        ],
                    ],
                    rect,
                    style,
                    &mut out.curve_segments,
                );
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
                    style,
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

    pub fn len(self) -> f64 {
        self.times[1].diff_i128(self.times[0]) as f64
    }

    pub fn corrected_handles(self) -> ((f64, f64), (f64, f64)) {
        let [a, b] = self.tangents;
        monotone_span_handles(self.len(), &a, &b)
    }

    fn controls(self, graph: GraphCurve<'_>) -> Cubic {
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
fn project_span(graph: GraphCurve<'_>, span: CurveSpan, out: &mut TimelineViewSnapshot) {
    let GraphCurve { input, axis, style } = graph;
    let [left, right] = span.times.map(TickReal::from_tick);
    let [v0, v1] = span.values;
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
            let mut writer = PolylineWriter::new(&mut out.polyline_points, rect);
            let mut emit = |range: Range<usize>| {
                out.curve_segments.push(VisibleCurveSegment::Polyline {
                    track_id: style.track_id,
                    color_token: style.color_token,
                    point_start: range.start,
                    point_len: range.len(),
                    selected: style.selected,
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
                        if let Some(range) = writer.line(a, b) {
                            emit(range);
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
                if let Some(range) = writer.line([x0, y], [x1, y]) {
                    emit(range);
                }
            }
            if let Some(range) = writer.finish() {
                emit(range);
            }
        }
    }
    if input.window.contains(right) && p1 != exact {
        bezier_clip::emit_line([p1, exact], rect, style, &mut out.curve_segments);
    }
}

struct GraphKeys<'a> {
    ids: &'a [KeyId],
    survivors: &'a [(KeyId, KeyId)],
}

impl<'a> GraphKeys<'a> {
    fn new(curve: ResolvedCurveTrack<'a>) -> Self {
        match curve {
            ResolvedCurveTrack::Committed(track) => Self {
                ids: track.dense_to_key(),
                survivors: &[],
            },
            ResolvedCurveTrack::Preview(track) => Self {
                ids: track.projected().dense_to_key(),
                survivors: track.projected().survivor_map(),
            },
        }
    }

    fn survivor(&self, key: KeyId) -> KeyId {
        self.survivors
            .binary_search_by_key(&key, |&(id, _)| id)
            .map_or(key, |i| self.survivors[i].1)
    }

    fn selected(&self, input: ProjectionInput<'_>, track_id: TrackId, i: usize) -> bool {
        let id = self.ids[i];
        input.key_selected(track_id, id)
            || (!self.survivors.is_empty()
                && input
                    .selected_keys(track_id)
                    .iter()
                    .any(|&(_, k)| self.survivor(k) == id))
    }
}

fn project_controls(
    graph: GraphCurve<'_>,
    curve: ResolvedCurveTrack<'_>,
    dense: bool,
    out: &mut TimelineViewSnapshot,
) {
    let GraphCurve { input, style, .. } = graph;
    let selected_keys = input.selected_keys(style.track_id);
    let hovered = input
        .overlay
        .hovered_key
        .filter(|&(id, _)| id == style.track_id)
        .map(|(_, key)| key);
    if dense && selected_keys.is_empty() && hovered.is_none() {
        return;
    }
    let samples = curve.samples();
    let visible = input.window.key_indices(samples.times());
    let keys = GraphKeys::new(curve);
    let hovered = hovered.map(|key| keys.survivor(key));
    let mut emit = |i| {
        let key_id = keys.ids[i];
        let selected = keys.selected(input, style.track_id, i);
        let hovered = hovered == Some(key_id);
        if !dense || selected || hovered {
            let tick = samples.times()[i];
            let value = samples.values()[i];
            let position = graph.point(tick.into(), value);
            if graph.rect().contains(position) {
                out.graph_keys.push(VisibleGraphKey {
                    track_id: style.track_id,
                    key_id,
                    tick,
                    value,
                    position_px: position.map(finite_pixel),
                    interpolation: samples.tangents()[i].interpolation,
                    selected,
                    hovered,
                });
            }
        }
        if !selected && !hovered {
            return;
        }
        let mut add = |span_index: usize, side| {
            let span = CurveSpan::new(samples, span_index);
            if span.tangents[0].interpolation != Interpolation::CubicBezier {
                return;
            }
            let [p0, p1, p2, p3] = span.controls(graph);
            let (knot, handle) = match side {
                TangentSide::Incoming => (p3, p2),
                TangentSide::Outgoing => (p0, p1),
            };
            if !graph.rect().contains(knot)
                || handle
                    .iter()
                    .any(|&p| !p.is_finite() || p.abs() > f64::from(f32::MAX))
            {
                return;
            }
            out.tangent_handles.push(VisibleTangentHandle {
                track_id: style.track_id,
                key_id,
                side,
                knot_px: knot.map(finite_pixel),
                handle_px: handle.map(finite_pixel),
                selected,
                hovered,
            });
        };
        if let Some(left) = i.checked_sub(1) {
            add(left, TangentSide::Incoming);
        }
        if i + 1 < samples.times().len() {
            add(i, TangentSide::Outgoing);
        }
    };
    if dense
        && let ResolvedCurveTrack::Committed(track) = curve
        && selected_keys.len() < visible.len()
    {
        let mut previous = None;
        for key in selected_keys.iter().map(|&(_, key)| key) {
            if previous != Some(key)
                && let Some(i) = track.dense_index(key).filter(|i| visible.contains(i))
            {
                emit(i);
            }
            previous = Some(key);
        }
        if let Some(key) = hovered
            && !input.key_selected(style.track_id, key)
            && let Some(i) = track.dense_index(key).filter(|i| visible.contains(i))
        {
            emit(i);
        }
    } else {
        for i in visible {
            emit(i);
        }
    }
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
                tangent_handles,
            ] = ranges;
            self.curve_by_slot[curve.track.index() as usize] = self.curve_offsets.len();
            self.curve_offsets.push(super::CurvePrimitiveRanges {
                track_id: curve.track,
                unit: curve.unit,
                curve_segments,
                polyline_points,
                m4_strips,
                m4_points,
                graph_keys,
                tangent_handles,
            });
        }
    }
}
