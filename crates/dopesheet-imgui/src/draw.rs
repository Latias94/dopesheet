use core::fmt::Write as _;

use dear_imgui_rs::{Color, DrawFlags, DrawListMut, ImColor32, Ui};
use dopesheet::PayloadId;
use dopesheet::curve::Interpolation;
use dopesheet::format::{
    format_axis_value_with_step, format_grid_label, format_ruler_tick,
    format_unit_suffix as append_unit,
};
use dopesheet::interaction::{ActiveDragFeedback, DragFeedbackKind, TimeExtendSide};
use dopesheet::model::{KeyframeType, TimelineDoc};
use dopesheet::nle::FadeSide;
use dopesheet::studio::{FeedbackTone, format_drag_feedback};
use dopesheet::time::Tick;
use dopesheet::time::ruler::TickTier;
use dopesheet::view::{
    CurveVisualFlags, GraphSeriesKind, HoverTarget, QuatDiscontinuityKind, SegmentEndpointFlags,
    SegmentOriginFlags, TimelineViewSnapshot, Viewport2D, VisibleClip, VisibleClipFade,
    VisibleClipMediaSegment, VisibleCurveSegment, YAxisMode,
};

use crate::theme::{alpha, row_dim};
use crate::{StackLabel, TimelineTheme};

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
        let selected = interaction.is_row_selected(index);
        let color = self.theme.row_color(row, selected);
        self.fill([0.0, top], [width, bottom], color, 0.0);
        if interaction.hovered
            == Some(HoverTarget::Row {
                track_id: row.track_id,
            })
        {
            let hover_overlay = if selected {
                alpha(self.theme.hover_accent, 0.10)
            } else {
                self.theme.hover_row
            };
            self.fill([0.0, top], [width, bottom], hover_overlay, 0.0);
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
        let ruler = viewport.effective_ruler_height_px().min(h);
        let panes = viewport.pane_y_ranges();
        if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
            let pinned_h = snapshot.pinned_rows_height_px.clamp(0.0, bottom - top);
            let scroll_top = top + pinned_h;
            if scroll_top < bottom {
                let _pane = self.draw.push_clip_rect(
                    self.point([0.0, scroll_top]),
                    self.point([w, bottom]),
                    true,
                );
                for (index, row) in snapshot.visible_rows.iter().enumerate() {
                    if !row.row_pinned {
                        self.row_background(snapshot, index, w);
                    }
                }
            }
            if pinned_h > 0.0 {
                let _pinned = self.draw.push_clip_rect(
                    self.point([0.0, top]),
                    self.point([w, scroll_top]),
                    true,
                );
                for (index, row) in snapshot.visible_rows.iter().enumerate() {
                    if row.row_pinned {
                        self.row_background(snapshot, index, w);
                    }
                }
            }
        }
        if let Some((x0, x1)) = snapshot.work_range_x_px {
            self.fill([x0, ruler], [x1, h], self.theme.work_range, 0.0);
            let edge = alpha(self.theme.border, 0.65);
            if (0.0..=w).contains(&x0) {
                self.line([x0, ruler], [x0, h], edge, 1.0);
            }
            if (0.0..=w).contains(&x1) {
                self.line([x1, ruler], [x1, h], edge, 1.0);
            }
        }
        let active_loop = snapshot
            .loop_selection_x_px
            .filter(|_| snapshot.loop_enabled)
            .or(snapshot.loop_range_x_px);
        if let Some((x0, x1)) = active_loop {
            self.fill(
                [x0, ruler],
                [x1, h],
                alpha(self.theme.loop_active, 0.055),
                0.0,
            );
        }
        self.ruler(ui, viewport, doc, snapshot);
        if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
            let mut painter = painter;
            let pinned_h = snapshot.pinned_rows_height_px.clamp(0.0, bottom - top);
            let scroll_top = top + pinned_h;
            if pinned_h <= 0.0 {
                let _pane =
                    self.draw
                        .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
                self.dopesheet(
                    ui,
                    doc,
                    snapshot,
                    viewport,
                    payload_label,
                    &mut painter,
                    None,
                );
            } else {
                if scroll_top < bottom {
                    let _pane = self.draw.push_clip_rect(
                        self.point([0.0, scroll_top]),
                        self.point([w, bottom]),
                        true,
                    );
                    self.dopesheet(
                        ui,
                        doc,
                        snapshot,
                        viewport,
                        payload_label,
                        &mut painter,
                        Some(false),
                    );
                }
                {
                    let _pinned = self.draw.push_clip_rect(
                        self.point([0.0, top]),
                        self.point([w, scroll_top]),
                        true,
                    );
                    self.dopesheet(
                        ui,
                        doc,
                        snapshot,
                        viewport,
                        payload_label,
                        &mut painter,
                        Some(true),
                    );
                }
                let _pane =
                    self.draw
                        .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
                if scroll_top + 2.0 <= bottom {
                    self.fill(
                        [0.0, scroll_top],
                        [w, scroll_top + 2.0],
                        alpha(self.theme.canvas, 0.30),
                        0.0,
                    );
                }
                self.line([0.0, scroll_top], [w, scroll_top], self.theme.border, 1.5);
            }
        }
        if let Some((top, bottom)) = panes.graph.filter(|(top, bottom)| top < bottom) {
            let _pane =
                self.draw
                    .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
            let axis = snapshot.value_axis(viewport).ok();
            if let Some(axis) = axis {
                self.axis_grid(w, axis);
            }
            if let Some(guide) = snapshot.value_snap_guide_px
                && guide.y_px.is_finite()
                && (top..=bottom).contains(&guide.y_px)
            {
                self.line(
                    [0.0, guide.y_px],
                    [w, guide.y_px],
                    self.theme.value_snap,
                    1.2,
                );
            }
            self.curves(snapshot);
            self.quat_discontinuities(ui, snapshot, w, top, bottom);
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
        let effective_top = viewport.effective_ruler_height_px().min(h);
        let secondary_h = (effective_top - top).max(0.0);
        let loop_h = viewport.layout.loop_bar_height_px().min(top);
        self.fill([0.0, 0.0], [w, top], self.theme.header, 0.0);
        if secondary_h > 0.0 {
            self.fill([0.0, top], [w, effective_top], self.theme.group_row, 0.0);
            self.line([0.0, top], [w, top], alpha(self.theme.border, 0.55), 1.0);
        }
        self.line(
            [0.0, effective_top],
            [w, effective_top],
            self.theme.border,
            1.0,
        );
        if loop_h > 0.0 {
            self.line(
                [0.0, loop_h],
                [w, loop_h],
                alpha(self.theme.border, 0.35),
                1.0,
            );
        }
        let text_height = ui.text_line_height();
        if snapshot.ruler_markers.is_empty() && top >= text_height * 2.0 + loop_h + 6.0 {
            let label = if viewport.pane_y_ranges().dopesheet.is_some() {
                "DOPE SHEET"
            } else {
                "GRAPH EDITOR"
            };
            self.text([10.0, loop_h + 2.0], self.theme.muted_text, label);
        }
        let hovered = snapshot.interaction.hovered;
        if let Some((x0, x1)) = snapshot.work_range_x_px {
            let ribbon_h = if loop_h > 0.0 {
                loop_h
            } else {
                3.0_f32.min(top)
            };
            if ribbon_h > 0.0 {
                let body_hovered = hovered == Some(HoverTarget::WorkRangeBody);
                let fill_color = if body_hovered {
                    alpha(self.theme.hover_accent, 0.28)
                } else {
                    self.theme.work_range
                };
                self.fill([x0, 0.0], [x1, ribbon_h], fill_color, 1.0);
                self.outline(
                    [x0, 0.0],
                    [x1, ribbon_h],
                    if body_hovered {
                        self.theme.hover_accent
                    } else {
                        alpha(self.theme.border, 0.85)
                    },
                    1.0,
                );
                let handle_w = 4.0_f32.min(((x1 - x0) * 0.25).max(1.5));
                for (is_end, hx0, hx1) in [
                    (false, x0, (x0 + handle_w).min(x1)),
                    (true, (x1 - handle_w).max(x0), x1),
                ] {
                    let edge_hovered = hovered == Some(HoverTarget::WorkRangeEdge { is_end });
                    let handle_color = if edge_hovered {
                        self.theme.hover_accent
                    } else {
                        alpha(self.theme.muted_text, 0.88)
                    };
                    self.fill([hx0, 0.0], [hx1, ribbon_h], handle_color, 0.5);
                    if edge_hovered {
                        let gx = if is_end { x1 } else { x0 };
                        if (0.0..=w).contains(&gx) {
                            self.line(
                                [gx, effective_top],
                                [gx, h],
                                alpha(self.theme.hover_accent, 0.65),
                                1.5,
                            );
                        }
                    }
                }
            }
        }
        if let Some((x0, x1)) = snapshot.loop_selection_x_px.or(snapshot.loop_range_x_px) {
            let ribbon_h = if loop_h > 0.0 {
                loop_h
            } else {
                3.0_f32.min(top)
            };
            let base = if snapshot.loop_enabled {
                self.theme.loop_active
            } else {
                self.theme.loop_inactive
            };
            let body_hovered = hovered == Some(HoverTarget::LoopRangeBody);
            let fill_alpha = if body_hovered {
                0.85
            } else if snapshot.loop_enabled {
                0.65
            } else {
                0.42
            };
            self.fill([x0, 0.0], [x1, ribbon_h], alpha(base, fill_alpha), 1.0);
            if body_hovered {
                self.outline([x0, 0.0], [x1, ribbon_h], self.theme.hover_accent, 1.0);
            }
            let handle_w = 3.5_f32.min(((x1 - x0) * 0.25).max(1.5));
            for (is_end, hx0, hx1) in [
                (false, x0, (x0 + handle_w).min(x1)),
                (true, (x1 - handle_w).max(x0), x1),
            ] {
                let edge_hovered = hovered == Some(HoverTarget::LoopRangeEdge { is_end });
                let handle_color = if edge_hovered {
                    self.theme.hover_accent
                } else {
                    base
                };
                self.fill([hx0, 0.0], [hx1, ribbon_h], handle_color, 0.5);
            }
        }
        self.ruler_section_ribbon(snapshot, w, loop_h, top, text_height);
        let mut grid_label = StackLabel::<64>::new();
        let mut last_end = 0.0;
        let mut major = snapshot
            .ruler_ticks
            .iter()
            .filter(|tick| tick.tier == TickTier::Big && tick.label_alpha > 0.2)
            .peekable();
        for tick in &snapshot.ruler_ticks {
            let x = tick.x_px;
            let (length, strength, grid_base) = match tick.tier {
                TickTier::Small => (4.0, 0.24, self.theme.grid_minor),
                TickTier::Medium => (7.0, 0.39, self.theme.grid),
                TickTier::Big => (11.0, 0.70, self.theme.grid),
            };
            self.line(
                [x, effective_top],
                [x, h],
                alpha(grid_base, strength * tick.line_strength),
                1.0,
            );
            self.line(
                [x, (top - length).max(loop_h)],
                [x, top],
                alpha(self.theme.muted_text, strength * tick.line_strength),
                1.0,
            );
            while major.peek().is_some_and(|next| next.x_px <= x) {
                major.next();
            }
            if tick.label_alpha <= 0.2 || top < text_height + loop_h + 2.0 {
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
                let label_y = (top - text_height - 5.0).max(loop_h + 1.0);
                self.text(
                    [label_x, label_y],
                    alpha(self.theme.text, tick.label_alpha),
                    &grid_label,
                );
                last_end = label_x + label_width + 10.0;
            }
        }
        if secondary_h > 0.0 && !snapshot.secondary_ruler_ticks.is_empty() {
            let _sec_clip = self.draw.push_clip_rect(
                self.point([0.0, top]),
                self.point([w, effective_top]),
                true,
            );
            let mut sec_last_end = 0.0;
            let mut sec_major = snapshot
                .secondary_ruler_ticks
                .iter()
                .filter(|tick| tick.tier == TickTier::Big && tick.label_alpha > 0.2)
                .peekable();
            for tick in &snapshot.secondary_ruler_ticks {
                let x = tick.x_px;
                let (length, strength) = match tick.tier {
                    TickTier::Small => (3.0, 0.24),
                    TickTier::Medium => (5.0, 0.39),
                    TickTier::Big => (7.0, 0.70),
                };
                self.line(
                    [x, (effective_top - length).max(top)],
                    [x, effective_top],
                    alpha(self.theme.muted_text, strength * tick.line_strength),
                    1.0,
                );
                while sec_major.peek().is_some_and(|next| next.x_px <= x) {
                    sec_major.next();
                }
                if tick.label_alpha <= 0.2 || secondary_h < text_height * 0.8 {
                    continue;
                }
                format_grid_label(doc.timebase(), tick.label, &mut grid_label);
                let label_x = x + 4.0;
                let label_width = ui.calc_text_size(grid_label.as_str())[0];
                let next_major = sec_major.peek().map_or(w, |next| next.x_px);
                if label_x >= sec_last_end
                    && label_x + label_width <= w
                    && (tick.tier == TickTier::Big || label_x + label_width + 5.0 < next_major)
                {
                    let label_y = (top + (secondary_h - text_height) * 0.5).max(top + 1.0);
                    self.text(
                        [label_x, label_y],
                        alpha(self.theme.muted_text, tick.label_alpha),
                        &grid_label,
                    );
                    sec_last_end = label_x + label_width + 8.0;
                }
            }
        }
    }

    fn ruler_section_ribbon(
        self,
        snapshot: &TimelineViewSnapshot,
        w: f32,
        loop_h: f32,
        ruler_bottom: f32,
        text_height: f32,
    ) {
        if snapshot.ruler_markers.is_empty() || ruler_bottom <= loop_h + 3.0 {
            return;
        }
        let max_lane = snapshot
            .ruler_markers
            .iter()
            .map(|m| m.lane)
            .max()
            .unwrap_or(0);
        let lane_count = f32::from(max_lane) + 1.0;
        let ribbon_top = loop_h + 1.0;
        // Reserve the bottom band for ruler tick labels so section pills never overlap tick text.
        let tick_label_top = (ruler_bottom - text_height - 5.0).max(ribbon_top + 4.0);
        let ribbon_bottom = tick_label_top.min(ruler_bottom - 1.0);
        let avail_h = (ribbon_bottom - ribbon_top).max(3.0);
        let lane_h = ((avail_h - (lane_count - 1.0)).max(3.0) / lane_count).clamp(3.0, 15.0);
        let hovered = snapshot.interaction.hovered;

        let _clip = self.draw.push_clip_rect(
            self.point([0.0, ribbon_top]),
            self.point([w, ribbon_bottom]),
            true,
        );
        for rm in &snapshot.ruler_markers {
            let y0 = ribbon_top + f32::from(rm.lane) * (lane_h + 1.0);
            let y1 = (y0 + lane_h).min(ribbon_bottom);
            if y1 <= y0 {
                continue;
            }
            let base = self.theme.marker_color(rm.color_token);
            let is_body_hovered = hovered
                == Some(HoverTarget::Marker {
                    track_id: rm.track_id,
                    marker_id: rm.marker_id,
                });
            let edge_hovered = match hovered {
                Some(HoverTarget::MarkerEdge {
                    track_id,
                    marker_id,
                    is_end,
                }) if track_id == rm.track_id && marker_id == rm.marker_id => Some(is_end),
                _ => None,
            };
            let accent = if is_body_hovered {
                self.theme.hover_accent
            } else {
                base
            };
            let x0 = rm.x0.clamp(0.0, w);
            let x1 = rm.x1.max(rm.x0 + 5.0).clamp(x0, w);
            if x1 <= x0 {
                continue;
            }
            self.fill([x0, y0], [x1, y1], alpha(accent, 0.34), 2.0);
            self.line([x0, y0], [x1, y0], alpha(accent, 0.92), 1.5);
            self.line([x0, y0], [x0, y1], accent, 1.5);
            if rm.x1 > rm.x0 {
                self.line([x1, y0], [x1, y1], alpha(accent, 0.80), 1.2);
            }
            if let Some(is_end) = edge_hovered {
                let gx = if is_end { x1 } else { x0 };
                self.line([gx, y0], [gx, y1], self.theme.hover_accent, 3.0);
            }
            if lane_h >= text_height * 0.85
                && x1 - x0 > 18.0
                && let Some(label) = snapshot.text_pool.slice(rm.label_range)
                && !label.is_empty()
            {
                let _label_clip = self.draw.push_clip_rect(
                    self.point([x0 + 3.0, y0]),
                    self.point([x1 - 2.0, y1]),
                    true,
                );
                let ty = y0 + (y1 - y0 - text_height) * 0.5;
                self.text([x0 + 4.0, ty], self.theme.text, label);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dopesheet(
        self,
        ui: &Ui,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        viewport: &Viewport2D,
        payload_label: Option<PayloadLabel>,
        painter: &mut Option<&mut dyn ClipContentPainter>,
        pinned_filter: Option<bool>,
    ) {
        let theme = self.theme;
        let row_accent_and_dim = |row_index: u32, track_id| {
            find_visible_row(snapshot, row_index, track_id).map_or_else(
                || theme.track_color_in_snapshot(snapshot, track_id, track_id.index()),
                |row| (theme.track_accent(row), row_dim(row)),
            )
        };

        // 1. ColorRgba gradient ramp strips (native 4-corner gradient quads, 0 B).
        self.color_ramp_strips_filtered(snapshot, pinned_filter);

        // 2. Discrete Bool/Enum/String latched state bands + sticky labels (0 B).
        self.discrete_bands_filtered(ui, snapshot, viewport.canvas_px.0, pinned_filter);

        // 3. Density spans & Constant hold spans.
        for span in &snapshot.density_spans {
            if !matches_row_pin(snapshot, span.row_index, span.track_id, pinned_filter) {
                continue;
            }
            let (accent, dim) = row_accent_and_dim(span.row_index, span.track_id);
            self.fill(
                [span.min_x_px, span.row_y_px - 5.0],
                [span.max_x_px, span.row_y_px + 5.0],
                alpha(accent, (0.25 + 0.60 * span.normalized_density.sqrt()) * dim),
                0.0,
            );
        }
        for hold in &snapshot.hold_spans {
            if hold.x1 <= hold.x0
                || !matches_row_pin(snapshot, hold.row_index, hold.track_id, pinned_filter)
            {
                continue;
            }
            let (_, dim) = row_accent_and_dim(hold.row_index, hold.track_id);
            let color = alpha(theme.hold_span, dim);
            let y = hold.row_y_px;
            self.fill(
                [hold.x0, y - 1.5],
                [hold.x1, y + 1.5],
                alpha(color, 0.36),
                0.0,
            );
            self.line(
                [hold.x0, y - 1.5],
                [hold.x1, y - 1.5],
                alpha(color, 0.85),
                1.0,
            );
            if hold.x1 - hold.x0 > 3.0 {
                self.line(
                    [hold.x1, y - 3.5],
                    [hold.x1, y + 3.5],
                    alpha(color, 0.72),
                    1.0,
                );
            }
        }

        // 4. Group summary diamonds.
        let interaction = &snapshot.interaction;
        for (index, key) in snapshot.summary_keys.iter().enumerate() {
            if !matches_row_pin(snapshot, key.row_index, key.group_track_id, pinned_filter) {
                continue;
            }
            let selection = interaction.summary_selection(index);
            let all_selected = selection.is_some_and(|s| s.all_selected);
            let any_selected = selection.is_some_and(|s| s.any_selected);
            let radius = if key.collapsed { 4.6 } else { 3.8 };
            let points = diamond([key.x_px, key.row_y_px], radius).map(|p| self.point(p));
            let [a, b, c, d] = points;
            if all_selected {
                self.draw.add_quad_filled(a, b, c, d, theme.selection);
                if key.collapsed {
                    self.draw
                        .add_quad(a, b, c, d, theme.text, 1.0, DrawFlags::NONE);
                }
            } else {
                if key.collapsed {
                    self.draw
                        .add_quad_filled(a, b, c, d, alpha(theme.muted_text, 0.45));
                }
                if any_selected {
                    self.draw
                        .add_triangle(a, c, d, theme.selection)
                        .filled(true)
                        .build();
                }
                let outline_color = if any_selected {
                    theme.selection
                } else if key.collapsed {
                    theme.text
                } else {
                    theme.muted_text
                };
                self.draw.add_quad(
                    a,
                    b,
                    c,
                    d,
                    outline_color,
                    if key.collapsed { 1.25 } else { 1.0 },
                    DrawFlags::NONE,
                );
            }
        }

        // 5. DopeSheet keyframes with v0.8 KeyframeType glyphs & semantic tints.
        let hovered_key = interaction.hovered.and_then(HoverTarget::key);
        for (index, key) in snapshot.dopesheet_keys.iter().enumerate() {
            if !matches_row_pin(snapshot, key.row_index, key.track_id, pinned_filter) {
                continue;
            }
            let (accent, dim) = row_accent_and_dim(key.row_index, key.track_id);
            let key_type = key.key_type();
            let base = theme.keyframe_type_color(key_type).unwrap_or(accent);
            let color = if hovered_key == Some((key.track_id, key.key_id)) {
                theme.hover_accent
            } else if interaction.is_dopesheet_key_selected(index) {
                theme.selection
            } else {
                alpha(base, dim)
            };
            self.key_glyph(
                [key.x_px, key.row_y_px],
                key.interpolation,
                key_type,
                color,
                4.4,
            );
            if key.has_dual_value() {
                self.line(
                    [key.x_px, key.row_y_px - 2.0],
                    [key.x_px, key.row_y_px + 2.0],
                    theme.canvas,
                    1.0,
                );
            }
        }

        // 6. NLE Clips, clip fades, crossfades, and on-clip TimeWarp overlays.
        let mut fallback = StackLabel::<64>::new();
        for (index, clip) in snapshot.clips.iter().enumerate() {
            if !matches_row_pin(snapshot, clip.row_index, clip.track_id, pinned_filter) {
                continue;
            }
            let min = [clip.x0, clip.row_y + 3.0];
            let max = [clip.x1, clip.row_y + clip.height - 3.0];
            if max[1] <= min[1] {
                continue;
            }
            let (_, dim) = row_accent_and_dim(clip.row_index, clip.track_id);
            let edge = if interaction.hovered
                == Some(HoverTarget::ClipBody {
                    track_id: clip.track_id,
                    clip_id: clip.clip_id,
                }) {
                theme.hover_accent
            } else if interaction.is_clip_selected(index) {
                theme.selection
            } else {
                alpha(theme.clip, 0.82 * dim)
            };
            self.fill(min, max, alpha(theme.clip, 0.29 * dim), 4.0);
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
            if let Some(fade) = clip.fade_in {
                self.clip_fade(
                    clip,
                    min,
                    max,
                    fade,
                    FadeSide::Incoming,
                    dim,
                    interaction.hovered,
                );
            }
            if let Some(fade) = clip.fade_out {
                self.clip_fade(
                    clip,
                    min,
                    max,
                    fade,
                    FadeSide::Outgoing,
                    dim,
                    interaction.hovered,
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
                    alpha(theme.clip, 0.30 * dim),
                    1.0,
                );
                self.line(
                    [source_x(a), y],
                    [source_x(b), y],
                    alpha(theme.clip, 0.76 * dim),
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
                    self.text([text_left, y], alpha(theme.text, dim), label);
                }
            }
        }
        for fade in &snapshot.crossfades {
            if !matches_track_pin(snapshot, fade.track_id, pinned_filter) {
                continue;
            }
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

        // On-clip TimeWarp speed-ramp polyline & draggable knots (0 B).
        self.clip_warp_overlays_filtered(snapshot, pinned_filter);

        // 7. Range / Point Markers (palette color_token + MarkerEdge trim grip).
        for (index, row) in snapshot.visible_rows.iter().enumerate() {
            if pinned_filter.is_some_and(|want| row.row_pinned != want) {
                continue;
            }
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
            let dim = row_dim(row);
            let center = row.row_y_px + row.height_px * 0.5;
            let half = (row.height_px * 0.5 - 1.0).max(0.0);
            let (top, bottom) = (center - half, center + half);
            let _row_clip = self.draw.push_clip_rect(
                self.point([0.0, row.row_y_px]),
                self.point([viewport.canvas_px.0, row.row_y_px + row.height_px]),
                true,
            );
            for (index, marker) in range.zip(markers) {
                let base_color = theme.marker_color(marker.color_token);
                let hovered_edge = match interaction.hovered {
                    Some(HoverTarget::MarkerEdge {
                        track_id,
                        marker_id,
                        is_end,
                    }) if track_id == marker.track_id && marker_id == marker.marker_id => {
                        Some(is_end)
                    }
                    _ => None,
                };
                let color = if interaction.hovered
                    == Some(HoverTarget::Marker {
                        track_id: marker.track_id,
                        marker_id: marker.marker_id,
                    }) {
                    theme.hover_accent
                } else if interaction.is_marker_selected(index) {
                    theme.selection
                } else {
                    alpha(base_color, dim)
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
                if let Some(is_end) = hovered_edge {
                    let gx = if is_end { marker.x1 } else { marker.x0 };
                    self.line([gx, top], [gx, bottom], theme.snap, 3.0);
                }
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
                        alpha(theme.text, dim),
                        label,
                    );
                }
            }
        }
    }

    fn color_ramp_strips_filtered(
        self,
        snapshot: &TimelineViewSnapshot,
        pinned_filter: Option<bool>,
    ) {
        if snapshot.color_ramp_strips.is_empty() {
            return;
        }
        for strip in &snapshot.color_ramp_strips {
            if !matches_row_index_pin(snapshot, strip.row_index, pinned_filter) {
                continue;
            }
            let span_w = strip.x1 - strip.x0;
            let top = strip.row_y_px + 4.0;
            let bottom = strip.row_y_px + strip.height_px - 4.0;
            if span_w <= 0.5 || bottom <= top {
                continue;
            }
            let start = strip.stop_start as usize;
            let end = start.saturating_add(strip.stop_len as usize);
            let Some(stops) = snapshot.color_ramp_stops.get(start..end) else {
                continue;
            };
            if stops.is_empty() {
                continue;
            }
            if stops.len() == 1 {
                let c = rgba_u8_to_imcolor(stops[0].rgba);
                self.draw.add_rect_filled_multicolor(
                    self.point([strip.x0, top]),
                    self.point([strip.x1, bottom]),
                    c,
                    c,
                    c,
                    c,
                );
            } else {
                for pair in stops.windows(2) {
                    let a = pair[0];
                    let b = pair[1];
                    let sx0 = strip.x0 + span_w * a.u_frac.clamp(0.0, 1.0);
                    let sx1 = strip.x0 + span_w * b.u_frac.clamp(0.0, 1.0);
                    if sx1 <= sx0 {
                        continue;
                    }
                    let ca = rgba_u8_to_imcolor(a.rgba);
                    let cb = rgba_u8_to_imcolor(b.rgba);
                    self.draw.add_rect_filled_multicolor(
                        self.point([sx0, top]),
                        self.point([sx1, bottom]),
                        ca,
                        cb,
                        cb,
                        ca,
                    );
                }
            }
            for stop in stops {
                if stop.hdr {
                    let hx = strip.x0 + span_w * stop.u_frac.clamp(0.0, 1.0);
                    self.line(
                        [hx, top - 2.0],
                        [hx, top + 4.0],
                        self.theme.hover_accent,
                        2.0,
                    );
                }
            }
            self.outline(
                [strip.x0, top],
                [strip.x1, bottom],
                alpha(self.theme.border, 0.75),
                2.0,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn discrete_bands(self, ui: &Ui, snapshot: &TimelineViewSnapshot, canvas_w: f32) {
        self.discrete_bands_filtered(ui, snapshot, canvas_w, None);
    }

    fn discrete_bands_filtered(
        self,
        ui: &Ui,
        snapshot: &TimelineViewSnapshot,
        canvas_w: f32,
        pinned_filter: Option<bool>,
    ) {
        if snapshot.discrete_spans.is_empty() {
            return;
        }
        let theme = self.theme;
        let text_h = ui.text_line_height();
        let mut fallback = StackLabel::<32>::new();
        for span in &snapshot.discrete_spans {
            if span.x1 <= span.x0
                || !matches_row_pin(snapshot, span.row_index, span.track_id, pinned_filter)
            {
                continue;
            }
            let dim =
                find_visible_row(snapshot, span.row_index, span.track_id).map_or(1.0, row_dim);
            let top = span.row_y_px + 3.0;
            let bottom = span.row_y_px + span.height_px - 3.0;
            if bottom <= top {
                continue;
            }
            let x0 = span.x0.max(-2.0);
            let x1 = span.x1.min(canvas_w + 2.0);
            if x1 <= x0 {
                continue;
            }
            let base = theme.discrete_color(span.color_token);
            self.fill([x0, top], [x1, bottom], alpha(base, 0.26 * dim), 3.0);
            self.fill(
                [x0, top],
                [(x0 + 3.0).min(x1), bottom],
                alpha(base, 0.88 * dim),
                1.0,
            );
            self.outline([x0, top], [x1, bottom], alpha(base, 0.72 * dim), 3.0);

            let clip_left = span.x0.max(0.0) + 4.0;
            let clip_right = span.x1.min(canvas_w) - 3.0;
            if clip_right - clip_left > 10.0 && bottom - top >= text_h * 0.8 {
                let label = if let Some(range) = span.label_range
                    && let Some(text) = snapshot.text_pool.slice(range)
                    && !text.is_empty()
                {
                    text
                } else {
                    fallback.clear();
                    let _ = write!(fallback, "#{}", span.payload.0);
                    fallback.as_str()
                };
                let _label_clip = self.draw.push_clip_rect(
                    self.point([clip_left, top]),
                    self.point([clip_right, bottom]),
                    true,
                );
                let ty = top.midpoint(bottom) - text_h * 0.5;
                self.text([clip_left + 2.0, ty], alpha(theme.text, dim), label);
            }
        }
    }

    fn clip_warp_overlays_filtered(
        self,
        snapshot: &TimelineViewSnapshot,
        pinned_filter: Option<bool>,
    ) {
        let pts = &snapshot.clip_warp_points;
        if pts.is_empty() {
            return;
        }
        let theme = self.theme;
        let hovered_warp = snapshot
            .interaction
            .hovered
            .and_then(HoverTarget::clip_warp_key);
        let mut i = 0;
        while i < pts.len() {
            let clip_id = pts[i].clip_id;
            let track_id = pts[i].track_id;
            let mut end = i + 1;
            while end < pts.len() && pts[end].clip_id == clip_id {
                end += 1;
            }
            if !matches_track_pin(snapshot, track_id, pinned_filter) {
                i = end;
                continue;
            }
            let (top, bottom) =
                if let Some(c) = snapshot.clips.iter().find(|c| c.clip_id == clip_id) {
                    (c.row_y + 6.0, c.row_y + c.height - 6.0)
                } else if let Some(r) = snapshot
                    .visible_rows
                    .iter()
                    .find(|r| r.track_id == track_id)
                {
                    (r.row_y_px + 6.0, r.row_y_px + r.height_px - 6.0)
                } else {
                    i = end;
                    continue;
                };
            if bottom > top {
                let run = &pts[i..end];
                let map_pt = |pt: &dopesheet::view::VisibleClipWarpPoint| {
                    [
                        pt.x_px,
                        (top - bottom).mul_add(pt.y_norm.clamp(0.0, 1.0), bottom),
                    ]
                };
                if run.len() >= 2 {
                    self.stroke(run.iter().map(map_pt), theme.retime, 1.6);
                }
                for pt in run {
                    let pos = map_pt(pt);
                    let is_hovered = hovered_warp
                        == Some((pt.track_id, pt.clip_id, pt.warp_track_id, pt.key_id));
                    let radius = if is_hovered { 4.4 } else { 3.2 };
                    let fill = if is_hovered {
                        theme.hover_accent
                    } else {
                        theme.retime
                    };
                    let center = self.point(pos);
                    self.draw
                        .add_circle(center, radius, fill)
                        .filled(true)
                        .build();
                    self.draw.add_circle(center, radius, theme.canvas).build();
                }
            }
            i = end;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn clip_fade(
        self,
        clip: &VisibleClip,
        min: [f32; 2],
        max: [f32; 2],
        fade: VisibleClipFade,
        side: FadeSide,
        dim: f32,
        hovered: Option<HoverTarget>,
    ) {
        let is_hovered = hovered
            == Some(HoverTarget::ClipFadeHandle {
                track_id: clip.track_id,
                clip_id: clip.clip_id,
                side,
            });
        let stroke_color = if is_hovered {
            self.theme.hover_accent
        } else {
            alpha(self.theme.clip_fade, dim)
        };
        if fade.x1 > fade.x0 {
            let corner = match side {
                FadeSide::Incoming => [
                    self.point([fade.x0, min[1]]),
                    self.point([fade.x1, min[1]]),
                    self.point([fade.x0, max[1]]),
                ],
                FadeSide::Outgoing => [
                    self.point([fade.x0, min[1]]),
                    self.point([fade.x1, min[1]]),
                    self.point([fade.x1, max[1]]),
                ],
            };
            self.draw
                .add_triangle(
                    corner[0],
                    corner[1],
                    corner[2],
                    alpha(self.theme.canvas, 0.36),
                )
                .filled(true)
                .build();
            let top = min[1];
            let bottom = max[1];
            self.stroke(
                (0..=12).map(|step| {
                    let u = f64::from(step) / 12.0;
                    let progress = match side {
                        FadeSide::Incoming => u,
                        FadeSide::Outgoing => 1.0 - u,
                    };
                    let w = fade.envelope.curve.evaluate(progress) as f32;
                    [
                        (fade.x1 - fade.x0).mul_add(u as f32, fade.x0),
                        (top - bottom).mul_add(w, bottom),
                    ]
                }),
                stroke_color,
                if is_hovered { 1.8 } else { 1.25 },
            );
        }
        if fade.handle_visible {
            let handle_y = if max[1] - min[1] > 4.0 {
                (clip.row_y + (clip.height * 0.18).min(5.0)).clamp(min[1] + 2.0, max[1] - 2.0)
            } else {
                min[1].midpoint(max[1])
            };
            let center = self.point([fade.handle_x, handle_y]);
            let radius = if is_hovered { 4.2 } else { 3.2 };
            let fill = if is_hovered {
                self.theme.hover_accent
            } else {
                self.theme.canvas
            };
            self.draw
                .add_circle(center, radius, fill)
                .filled(true)
                .build();
            self.draw.add_circle(center, radius, stroke_color).build();
        }
    }

    /// Renders Ghost reference curves, M4 envelopes/strips, and all live curve segments
    /// (including extrapolated dashed strokes and cycle-seam ticks) with strictly `0 B` heap alloc.
    pub(crate) fn curves(self, snapshot: &TimelineViewSnapshot) {
        // 1. Session Ghost Reference Curves behind live curves (0 B).
        if !snapshot.ghost_curve_segments.is_empty() {
            let ghost_color = self.theme.ghost_curve;
            for segment in &snapshot.ghost_curve_segments {
                let extrap = segment.origin().contains(SegmentOriginFlags::EXTRAPOLATED);
                let col = if extrap {
                    alpha(ghost_color, 0.55)
                } else {
                    ghost_color
                };
                self.draw_curve_segment(
                    *segment,
                    &snapshot.ghost_polyline_points,
                    col,
                    1.35,
                    extrap,
                );
            }
        }

        // 2. Dense M4 envelopes (Envelope / Both).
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
                let (accent, row_d) = self.theme.track_color_in_snapshot(
                    snapshot,
                    ranges.track_id,
                    ranges.track_id.index(),
                );
                let series_col = self.theme.graph_series_color(ranges.series_kind, accent);
                let dim = curve_flag_dim(snapshot.curve_flags(index), row_d);
                let color = ImColor32::from(alpha(series_col, opacity * dim));
                for span in snapshot.m4_spans_for(index) {
                    let pad = (1.0 - (span.max_y - span.min_y)).max(0.0) * 0.5;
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

        // 3. Dense M4 chronological polyline strips.
        for index in 0..snapshot.curve_count() {
            let Some(ranges) = snapshot.curve_ranges(index) else {
                continue;
            };
            let strips = snapshot.m4_strips_for(index);
            if strips.is_empty() {
                continue;
            }
            let (accent, row_d) = self.theme.track_color_in_snapshot(
                snapshot,
                ranges.track_id,
                ranges.track_id.index(),
            );
            let series_col = self.theme.graph_series_color(ranges.series_kind, accent);
            let dim = curve_flag_dim(snapshot.curve_flags(index), row_d);
            for strip in strips {
                if let Some(points) = snapshot
                    .m4_points
                    .get(strip.point_start..strip.point_start.saturating_add(strip.point_len))
                {
                    self.stroke(points.iter().copied(), alpha(series_col, 0.81 * dim), 1.15);
                }
            }
        }

        // 4. Live curve segments (Scalar, Quat XYZW, Quat AngularVelocity, Extrapolation dashed).
        for curve_index in 0..snapshot.curve_count() {
            let Some(ranges) = snapshot.curve_ranges(curve_index) else {
                continue;
            };
            let flags = snapshot.curve_flags(curve_index);
            let (track_accent, row_d) = self.theme.track_color_in_snapshot(
                snapshot,
                ranges.track_id,
                ranges.track_id.index(),
            );
            let series_color = self
                .theme
                .graph_series_color(ranges.series_kind, track_accent);
            let dim = curve_flag_dim(flags, row_d);
            let seg_range = ranges.curve_segments.clone();
            let Some(segments) = snapshot.curve_segments.get(seg_range.clone()) else {
                continue;
            };
            for (index, segment) in seg_range.zip(segments) {
                let selected = snapshot.interaction.is_curve_segment_selected(index);
                let is_extrap = segment.origin().contains(SegmentOriginFlags::EXTRAPOLATED);
                let base_alpha = if selected { 1.0 } else { dim };
                let color = alpha(
                    series_color,
                    if is_extrap {
                        base_alpha * 0.48
                    } else {
                        base_alpha
                    },
                );
                let width = if selected {
                    2.6
                } else if flags.contains(CurveVisualFlags::PINNED) {
                    2.2
                } else if ranges.series_kind == GraphSeriesKind::QuatAngularVelocity {
                    2.0
                } else {
                    1.8
                };
                self.draw_curve_segment(
                    *segment,
                    &snapshot.polyline_points,
                    color,
                    width,
                    is_extrap,
                );
                // Cycle seam ticks on pre/post-infinity cycle boundaries.
                let ep = segment.endpoints();
                if ep.start.contains(SegmentEndpointFlags::CYCLE_SEAM)
                    && let Some(pt) = segment_start_point(*segment, &snapshot.polyline_points)
                {
                    self.line(
                        [pt[0], pt[1] - 4.5],
                        [pt[0], pt[1] + 4.5],
                        alpha(series_color, 0.72),
                        1.4,
                    );
                }
                if ep.end.contains(SegmentEndpointFlags::CYCLE_SEAM)
                    && let Some(pt) = segment_end_point(*segment, &snapshot.polyline_points)
                {
                    self.line(
                        [pt[0], pt[1] - 4.5],
                        [pt[0], pt[1] + 4.5],
                        alpha(series_color, 0.72),
                        1.4,
                    );
                }
            }
        }
    }

    fn draw_curve_segment(
        self,
        segment: VisibleCurveSegment,
        polyline_points: &[[f32; 2]],
        color: Color,
        width: f32,
        dashed: bool,
    ) {
        const DASH: f32 = 6.0;
        const GAP: f32 = 4.0;
        match segment {
            VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => {
                if dashed {
                    self.dashed_cubic_bezier(p0, p1, p2, p3, color, width, DASH, GAP);
                } else {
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
            }
            VisibleCurveSegment::Line { p0, p1, .. } => {
                if dashed {
                    self.dashed_line(p0, p1, color, width, DASH, GAP);
                } else {
                    self.line(p0, p1, color, width);
                }
            }
            VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                if dashed {
                    self.dashed_polyline([p0, p1, p2], color, width, DASH, GAP);
                } else {
                    self.stroke([p0, p1, p2], color, width);
                }
            }
            VisibleCurveSegment::Polyline {
                point_start,
                point_len,
                ..
            } => {
                if let Some(points) =
                    polyline_points.get(point_start..point_start.saturating_add(point_len))
                {
                    if dashed {
                        self.dashed_polyline(points.iter().copied(), color, width, DASH, GAP);
                    } else {
                        self.stroke(points.iter().copied(), color, width);
                    }
                }
            }
        }
    }

    fn quat_discontinuities(
        self,
        ui: &Ui,
        snapshot: &TimelineViewSnapshot,
        w: f32,
        top: f32,
        bottom: f32,
    ) {
        if snapshot.quat_discontinuities.is_empty() {
            return;
        }
        let [bw, bh] = ui.calc_text_size("±q");
        for seam in &snapshot.quat_discontinuities {
            if !seam.x_px.is_finite() || seam.x_px < -16.0 || seam.x_px > w + 16.0 {
                continue;
            }
            let color = match seam.kind {
                QuatDiscontinuityKind::DoubleCoverHermiteFlip => self.theme.quat_seam_warn,
                QuatDiscontinuityKind::DoubleCoverAutoAligned => self.theme.quat_seam_info,
            };
            self.dashed_line(
                [seam.x_px, top],
                [seam.x_px, bottom],
                alpha(color, 0.72),
                1.2,
                4.0,
                4.0,
            );
            let pill_w = bw + 8.0;
            let pill_h = bh + 4.0;
            let px = (seam.x_px - pill_w * 0.5).clamp(2.0, (w - pill_w - 2.0).max(2.0));
            let py = (top + 28.0).min((bottom - pill_h - 2.0).max(top + 2.0));
            self.fill(
                [px, py],
                [px + pill_w, py + pill_h],
                alpha(self.theme.header, 0.92),
                3.0,
            );
            self.outline([px, py], [px + pill_w, py + pill_h], color, 3.0);
            self.text([px + 4.0, py + 2.0], color, "±q");
        }
    }

    fn graph_controls(self, snapshot: &TimelineViewSnapshot) {
        let interaction = &snapshot.interaction;
        for handle in &interaction.tangent_handles {
            let mode_color = self.theme.tangent_color(handle.tangent_mode);
            let hovered = handle.hovered();
            let stem_color = if hovered {
                self.theme.hover_accent
            } else {
                alpha(mode_color, 0.78)
            };
            let stem_width = if hovered { 1.6 } else { 1.1 };
            self.line(handle.knot_px, handle.handle_px, stem_color, stem_width);
            let radius = if hovered { 4.6 } else { 4.0 };
            let ring_color = if hovered { self.theme.text } else { mode_color };
            if handle.weighted() {
                // Weighted tangent handle: filled circle cap.
                let fill_color = if hovered {
                    self.theme.hover_accent
                } else if handle.selected() {
                    self.theme.selection
                } else {
                    mode_color
                };
                self.draw
                    .add_circle(self.point(handle.handle_px), radius, fill_color)
                    .filled(true)
                    .build();
                self.draw
                    .add_circle(self.point(handle.handle_px), radius, ring_color)
                    .build();
            } else {
                // Non-weighted tangent handle: hollow square cap.
                let fill_color = if hovered {
                    self.theme.hover_accent
                } else if handle.selected() {
                    self.theme.selection
                } else {
                    self.theme.canvas
                };
                let half = radius * 0.88;
                let [hx, hy] = handle.handle_px;
                self.fill(
                    [hx - half, hy - half],
                    [hx + half, hy + half],
                    fill_color,
                    0.5,
                );
                self.outline(
                    [hx - half, hy - half],
                    [hx + half, hy + half],
                    ring_color,
                    0.5,
                );
            }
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
            let lod_alpha = if selected || is_hovered {
                1.0
            } else {
                f32::from(
                    snapshot
                        .curve_key_lod_alpha_for_track(key.track_id)
                        .unwrap_or(255),
                ) / 255.0
            };
            if lod_alpha <= 0.01 {
                continue;
            }
            let (accent, dim) =
                self.theme
                    .track_color_in_snapshot(snapshot, key.track_id, key.track_id.index());
            let base = self
                .theme
                .keyframe_type_color(key.key_type)
                .unwrap_or(accent);
            let color = if is_hovered {
                self.theme.hover_accent
            } else if selected {
                self.theme.selection
            } else {
                alpha(base, dim * lod_alpha)
            };
            let outline = if selected && is_hovered {
                self.theme.selection
            } else {
                alpha(self.theme.canvas, lod_alpha)
            };
            self.key_glyph(
                key.position_px,
                key.interpolation,
                key.key_type,
                outline,
                5.0,
            );
            self.key_glyph(key.position_px, key.interpolation, key.key_type, color, 3.5);
        }
    }

    fn key_glyph(
        self,
        [x, y]: [f32; 2],
        interpolation: Interpolation,
        key_type: KeyframeType,
        color: Color,
        radius: f32,
    ) {
        match key_type {
            KeyframeType::Keyframe => match interpolation {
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
            },
            KeyframeType::Breakdown => {
                self.draw
                    .add_circle(self.point([x, y]), radius * 0.92, color)
                    .filled(true)
                    .build();
            }
            KeyframeType::Extreme => {
                let outer = diamond([x, y], radius * 1.15).map(|p| self.point(p));
                let inner = diamond([x, y], radius * 0.52).map(|p| self.point(p));
                self.draw
                    .add_quad_filled(outer[0], outer[1], outer[2], outer[3], color);
                self.draw.add_quad_filled(
                    inner[0],
                    inner[1],
                    inner[2],
                    inner[3],
                    self.theme.canvas,
                );
                self.draw.add_quad(
                    outer[0],
                    outer[1],
                    outer[2],
                    outer[3],
                    color,
                    1.4,
                    DrawFlags::NONE,
                );
            }
            KeyframeType::Jitter => {
                // 4-point star built from 4 zero-alloc filled triangles around the center.
                let c = self.point([x, y]);
                let outer_r = radius * 1.25;
                let inner_r = radius * 0.42;
                let tips = [
                    self.point([x, y - outer_r]),
                    self.point([x + outer_r, y]),
                    self.point([x, y + outer_r]),
                    self.point([x - outer_r, y]),
                ];
                let valleys = [
                    self.point([x + inner_r, y - inner_r]),
                    self.point([x + inner_r, y + inner_r]),
                    self.point([x - inner_r, y + inner_r]),
                    self.point([x - inner_r, y - inner_r]),
                ];
                for i in 0..4 {
                    let prev_v = valleys[(i + 3) % 4];
                    let next_v = valleys[i];
                    self.draw
                        .add_triangle(c, prev_v, tips[i], color)
                        .filled(true)
                        .build();
                    self.draw
                        .add_triangle(c, tips[i], next_v, color)
                        .filled(true)
                        .build();
                }
            }
            KeyframeType::MovingHold => {
                let half = radius * 0.92;
                self.fill([x - half, y - half], [x + half, y + half], color, 1.2);
            }
        }
    }

    /// Zero-allocation polyline stroke using Dear `ImGui`'s internal path buffer.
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

    /// Zero-allocation dashed line segment.
    fn dashed_line(self, a: [f32; 2], b: [f32; 2], color: Color, width: f32, dash: f32, gap: f32) {
        let mut phase = 0.0_f32;
        self.dashed_segment(a, b, color, width, dash, gap, &mut phase);
    }

    /// Zero-allocation dashed polyline streaming directly through a running dash phase.
    fn dashed_polyline(
        self,
        points: impl IntoIterator<Item = [f32; 2]>,
        color: Color,
        width: f32,
        dash: f32,
        gap: f32,
    ) {
        let mut iter = points.into_iter();
        let Some(mut prev) = iter.next() else {
            return;
        };
        let mut phase = 0.0_f32;
        for next in iter {
            self.dashed_segment(prev, next, color, width, dash, gap, &mut phase);
            prev = next;
        }
    }

    /// Zero-allocation dashed cubic Bézier curve evaluated on the stack.
    #[allow(clippy::too_many_arguments)]
    fn dashed_cubic_bezier(
        self,
        p0: [f32; 2],
        p1: [f32; 2],
        p2: [f32; 2],
        p3: [f32; 2],
        color: Color,
        width: f32,
        dash: f32,
        gap: f32,
    ) {
        let chord = ((p3[0] - p0[0]).hypot(p3[1] - p0[1]))
            .max((p1[0] - p0[0]).hypot(p1[1] - p0[1]) + (p3[0] - p2[0]).hypot(p3[1] - p2[1]));
        let steps = ((chord / 10.0).ceil() as usize).clamp(8, 32);
        let mut prev = p0;
        let mut phase = 0.0_f32;
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            let u = 1.0 - t;
            let u2 = u * u;
            let t2 = t * t;
            let b0 = u2 * u;
            let b1 = 3.0 * u2 * t;
            let b2 = 3.0 * u * t2;
            let b3 = t2 * t;
            let cur = [
                b0 * p0[0] + b1 * p1[0] + b2 * p2[0] + b3 * p3[0],
                b0 * p0[1] + b1 * p1[1] + b2 * p2[1] + b3 * p3[1],
            ];
            self.dashed_segment(prev, cur, color, width, dash, gap, &mut phase);
            prev = cur;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dashed_segment(
        self,
        a: [f32; 2],
        b: [f32; 2],
        color: Color,
        width: f32,
        dash: f32,
        gap: f32,
        phase: &mut f32,
    ) {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-4 {
            return;
        }
        let period = (dash + gap).max(1.0);
        let ux = dx / len;
        let uy = dy / len;
        let mut dist = 0.0_f32;
        while dist < len {
            let p = *phase % period;
            if p < dash {
                let take = (dash - p).min(len - dist);
                let p0 = [a[0] + ux * dist, a[1] + uy * dist];
                let p1 = [a[0] + ux * (dist + take), a[1] + uy * (dist + take)];
                self.line(p0, p1, color, width);
                dist += take;
                *phase = (*phase + take) % period;
            } else {
                let skip = (period - p).min(len - dist);
                dist += skip;
                *phase = (*phase + skip) % period;
            }
        }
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
        let panes = viewport.pane_y_ranges();
        let ruler = viewport.effective_ruler_height_px().min(h);
        let primary_ruler = viewport.layout.ruler_height_px.min(h);

        // SubSequence Context Curtains dimming outside parent active window.
        if let Some((cx0, cx1)) = snapshot.context_range_x_px {
            let left_end = cx0.clamp(0.0, w);
            let right_start = cx1.clamp(0.0, w);
            if left_end > 0.0 {
                self.fill([0.0, ruler], [left_end, h], theme.subseq_curtain, 0.0);
                self.line(
                    [left_end, ruler],
                    [left_end, h],
                    alpha(theme.border, 0.85),
                    1.2,
                );
            }
            if right_start < w {
                self.fill([right_start, ruler], [w, h], theme.subseq_curtain, 0.0);
                self.line(
                    [right_start, ruler],
                    [right_start, h],
                    alpha(theme.border, 0.85),
                    1.2,
                );
            }
        }

        // Slip/Slide/Trim Media Handle Rails.
        if let Some((mx0, mx1)) = snapshot.clip_media_bounds_px
            && let Some((top, bottom)) = panes.dopesheet.filter(|(t, b)| t < b)
        {
            let _pane =
                self.draw
                    .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
            for (x, dir) in [(mx0, 1.0_f32), (mx1, -1.0_f32)] {
                if x.is_finite() && (-8.0..=w + 8.0).contains(&x) {
                    self.dashed_line([x, top], [x, bottom], theme.clip_media_wall, 1.6, 5.0, 3.0);
                    self.line(
                        [x, top + 2.0],
                        [x + dir * 6.0, top + 2.0],
                        theme.clip_media_wall,
                        2.0,
                    );
                    self.line(
                        [x, bottom - 2.0],
                        [x + dir * 6.0, bottom - 2.0],
                        theme.clip_media_wall,
                        2.0,
                    );
                }
            }
        }

        if !snapshot.ghost_keys.is_empty() {
            if let Some((top, bottom)) = panes.dopesheet.filter(|(t, b)| t < b) {
                let pinned_h = snapshot
                    .pinned_rows_height_px
                    .clamp(0.0, (bottom - top).max(0.0));
                let scroll_top = top + pinned_h;
                let draw_dopesheet_ghosts =
                    |clip_top: f32, clip_bottom: f32, pinned_filter: Option<bool>| {
                        if clip_bottom <= clip_top {
                            return;
                        }
                        let _pane = self.draw.push_clip_rect(
                            self.point([0.0, clip_top]),
                            self.point([w, clip_bottom]),
                            true,
                        );
                        for ghost in &snapshot.ghost_keys {
                            if !matches_track_pin(snapshot, ghost.track_id, pinned_filter) {
                                continue;
                            }
                            if let Some(y) = ghost.sheet_y_px {
                                let [d_top, d_right, d_bottom, d_left] =
                                    diamond([ghost.x_px, y], 4.0).map(|p| self.point(p));
                                self.draw.add_quad_filled(
                                    d_top,
                                    d_right,
                                    d_bottom,
                                    d_left,
                                    alpha(theme.ghost_key, 0.35),
                                );
                                self.draw.add_quad(
                                    d_top,
                                    d_right,
                                    d_bottom,
                                    d_left,
                                    theme.ghost_key,
                                    1.2,
                                    DrawFlags::NONE,
                                );
                            }
                        }
                    };
                if pinned_h > 0.0 {
                    draw_dopesheet_ghosts(scroll_top, bottom, Some(false));
                    draw_dopesheet_ghosts(top, scroll_top, Some(true));
                } else {
                    draw_dopesheet_ghosts(top, bottom, None);
                }
            }
            if let Some((top, bottom)) = panes.graph.filter(|(t, b)| t < b) {
                let _pane =
                    self.draw
                        .push_clip_rect(self.point([0.0, top]), self.point([w, bottom]), true);
                for ghost in &snapshot.ghost_keys {
                    if let Some(y) = ghost.graph_y_px {
                        let [top, right, bottom, left] =
                            diamond([ghost.x_px, y], 4.0).map(|p| self.point(p));
                        self.draw.add_quad_filled(
                            top,
                            right,
                            bottom,
                            left,
                            alpha(theme.ghost_key, 0.35),
                        );
                        self.draw.add_quad(
                            top,
                            right,
                            bottom,
                            left,
                            theme.ghost_key,
                            1.2,
                            DrawFlags::NONE,
                        );
                    }
                }
            }
        }
        if !snapshot.ripple_ghosts_px.is_empty()
            && let Some((pane_top, pane_bottom)) = panes.dopesheet.filter(|(t, b)| t < b)
        {
            let pinned_h = snapshot
                .pinned_rows_height_px
                .clamp(0.0, (pane_bottom - pane_top).max(0.0));
            let scroll_top = pane_top + pinned_h;
            let draw_ripple_band =
                |clip_top: f32, clip_bottom: f32, pinned_filter: Option<bool>| {
                    if clip_bottom <= clip_top {
                        return;
                    }
                    let _pane = self.draw.push_clip_rect(
                        self.point([0.0, clip_top]),
                        self.point([w, clip_bottom]),
                        true,
                    );
                    for ghost in &snapshot.ripple_ghosts_px {
                        if !matches_track_pin(snapshot, ghost.track_id, pinned_filter) {
                            continue;
                        }
                        let top = ghost.row_y + 4.0;
                        let bottom = ghost.row_y + ghost.height - 4.0;
                        if top >= bottom {
                            continue;
                        }
                        let x0 = ghost.x0.max(0.0);
                        let end = ghost.x1.min(w);
                        if x0 >= end {
                            continue;
                        }
                        self.fill([x0, top], [end, bottom], alpha(theme.snap, 0.14), 3.0);
                        let mut x = x0;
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
                };
            if pinned_h > 0.0 {
                draw_ripple_band(scroll_top, pane_bottom, Some(false));
                draw_ripple_band(pane_top, scroll_top, Some(true));
            } else {
                draw_ripple_band(pane_top, pane_bottom, None);
            }
        }
        if let Some(cage) = snapshot.retime_cage_px {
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
            self.outline(a, b, theme.marquee_stroke, 1.0);
        }
        for guide in &snapshot.snap_guides_px {
            self.line([guide.x_px, 0.0], [guide.x_px, h], theme.snap, 1.0);
        }
        // Razor / Blade snapped cut preview line.
        if let Some(guide) = snapshot.interaction.razor_guide
            && guide.x_px.is_finite()
            && (0.0..=w).contains(&guide.x_px)
        {
            let col = if guide.allowed {
                theme.razor_line
            } else {
                theme.razor_blocked
            };
            let y0 = guide.y_top.clamp(0.0, h);
            let y1 = guide.y_bottom.clamp(y0, h);
            self.line([guide.x_px, y0], [guide.x_px, y1], col, 1.8);
            self.line([guide.x_px - 4.0, y0], [guide.x_px + 4.0, y0], col, 1.8);
            self.line([guide.x_px - 4.0, y1], [guide.x_px + 4.0, y1], col, 1.8);
        }
        if let Some(hover_time) = snapshot.interaction.hover_time
            && hover_time.x_px.is_finite()
            && (0.0..=w).contains(&hover_time.x_px)
        {
            self.line(
                [hover_time.x_px, 0.0],
                [hover_time.x_px, h],
                alpha(theme.hover_accent, 0.30),
                1.0,
            );
            if ruler > 0.0 {
                self.line(
                    [hover_time.x_px, (ruler - 5.0).max(0.0)],
                    [hover_time.x_px, ruler],
                    alpha(theme.hover_accent, 0.80),
                    1.5,
                );
            }
        }
        let x = snapshot.playhead_x_px;
        if (0.0..=w).contains(&x) {
            self.line([x, 0.0], [x, h], theme.playhead, 1.0);
            if viewport.layout.ruler_height_px >= 12.0 {
                let cap_top = viewport
                    .layout
                    .loop_bar_height_px()
                    .min(primary_ruler * 0.4);
                self.fill(
                    [x - 5.5, cap_top],
                    [x + 5.5, cap_top + 6.0],
                    theme.playhead,
                    2.0,
                );
                self.draw
                    .add_triangle(
                        self.point([x - 5.5, cap_top + 5.0]),
                        self.point([x + 5.5, cap_top + 5.0]),
                        self.point([x, cap_top + 11.0]),
                        theme.playhead,
                    )
                    .filled(true)
                    .build();
            }
        } else if viewport.layout.ruler_height_px >= 12.0 {
            let cy = viewport
                .layout
                .loop_bar_height_px()
                .min(primary_ruler * 0.4)
                + 5.5;
            let tri = match snapshot.playhead_offscreen(w) {
                std::cmp::Ordering::Less => Some(([3.0, cy], [9.0, cy - 4.0], [9.0, cy + 4.0])),
                std::cmp::Ordering::Greater => {
                    Some(([w - 3.0, cy], [w - 9.0, cy - 4.0], [w - 9.0, cy + 4.0]))
                }
                std::cmp::Ordering::Equal => None,
            };
            if let Some((p0, p1, p2)) = tri {
                self.draw
                    .add_triangle(
                        self.point(p0),
                        self.point(p1),
                        self.point(p2),
                        theme.playhead,
                    )
                    .filled(true)
                    .build();
            }
        }
    }

    /// Zero-allocation floating HUD capsule backed by [`dopesheet::studio::format_drag_feedback`].
    pub(crate) fn drag_feedback_hud(
        self,
        ui: &Ui,
        viewport: &Viewport2D,
        doc: &TimelineDoc,
        feedback: ActiveDragFeedback,
    ) {
        let (w, h) = viewport.canvas_px;
        if w <= 16.0 || h <= 16.0 {
            return;
        }
        let mut combined = StackLabel::<196>::new();
        let (anchor_px, tone) = match feedback.kind {
            DragFeedbackKind::WorkRange { start, end } => {
                let mut a = StackLabel::<48>::new();
                let mut b = StackLabel::<48>::new();
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, start, &mut a);
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, end, &mut b);
                let _ = write!(combined, "Work Range  {} - {}", a.as_str(), b.as_str());
                (feedback.anchor_px, FeedbackTone::Accent)
            }
            DragFeedbackKind::TimeExtend { pivot, side, delta } => {
                let side_label = match side {
                    TimeExtendSide::Left => "Time Extend L",
                    TimeExtendSide::Right => "Time Extend R",
                };
                let sign = match delta.0.cmp(&0) {
                    core::cmp::Ordering::Greater => "+",
                    core::cmp::Ordering::Less => "-",
                    core::cmp::Ordering::Equal => "",
                };
                let mut mag = StackLabel::<48>::new();
                let abs_u64 = delta.0.unsigned_abs();
                if let Ok(abs_i64) = i64::try_from(abs_u64) {
                    format_ruler_tick(doc.timebase(), viewport.ruler_mode, Tick(abs_i64), &mut mag);
                } else {
                    let _ = write!(mag, "{abs_u64}t");
                }
                let mut piv = StackLabel::<48>::new();
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, pivot, &mut piv);
                let _ = write!(
                    combined,
                    "{side_label}  {sign}{} @ {}",
                    mag.as_str(),
                    piv.as_str()
                );
                (feedback.anchor_px, FeedbackTone::Accent)
            }
            _ => {
                let capsule = format_drag_feedback(doc, viewport, feedback);
                let title = capsule.title.as_str();
                let detail = capsule.detail.as_str();
                if !title.is_empty() && !detail.is_empty() {
                    let _ = write!(combined, "{title}  {detail}");
                } else if !title.is_empty() {
                    let _ = combined.write_str(title);
                } else {
                    let _ = combined.write_str(detail);
                }
                (capsule.anchor_px, capsule.tone)
            }
        };
        if combined.as_str().is_empty() {
            return;
        }
        let [tw, th] = ui.calc_text_size(combined.as_str());
        let pill_w = tw + 14.0;
        let pill_h = th + 8.0;
        let x = (anchor_px[0] + 14.0).clamp(4.0, (w - pill_w - 4.0).max(4.0));
        let y = (anchor_px[1] - pill_h - 8.0).clamp(4.0, (h - pill_h - 4.0).max(4.0));
        let min = [x, y];
        let max = [x + pill_w, y + pill_h];
        let border = match tone {
            FeedbackTone::ConstraintWall => self.theme.constraint_wall,
            FeedbackTone::Warning => self.theme.retime,
            FeedbackTone::Accent => self.theme.selection,
            FeedbackTone::Neutral => self.theme.border,
        };
        let text_color = if tone == FeedbackTone::ConstraintWall {
            self.theme.constraint_wall
        } else {
            self.theme.text
        };
        let _clip = self
            .draw
            .push_clip_rect(self.origin, self.point([w, h]), true);
        self.fill(min, max, alpha(self.theme.header, 0.94), 4.0);
        self.outline(min, max, border, 4.0);
        self.text([x + 7.0, y + 4.0], text_color, combined.as_str());
    }
}

#[inline]
fn curve_flag_dim(flags: CurveVisualFlags, fallback_row_dim: f32) -> f32 {
    let mut dim = if flags.contains(CurveVisualFlags::MUTED) {
        0.38
    } else if flags.contains(CurveVisualFlags::SOLO_DIMMED) {
        0.48
    } else {
        fallback_row_dim
    };
    if flags.contains(CurveVisualFlags::ISOLATION_DIMMED) {
        dim *= 0.25;
    }
    dim
}

#[inline]
fn rgba_u8_to_imcolor(rgba: [u8; 4]) -> ImColor32 {
    ImColor32::from(Color::new(
        f32::from(rgba[0]) / 255.0,
        f32::from(rgba[1]) / 255.0,
        f32::from(rgba[2]) / 255.0,
        f32::from(rgba[3]) / 255.0,
    ))
}

#[inline]
fn segment_start_point(seg: VisibleCurveSegment, polyline_points: &[[f32; 2]]) -> Option<[f32; 2]> {
    match seg {
        VisibleCurveSegment::CubicBezier { p0, .. }
        | VisibleCurveSegment::Line { p0, .. }
        | VisibleCurveSegment::Step { p0, .. } => Some(p0),
        VisibleCurveSegment::Polyline {
            point_start,
            point_len,
            ..
        } => polyline_points
            .get(point_start..point_start.saturating_add(point_len))?
            .first()
            .copied(),
    }
}

#[inline]
fn segment_end_point(seg: VisibleCurveSegment, polyline_points: &[[f32; 2]]) -> Option<[f32; 2]> {
    match seg {
        VisibleCurveSegment::CubicBezier { p3, .. } => Some(p3),
        VisibleCurveSegment::Line { p1, .. } => Some(p1),
        VisibleCurveSegment::Step { p2, .. } => Some(p2),
        VisibleCurveSegment::Polyline {
            point_start,
            point_len,
            ..
        } => polyline_points
            .get(point_start..point_start.saturating_add(point_len))?
            .last()
            .copied(),
    }
}

#[inline]
fn matches_row_index_pin(
    snapshot: &TimelineViewSnapshot,
    row_index: u32,
    pinned_filter: Option<bool>,
) -> bool {
    let Some(want) = pinned_filter else {
        return true;
    };
    snapshot
        .visible_rows
        .iter()
        .find(|row| row.row_index == row_index)
        .is_some_and(|row| row.row_pinned == want)
}

#[inline]
fn matches_row_pin(
    snapshot: &TimelineViewSnapshot,
    row_index: u32,
    track_id: dopesheet::TrackId,
    pinned_filter: Option<bool>,
) -> bool {
    let Some(want) = pinned_filter else {
        return true;
    };
    find_visible_row(snapshot, row_index, track_id).is_some_and(|row| row.row_pinned == want)
}

#[inline]
fn matches_track_pin(
    snapshot: &TimelineViewSnapshot,
    track_id: dopesheet::TrackId,
    pinned_filter: Option<bool>,
) -> bool {
    let Some(want) = pinned_filter else {
        return true;
    };
    snapshot
        .visible_rows
        .iter()
        .find(|row| row.track_id == track_id)
        .is_some_and(|row| row.row_pinned == want)
}

#[inline]
fn find_visible_row(
    snapshot: &TimelineViewSnapshot,
    row_index: u32,
    track_id: dopesheet::TrackId,
) -> Option<&dopesheet::view::VisibleTrackRow> {
    let first = snapshot.visible_rows.first()?.row_index;
    if let Some(local) = row_index.checked_sub(first)
        && let Some(row) = snapshot.visible_rows.get(local as usize)
        && row.track_id == track_id
    {
        return Some(row);
    }
    snapshot
        .visible_rows
        .iter()
        .find(|row| row.track_id == track_id)
}

fn diamond([x, y]: [f32; 2], radius: f32) -> [[f32; 2]; 4] {
    [
        [x, y - radius],
        [x + radius, y],
        [x, y + radius],
        [x - radius, y],
    ]
}
