use core::fmt::Write as _;

use dopesheet::curve::Interpolation;
use dopesheet::format::{
    StackLabel, format_axis_value_with_step, format_grid_label, format_ruler_tick,
    format_unit_suffix,
};
use dopesheet::model::{ClipLoopMode, TimelineDoc, TrackKind, UnitTag};
use dopesheet::time::ruler::TickTier;
use dopesheet::view::{
    HoverTarget, TimelineViewSnapshot, Viewport2D, VisibleClip, VisibleClipMediaSegment,
    VisibleCurveSegment, VisibleTrackKind, VisibleTrackRow, YAxisMode,
};
use egui::epaint::{CubicBezierShape, Mesh, PathStroke, tessellator::Path};
use egui::{
    Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use crate::TimelineTheme;
use crate::theme::alpha;

/// Draws host-owned media such as waveforms or thumbnails in a visible clip.
///
/// The painter is clipped to `rect` and to the visible timeline pane. Segment X coordinates
/// are canvas-local, like `clip.x0` and `clip.x1`. Add `rect.left() - clip.x0` to convert
/// them to screen coordinates. The segment endpoints already account for loops, reversed
/// media, warps and live ripple splits.
pub trait ClipContentPainter {
    fn paint_clip_content(
        &mut self,
        painter: &Painter,
        clip: &VisibleClip,
        segments: &[VisibleClipMediaSegment],
        rect: Rect,
    );
}

/// Paints an already projected timeline snapshot. `canvas_rect.min` corresponds to
/// snapshot coordinate `(0, 0)`. The timeline data area excludes the track header column.
/// Headers are painted immediately to its left using `viewport.layout.header_width_px`.
/// Header rows come from `snapshot.visible_rows`, which the core projects for dope and split views.
/// The viewport, document and snapshot must describe the same projection.
pub fn render_snapshot_to_painter(
    painter: &Painter,
    canvas_rect: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
) {
    render_timeline(painter, canvas_rect, doc, viewport, snapshot, theme, None);
    render_headers(painter, canvas_rect, doc, viewport, snapshot, theme);
}

/// Paints the timeline and invokes `clip_painter` for every visible clip body.
pub fn render_snapshot_to_painter_with_clip_painter(
    painter: &Painter,
    canvas_rect: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
    clip_painter: &mut dyn ClipContentPainter,
) {
    render_timeline(
        painter,
        canvas_rect,
        doc,
        viewport,
        snapshot,
        theme,
        Some(clip_painter),
    );
    render_headers(painter, canvas_rect, doc, viewport, snapshot, theme);
}

pub(crate) fn render_timeline(
    painter: &Painter,
    rect: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
    clip_painter: Option<&mut dyn ClipContentPainter>,
) {
    if viewport.validate().is_err() || !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(rect);
    let canvas = Canvas {
        painter: &painter,
        origin: rect.min,
        theme,
    };
    let (w, h) = viewport.canvas_px;
    canvas.fill([0.0, 0.0], [w, h], theme.canvas, 0);
    if snapshot.identity.is_none() {
        return;
    }
    let ruler = viewport.layout.ruler_height_px.min(h);
    let panes = viewport.pane_y_ranges();
    if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
        let pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, bottom]));
        let panel = Canvas {
            painter: &pane,
            ..canvas
        };
        for (index, &row) in snapshot.visible_rows.iter().enumerate() {
            let y = row.row_y_px + row.height_px;
            panel.fill(
                [0.0, row.row_y_px],
                [w, y],
                theme.row_color(row, index, &snapshot.interaction),
                0,
            );
            panel.line([0.0, y], [w, y], alpha(theme.border, 0.55), 1.0);
        }
    }
    if let Some((x0, x1)) = snapshot.loop_range_x_px {
        canvas.fill([x0, ruler], [x1, h], alpha(theme.snap, 0.055), 0);
    }
    canvas.ruler(viewport, doc, snapshot);
    if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
        let pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, bottom]));
        Canvas {
            painter: &pane,
            ..canvas
        }
        .dopesheet(doc, snapshot, viewport, clip_painter);
    }
    if let Some((top, bottom)) = panes.graph.filter(|(top, bottom)| top < bottom) {
        let pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, bottom]));
        let graph = Canvas {
            painter: &pane,
            ..canvas
        };
        let axis = snapshot.value_axis(viewport).ok();
        if let Some(axis) = axis {
            graph.axis_grid(w, axis);
        }
        graph.curves(snapshot);
        graph.graph_controls(snapshot);
        if let Some(axis) = axis {
            graph.axis_labels(w, axis, snapshot, panes.dopesheet.is_some());
        }
        if panes.dopesheet.is_some() {
            graph.line([0.0, top], [w, top], theme.border, 1.0);
        }
    }
    canvas.overlays(viewport, doc, snapshot);
    if snapshot.visible_rows.is_empty() && doc.tracks().next().is_none() {
        painter.text(
            canvas.point([w * 0.5, ruler.midpoint(h)]),
            Align2::CENTER_CENTER,
            "No tracks in timeline",
            FontId::proportional(13.0),
            theme.muted_text,
        );
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Canvas<'a> {
    pub painter: &'a Painter,
    pub origin: Pos2,
    pub theme: &'a TimelineTheme,
}

