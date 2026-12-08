use core::ops::Range;

use crate::curve::{Interpolation, KeyTangent, correct_bezpart_span};
use crate::error::{CoreError, Result};
use crate::eval::evaluate_curve_at_view;
use crate::id::{KeyId, TrackId};
use crate::model::{
    CurveSamples, TimelineDoc, TrackFlags, TrackKind, UnitTag, preview::ResolvedCurveTrack,
};
use crate::time::{Tick, TickReal};

use super::bezier_clip::{self, Cubic, CurveStyle, PixelRect, Point, PolylineWriter};
use super::snapshot::{ProjectionInput, finite_pixel};
use super::{
    TangentSide, TimelineViewSnapshot, TrackNormalizationRange, VisibleCurveSegment,
    VisibleGraphKey, VisibleTangentHandle, YAxisMode,
};

#[derive(Clone, Copy, Debug)]
pub(super) struct CurveRange {
    track: TrackId,
    unit: UnitTag,
}

#[derive(Clone, Copy)]
pub(super) struct YProjection {
    pub rect: PixelRect,
    bounds: [f64; 2],
}

impl YProjection {
    pub fn y(self, value: f64) -> f64 {
        self.y_offset(value, 0.0)
    }

    fn y_offset(self, value: f64, offset: f64) -> f64 {
        let [min, max] = self.bounds;
        if min >= max {
            return self.rect.top.midpoint(self.rect.bottom);
        }
        let delta = (max - value) - offset;
        let span = max - min;
        let ratio = if delta.is_finite() && span.is_finite() {
            delta / span
        } else {
            ((max * 0.5 - value * 0.5) - offset * 0.5) / (max * 0.5 - min * 0.5)
        };
        (self.rect.top + ratio * (self.rect.bottom - self.rect.top)).clamp(-f64::MAX, f64::MAX)
    }
}

pub(super) fn project(
    doc: &mut TimelineDoc,
    input: ProjectionInput<'_>,
    requested_mode: YAxisMode,
    viewport_bounds: [f64; 2],
    (top, bottom): (f32, f32),
    out: &mut TimelineViewSnapshot,
) -> Result<YProjection> {
    let tree = doc.track_tree();
    super::summary::push_tracks(&mut out.scratch_tracks, tree.roots(), 0);
    while let Some((id, _)) = out.scratch_tracks.pop() {
        let entry = tree.get(id).ok_or(CoreError::InvalidHandle("track"))?;
        if entry.properties().flags.contains(TrackFlags::HIDDEN) {
            continue;
        }
        match entry.kind() {
            TrackKind::Group if !input.overlay.collapsed_tracks.contains(&id) => {
                super::summary::push_tracks(&mut out.scratch_tracks, entry.children(), 0);
            }
            TrackKind::Curve(_) => out.scratch_curve_ranges.push(CurveRange {
                track: id,
                unit: entry.properties().unit,
            }),
            _ => {}
        }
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
    let normalized = mode == YAxisMode::Normalized;
    let bounds = if normalized {
        [-1.0, 1.0]
    } else {
        lock.unwrap_or(viewport_bounds)
    };
    let axis = YProjection {
        rect: PixelRect {
            width: input.window.width,
            top: f64::from(top),
            bottom: f64::from(bottom),
        },
        bounds,
    };
    out.y_axis_info.effective_mode = mode;
    out.y_axis_info.unit = if mixed || normalized { None } else { unit };
    [out.y_axis_info.min_label, out.y_axis_info.max_label] = bounds;
    for index in 0..out.scratch_curve_ranges.len() {
        let track_id = out.scratch_curve_ranges[index].track;
        let scale = if normalized {
            let range = if let Some(bounds) = lock {
                bounds
            } else {
                normalization_range(doc, input, track_id)?
            };
            out.y_axis_info
                .normalization_ranges
                .push(TrackNormalizationRange {
                    track_id,
                    min: range[0],
                    max: range[1],
                });
            YProjection {
                bounds: range,
                ..axis
            }
        } else {
            axis
        };
        let style = CurveStyle {
            track_id,
            color_token: track_id.index(),
            selected: input.overlay.selected_tracks.contains(&track_id),
        };
        project_curve(
            doc,
            GraphCurve {
                input,
                axis: scale,
                style,
            },
            out,
        )?;
    }
    Ok(axis)
}

fn normalization_range(
    doc: &mut TimelineDoc,
    input: ProjectionInput<'_>,
    id: TrackId,
) -> Result<[f64; 2]> {
    let window = input.window;
    let bounds = doc.query_curve_range_bounds(id, input.read_view, window.min, window.max)?;
    let first = evaluate_curve_at_view(doc, id, input.read_view, window.min, None)?;
    let last = evaluate_curve_at_view(doc, id, input.read_view, window.max, None)?;
    let min = first.min(last);
    let max = first.max(last);
    Ok(bounds.map_or([min, max], |bounds| {
        [bounds.min_v.min(min), bounds.max_v.max(max)]
    }))
}

#[derive(Clone, Copy)]
pub(super) struct GraphCurve<'a> {
    pub input: ProjectionInput<'a>,
    pub axis: YProjection,
    pub style: CurveStyle,
}

