use core::fmt::Write as _;

use dear_imgui_rs::{Color, DrawFlags, DrawListMut, Ui};
use dopesheet::PayloadId;
use dopesheet::curve::Interpolation;
use dopesheet::model::TimelineDoc;
use dopesheet::time::ruler::TickTier;
use dopesheet::view::{
    HoverTarget, TimelineViewSnapshot, Viewport2D, VisibleClip, VisibleClipMediaSegment,
    VisibleCurveSegment, YAxisMode,
};

use crate::theme::alpha;
use crate::{StackLabel, TimelineTheme};
use dopesheet::format::{
    format_axis_value_with_step, format_grid_label, format_unit_suffix as append_unit,
};

pub(crate) type PayloadLabel = fn(PayloadId) -> Option<&'static str>;

/// Host-drawn clip contents such as waveforms or thumbnails.
pub trait ClipContentPainter {
    /// Draws inside the clipped, screen-space rectangle. Segment X coordinates are relative to
    /// the snapshot canvas. Map the clip's visible `x0..x1` to `rect_min[0]..rect_max[0]` to
    /// position content across the interior. Each segment supplies its own source endpoints.
    /// The slice has the projection limit documented by [`TimelineViewSnapshot::clip_media_segments`].
    fn paint_clip_content(
        &mut self,
        draw_list: &DrawListMut<'_>,
        clip: &VisibleClip,
        segments: &[VisibleClipMediaSegment],
        rect_min: [f32; 2],
        rect_max: [f32; 2],
    );
}

/// Draws an already projected snapshot into a Dear `ImGui` draw list.
/// `canvas_origin` is the screen position corresponding to snapshot pixel `(0, 0)`.
/// The viewport and document must match the snapshot's projection.
pub fn render_snapshot_to_draw_list(
    ui: &Ui,
    draw_list: &DrawListMut<'_>,
    canvas_origin: [f32; 2],
    viewport: &Viewport2D,
    doc: &TimelineDoc,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
) {
    render_snapshot_to_draw_list_with_painter(
        ui,
        draw_list,
        canvas_origin,
        viewport,
        doc,
        snapshot,
        theme,
        None,
    );
}

/// Draws a prebuilt snapshot with optional host-drawn clip contents.
///
/// The viewport and document must match the snapshot. `canvas_origin` is the screen position of
/// snapshot pixel `(0, 0)`.
#[allow(clippy::too_many_arguments)]
pub fn render_snapshot_to_draw_list_with_painter(
    ui: &Ui,
    draw_list: &DrawListMut<'_>,
    canvas_origin: [f32; 2],
    viewport: &Viewport2D,
    doc: &TimelineDoc,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
    painter: Option<&mut dyn ClipContentPainter>,
) {
    Canvas {
        draw: draw_list,
        origin: canvas_origin,
        theme,
    }
    .render(ui, viewport, doc, snapshot, None, painter);
}

#[derive(Clone, Copy)]
pub(crate) struct Canvas<'a, 'ui> {
    pub draw: &'a DrawListMut<'ui>,
    pub origin: [f32; 2],
    pub theme: &'a TimelineTheme,
}