impl Canvas<'_> {
    fn point(self, [x, y]: [f32; 2]) -> Pos2 {
        self.origin + vec2(x, y)
    }

    fn rect(self, a: [f32; 2], b: [f32; 2]) -> Rect {
        Rect::from_min_max(self.point(a), self.point(b))
    }

    fn fill(self, a: [f32; 2], b: [f32; 2], color: Color32, radius: u8) {
        self.painter.rect_filled(self.rect(a, b), radius, color);
    }

    fn outline(self, rect: Rect, color: Color32, radius: u8) {
        self.painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, color),
            StrokeKind::Inside,
        );
    }

    pub(crate) fn line(self, a: [f32; 2], b: [f32; 2], color: Color32, width: f32) {
        self.painter
            .line_segment([self.point(a), self.point(b)], Stroke::new(width, color));
    }

    fn text(self, p: [f32; 2], color: Color32, text: &str) {
        self.painter.text(
            self.point(p),
            Align2::LEFT_TOP,
            text,
            FontId::proportional(12.0),
            color,
        );
    }

    fn ruler(self, viewport: &Viewport2D, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        let (w, h) = viewport.canvas_px;
        let top = viewport.layout.ruler_height_px.min(h);
        self.fill([0.0, 0.0], [w, top], self.theme.header, 0);
        self.line([0.0, top], [w, top], self.theme.border, 1.0);
        if let Some((x0, x1)) = snapshot.loop_range_x_px {
            self.fill(
                [x0, (top - 3.0).max(0.0)],
                [x1, top],
                alpha(self.theme.snap, 0.65),
                0,
            );
        }
        let mut label = StackLabel::<64>::new();
        let mut last_end = 0.0;
        let mut majors = snapshot
            .ruler_ticks
            .iter()
            .filter(|tick| tick.tier == TickTier::Big && tick.label_alpha > 0.2)
            .peekable();
        for tick in &snapshot.ruler_ticks {
            let x = tick.x_px;
            let (length, strength) = match tick.tier {
                TickTier::Small => (4.0, 0.18),
                TickTier::Medium => (7.0, 0.32),
                TickTier::Big => (11.0, 0.65),
            };
            self.line(
                [x, top],
                [x, h],
                alpha(self.theme.grid, strength * tick.line_strength),
                1.0,
            );
            self.line(
                [x, (top - length).max(0.0)],
                [x, top],
                alpha(self.theme.muted_text, strength * tick.line_strength),
                1.0,
            );
            while majors.peek().is_some_and(|next| next.x_px <= x) {
                majors.next();
            }
            if tick.label_alpha <= 0.2 || top < 18.0 {
                continue;
            }
            // Prefer the solver's exact musical grid label at a rounded meter boundary.
            format_grid_label(doc.timebase(), tick.label, &mut label);
            let color = alpha(self.theme.text, tick.label_alpha);
            let galley = self.painter.layout_no_wrap(
                label.as_str().to_owned(),
                FontId::monospace(11.0),
                color,
            );
            let left = x + 5.0;
            let right = left + galley.size().x;
            let next_major = majors.peek().map_or(w, |next| next.x_px);
            if left >= last_end
                && right <= w
                && (tick.tier == TickTier::Big || right + 5.0 < next_major)
            {
                self.painter.galley(
                    self.point([left, (top - galley.size().y - 9.0).max(0.0)]),
                    galley,
                    color,
                );
                last_end = right + 8.0;
            }
        }
    }

    fn dopesheet(
        self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        viewport: &Viewport2D,
        mut clip_painter: Option<&mut dyn ClipContentPainter>,
    ) {
        let theme = self.theme;
        for span in &snapshot.density_spans {
            self.fill(
                [span.min_x_px, span.row_y_px - 5.0],
                [span.max_x_px, span.row_y_px + 5.0],
                alpha(
                    theme.curve(span.track_id.index()),
                    0.25 + 0.60 * span.normalized_density.sqrt(),
                ),
                0,
            );
        }
        let interaction = &snapshot.interaction;
        let mut batch = Batch::new(self);
        batch.reserve_diamonds(snapshot.dopesheet_keys.len() + snapshot.summary_keys.len());
        for (index, key) in snapshot.summary_keys.iter().enumerate() {
            let points = diamond(self.point([key.x_px, key.row_y_px]), 4.0);
            let selection = interaction.summary_selection(index);
            let color = if selection.is_some_and(|s| s.any_selected || s.all_selected) {
                theme.playhead
            } else {
                theme.muted_text
            };
            let fill = if selection.is_some_and(|s| s.all_selected) {
                color
            } else {
                if selection.is_some_and(|s| s.any_selected) {
                    batch.polygon(&[points[0], points[2], points[3]], color);
                }
                Color32::TRANSPARENT
            };
            batch.path.clear();
            batch.path.add_line_loop(&points);
            batch.path.fill_and_stroke(
                batch.feather,
                fill,
                &PathStroke::new(1.0, color),
                &mut batch.mesh,
            );
        }
        let hovered = interaction.hovered.and_then(HoverTarget::key);
        for (index, key) in snapshot.dopesheet_keys.iter().enumerate() {
            let color = if hovered == Some((key.track_id, key.key_id)) {
                theme.text
            } else if interaction.is_dopesheet_key_selected(index) {
                theme.playhead
            } else {
                theme.curve(key.track_id.index())
            };
            batch.key([key.x_px, key.row_y_px], key.interpolation, color, 4.4);
            if key.has_dual_value {
                batch.stroke(
                    [
                        [key.x_px, key.row_y_px - 2.0],
                        [key.x_px, key.row_y_px + 2.0],
                    ],
                    theme.canvas,
                    1.0,
                );
            }
        }
        batch.flush();
        for (index, clip) in snapshot.clips.iter().enumerate() {
            let rect = self.rect(
                [clip.x0, clip.row_y + 3.0],
                [clip.x1, clip.row_y + clip.height - 3.0],
            );
            if !rect.is_positive() {
                continue;
            }
            let edge = if interaction.hovered
                == Some(HoverTarget::ClipBody {
                    track_id: clip.track_id,
                    clip_id: clip.clip_id,
                }) {
                theme.text
            } else if interaction.is_clip_selected(index) {
                theme.playhead
            } else {
                alpha(theme.clip, 0.82)
            };
            self.painter.rect_filled(rect, 4, alpha(theme.clip, 0.29));
            let clipped = self.painter.with_clip_rect(rect);
            if let Some(callback) = clip_painter.as_deref_mut() {
                callback.paint_clip_content(
                    &clipped,
                    clip,
                    snapshot.clip_media_segments(clip),
                    rect,
                );
            }
            self.clip_details(&clipped, doc, clip, snapshot, rect);
            self.outline(rect, edge, 4);
            if let Some(HoverTarget::ClipEdge {
                track_id,
                clip_id,
                is_end,
            }) = interaction.hovered
                && (track_id, clip_id) == (clip.track_id, clip.clip_id)
            {
                let x = if is_end { rect.right() } else { rect.left() };
                clipped.vline(x, rect.y_range(), Stroke::new(4.0, theme.text));
            }
        }
        for fade in &snapshot.crossfades {
            let top = fade.row_y + 3.0;
            let bottom = fade.row_y + fade.height - 3.0;
            if bottom <= top {
                continue;
            }
            self.fill(
                [fade.x0, top],
                [fade.x1, bottom],
                alpha(theme.crossfade, 0.12),
                2,
            );
            for inverse in [false, true] {
                batch.stroke(
                    (0..=16).map(|step| {
                        let u = f64::from(step) / 16.0;
                        let weight = fade.weight_for_clip(fade.right_clip, u) as f32;
                        let weight = if inverse { 1.0 - weight } else { weight };
                        [
                            (fade.x1 - fade.x0).mul_add(u as f32, fade.x0),
                            (top - bottom).mul_add(weight, bottom),
                        ]
                    }),
                    alpha(theme.crossfade, if inverse { 0.45 } else { 0.90 }),
                    1.15,
                );
            }
        }
        batch.flush();
        for (index, row) in snapshot.visible_rows.iter().enumerate() {
            let Some(ranges) = snapshot.row_ranges(index) else {
                continue;
            };
            let markers = snapshot.row_markers(index);
            if markers.is_empty() {
                continue;
            }
            let center = row.row_y_px + row.height_px * 0.5;
            let half = (row.height_px * 0.5 - 1.0).max(0.0);
            let (top, bottom) = (center - half, center + half);
            let painter = self.painter.with_clip_rect(self.rect(
                [0.0, row.row_y_px],
                [viewport.canvas_px.0, row.row_y_px + row.height_px],
            ));
            let row_canvas = Canvas {
                painter: &painter,
                ..self
            };
            let mut flags = Batch::new(row_canvas);
            for (marker_index, marker) in ranges.markers.zip(markers) {
                let color = if interaction.hovered
                    == Some(HoverTarget::Marker {
                        track_id: marker.track_id,
                        marker_id: marker.marker_id,
                    }) {
                    theme.text
                } else if interaction.is_marker_selected(marker_index) {
                    theme.playhead
                } else {
                    theme.marker
                };
                let range = marker.x1 > marker.x0;
                if range {
                    row_canvas.fill([marker.x0, top], [marker.x1, bottom], alpha(color, 0.16), 3);
                    row_canvas.line([marker.x0, top], [marker.x1, top], alpha(color, 0.75), 1.0);
                    row_canvas.line(
                        [marker.x1, top],
                        [marker.x1, bottom],
                        alpha(color, 0.60),
                        1.0,
                    );
                }
                row_canvas.line([marker.x0, top], [marker.x0, bottom], color, 1.0);
                let flag = 6.0_f32.min(bottom - top);
                if flag > 0.0 {
                    flags.polygon(
                        &[
                            self.point([marker.x0, top]),
                            self.point([marker.x0 + flag, top]),
                            self.point([marker.x0, top + flag]),
                        ],
                        color,
                    );
                }
                if let Some(data) = doc.marker(marker.marker_id) {
                    painter.text(
                        self.point([marker.x0 + 10.0, center]),
                        Align2::LEFT_CENTER,
                        &data.label,
                        FontId::proportional(11.0),
                        theme.text,
                    );
                }
            }
            flags.flush();
        }
    }

    fn clip_details(
        self,
        painter: &Painter,
        doc: &TimelineDoc,
        clip: &VisibleClip,
        snapshot: &TimelineViewSnapshot,
        rect: Rect,
    ) {
        let theme = self.theme;
        let width = rect.width() - 8.0;
        if width <= 10.0 {
            return;
        }
        let source_x = |u: f32| rect.left() + 4.0 + width * u.clamp(0.0, 1.0);
        let y = rect.bottom() - 2.5;
        let (a, b) = clip.source_uv;
        painter.line_segment(
            [pos2(source_x(0.0), y), pos2(source_x(1.0), y)],
            Stroke::new(1.0_f32, alpha(theme.clip, 0.30)),
        );
        painter.line_segment(
            [pos2(source_x(a), y), pos2(source_x(b), y)],
            Stroke::new(1.0_f32, alpha(theme.clip, 0.76)),
        );
        if width <= 20.0 {
            return;
        }
        let mut label = StackLabel::<128>::new();
        let name = doc
            .track(clip.track_id)
            .map_or("Clip", |entry| entry.properties().name.as_str());
        let name = if name.is_empty() { "Clip" } else { name };
        let _ = write!(label, "{name} / {}", clip.payload.0);
        let decoration = match (clip.has_warp, clip.loop_mode) {
            (true, _) => "Warp",
            (_, ClipLoopMode::Loop) => "Loop",
            (_, ClipLoopMode::PingPong) => "Ping-pong",
            _ => "",
        };
        let mut right = rect.right() - 4.0;
        if !decoration.is_empty() && width > 90.0 {
            let galley = painter.layout_no_wrap(
                decoration.to_owned(),
                FontId::proportional(10.0),
                theme.crossfade,
            );
            right -= galley.size().x + 5.0;
            painter.galley(pos2(right + 2.0, rect.top() + 2.0), galley, theme.crossfade);
        }
        let left = snapshot
            .crossfades
            .iter()
            .filter(|fade| {
                fade.track_id == clip.track_id && fade.x0 <= clip.x0 + 1.5 && fade.x1 > clip.x0
            })
            .map(|fade| self.origin.x + fade.x1)
            .fold(rect.left(), f32::max)
            + 6.0;
        if left < right - 4.0 {
            let label_painter = painter.with_clip_rect(Rect::from_min_max(
                pos2(left - 4.0, rect.top()),
                pos2(right, rect.bottom()),
            ));
            let galley = label_painter.layout_no_wrap(
                label.as_str().to_owned(),
                FontId::proportional(11.0),
                theme.text,
            );
            let pos = pos2(left, rect.center().y - galley.size().y * 0.5);
            label_painter.rect_filled(
                Rect::from_min_size(pos, galley.size()).expand2(vec2(4.0, 1.0)),
                5,
                alpha(theme.canvas, 0.68),
            );
            label_painter.galley(pos, galley, theme.text);
        }
    }

    pub(crate) fn curves(self, snapshot: &TimelineViewSnapshot) {
        let mut batch = Batch::new(self);
        if !snapshot.m4_spans.is_empty() {
            batch.mesh.reserve_vertices(snapshot.m4_spans.len() * 4);
            batch.mesh.reserve_triangles(snapshot.m4_spans.len() * 2);
            for index in 0..snapshot.curve_count() {
                let Some(curve) = snapshot.curve_ranges(index) else {
                    continue;
                };
                let opacity = if curve.m4_strips.is_empty() {
                    0.82
                } else {
                    0.32
                };
                let color = alpha(self.theme.curve(curve.track_id.index()), opacity);
                for span in snapshot.m4_spans_for(index) {
                    // A constant run still needs one physical pixel of coverage.
                    let pad = ((batch.feather - (span.max_y - span.min_y)) * 0.5).max(0.0);
                    let rect = self.rect([span.x0, span.min_y - pad], [span.x1, span.max_y + pad]);
                    batch.mesh.add_colored_rect(rect, color);
                }
            }
        }
        for strip in &snapshot.m4_strips {
            if let Some(points) = snapshot
                .m4_points
                .get(strip.point_start..strip.point_start.saturating_add(strip.point_len))
            {
                batch.stroke(
                    points.iter().copied(),
                    alpha(self.theme.curve(strip.color_token), 0.82),
                    1.15,
                );
            }
        }
        batch.flush();
        for (index, segment) in snapshot.curve_segments.iter().enumerate() {
            let selected = snapshot.interaction.is_curve_segment_selected(index);
            let token = match *segment {
                VisibleCurveSegment::CubicBezier { color_token, .. }
                | VisibleCurveSegment::Line { color_token, .. }
                | VisibleCurveSegment::Step { color_token, .. }
                | VisibleCurveSegment::Polyline { color_token, .. } => color_token,
            };
            let color = self.theme.curve(token);
            let width = if selected { 2.6 } else { 1.8 };
            match *segment {
                VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => {
                    batch.flush();
                    self.painter.add(CubicBezierShape::from_points_stroke(
                        [p0, p1, p2, p3].map(|p| self.point(p)),
                        false,
                        Color32::TRANSPARENT,
                        Stroke::new(width, color),
                    ));
                }
                VisibleCurveSegment::Line { p0, p1, .. } => batch.stroke([p0, p1], color, width),
                VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                    batch.stroke([p0, p1, p2], color, width);
                }
                VisibleCurveSegment::Polyline {
                    point_start,
                    point_len,
                    ..
                } => {
                    if let Some(points) = snapshot
                        .polyline_points
                        .get(point_start..point_start.saturating_add(point_len))
                    {
                        batch.stroke(points.iter().copied(), color, width);
                    }
                }
            }
        }
        batch.flush();
    }

    fn graph_controls(self, snapshot: &TimelineViewSnapshot) {
        let interaction = &snapshot.interaction;
        for handle in &interaction.tangent_handles {
            let hovered = interaction.hovered
                == Some(HoverTarget::TangentHandle {
                    track_id: handle.track_id,
                    key_id: handle.key_id,
                    side: handle.side,
                });
            let color = if hovered {
                self.theme.snap
            } else if handle.selected {
                self.theme.playhead
            } else {
                self.theme.text
            };
            self.line(handle.knot_px, handle.handle_px, alpha(color, 0.69), 1.0);
            self.painter.circle(
                self.point(handle.handle_px),
                if hovered { 5.0 } else { 4.0 },
                self.theme.canvas,
                Stroke::new(1.0_f32, color),
            );
        }
        let mut batch = Batch::new(self);
        batch
            .reserve_diamonds(2 * (snapshot.graph_keys.len() + interaction.dense_graph_keys.len()));
        let hovered = interaction.hovered.and_then(HoverTarget::key);
        let keys = snapshot
            .graph_keys
            .iter()
            .enumerate()
            .map(|(i, key)| (key, interaction.is_graph_key_selected(i)));
        let dense = interaction
            .dense_graph_keys
            .iter()
            .enumerate()
            .map(|(i, key)| (key, interaction.is_dense_graph_key_selected(i)));
        for (key, selected) in keys.chain(dense) {
            let is_hovered = hovered == Some((key.track_id, key.key_id));
            let color = if is_hovered {
                self.theme.text
            } else if selected {
                self.theme.playhead
            } else {
                self.theme.curve(key.track_id.index())
            };
            let outline = if selected && is_hovered {
                self.theme.playhead
            } else {
                self.theme.canvas
            };
            batch.key(key.position_px, key.interpolation, outline, 5.0);
            batch.key(key.position_px, key.interpolation, color, 3.5);
        }
        batch.flush();
    }

    fn axis_grid(self, w: f32, axis: dopesheet::view::ValueAxis) {
        let zero = axis.zero_y_px();
        for tick in axis.ticks_iter(56.0) {
            if !tick.is_zero || zero.is_none() {
                self.line(
                    [0.0, tick.y_px],
                    [w, tick.y_px],
                    alpha(self.theme.grid, 0.26),
                    1.0,
                );
            }
        }
        if let Some(y) = zero {
            self.line(
                [0.0, y as f32],
                [w, y as f32],
                alpha(self.theme.grid, 0.70),
                1.1,
            );
        }
    }
    fn axis_labels(
        self,
        w: f32,
        values: dopesheet::view::ValueAxis,
        snapshot: &TimelineViewSnapshot,
        split: bool,
    ) {
        let (top, bottom) = (values.top_px() as f32, values.bottom_px() as f32);
        let bounds = self.rect([0.0, top], [w, bottom]);
        let mut label = StackLabel::<64>::new();
        let axis = &snapshot.y_axis_info;
        if axis.effective_mode == YAxisMode::Normalized {
            let _ = label.write_str("NORMALIZED");
        } else if let Some(unit) = axis.unit {
            format_unit_suffix(unit, &mut label);
        }
        let badge_galley = |text: &str| {
            self.painter.layout_no_wrap(
                text.to_owned(),
                FontId::proportional(12.0),
                self.theme.muted_text,
            )
        };
        let axis = badge_galley(if label.as_str().is_empty() {
            "VALUE AXIS"
        } else {
            label.as_str()
        });
        let padding = vec2(12.0, 6.0);
        let axis_rect = Rect::from_min_size(
            self.point([(w - axis.size().x - 20.0).max(0.0), top + 8.0]),
            axis.size() + padding,
        );
        self.badge(axis_rect, axis);
        let mut title_rect = None;
        if split {
            let title = badge_galley("GRAPH EDITOR");
            let rect = Rect::from_min_size(self.point([9.0, top + 8.0]), title.size() + padding);
            if rect.right() + 6.0 <= axis_rect.left() {
                self.badge(rect, title);
                title_rect = Some(rect);
            }
        }
        let ticks = values.ticks_iter(56.0);
        let mut sample = ticks.clone();
        let step = sample.next().zip(sample.next()).map_or_else(
            || values.max_value() - values.min_value(),
            |(first, next)| next.value - first.value,
        );
        let mut draw_label = |value, y, step| {
            format_axis_value_with_step(value, step, None, &mut label);
            let galley = self.painter.layout_no_wrap(
                label.as_str().to_owned(),
                FontId::monospace(11.0),
                self.theme.muted_text,
            );
            let size = galley.size();
            for x in [w - size.x - 10.0, 9.0] {
                let pos = self.point([x, y - size.y * 0.5]);
                let rect = Rect::from_min_size(pos, size).expand2(vec2(4.0, 1.0));
                if bounds.contains_rect(rect)
                    && !rect.intersects(axis_rect)
                    && title_rect.is_none_or(|title| !rect.intersects(title))
                {
                    self.painter
                        .rect_filled(rect, 3, alpha(self.theme.canvas, 0.90));
                    self.painter.galley(pos, galley, self.theme.muted_text);
                    return true;
                }
            }
            false
        };
        let mut drawn = false;
        for tick in ticks {
            drawn |= draw_label(tick.value, tick.y_px, step);
        }
        if !drawn {
            let mid = values.min_value().midpoint(values.max_value());
            let y = top.midpoint(bottom);
            self.line([0.0, y], [w, y], alpha(self.theme.grid, 0.26), 1.0);
            draw_label(mid, y, step * 0.1);
        }
    }

    fn badge(self, rect: Rect, galley: std::sync::Arc<egui::Galley>) {
        self.painter.rect_filled(rect, 4, self.theme.header);
        self.outline(rect, self.theme.border, 4);
        self.painter
            .galley(rect.min + vec2(6.0, 3.0), galley, self.theme.muted_text);
    }

    fn overlays(self, viewport: &Viewport2D, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        let (w, h) = viewport.canvas_px;
        let theme = self.theme;
        for ghost in &snapshot.ripple_ghosts_px {
            let top = ghost.row_y + 4.0;
            let bottom = ghost.row_y + ghost.height - 4.0;
            if top < bottom {
                let x0 = ghost.x0.max(0.0);
                let x1 = ghost.x1.min(w);
                self.fill([x0, top], [x1, bottom], alpha(theme.snap, 0.14), 3);
                let mut x = x0;
                while x < x1 {
                    for y in [top, bottom] {
                        self.line([x, y], [(x + 5.0).min(x1), y], alpha(theme.snap, 0.72), 1.0);
                    }
                    x += 9.0;
                }
            }
        }
        if let Some(cage) = snapshot.retime_cage_px {
            let panes = viewport.pane_y_ranges();
            for (pane_range, cage_range) in [
                (panes.dopesheet, cage.sheet_y_range_px),
                (panes.graph, cage.y_range_px),
            ] {
                let (Some((pane_top, pane_bottom)), Some((top, bottom))) = (pane_range, cage_range)
                else {
                    continue;
                };
                if pane_top >= pane_bottom {
                    continue;
                }
                let x0 = cage.x0.max(-8.0);
                let x1 = cage.x1.min(w + 8.0);
                let y0 = top.max(pane_top - 8.0);
                let y1 = bottom.min(pane_bottom + 8.0);
                if x0 > x1 || y0 > y1 {
                    continue;
                }
                let pane = self
                    .painter
                    .with_clip_rect(self.rect([0.0, pane_top], [w, pane_bottom]));
                let panel = Canvas {
                    painter: &pane,
                    ..self
                };
                if x0 < x1 && y0 < y1 {
                    let rect = panel.rect([x0, y0], [x1, y1]);
                    panel
                        .painter
                        .rect_filled(rect, 0, alpha(theme.retime, 0.09));
                    panel.outline(rect, theme.retime, 0);
                } else if x0 < x1 || y0 < y1 {
                    panel.line([x0, y0], [x1, y1], theme.retime, 1.0);
                }
                if (0.0..=w).contains(&cage.pivot_x_px) {
                    let (py0, py1) = if y0 < y1 {
                        (y0, y1)
                    } else {
                        (y0 - 4.0, y1 + 4.0)
                    };
                    panel.line(
                        [cage.pivot_x_px, py0],
                        [cage.pivot_x_px, py1],
                        alpha(theme.retime, 0.74),
                        1.0,
                    );
                }
                for x in [cage.x0, cage.x1] {
                    for y in [top, bottom] {
                        if (-4.0..=w + 4.0).contains(&x)
                            && (pane_top - 4.0..=pane_bottom + 4.0).contains(&y)
                        {
                            panel.painter.rect_filled(
                                Rect::from_center_size(panel.point([x, y]), Vec2::splat(6.0)),
                                1,
                                theme.retime,
                            );
                        }
                    }
                }
            }
        }
        if let Some(rect) = snapshot.selection_rect {
            let rect = self.rect(
                [rect.min_x.clamp(0.0, w), rect.min_y.clamp(0.0, h)],
                [rect.max_x.clamp(0.0, w), rect.max_y.clamp(0.0, h)],
            );
            if rect.is_positive() {
                self.painter.rect_filled(rect, 1, theme.marquee);
                self.outline(rect, alpha(theme.clip, 0.9), 1);
            }
        }
        let mut label = StackLabel::<64>::new();
        for guide in &snapshot.snap_guides_px {
            self.line([guide.x_px, 0.0], [guide.x_px, h], theme.snap, 1.0);
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, guide.tick, &mut label);
            self.text(
                [guide.x_px + 4.0, viewport.layout.ruler_height_px + 3.0],
                theme.snap,
                label.as_str(),
            );
        }
        let x = snapshot.playhead_x_px;
        if (0.0..=w).contains(&x) {
            self.line([x, 0.0], [x, h], theme.playhead, 1.25);
            if viewport.layout.ruler_height_px >= 12.0 {
                self.fill([x - 6.0, 0.0], [x + 6.0, 7.0], theme.playhead, 2);
                self.painter.add(Shape::convex_polygon(
                    vec![
                        self.point([x - 6.0, 6.0]),
                        self.point([x + 6.0, 6.0]),
                        self.point([x, 12.0]),
                    ],
                    theme.playhead,
                    Stroke::NONE,
                ));
            }
        }
    }
}