impl GraphCurve<'_> {
    fn point(self, time: TickReal, value: f64) -> Point {
        [self.input.window.x(time), self.axis.y(value)]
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
    let dense = spans.len() as f64 > window.width * super::m4::DENSE_SPANS_PER_PX;
    project_controls(graph, curve, dense, out);
    if times.len() < 2 {
        let y = axis.y(samples.held_value_at(window.min, curve.default_value()));
        bezier_clip::emit_line(
            [[0.0, y], [window.width, y]],
            axis.rect,
            style,
            &mut out.curve_segments,
        );
        return Ok(());
    }
    project_exterior(doc, graph, samples, &mut out.curve_segments)?;
    if dense {
        return super::m4::project(doc, graph, out);
    }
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
    }
    Ok(())
}

/// Projects held and linear tails adjoining the authored spans.
fn project_exterior(
    doc: &TimelineDoc,
    graph: GraphCurve<'_>,
    samples: CurveSamples<'_>,
    out: &mut alloc::vec::Vec<VisibleCurveSegment>,
) -> Result<()> {
    use crate::curve::Extrapolation;

    let window = graph.input.window;
    let id = graph.style.track_id;
    let committed = doc.curve_track(id)?;
    let times = samples.times();
    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    let sample = |t| evaluate_curve_at_view(doc, id, graph.input.read_view, t, None);
    if window.min < first
        && matches!(
            committed.pre_extrapolation,
            Extrapolation::Hold | Extrapolation::Linear
        )
    {
        let end = window.max.min(first);
        let incoming = samples.right_in_value(0).expect("first curve key");
        let value = if end == first { incoming } else { sample(end)? };
        bezier_clip::emit_line(
            [
                graph.point(window.min, sample(window.min)?),
                graph.point(end, value),
            ],
            graph.axis.rect,
            graph.style,
            out,
        );
        if window.contains(first) {
            bezier_clip::emit_line(
                [
                    graph.point(first, incoming),
                    graph.point(first, samples.values()[0]),
                ],
                graph.axis.rect,
                graph.style,
                out,
            );
        }
    }
    if window.max > last
        && matches!(
            committed.post_extrapolation,
            Extrapolation::Hold | Extrapolation::Linear
        )
    {
        let start = window.min.max(last);
        bezier_clip::emit_line(
            [
                graph.point(start, sample(start)?),
                graph.point(window.max, sample(window.max)?),
            ],
            graph.axis.rect,
            graph.style,
            out,
        );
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
        correct_bezpart_span(self.len(), (a.out_dt, a.out_dv), (b.in_dt, b.in_dv))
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
                graph.axis.y_offset(v0, out_v),
            ],
            [
                (right.diff_f64(window.min) + in_t) * window.px_per_tick,
                graph.axis.y_offset(v1, in_v),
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
    let rect = axis.rect;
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
                    axis.y(v0 * (d1 / span.len()) + v1 * (d0 / span.len()))
                } else if d0 <= d1 {
                    axis.y_offset(v0, diff * (d0 / span.len()))
                } else {
                    axis.y_offset(v1, -diff * (d1 / span.len()))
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
                            axis.y_offset(v0, dv * factor)
                        } else {
                            axis.y((1.0 - factor) * v0 + factor * v1)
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
                    axis.y_offset(v0, dv * factor)
                } else {
                    axis.y((1.0 - factor) * v0 + factor * v1)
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
    let GraphCurve { input, style, axis } = graph;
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
            let position = graph.point(samples.times()[i].into(), samples.values()[i]);
            if axis.rect.contains(position) {
                out.graph_keys.push(VisibleGraphKey {
                    track_id: style.track_id,
                    key_id,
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
            if !axis.rect.contains(knot)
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