impl Canvas<'_, '_> {
    pub(crate) fn point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [self.origin[0] + x, self.origin[1] + y]
    }

    pub(crate) fn fill(self, min: [f32; 2], max: [f32; 2], color: Color, radius: f32) {
        self.draw
            .add_rect(self.point(min), self.point(max), color)
            .filled(true)
            .rounding(radius)
            .build();
    }

    pub(crate) fn outline(self, min: [f32; 2], max: [f32; 2], color: Color, radius: f32) {
        self.draw
            .add_rect(self.point(min), self.point(max), color)
            .rounding(radius)
            .build();
    }

    pub(crate) fn line(self, a: [f32; 2], b: [f32; 2], color: Color, width: f32) {
        self.draw
            .add_line(self.point(a), self.point(b), color)
            .thickness(width)
            .build();
    }

    pub(crate) fn text(self, p: [f32; 2], color: Color, text: impl AsRef<str>) {
        self.draw.add_text(self.point(p), color, text);
    }

    pub(crate) fn row_background(self, snapshot: &TimelineViewSnapshot, index: usize, width: f32) {
        let row = snapshot.visible_rows[index];
        let interaction = &snapshot.interaction;
        let top = row.row_y_px;
        let bottom = top + row.height_px;
        let color = self
            .theme
            .row_color(row, interaction.is_row_selected(index));
        self.fill([0.0, top], [width, bottom], color, 0.0);
        if interaction.hovered
            == Some(HoverTarget::Row {
                track_id: row.track_id,
            })
        {
            self.fill(
                [0.0, top],
                [width, bottom],
                alpha(self.theme.text, 0.08),
                0.0,
            );
        }
        self.line(
            [0.0, bottom],
            [width, bottom],
            alpha(self.theme.border, 0.55),
            1.0,
        );
    }

    pub(crate) fn render(
        self,
        ui: &Ui,
        viewport: &Viewport2D,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        payload_label: Option<PayloadLabel>,
        painter: Option<&mut dyn ClipContentPainter>,
    ) {
        let (w, h) = viewport.canvas_px;
        if viewport.validate().is_err() || !self.origin.into_iter().all(f32::is_finite) {
            return;
        }
        let _clip = self
            .draw
            .push_clip_rect(self.origin, self.point([w, h]), true);
        self.fill([0.0, 0.0], [w, h], self.theme.canvas, 0.0);
        if snapshot.identity.is_none() {
            return;
        }
        let ruler = viewport.layout.ruler_height_px.min(h);
        let panes = viewport.pane_y_ranges();
        if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
            let _pane =
                self.draw
                    .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
            for index in 0..snapshot.visible_rows.len() {
                self.row_background(snapshot, index, w);
            }
        }
        if let Some((x0, x1)) = snapshot.loop_range_x_px {
            self.fill([x0, ruler], [x1, h], alpha(self.theme.snap, 0.055), 0.0);
        }
        self.ruler(ui, viewport, doc, snapshot);
        if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
            let _pane =
                self.draw
                    .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
            self.dopesheet(ui, doc, snapshot, viewport, payload_label, painter);
        }
        if let Some((top, bottom)) = panes.graph.filter(|(top, bottom)| top < bottom) {
            let _pane =
                self.draw
                    .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
            let axis = snapshot.value_axis(viewport).ok();
            if let Some(axis) = axis {
                self.axis_grid(w, axis);
            }
            self.curves(snapshot);
            self.graph_controls(snapshot);
            if let Some(axis) = axis {
                self.axis_labels(ui, w, axis, snapshot, panes.dopesheet.is_some());
            }
            if panes.dopesheet.is_some() {
                self.line([0.0, top], [w, top], self.theme.border, 1.0);
            }
        }
        self.overlays(viewport, snapshot);
        if snapshot.visible_rows.is_empty() && doc.tracks().next().is_none() {
            let text = "No tracks in timeline";
            let [tw, th] = ui.calc_text_size(text);
            self.text(
                [(w - tw) * 0.5, ruler.midpoint(h) - th * 0.5],
                self.theme.muted_text,
                text,
            );
        }
    }

    fn ruler(
        self,
        ui: &Ui,
        viewport: &Viewport2D,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
    ) {
        let (w, h) = viewport.canvas_px;
        let top = viewport.layout.ruler_height_px.min(h);
        self.fill([0.0, 0.0], [w, top], self.theme.header, 0.0);
        self.line([0.0, top], [w, top], self.theme.border, 1.0);
        let text_height = ui.text_line_height();
        if top >= text_height * 2.0 + 12.0 {
            let label = if viewport.pane_y_ranges().dopesheet.is_some() {
                "DOPE SHEET"
            } else {
                "GRAPH EDITOR"
            };
            self.text([10.0, 5.0], self.theme.muted_text, label);
        }
        if let Some((x0, x1)) = snapshot.loop_range_x_px {
            self.fill(
                [x0, (top - 3.0).max(0.0)],
                [x1, top],
                alpha(self.theme.snap, 0.65),
                0.0,
            );
        }
        let mut grid_label = StackLabel::<64>::new();
        let mut last_end = 0.0;
        let mut major = snapshot
            .ruler_ticks
            .iter()
            .filter(|tick| tick.tier == TickTier::Big && tick.label_alpha > 0.2)
            .peekable();
        for tick in &snapshot.ruler_ticks {
            let x = tick.x_px;
            let (length, strength) = match tick.tier {
                TickTier::Small => (4.0, 0.24),
                TickTier::Medium => (7.0, 0.39),
                TickTier::Big => (11.0, 0.70),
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
            while major.peek().is_some_and(|next| next.x_px <= x) {
                major.next();
            }
            if tick.label_alpha <= 0.2 || top < text_height + 10.0 {
                continue;
            }
            format_grid_label(doc.timebase(), tick.label, &mut grid_label);
            let label_x = x + 5.0;
            let label_width = ui.calc_text_size(grid_label.as_str())[0];
            let next_major = major.peek().map_or(w, |next| next.x_px);
            if label_x >= last_end
                && label_x + label_width <= w
                && (tick.tier == TickTier::Big || label_x + label_width + 5.0 < next_major)
            {
                self.text(
                    [label_x, top - text_height - 8.0],
                    alpha(self.theme.text, tick.label_alpha),
                    &grid_label,
                );
                last_end = label_x + label_width + 10.0;
            }
        }
    }

    fn dopesheet(
        self,
        ui: &Ui,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        viewport: &Viewport2D,
        payload_label: Option<PayloadLabel>,
        mut painter: Option<&mut dyn ClipContentPainter>,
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
                0.0,
            );
        }
        let interaction = &snapshot.interaction;
        for (index, key) in snapshot.summary_keys.iter().enumerate() {
            let selection = interaction.summary_selection(index);
            let any_selected = selection.is_some_and(|s| s.any_selected);
            let points = diamond([key.x_px, key.row_y_px], 4.0).map(|p| self.point(p));
            let [a, b, c, d] = points;
            if selection.is_some_and(|s| s.all_selected) {
                self.draw.add_quad_filled(a, b, c, d, theme.playhead);
            } else {
                self.draw.add_quad(
                    a,
                    b,
                    c,
                    d,
                    if any_selected {
                        theme.playhead
                    } else {
                        theme.muted_text
                    },
                    1.0,
                    DrawFlags::NONE,
                );
                if any_selected {
                    self.draw
                        .add_triangle(a, c, d, theme.playhead)
                        .filled(true)
                        .build();
                }
            }
        }
        let hovered_key = interaction.hovered.and_then(HoverTarget::key);
        for (index, key) in snapshot.dopesheet_keys.iter().enumerate() {
            let color = if hovered_key == Some((key.track_id, key.key_id)) {
                theme.text
            } else if interaction.is_dopesheet_key_selected(index) {
                theme.playhead
            } else {
                theme.curve(key.track_id.index())
            };
            self.key([key.x_px, key.row_y_px], key.interpolation, color, 4.4);
            if key.has_dual_value {
                self.line(
                    [key.x_px, key.row_y_px - 2.0],
                    [key.x_px, key.row_y_px + 2.0],
                    theme.canvas,
                    1.0,
                );
            }
        }
        let mut fallback = StackLabel::<64>::new();
        for (index, clip) in snapshot.clips.iter().enumerate() {
            let min = [clip.x0, clip.row_y + 3.0];
            let max = [clip.x1, clip.row_y + clip.height - 3.0];
            if max[1] <= min[1] {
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
            self.fill(min, max, alpha(theme.clip, 0.29), 4.0);
            if let Some(painter) = painter.as_deref_mut()
                && max[0] > min[0]
            {
                let inset_x = ((max[0] - min[0]) * 0.25).min(1.0);
                let inset_y = ((max[1] - min[1]) * 0.25).min(1.0);
                let rect_min = self.point([min[0] + inset_x, min[1] + inset_y]);
                let rect_max = self.point([max[0] - inset_x, max[1] - inset_y]);
                let _clip = self.draw.push_clip_rect(rect_min, rect_max, true);
                painter.paint_clip_content(
                    self.draw,
                    clip,
                    snapshot.clip_media_segments(clip),
                    rect_min,
                    rect_max,
                );
            }
            self.outline(min, max, edge, 4.0);
            if let Some(HoverTarget::ClipEdge {
                track_id,
                clip_id,
                is_end,
            }) = interaction.hovered
                && (track_id, clip_id) == (clip.track_id, clip.clip_id)
            {
                let x = if is_end { max[0] } else { min[0] };
                self.line([x, min[1]], [x, max[1]], theme.snap, 3.0);
            }
            let width = (max[0] - min[0] - 8.0).max(0.0);
            if width > 10.0 {
                let (a, b) = clip.source_uv;
                let source_x = |u: f32| min[0] + 4.0 + width * u.clamp(0.0, 1.0);
                let y = max[1] - 3.0;
                self.line(
                    [source_x(0.0), y],
                    [source_x(1.0), y],
                    alpha(theme.clip, 0.30),
                    1.0,
                );
                self.line(
                    [source_x(a), y],
                    [source_x(b), y],
                    alpha(theme.clip, 0.76),
                    1.0,
                );
            }
            if width > 20.0 {
                let track_name = doc
                    .track(clip.track_id)
                    .map_or("Clip", |entry| entry.properties().name.as_str());
                let label = doc.clip(clip.clip_id).map_or(track_name, |clip| {
                    payload_label
                        .and_then(|resolve| resolve(clip.payload))
                        .unwrap_or_else(|| {
                            fallback.clear();
                            let _ = write!(
                                fallback,
                                "{} / {}",
                                if track_name.is_empty() {
                                    "Clip"
                                } else {
                                    track_name
                                },
                                clip.payload.0
                            );
                            fallback.as_str()
                        })
                });
                let pad = if clip.has_warp && width > 46.0 {
                    let x = max[0] - 13.0;
                    let y = min[1].midpoint(max[1]);
                    self.stroke(
                        [
                            [x - 3.0, y + 3.0],
                            [x, y - 4.0],
                            [x + 1.0, y],
                            [x + 4.0, y - 3.0],
                        ],
                        theme.retime,
                        1.25,
                    );
                    21.0
                } else {
                    2.0
                };
                let left_fade_end = snapshot
                    .crossfades
                    .iter()
                    .filter(|fade| {
                        fade.track_id == clip.track_id
                            && fade.x0 <= min[0] + 1.5
                            && fade.x1 > min[0]
                    })
                    .map(|fade| fade.x1)
                    .fold(min[0], f32::max);
                let text_left = (left_fade_end + 7.0).min(max[0] - pad);
                if text_left < max[0] - pad - 4.0 {
                    let _clip = self.draw.push_clip_rect(
                        self.point([left_fade_end + 2.0, min[1]]),
                        self.point([max[0] - pad, max[1]]),
                        true,
                    );
                    let [tw, th] = ui.calc_text_size(label);
                    let y = min[1].midpoint(max[1]) - th * 0.5;
                    self.fill(
                        [text_left - 4.0, y - 1.0],
                        [(text_left + tw + 4.0).min(max[0] - pad), y + th + 1.0],
                        alpha(theme.canvas, 0.68),
                        5.0,
                    );
                    self.text([text_left, y], theme.text, label);
                }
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
                2.0,
            );
            for inverse in [false, true] {
                self.stroke(
                    (0..=16).map(|step| {
                        let u = f64::from(step) / 16.0;
                        let weight = fade.weight_for_clip(fade.right_clip, u) as f32;
                        let weight = if inverse { 1.0 - weight } else { weight };
                        [
                            (fade.x1 - fade.x0).mul_add(u as f32, fade.x0),
                            (top - bottom).mul_add(weight, bottom),
                        ]
                    }),
                    alpha(theme.crossfade, if inverse { 0.40 } else { 0.87 }),
                    1.1,
                );
            }
        }
        for (index, row) in snapshot.visible_rows.iter().enumerate() {
            let Some(range) = snapshot.row_ranges(index).map(|r| r.markers) else {
                continue;
            };
            let Some(markers) = snapshot
                .markers
                .get(range.clone())
                .filter(|m| !m.is_empty())
            else {
                continue;
            };
            let center = row.row_y_px + row.height_px * 0.5;
            let half = (row.height_px * 0.5 - 1.0).max(0.0);
            let (top, bottom) = (center - half, center + half);
            let _row_clip = self.draw.push_clip_rect(
                self.point([0.0, row.row_y_px]),
                self.point([viewport.canvas_px.0, row.row_y_px + row.height_px]),
                true,
            );
            for (index, marker) in range.zip(markers) {
                let color = if interaction.hovered
                    == Some(HoverTarget::Marker {
                        track_id: marker.track_id,
                        marker_id: marker.marker_id,
                    }) {
                    theme.text
                } else if interaction.is_marker_selected(index) {
                    theme.playhead
                } else {
                    theme.marker
                };
                if marker.x1 > marker.x0 {
                    self.fill(
                        [marker.x0, top],
                        [marker.x1, bottom],
                        alpha(color, 0.16),
                        3.0,
                    );
                    self.line([marker.x0, top], [marker.x1, top], alpha(color, 0.75), 1.0);
                    self.line(
                        [marker.x1, top],
                        [marker.x1, bottom],
                        alpha(color, 0.60),
                        1.0,
                    );
                }
                self.line([marker.x0, top], [marker.x0, bottom], color, 1.0);
                let flag = 6.0_f32.min(bottom - top);
                self.draw
                    .add_triangle(
                        self.point([marker.x0, top]),
                        self.point([marker.x0 + flag, top]),
                        self.point([marker.x0, top + flag]),
                        color,
                    )
                    .filled(true)
                    .build();
                if let Some(marker_doc) = doc.marker(marker.marker_id) {
                    let label = payload_label
                        .and_then(|resolve| resolve(marker.payload))
                        .unwrap_or(&marker_doc.label);
                    self.text(
                        [marker.x0 + 10.0, center - ui.text_line_height() * 0.5],
                        theme.text,
                        label,
                    );
                }
            }
        }
    }

    pub(crate) fn curves(self, snapshot: &TimelineViewSnapshot) {
        // Projection emits spans only for Envelope and Both. Draw them behind the strips.
        if !snapshot.m4_spans.is_empty() {
            for index in 0..snapshot.curve_count() {
                let Some(ranges) = snapshot.curve_ranges(index) else {
                    continue;
                };
                let opacity = if ranges.m4_strips.is_empty() {
                    0.81
                } else {
                    0.32
                };
                let color = dear_imgui_rs::ImColor32::from(alpha(
                    self.theme.curve(ranges.track_id.index()),
                    opacity,
                ));
                for span in snapshot.m4_spans_for(index) {
                    // A constant run still needs one visible pixel of height.
                    let pad = (1.0 - (span.max_y - span.min_y)).max(0.0) * 0.5;
                    // Emit a single quad without antialiased fringes between adjacent columns.
                    self.draw.add_rect_filled_multicolor(
                        self.point([span.x0, span.min_y - pad]),
                        self.point([span.x1, span.max_y + pad]),
                        color,
                        color,
                        color,
                        color,
                    );
                }
            }
        }
        for strip in &snapshot.m4_strips {
            if let Some(points) = snapshot
                .m4_points
                .get(strip.point_start..strip.point_start.saturating_add(strip.point_len))
            {
                self.stroke(
                    points.iter().copied(),
                    alpha(self.theme.curve(strip.color_token), 0.81),
                    1.15,
                );
            }
        }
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
                    self.draw
                        .add_bezier_curve(
                            self.point(p0),
                            self.point(p1),
                            self.point(p2),
                            self.point(p3),
                            color,
                        )
                        .thickness(width)
                        .build();
                }
                VisibleCurveSegment::Line { p0, p1, .. } => self.line(p0, p1, color, width),
                VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                    self.stroke([p0, p1, p2], color, width);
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
                        self.stroke(points.iter().copied(), color, width);
                    }
                }
            }
        }
    }

    fn graph_controls(self, snapshot: &TimelineViewSnapshot) {
        let interaction = &snapshot.interaction;
        for handle in &interaction.tangent_handles {
            let color = if handle.hovered {
                self.theme.snap
            } else if handle.selected {
                self.theme.playhead
            } else {
                self.theme.text
            };
            self.line(handle.knot_px, handle.handle_px, alpha(color, 0.69), 1.0);
            self.draw
                .add_circle(self.point(handle.handle_px), 4.0, self.theme.canvas)
                .filled(true)
                .build();
            self.draw
                .add_circle(self.point(handle.handle_px), 4.0, color)
                .build();
        }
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
            self.key(key.position_px, key.interpolation, outline, 5.0);
            self.key(key.position_px, key.interpolation, color, 3.5);
        }
    }

    fn key(self, [x, y]: [f32; 2], interpolation: Interpolation, color: Color, radius: f32) {
        match interpolation {
            Interpolation::Constant => self.fill(
                [x - radius, y - radius],
                [x + radius, y + radius],
                color,
                1.0,
            ),
            Interpolation::Easing(_) => self
                .draw
                .add_circle(self.point([x, y]), radius, color)
                .filled(true)
                .build(),
            _ => {
                let [top, right, bottom, left] = diamond([x, y], radius).map(|p| self.point(p));
                self.draw.add_quad_filled(top, right, bottom, left, color);
            }
        }
    }

    pub(crate) fn stroke(
        self,
        points: impl IntoIterator<Item = [f32; 2]>,
        color: Color,
        width: f32,
    ) {
        self.draw.path_clear();
        for point in points {
            self.draw.path_line_to(self.point(point));
        }
        self.draw.path_stroke(color, width, DrawFlags::NONE);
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
        ui: &Ui,
        w: f32,
        values: dopesheet::view::ValueAxis,
        snapshot: &TimelineViewSnapshot,
        split: bool,
    ) {
        let (top, bottom) = (values.top_px() as f32, values.bottom_px() as f32);
        let mut label = StackLabel::<64>::new();
        let axis = &snapshot.y_axis_info;
        if axis.effective_mode == YAxisMode::Normalized {
            let _ = label.write_str("NORMALIZED");
        } else if let Some(unit) = axis.unit {
            append_unit(unit, &mut label);
        }
        let badge = if label.as_str().is_empty() {
            "VALUE AXIS"
        } else {
            label.as_str()
        };
        let [badge_width, badge_height] = ui.calc_text_size(badge);
        let badge_x = (w - badge_width - 20.0).max(0.0);
        let badge_min = [badge_x, top + 8.0];
        let badge_max = [
            badge_x + badge_width + 12.0,
            badge_min[1] + badge_height + 6.0,
        ];
        self.badge(badge_min, badge_max, badge);
        let mut title_rect = None;
        if split {
            let title = "GRAPH EDITOR";
            let [width, height] = ui.calc_text_size(title);
            let min = [9.0, badge_min[1]];
            let max = [min[0] + width + 12.0, min[1] + height + 6.0];
            if max[0] + 6.0 <= badge_x {
                self.badge(min, max, title);
                title_rect = Some((min, max));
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
            let [width, height] = ui.calc_text_size(label.as_str());
            for x in [w - width - 10.0, 9.0] {
                let pos = [x, y - height * 0.5];
                let min = [x - 4.0, pos[1] - 1.0];
                let max = [x + width + 4.0, pos[1] + height + 1.0];
                let intersects = |a: [f32; 2], b: [f32; 2]| {
                    min[0] <= b[0] && max[0] >= a[0] && min[1] <= b[1] && max[1] >= a[1]
                };
                if min[0] >= 0.0
                    && max[0] <= w
                    && min[1] >= top
                    && max[1] <= bottom
                    && !intersects(badge_min, badge_max)
                    && !title_rect.is_some_and(|(a, b)| intersects(a, b))
                {
                    self.fill(min, max, alpha(self.theme.canvas, 0.88), 3.0);
                    self.text(pos, self.theme.muted_text, &label);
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

    fn badge(self, min: [f32; 2], max: [f32; 2], text: &str) {
        self.fill(min, max, self.theme.header, 4.0);
        self.outline(min, max, self.theme.border, 4.0);
        self.text([min[0] + 6.0, min[1] + 3.0], self.theme.muted_text, text);
    }

    fn overlays(self, viewport: &Viewport2D, snapshot: &TimelineViewSnapshot) {
        let (w, h) = viewport.canvas_px;
        let theme = self.theme;
        for ghost in &snapshot.ripple_ghosts_px {
            let top = ghost.row_y + 4.0;
            let bottom = ghost.row_y + ghost.height - 4.0;
            if top >= bottom {
                continue;
            }
            let end = ghost.x1.min(w);
            self.fill([ghost.x0, top], [end, bottom], alpha(theme.snap, 0.14), 3.0);
            let mut x = ghost.x0;
            while x < end {
                for y in [top, bottom] {
                    self.line(
                        [x, y],
                        [(x + 5.0).min(end), y],
                        alpha(theme.snap, 0.72),
                        1.0,
                    );
                }
                x += 9.0;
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
                let _pane = self.draw.push_clip_rect(
                    self.point([0.0, pane_top]),
                    self.point([w, pane_bottom]),
                    true,
                );
                if x0 < x1 && y0 < y1 {
                    self.fill([x0, y0], [x1, y1], alpha(theme.retime, 0.09), 0.0);
                    self.outline([x0, y0], [x1, y1], theme.retime, 0.0);
                } else if x0 < x1 || y0 < y1 {
                    self.line([x0, y0], [x1, y1], theme.retime, 1.0);
                }
                if (0.0..=w).contains(&cage.pivot_x_px) {
                    let (py0, py1) = if y0 < y1 {
                        (y0, y1)
                    } else {
                        (y0 - 4.0, y1 + 4.0)
                    };
                    self.line(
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
                            self.fill([x - 3.0, y - 3.0], [x + 3.0, y + 3.0], theme.retime, 1.0);
                        }
                    }
                }
            }
        }
        if let Some(rect) = snapshot.selection_rect {
            let a = [rect.min_x.clamp(0.0, w), rect.min_y.clamp(0.0, h)];
            let b = [rect.max_x.clamp(0.0, w), rect.max_y.clamp(0.0, h)];
            self.fill(a, b, theme.marquee, 1.0);
            self.outline(a, b, alpha(theme.clip, 0.9), 1.0);
        }
        for guide in &snapshot.snap_guides_px {
            self.line([guide.x_px, 0.0], [guide.x_px, h], theme.snap, 1.0);
        }
        let x = snapshot.playhead_x_px;
        if (0.0..=w).contains(&x) {
            self.line([x, 0.0], [x, h], theme.playhead, 1.0);
            if viewport.layout.ruler_height_px >= 12.0 {
                self.fill([x - 6.0, 0.0], [x + 6.0, 7.0], theme.playhead, 2.0);
                self.draw
                    .add_triangle(
                        self.point([x - 6.0, 6.0]),
                        self.point([x + 6.0, 6.0]),
                        self.point([x, 12.0]),
                        theme.playhead,
                    )
                    .filled(true)
                    .build();
            }
        }
    }
}

fn diamond([x, y]: [f32; 2], radius: f32) -> [[f32; 2]; 4] {
    [
        [x, y - radius],
        [x + radius, y],
        [x, y + radius],
        [x - radius, y],
    ]
}