// egui owns submitted meshes. Keep the tessellation scratch for every primitive
// in a layer, including paths following a flush to a different paint order.
struct Batch<'a> {
    canvas: Canvas<'a>,
    mesh: Mesh,
    path: Path,
    points: Vec<Pos2>,
    feather: f32,
}

impl<'a> Batch<'a> {
    fn new(canvas: Canvas<'a>) -> Self {
        Self {
            canvas,
            mesh: Mesh::default(),
            path: Path::default(),
            points: Vec::new(),
            feather: canvas.painter.pixels_per_point().recip(),
        }
    }

    fn reserve_diamonds(&mut self, count: usize) {
        // Four corners with inner and outer vertices for egui's antialiasing.
        if count > 0 {
            self.mesh.reserve_vertices(count * 8);
            // The tessellator reserves twelve triangles before emitting ten.
            self.mesh.reserve_triangles(count * 10 + 2);
        }
    }

    fn flush(&mut self) {
        if !self.mesh.is_empty() {
            self.canvas.painter.add(std::mem::take(&mut self.mesh));
        }
    }

    fn stroke(&mut self, points: impl IntoIterator<Item = [f32; 2]>, color: Color32, width: f32) {
        self.points.clear();
        self.points
            .extend(points.into_iter().map(|p| self.canvas.point(p)));
        self.points.dedup();
        if self.points.len() >= 2 {
            self.path.clear();
            self.path.add_open_points(&self.points);
            self.path
                .stroke_open(self.feather, &PathStroke::new(width, color), &mut self.mesh);
        }
    }

    fn polygon(&mut self, points: &[Pos2], color: Color32) {
        self.path.clear();
        self.path.add_line_loop(points);
        self.path.fill(self.feather, color, &mut self.mesh);
    }

    fn key(&mut self, point: [f32; 2], interpolation: Interpolation, color: Color32, radius: f32) {
        let center = self.canvas.point(point);
        match interpolation {
            Interpolation::Constant => self.mesh.add_colored_rect(
                Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
                color,
            ),
            Interpolation::Easing(_) => {
                self.path.clear();
                self.path.add_circle(center, radius);
                self.path.fill(self.feather, color, &mut self.mesh);
            }
            _ => self.polygon(&diamond(center, radius), color),
        }
    }
}

fn diamond(center: Pos2, radius: f32) -> [Pos2; 4] {
    [
        center + vec2(0.0, -radius),
        center + vec2(radius, 0.0),
        center + vec2(0.0, radius),
        center + vec2(-radius, 0.0),
    ]
}

pub(crate) fn header_rect(canvas: Rect, viewport: &Viewport2D) -> Rect {
    Rect::from_min_max(
        pos2(
            canvas.left() - viewport.layout.header_width_px,
            canvas.top(),
        ),
        pos2(canvas.left(), canvas.bottom()),
    )
}

pub(crate) fn header_rows_clip(header: Rect, viewport: &Viewport2D) -> Rect {
    let panes = viewport.pane_y_ranges();
    let (top, bottom) = panes.dopesheet.or(panes.graph).unwrap_or((0.0, 0.0));
    Rect::from_min_max(
        pos2(header.left(), header.top() + top),
        pos2(header.right(), header.top() + bottom),
    )
    .intersect(header)
}

/// The same header hit rectangles are used for painting and the widget's row controls.
#[derive(Clone, Copy)]
pub(crate) struct HeaderRowLayout {
    pub row: Rect,
    pub collapse: Option<Rect>,
    pub name: Rect,
    pub flags: Option<[Rect; 3]>,
}

pub(crate) fn header_row_layout(header: Rect, row: VisibleTrackRow) -> HeaderRowLayout {
    let rect = Rect::from_min_size(
        pos2(header.left(), header.top() + row.row_y_px),
        vec2(header.width(), row.height_px),
    );
    let flags = (header.width() >= 144.0 && row.height_px >= 14.0).then(|| {
        std::array::from_fn(|index| {
            Rect::from_center_size(
                pos2(header.right() - 65.0 + index as f32 * 24.0, rect.center().y),
                vec2(22.0, row.height_px.min(22.0)),
            )
        })
    });
    let right = flags.map_or(header.right() - 4.0, |flags| flags[0].left() - 4.0);
    let left =
        (header.left() + 8.0 + row.depth as f32 * 12.0).min((right - 28.0).max(header.left()));
    let collapse = (row.kind == VisibleTrackKind::Group)
        .then(|| Rect::from_min_size(pos2(left - 4.0, rect.top()), vec2(22.0, rect.height())));
    let name_left = collapse.map_or(left, |rect| rect.right());
    HeaderRowLayout {
        row: rect,
        collapse,
        name: Rect::from_min_max(
            pos2(name_left.min(right), rect.top()),
            pos2(right, rect.bottom()),
        ),
        flags,
    }
}

pub(crate) fn render_headers(
    painter: &Painter,
    canvas: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
) {
    let header = header_rect(canvas, viewport);
    if !header.is_finite() || !header.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(header);
    let ruler = viewport.layout.ruler_height_px.min(header.height());
    painter.rect_filled(header, 0, theme.canvas);
    let title_bar = Rect::from_min_size(header.min, vec2(header.width(), ruler));
    painter.rect_filled(title_bar, 0, theme.header);
    painter.line_segment(
        [title_bar.left_bottom(), title_bar.right_bottom()],
        Stroke::new(1.0_f32, theme.border),
    );
    if ruler >= 15.0 {
        painter.text(
            pos2(header.left() + 10.0, title_bar.center().y),
            Align2::LEFT_CENTER,
            "TRACKS",
            FontId::proportional(11.0),
            theme.muted_text,
        );
        if header.width() >= 144.0 {
            for (index, label) in ["M", "S", "L"].into_iter().enumerate() {
                painter.text(
                    pos2(
                        header.right() - 65.0 + index as f32 * 24.0,
                        title_bar.center().y,
                    ),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(10.0),
                    theme.muted_text,
                );
            }
        }
    }
    let rows_painter = painter.with_clip_rect(header_rows_clip(header, viewport));
    let (pointer, pressed) = painter
        .ctx()
        .input(|i| (i.pointer.hover_pos(), i.pointer.primary_down()));
    let feedback = |rows_painter: &Painter, rect: Rect, enabled: bool| {
        let hovered =
            pointer.is_some_and(|p| rect.contains(p) && rows_painter.clip_rect().contains(p));
        if enabled || hovered {
            let fill = if hovered {
                alpha(theme.snap, if pressed { 0.35 } else { 0.16 })
            } else {
                theme.selected_row
            };
            rows_painter.rect_filled(rect.shrink(1.0), 6, fill);
        }
    };
    for (index, &row) in snapshot.visible_rows.iter().enumerate() {
        let Some(entry) = doc.track(row.track_id) else {
            continue;
        };
        let layout = header_row_layout(header, row);
        rows_painter.rect_filled(
            layout.row,
            0,
            theme.row_color(row, index, &snapshot.interaction),
        );
        rows_painter.line_segment(
            [layout.row.left_bottom(), layout.row.right_bottom()],
            Stroke::new(1.0_f32, alpha(theme.border, 0.55)),
        );
        let rows_painter = rows_painter.with_clip_rect(layout.row);
        let center = layout.row.center().y;
        if let Some(rect) = layout.collapse {
            feedback(&rows_painter, rect, false);
            let p = rect.center();
            let points = if row.collapsed {
                [
                    p + vec2(-2.0, -4.0),
                    p + vec2(2.0, 0.0),
                    p + vec2(-2.0, 4.0),
                ]
            } else {
                [
                    p + vec2(-4.0, -2.0),
                    p + vec2(0.0, 2.0),
                    p + vec2(4.0, -2.0),
                ]
            };
            for [a, b] in points.array_windows() {
                rows_painter.line_segment([*a, *b], Stroke::new(1.5_f32, theme.muted_text));
            }
        }
        let name_painter = rows_painter.with_clip_rect(layout.name);
        name_painter.rect_filled(
            Rect::from_center_size(pos2(layout.name.left() + 4.0, center), vec2(6.0, 6.0)),
            2,
            theme.track(row),
        );
        let mut unit = StackLabel::<32>::new();
        format_unit_suffix(row.unit, &mut unit);
        let mut name_right = layout.name.right();
        if row.unit != UnitTag::Unitless && layout.name.width() > 52.0 {
            let text = name_painter.text(
                pos2(name_right - 2.0, center),
                Align2::RIGHT_CENTER,
                unit.as_str(),
                FontId::proportional(10.0),
                theme.muted_text,
            );
            name_right = text.left() - 5.0;
        }
        if matches!(entry.kind(), TrackKind::Curve(curve) if !curve.modifiers().is_empty())
            && name_right - layout.name.left() > 38.0
        {
            let badge = name_painter.text(
                pos2(name_right - 1.0, center),
                Align2::RIGHT_CENTER,
                "fx",
                FontId::monospace(10.0),
                theme.modifier,
            );
            name_right = badge.left() - 4.0;
        }
        let name_left = layout.name.left() + 12.0;
        if name_right > name_left {
            let name = &entry.properties().name;
            let name = if name.is_empty() {
                if row.kind == VisibleTrackKind::Group {
                    "Group"
                } else {
                    "Track"
                }
            } else {
                name.as_str()
            };
            let clipped = rows_painter.with_clip_rect(Rect::from_min_max(
                pos2(name_left, layout.row.top()),
                pos2(name_right, layout.row.bottom()),
            ));
            clipped.text(
                pos2(name_left, center),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(12.0),
                if row.muted {
                    theme.muted_text
                } else {
                    theme.text
                },
            );
        }
        if let Some(rects) = layout.flags {
            for ((rect, label), enabled) in rects
                .into_iter()
                .zip(["M", "S", "L"])
                .zip([row.muted, row.solo, row.locked])
            {
                feedback(&rows_painter, rect, enabled);
                rows_painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(10.0),
                    if enabled {
                        theme.snap
                    } else {
                        theme.muted_text
                    },
                );
            }
        }
    }
    painter.line_segment(
        [header.right_top(), header.right_bottom()],
        Stroke::new(1.0_f32, theme.border),
    );
}

#[test]
fn warmed_batch_tessellates_diamonds_and_strokes_without_per_primitive_allocations() {
    let theme = TimelineTheme::default();
    let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
        let mut batch = Batch::new(Canvas {
            painter: ui.painter(),
            origin: Pos2::ZERO,
            theme: &theme,
        });
        let mut draw = || {
            batch.mesh.indices.clear();
            batch.mesh.vertices.clear();
            for i in 0..128 {
                let x = i as f32 * 10.;
                batch.key([x, 20.], Interpolation::Linear, theme.text, 4.);
                batch.stroke(
                    [[x, 40.], [x + 5., 40.], [x + 5., 60.]],
                    theme.playhead,
                    1.8,
                );
            }
            assert!(batch.mesh.is_valid() && !batch.mesh.is_empty());
        };
        draw();
        assert_eq!(allocation_counter::measure(draw).bytes_total, 0);
    });
    output.textures_delta.clear();
}
