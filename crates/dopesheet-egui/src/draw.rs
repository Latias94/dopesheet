use core::cmp::Ordering;
use core::fmt::Write as _;

use dopesheet::TrackId;
use dopesheet::curve::Interpolation;
use dopesheet::format::{
    StackLabel, format_axis_value_with_step, format_grid_label, format_ruler_tick,
    format_unit_suffix,
};
use dopesheet::interaction::{ActiveDragFeedback, DragFeedbackKind, TimeExtendSide};
use dopesheet::model::{ClipLoopMode, KeyframeType, TimelineDoc, UnitTag};
use dopesheet::nle::FadeSide;
use dopesheet::studio::{FeedbackTone, OutlinerController, OutlinerFlag, format_drag_feedback};
use dopesheet::time::ruler::{RulerMode, TickTier};
use dopesheet::view::{
    CurveVisualFlags, GraphSeriesKind, HoverTarget, QuatDiscontinuityKind, SegmentEndpointFlags,
    SegmentOriginFlags, TimelineViewSnapshot, Viewport2D, VisibleClip, VisibleClipFade,
    VisibleClipMediaSegment, VisibleCurveSegment, VisibleTrackKind, VisibleTrackRow, YAxisMode,
};
use egui::epaint::{CubicBezierShape, Mesh, PathStroke, tessellator::Path};
use egui::text::{LayoutJob, TextFormat};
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

/// Paints a crisp floating HUD pill near `feedback.anchor_px` during direct manipulation,
/// formatted via [`dopesheet::studio::format_drag_feedback`] (`0 B` stack formatter).
pub fn render_drag_feedback(
    painter: &Painter,
    canvas_rect: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    feedback: ActiveDragFeedback,
    theme: &TimelineTheme,
) {
    if !canvas_rect.is_finite() || !canvas_rect.is_positive() {
        return;
    }
    let mut capsule = format_drag_feedback(doc, viewport, feedback);
    if capsule.title.as_str().is_empty() && capsule.detail.as_str().is_empty() {
        match feedback.kind {
            DragFeedbackKind::WorkRange { start, end } => {
                let _ = capsule.title.write_str("Work Range");
                let mut a = StackLabel::<40>::new();
                let mut b = StackLabel::<40>::new();
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, start, &mut a);
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, end, &mut b);
                let _ = write!(capsule.detail, "{} – {}", a.as_str(), b.as_str());
                capsule.tone = FeedbackTone::Accent;
            }
            DragFeedbackKind::TimeExtend { pivot, side, delta } => {
                let title = match side {
                    TimeExtendSide::Left => "Time Extend Left",
                    TimeExtendSide::Right => "Time Extend Right",
                };
                let _ = capsule.title.write_str(title);
                let mut piv = StackLabel::<40>::new();
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, pivot, &mut piv);
                let sign = match delta.0.cmp(&0) {
                    Ordering::Greater => "+",
                    Ordering::Less => "-",
                    Ordering::Equal => "",
                };
                let _ = capsule.detail.write_str("Δt ");
                format_signed_delta_ticks(
                    doc,
                    viewport,
                    sign,
                    u128::from(delta.0.unsigned_abs()),
                    &mut capsule.detail,
                );
                let _ = write!(capsule.detail, "  @ {}", piv.as_str());
                capsule.tone = FeedbackTone::Accent;
            }
            _ => {}
        }
    }
    if capsule.title.as_str().is_empty() && capsule.detail.as_str().is_empty() {
        return;
    }
    let painter = painter.with_clip_rect(canvas_rect);
    let accent = match capsule.tone {
        FeedbackTone::ConstraintWall => theme.constraint_wall,
        FeedbackTone::Warning => theme.quat_seam_warn,
        FeedbackTone::Accent => theme.selection,
        FeedbackTone::Neutral => theme.border,
    };
    let mut text = StackLabel::<196>::new();
    if !capsule.title.as_str().is_empty() {
        let _ = text.write_str(capsule.title.as_str());
        if !capsule.detail.as_str().is_empty() {
            let _ = text.write_str("  ");
        }
    }
    let _ = text.write_str(capsule.detail.as_str());

    let galley = painter.layout_no_wrap(
        text.as_str().to_owned(),
        FontId::monospace(11.0),
        theme.text,
    );
    let pad = vec2(8.0, 4.0);
    let pill_size = galley.size() + pad * 2.0;
    let raw_pos = canvas_rect.min
        + vec2(
            capsule.anchor_px[0] + 14.0,
            capsule.anchor_px[1] - pill_size.y - 10.0,
        );
    let min_x = canvas_rect.left() + 6.0;
    let max_x = (canvas_rect.right() - pill_size.x - 6.0).max(min_x);
    let min_y = canvas_rect.top() + 6.0;
    let max_y = (canvas_rect.bottom() - pill_size.y - 6.0).max(min_y);
    let pill_pos = pos2(raw_pos.x.clamp(min_x, max_x), raw_pos.y.clamp(min_y, max_y));
    let pill_rect = Rect::from_min_size(pill_pos, pill_size);
    painter.rect_filled(pill_rect, 6, alpha(theme.header, 0.96));
    painter.rect_stroke(pill_rect, 6, Stroke::new(1.0, accent), StrokeKind::Inside);
    painter.galley(pill_pos + pad, galley, theme.text);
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
    let ruler = viewport.effective_ruler_height_px().min(h);
    let panes = viewport.pane_y_ranges();
    if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
        let pinned_h = snapshot
            .pinned_rows_height_px
            .clamp(0.0, (bottom - top).max(0.0));
        let sticky_bottom = top + pinned_h;
        if sticky_bottom < bottom {
            let scroll_pane =
                painter.with_clip_rect(canvas.rect([0.0, sticky_bottom], [w, bottom]));
            let panel = Canvas {
                painter: &scroll_pane,
                ..canvas
            };
            for (index, &row) in snapshot.visible_rows.iter().enumerate() {
                if row.row_pinned {
                    continue;
                }
                let y = row.row_y_px + row.height_px;
                panel.fill(
                    [0.0, row.row_y_px],
                    [w, y],
                    theme.row_color(row, index, &snapshot.interaction),
                    0,
                );
                if row.inherited_muted || row.solo_dimmed {
                    panel.fill([0.0, row.row_y_px], [w, y], alpha(theme.canvas, 0.34), 0);
                }
                panel.line([0.0, y], [w, y], alpha(theme.border, 0.42), 1.0);
            }
        }
        if pinned_h > 0.5 {
            let sticky_pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, sticky_bottom]));
            let panel = Canvas {
                painter: &sticky_pane,
                ..canvas
            };
            for (index, &row) in snapshot.visible_rows.iter().enumerate() {
                if !row.row_pinned {
                    continue;
                }
                let y = row.row_y_px + row.height_px;
                panel.fill(
                    [0.0, row.row_y_px],
                    [w, y],
                    theme.row_color(row, index, &snapshot.interaction),
                    0,
                );
                panel.fill(
                    [0.0, row.row_y_px],
                    [w, y],
                    alpha(theme.selection, 0.045),
                    0,
                );
                if row.inherited_muted || row.solo_dimmed {
                    panel.fill([0.0, row.row_y_px], [w, y], alpha(theme.canvas, 0.34), 0);
                }
                panel.line([0.0, y], [w, y], alpha(theme.border, 0.48), 1.0);
            }
        }
    }
    if let Some((x0, x1)) = snapshot.work_range_x_px {
        let a = x0.clamp(0.0, w);
        let b = x1.clamp(0.0, w);
        let hovered_body = snapshot.interaction.hovered == Some(HoverTarget::WorkRangeBody);
        let hovered_start =
            snapshot.interaction.hovered == Some(HoverTarget::WorkRangeEdge { is_end: false });
        let hovered_end =
            snapshot.interaction.hovered == Some(HoverTarget::WorkRangeEdge { is_end: true });
        if b > a {
            let fill = if hovered_body {
                alpha(theme.selection, 0.10)
            } else {
                theme.work_range
            };
            canvas.fill([a, ruler], [b, h], fill, 0);
        }
        if (0.0..=w).contains(&x0) {
            let (col, width) = if hovered_start {
                (theme.hover_accent, 1.6)
            } else {
                (
                    alpha(theme.border, if hovered_body { 0.90 } else { 0.70 }),
                    1.0,
                )
            };
            canvas.line([x0, ruler], [x0, h], col, width);
        }
        if (0.0..=w).contains(&x1) {
            let (col, width) = if hovered_end {
                (theme.hover_accent, 1.6)
            } else {
                (
                    alpha(theme.border, if hovered_body { 0.90 } else { 0.70 }),
                    1.0,
                )
            };
            canvas.line([x1, ruler], [x1, h], col, width);
        }
    }
    if let Some((x0, x1)) = snapshot.loop_selection_x_px.or(snapshot.loop_range_x_px) {
        let (loop_col, fill_alpha) = if snapshot.loop_enabled {
            (theme.loop_active, 0.055)
        } else {
            (theme.loop_inactive, 0.025)
        };
        canvas.fill([x0, ruler], [x1, h], alpha(loop_col, fill_alpha), 0);
    }
    canvas.ruler(viewport, doc, snapshot);
    if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
        let pinned_h = snapshot
            .pinned_rows_height_px
            .clamp(0.0, (bottom - top).max(0.0));
        let sticky_bottom = top + pinned_h;
        if pinned_h > 0.5 {
            let mut clip_painter = clip_painter;
            if sticky_bottom < bottom {
                let scroll_pane =
                    painter.with_clip_rect(canvas.rect([0.0, sticky_bottom], [w, bottom]));
                Canvas {
                    painter: &scroll_pane,
                    ..canvas
                }
                .dopesheet(
                    doc,
                    snapshot,
                    viewport,
                    clip_painter.as_deref_mut(),
                    Some(false),
                );
            }
            let sticky_pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, sticky_bottom]));
            Canvas {
                painter: &sticky_pane,
                ..canvas
            }
            .dopesheet(doc, snapshot, viewport, clip_painter, Some(true));

            // Subtle crisp divider + drop shadow below the sticky pinned rows
            let full_pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, bottom]));
            let divider_canvas = Canvas {
                painter: &full_pane,
                ..canvas
            };
            if sticky_bottom < bottom {
                divider_canvas.fill(
                    [0.0, sticky_bottom],
                    [w, (sticky_bottom + 3.0).min(bottom)],
                    alpha(theme.canvas, 0.30),
                    0,
                );
            }
            divider_canvas.line(
                [0.0, sticky_bottom],
                [w, sticky_bottom],
                alpha(theme.border, 0.95),
                1.25,
            );
        } else {
            let pane = painter.with_clip_rect(canvas.rect([0.0, top], [w, bottom]));
            Canvas {
                painter: &pane,
                ..canvas
            }
            .dopesheet(doc, snapshot, viewport, clip_painter, None);
        }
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
        graph.ghost_curves(snapshot);
        graph.curves(snapshot);
        graph.quat_discontinuities(snapshot, top, bottom, w);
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

    fn row_dimmed(snapshot: &TimelineViewSnapshot, track_id: TrackId) -> bool {
        snapshot
            .visible_rows
            .iter()
            .find(|r| r.track_id == track_id)
            .is_some_and(|r| r.inherited_muted || r.solo_dimmed)
    }

    fn track_color(
        self,
        snapshot: &TimelineViewSnapshot,
        track_id: TrackId,
        fallback_token: u32,
    ) -> Color32 {
        if let Some(row) = snapshot
            .visible_rows
            .iter()
            .find(|r| r.track_id == track_id)
        {
            let base = self.theme.track_accent(row);
            if row.inherited_muted || row.solo_dimmed {
                return alpha(base, 0.45);
            }
            return base;
        }
        self.theme.curve(fallback_token)
    }

    fn curve_style(
        self,
        snapshot: &TimelineViewSnapshot,
        curve_index: Option<usize>,
        track_id: TrackId,
        fallback_token: u32,
    ) -> (Color32, CurveVisualFlags) {
        let Some(idx) = curve_index else {
            return (
                self.track_color(snapshot, track_id, fallback_token),
                CurveVisualFlags::empty(),
            );
        };
        let flags = snapshot.curve_flags(idx);
        let series_kind = snapshot
            .curve_ranges(idx)
            .map_or(GraphSeriesKind::ScalarCurve, |r| r.series_kind);
        let base = match series_kind {
            GraphSeriesKind::ScalarCurve => self.track_color(snapshot, track_id, fallback_token),
            GraphSeriesKind::QuatComponent(comp) => self.theme.quat_component_color(comp),
            GraphSeriesKind::QuatAngularVelocity => self.theme.quat_velocity,
        };
        let color = if flags.contains(CurveVisualFlags::ISOLATION_DIMMED) {
            alpha(base, 0.20)
        } else if flags.contains(CurveVisualFlags::MUTED)
            || flags.contains(CurveVisualFlags::SOLO_DIMMED)
        {
            alpha(base, 0.38)
        } else {
            base
        };
        (color, flags)
    }

    fn ruler(self, viewport: &Viewport2D, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        let (w, h) = viewport.canvas_px;
        let top = viewport.layout.ruler_height_px.min(h);
        let effective_top = viewport.effective_ruler_height_px().min(h);
        let secondary_h = (effective_top - top).max(0.0);
        let loop_h = viewport.layout.loop_bar_height_px().min(top);
        let has_ruler_markers = !snapshot.ruler_markers.is_empty();
        let section_h = viewport
            .layout
            .section_bar_height_px(has_ruler_markers)
            .min((top - loop_h).max(0.0));
        self.fill([0.0, 0.0], [w, top], self.theme.header, 0);
        self.line(
            [0.0, top],
            [w, top],
            if secondary_h > 0.5 {
                alpha(self.theme.border, 0.55)
            } else {
                self.theme.border
            },
            1.0,
        );

        // Top-ribbon loop & work range bar inside `[0.0, loop_bar_height_px())`
        if loop_h > 0.5 {
            self.fill([0.0, 0.0], [w, loop_h], alpha(self.theme.canvas, 0.40), 0);
            self.line(
                [0.0, loop_h],
                [w, loop_h],
                alpha(self.theme.border, 0.45),
                1.0,
            );
        }
        if let Some((x0, x1)) = snapshot.work_range_x_px {
            let hovered_body = snapshot.interaction.hovered == Some(HoverTarget::WorkRangeBody);
            let hovered_start =
                snapshot.interaction.hovered == Some(HoverTarget::WorkRangeEdge { is_end: false });
            let hovered_end =
                snapshot.interaction.hovered == Some(HoverTarget::WorkRangeEdge { is_end: true });
            let bar_h = loop_h.max(4.0).min(top);
            let a = x0.clamp(0.0, w);
            let b = x1.clamp(0.0, w);
            let base = self.theme.selection;
            if b > a {
                let fill_strength = if hovered_body || hovered_start || hovered_end {
                    0.46
                } else {
                    0.24
                };
                self.fill([a, 0.0], [b, bar_h], alpha(base, fill_strength), 1);
                self.line(
                    [a, (bar_h - 1.0).max(0.0)],
                    [b, (bar_h - 1.0).max(0.0)],
                    alpha(base, if hovered_body { 0.95 } else { 0.72 }),
                    1.5,
                );
            }
            let cap_w = 5.0;
            for (edge_x, is_hovered) in [(x0, hovered_start), (x1, hovered_end)] {
                if (-cap_w..=w + cap_w).contains(&edge_x) {
                    let cap_color = if is_hovered {
                        self.theme.hover_accent
                    } else {
                        alpha(base, 0.88)
                    };
                    self.fill(
                        [(edge_x - cap_w * 0.5).max(0.0), 0.0],
                        [(edge_x + cap_w * 0.5).min(w), bar_h],
                        cap_color,
                        1,
                    );
                }
            }
        }
        if let Some((x0, x1)) = snapshot.loop_selection_x_px.or(snapshot.loop_range_x_px) {
            let base = if snapshot.loop_enabled {
                self.theme.loop_active
            } else {
                self.theme.loop_inactive
            };
            let hovered_body = snapshot.interaction.hovered == Some(HoverTarget::LoopRangeBody);
            let hovered_start =
                snapshot.interaction.hovered == Some(HoverTarget::LoopRangeEdge { is_end: false });
            let hovered_end =
                snapshot.interaction.hovered == Some(HoverTarget::LoopRangeEdge { is_end: true });
            let bar_h = loop_h.max(4.0).min(top);
            let a = x0.clamp(0.0, w);
            let b = x1.clamp(0.0, w);
            if b > a {
                let fill_strength = if hovered_body {
                    0.55
                } else if snapshot.loop_enabled {
                    0.38
                } else {
                    0.22
                };
                self.fill([a, 0.0], [b, bar_h], alpha(base, fill_strength), 1);
                self.line([a, 1.0], [b, 1.0], alpha(base, 0.92), 1.5);
            }
            let cap_w = 4.0;
            for (edge_x, is_hovered) in [(x0, hovered_start), (x1, hovered_end)] {
                if (-cap_w..=w + cap_w).contains(&edge_x) {
                    let cap_color = if is_hovered {
                        self.theme.hover_accent
                    } else {
                        base
                    };
                    self.fill(
                        [(edge_x - cap_w * 0.5).max(0.0), 0.0],
                        [(edge_x + cap_w * 0.5).min(w), bar_h],
                        cap_color,
                        1,
                    );
                }
            }
        }

        // Dedicated Ruler Section Ribbon for `TrackFlags::RULER_PINNED` marker tracks
        if section_h > 0.5 {
            let section_top = loop_h;
            let section_bottom = loop_h + section_h;
            self.fill(
                [0.0, section_top],
                [w, section_bottom],
                alpha(self.theme.canvas, 0.28),
                0,
            );
            self.line(
                [0.0, section_bottom],
                [w, section_bottom],
                alpha(self.theme.border, 0.40),
                1.0,
            );
            let lane_count = snapshot
                .ruler_markers
                .iter()
                .map(|m| usize::from(m.lane) + 1)
                .max()
                .unwrap_or(1)
                .max(1);
            let lane_h = (section_h / lane_count as f32).max(2.0);
            let interaction = &snapshot.interaction;
            for rm in &snapshot.ruler_markers {
                let hovered_marker = interaction.hovered
                    == Some(HoverTarget::Marker {
                        track_id: rm.track_id,
                        marker_id: rm.marker_id,
                    });
                let hovered_edge = match interaction.hovered {
                    Some(HoverTarget::MarkerEdge {
                        track_id,
                        marker_id,
                        is_end,
                    }) if track_id == rm.track_id && marker_id == rm.marker_id => Some(is_end),
                    _ => None,
                };
                let color = if hovered_marker || hovered_edge.is_some() {
                    self.theme.hover_accent
                } else {
                    self.theme.marker_color(rm.color_token)
                };
                let y0 = section_top + f32::from(rm.lane) * lane_h;
                let y1 = (y0 + lane_h).min(section_bottom);
                let x0 = rm.x0.clamp(0.0, w);
                let x1 = rm.x1.clamp(0.0, w);
                if x1 > x0 + 1.0 {
                    self.fill([x0, y0], [x1, y1], alpha(color, 0.36), 1);
                    self.line([x0, y0 + 0.5], [x1, y0 + 0.5], color, 1.5);
                    if let Some(label) = snapshot.text_pool.slice(rm.label_range)
                        && !label.is_empty()
                        && x1 - x0 >= 28.0
                        && lane_h >= 6.0
                    {
                        let clip_rect = self.rect([x0 + 2.0, y0], [x1 - 2.0, y1]);
                        self.painter.with_clip_rect(clip_rect).text(
                            self.point([x0 + 3.0, y0.midpoint(y1)]),
                            Align2::LEFT_CENTER,
                            label,
                            FontId::proportional(8.5),
                            self.theme.text,
                        );
                    }
                } else if (0.0..=w).contains(&rm.x0) {
                    self.line([rm.x0, y0], [rm.x0, y1], color, 2.0);
                }
                if let Some(is_end) = hovered_edge {
                    let ex = if is_end { rm.x1 } else { rm.x0 };
                    if (-2.0..=w + 2.0).contains(&ex) {
                        self.line([ex, y0], [ex, y1], self.theme.hover_accent, 3.0);
                    }
                }
            }
        }

        let mut label = StackLabel::<64>::new();
        let mut last_end = 0.0;
        let mut majors = snapshot
            .ruler_ticks
            .iter()
            .filter(|tick| tick.tier == TickTier::Big && tick.label_alpha > 0.2)
            .peekable();
        let ribbon_bottom = loop_h + section_h;
        let label_band_top = if ribbon_bottom > 0.5 && top >= ribbon_bottom + 12.0 {
            ribbon_bottom + 1.0
        } else {
            0.0
        };
        for tick in &snapshot.ruler_ticks {
            let x = tick.x_px;
            let (length, strength, grid_color) = match tick.tier {
                TickTier::Small => (4.0, 0.42, self.theme.grid_minor),
                TickTier::Medium => (7.0, 0.34, self.theme.grid),
                TickTier::Big => (11.0, 0.58, self.theme.grid),
            };
            self.line(
                [x, effective_top],
                [x, h],
                alpha(grid_color, strength * tick.line_strength),
                1.0,
            );
            self.line(
                [x, (top - length).max(label_band_top)],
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
                let label_y = (top - galley.size().y - 5.0).max(label_band_top);
                self.painter
                    .galley(self.point([left, label_y]), galley, color);
                last_end = right + 8.0;
            }
        }

        // Optional secondary ruler strip immediately below the primary ruler
        if viewport.secondary_ruler_mode.is_some() && secondary_h > 0.5 {
            self.fill([0.0, top], [w, effective_top], self.theme.header, 0);
            self.fill(
                [0.0, top],
                [w, effective_top],
                alpha(self.theme.canvas, 0.24),
                0,
            );
            self.line(
                [0.0, effective_top],
                [w, effective_top],
                self.theme.border,
                1.0,
            );
            let sec_painter = self
                .painter
                .with_clip_rect(self.rect([0.0, top], [w, effective_top]));
            let sec = Canvas {
                painter: &sec_painter,
                ..self
            };
            let mut sec_last_end = 0.0;
            let mut sec_majors = snapshot
                .secondary_ruler_ticks
                .iter()
                .filter(|tick| tick.tier == TickTier::Big && tick.label_alpha > 0.2)
                .peekable();
            for tick in &snapshot.secondary_ruler_ticks {
                let x = tick.x_px;
                let (length, strength) = match tick.tier {
                    TickTier::Small => (3.0, 0.36),
                    TickTier::Medium => (5.0, 0.44),
                    TickTier::Big => (7.0, 0.62),
                };
                sec.line(
                    [x, (effective_top - length).max(top)],
                    [x, effective_top],
                    alpha(self.theme.muted_text, strength * tick.line_strength),
                    1.0,
                );
                while sec_majors.peek().is_some_and(|next| next.x_px <= x) {
                    sec_majors.next();
                }
                if tick.label_alpha <= 0.2 || secondary_h < 12.0 {
                    continue;
                }
                format_grid_label(doc.timebase(), tick.label, &mut label);
                let base_color = if tick.tier == TickTier::Big {
                    self.theme.text
                } else {
                    self.theme.muted_text
                };
                let color = alpha(base_color, tick.label_alpha * 0.85);
                let galley = sec.painter.layout_no_wrap(
                    label.as_str().to_owned(),
                    FontId::monospace(10.0),
                    color,
                );
                let left = x + 4.0;
                let right = left + galley.size().x;
                let next_major = sec_majors.peek().map_or(w, |next| next.x_px);
                if left >= sec_last_end
                    && right <= w
                    && (tick.tier == TickTier::Big || right + 5.0 < next_major)
                {
                    let label_y =
                        (top + (secondary_h - galley.size().y) * 0.5).clamp(top, effective_top);
                    sec.painter
                        .galley(sec.point([left, label_y]), galley, color);
                    sec_last_end = right + 8.0;
                }
            }
        }
    }

    fn dopesheet<'p>(
        self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        viewport: &Viewport2D,
        mut clip_painter: Option<&mut (dyn ClipContentPainter + 'p)>,
        pinned_filter: Option<bool>,
    ) {
        let theme = self.theme;
        let canvas_w = viewport.canvas_px.0;
        let include_track = |track_id: TrackId| match pinned_filter {
            None => true,
            Some(want) => is_track_row_pinned(snapshot, track_id) == want,
        };
        let include_row_index = |row_index: u32| match pinned_filter {
            None => true,
            Some(want) => is_row_index_pinned(snapshot, row_index) == want,
        };

        // 1. Continuous ColorRgba linear-gradient ramp strips (under keys)
        for strip in &snapshot.color_ramp_strips {
            if !include_row_index(strip.row_index) {
                continue;
            }
            let x0 = strip.x0.clamp(0.0, canvas_w);
            let x1 = strip.x1.clamp(0.0, canvas_w);
            if x1 <= x0 + 0.5 || strip.stop_len == 0 {
                continue;
            }
            let start = strip.stop_start as usize;
            let end = start.saturating_add(strip.stop_len as usize);
            let Some(stops) = snapshot.color_ramp_stops.get(start..end) else {
                continue;
            };
            let band_h = (strip.height_px - 8.0).clamp(6.0, 14.0);
            let y0 = strip.row_y_px + (strip.height_px - band_h) * 0.5;
            let y1 = y0 + band_h;
            let strip_rect = self.rect([x0, y0], [x1, y1]);
            // Dark checkerboard-neutral backing for translucent alpha stops.
            self.painter
                .rect_filled(strip_rect, 2, alpha(theme.canvas, 0.85));
            let span_w = (strip.x1 - strip.x0).max(1e-3);
            let stop_x = |u: f32| (strip.x0 + span_w * u.clamp(0.0, 1.0)).clamp(x0, x1);
            let stop_color =
                |rgba: [u8; 4]| Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
            if stops.len() == 1 {
                self.painter
                    .rect_filled(strip_rect, 2, stop_color(stops[0].rgba));
            } else {
                let mut mesh = Mesh::default();
                mesh.reserve_vertices(stops.len() * 2);
                mesh.reserve_triangles((stops.len() - 1) * 2);
                for pair in stops.windows(2) {
                    let a = pair[0];
                    let b = pair[1];
                    let ax = stop_x(a.u_frac);
                    let bx = stop_x(b.u_frac);
                    if bx <= ax {
                        continue;
                    }
                    let ca = stop_color(a.rgba);
                    let cb = stop_color(b.rgba);
                    let base = mesh.vertices.len() as u32;
                    mesh.colored_vertex(self.point([ax, y0]), ca);
                    mesh.colored_vertex(self.point([bx, y0]), cb);
                    mesh.colored_vertex(self.point([bx, y1]), cb);
                    mesh.colored_vertex(self.point([ax, y1]), ca);
                    mesh.add_triangle(base, base + 1, base + 2);
                    mesh.add_triangle(base, base + 2, base + 3);
                }
                if !mesh.is_empty() {
                    self.painter.add(Shape::mesh(mesh));
                }
            }
            self.outline(strip_rect, alpha(theme.border, 0.80), 2);
            // HDR indicator tick whenever any stop exceeds 1.0
            for stop in stops {
                if stop.hdr {
                    let hx = stop_x(stop.u_frac);
                    self.painter.add(Shape::convex_polygon(
                        vec![
                            self.point([hx, y0 - 3.5]),
                            self.point([hx + 3.0, y0 + 0.5]),
                            self.point([hx - 3.0, y0 + 0.5]),
                        ],
                        theme.hover_accent,
                        Stroke::NONE,
                    ));
                }
            }
        }

        // 2. Stepped Discrete / Bool / Enum / String state bands (under keys)
        for span in &snapshot.discrete_spans {
            if !include_track(span.track_id) {
                continue;
            }
            let x0 = span.x0.clamp(0.0, canvas_w);
            let x1 = span.x1.clamp(0.0, canvas_w);
            if x1 <= x0 + 0.5 {
                continue;
            }
            let pad_y = 3.0_f32.min((span.height_px - 4.0).max(0.0) * 0.5);
            let y0 = span.row_y_px + pad_y;
            let y1 = span.row_y_px + span.height_px - pad_y;
            if y1 <= y0 {
                continue;
            }
            let dimmed = Self::row_dimmed(snapshot, span.track_id);
            let base = theme.discrete_color(span.color_token);
            let fill_alpha = if dimmed { 0.14 } else { 0.28 };
            let border_alpha = if dimmed { 0.35 } else { 0.72 };
            let rect = self.rect([x0, y0], [x1, y1]);
            self.painter.rect_filled(rect, 3, alpha(base, fill_alpha));
            self.outline(rect, alpha(base, border_alpha), 3);
            if span.x0 >= -1.0 && span.x0 <= canvas_w {
                self.fill([x0, y0], [(x0 + 2.5).min(x1), y1], alpha(base, 0.90), 1);
            }
            if let Some(range) = span.label_range
                && let Some(label) = snapshot.text_pool.slice(range)
                && !label.is_empty()
                && x1 - x0 >= 22.0
            {
                let text_clip = self.rect([x0 + 4.0, y0], [x1 - 3.0, y1]);
                self.painter.with_clip_rect(text_clip).text(
                    self.point([x0 + 6.0, y0.midpoint(y1)]),
                    Align2::LEFT_CENTER,
                    label,
                    FontId::proportional(11.0),
                    if dimmed { theme.muted_text } else { theme.text },
                );
            }
        }

        // 3. Explicit `Interpolation::Constant` hold spans under keys
        for span in &snapshot.hold_spans {
            if !include_track(span.track_id) || span.x1 <= span.x0 {
                continue;
            }
            let base_alpha = if Self::row_dimmed(snapshot, span.track_id) {
                0.24
            } else {
                0.52
            };
            self.fill(
                [span.x0, span.row_y_px - 2.0],
                [span.x1, span.row_y_px + 2.0],
                alpha(theme.hold_span, base_alpha),
                1,
            );
            self.line(
                [span.x0, span.row_y_px],
                [span.x1, span.row_y_px],
                alpha(theme.hold_span, (base_alpha + 0.25).min(1.0)),
                1.0,
            );
        }

        for span in &snapshot.density_spans {
            if !include_track(span.track_id) {
                continue;
            }
            let color = self.track_color(snapshot, span.track_id, span.track_id.index());
            self.fill(
                [span.min_x_px, span.row_y_px - 5.0],
                [span.max_x_px, span.row_y_px + 5.0],
                alpha(color, 0.25 + 0.60 * span.normalized_density.sqrt()),
                0,
            );
        }

        let interaction = &snapshot.interaction;
        let mut batch = Batch::new(self);
        batch.reserve_diamonds(snapshot.dopesheet_keys.len() + snapshot.summary_keys.len());
        for (index, key) in snapshot.summary_keys.iter().enumerate() {
            if !include_track(key.group_track_id) {
                continue;
            }
            let points = diamond(self.point([key.x_px, key.row_y_px]), 4.2);
            let selection = interaction.summary_selection(index);
            let color = if selection.is_some_and(|s| s.any_selected || s.all_selected) {
                theme.selection
            } else {
                theme.muted_text
            };
            let fill = if selection.is_some_and(|s| s.all_selected) {
                color
            } else if key.collapsed {
                if selection.is_some_and(|s| s.any_selected) {
                    batch.polygon(&[points[0], points[2], points[3]], theme.selection);
                    alpha(theme.muted_text, 0.45)
                } else {
                    alpha(color, 0.78)
                }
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
                &PathStroke::new(1.15, color),
                &mut batch.mesh,
            );
        }
        let hovered = interaction.hovered.and_then(HoverTarget::key);
        for (index, key) in snapshot.dopesheet_keys.iter().enumerate() {
            if !include_track(key.track_id) {
                continue;
            }
            let key_type = key.key_type();
            let color = if hovered == Some((key.track_id, key.key_id)) {
                theme.hover_accent
            } else if interaction.is_dopesheet_key_selected(index) {
                theme.selection
            } else if let Some(tint) = theme.keyframe_type_color(key_type) {
                if Self::row_dimmed(snapshot, key.track_id) {
                    alpha(tint, 0.45)
                } else {
                    tint
                }
            } else {
                self.track_color(snapshot, key.track_id, key.track_id.index())
            };
            batch.key_typed(
                [key.x_px, key.row_y_px],
                key.interpolation,
                key_type,
                color,
                theme.canvas,
                4.4,
            );
            if key.has_dual_value() {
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

        // 4. Clips + embedded media + fades + on-clip TimeWarp speed-ramp overlay
        for (index, clip) in snapshot.clips.iter().enumerate() {
            if !include_track(clip.track_id) {
                continue;
            }
            let rect = self.rect(
                [clip.x0, clip.row_y + 3.0],
                [clip.x1, clip.row_y + clip.height - 3.0],
            );
            if !rect.is_positive() {
                continue;
            }
            let dimmed = Self::row_dimmed(snapshot, clip.track_id);
            let selected = interaction.is_clip_selected(index);
            let body_hovered = interaction.hovered
                == Some(HoverTarget::ClipBody {
                    track_id: clip.track_id,
                    clip_id: clip.clip_id,
                });
            let edge = if body_hovered {
                theme.hover_accent
            } else if selected {
                theme.selection
            } else {
                alpha(theme.clip, if dimmed { 0.45 } else { 0.82 })
            };
            let body_alpha = if dimmed {
                0.15
            } else if selected {
                0.36
            } else {
                0.28
            };
            self.painter
                .rect_filled(rect, 4, alpha(theme.clip, body_alpha));
            let clipped = self.painter.with_clip_rect(rect);
            if let Some(callback) = clip_painter.as_deref_mut() {
                callback.paint_clip_content(
                    &clipped,
                    clip,
                    snapshot.clip_media_segments(clip),
                    rect,
                );
            }
            self.clip_fades(&clipped, clip, rect, interaction);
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
                clipped.vline(x, rect.y_range(), Stroke::new(4.0, theme.hover_accent));
            }
        }

        // On-clip TimeWarp curve polyline & draggable knots
        if !snapshot.clip_warp_points.is_empty() {
            let mut idx = 0;
            while idx < snapshot.clip_warp_points.len() {
                let clip_id = snapshot.clip_warp_points[idx].clip_id;
                let start = idx;
                while idx < snapshot.clip_warp_points.len()
                    && snapshot.clip_warp_points[idx].clip_id == clip_id
                {
                    idx += 1;
                }
                let pts = &snapshot.clip_warp_points[start..idx];
                if !include_track(pts[0].track_id) {
                    continue;
                }
                let Some(clip) = snapshot.clips.iter().find(|c| c.clip_id == clip_id) else {
                    continue;
                };
                let inner_top = clip.row_y + 5.0;
                let inner_bottom = clip.row_y + clip.height - 5.0;
                let inner_h = (inner_bottom - inner_top).max(1.0);
                let clip_rect = self.rect(
                    [clip.x0, clip.row_y + 3.0],
                    [clip.x1, clip.row_y + clip.height - 3.0],
                );
                let cp = self.painter.with_clip_rect(clip_rect);
                if pts.len() >= 2 {
                    let line: Vec<Pos2> = pts
                        .iter()
                        .map(|p| {
                            self.point([p.x_px, inner_bottom - p.y_norm.clamp(0.0, 1.0) * inner_h])
                        })
                        .collect();
                    cp.add(Shape::line(line, Stroke::new(1.5, theme.retime)));
                }
                for p in pts {
                    let center =
                        self.point([p.x_px, inner_bottom - p.y_norm.clamp(0.0, 1.0) * inner_h]);
                    let hovered_pt = interaction.hovered.and_then(HoverTarget::clip_warp_key)
                        == Some((p.track_id, p.clip_id, p.warp_track_id, p.key_id));
                    let color = if hovered_pt {
                        theme.hover_accent
                    } else {
                        theme.retime
                    };
                    cp.circle(
                        center,
                        if hovered_pt { 4.8 } else { 3.5 },
                        if hovered_pt { color } else { theme.header },
                        Stroke::new(1.4, color),
                    );
                }
            }
        }

        // 5. Crossfades
        for fade in &snapshot.crossfades {
            if !include_track(fade.track_id) {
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

        // 6. Row Markers (tinted via `theme.marker_color(color_token)` + `MarkerEdge` grips)
        for (index, row) in snapshot.visible_rows.iter().enumerate() {
            if pinned_filter.is_some_and(|want| row.row_pinned != want) {
                continue;
            }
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
                [canvas_w, row.row_y_px + row.height_px],
            ));
            let row_canvas = Canvas {
                painter: &painter,
                ..self
            };
            let mut flags = Batch::new(row_canvas);
            for (marker_index, marker) in ranges.markers.zip(markers) {
                let hovered_body = interaction.hovered
                    == Some(HoverTarget::Marker {
                        track_id: marker.track_id,
                        marker_id: marker.marker_id,
                    });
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
                let color = if hovered_body || hovered_edge.is_some() {
                    theme.hover_accent
                } else if interaction.is_marker_selected(marker_index) {
                    theme.selection
                } else {
                    theme.marker_color(marker.color_token)
                };
                let range = marker.x1 > marker.x0;
                if range {
                    row_canvas.fill([marker.x0, top], [marker.x1, bottom], alpha(color, 0.16), 3);
                    row_canvas.line([marker.x0, top], [marker.x1, top], alpha(color, 0.78), 1.0);
                    row_canvas.line(
                        [marker.x1, top],
                        [marker.x1, bottom],
                        alpha(color, 0.65),
                        1.0,
                    );
                }
                row_canvas.line([marker.x0, top], [marker.x0, bottom], color, 1.0);
                if let Some(is_end) = hovered_edge {
                    let ex = if is_end { marker.x1 } else { marker.x0 };
                    row_canvas.line([ex, top], [ex, bottom], theme.hover_accent, 3.0);
                }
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

    fn clip_fades(
        self,
        painter: &Painter,
        clip: &VisibleClip,
        rect: Rect,
        interaction: &dopesheet::view::InteractionSnapshot,
    ) {
        let draw_fade = |fade: VisibleClipFade, side: FadeSide| {
            let x0 = self.origin.x + fade.x0;
            let x1 = self.origin.x + fade.x1;
            let span = x1 - x0;
            let top = rect.top();
            let bottom = rect.bottom();
            let height = bottom - top;
            if span > 1.0 && height > 2.0 {
                const STEPS: usize = 12;
                let mut curve_pts = Vec::with_capacity(STEPS + 1);
                for step in 0..=STEPS {
                    let u = step as f64 / STEPS as f64;
                    let progress = match side {
                        FadeSide::Incoming => u,
                        FadeSide::Outgoing => 1.0 - u,
                    };
                    let gain = (fade.envelope.curve.evaluate(progress) as f32).clamp(0.0, 1.0);
                    let x = x0 + span * (u as f32);
                    let y = bottom - gain * height;
                    curve_pts.push(pos2(x, y));
                }
                let scrim = alpha(self.theme.canvas, 0.42);
                let mut mesh = Mesh::default();
                for pair in curve_pts.windows(2) {
                    let a = pair[0];
                    let b = pair[1];
                    let base = mesh.vertices.len() as u32;
                    mesh.colored_vertex(pos2(a.x, top), scrim);
                    mesh.colored_vertex(pos2(b.x, top), scrim);
                    mesh.colored_vertex(b, scrim);
                    mesh.colored_vertex(a, scrim);
                    mesh.add_triangle(base, base + 1, base + 2);
                    mesh.add_triangle(base, base + 2, base + 3);
                }
                painter.add(Shape::mesh(mesh));
                painter.add(Shape::line(
                    curve_pts,
                    Stroke::new(1.35, self.theme.clip_fade),
                ));
            }
            if fade.handle_visible {
                let hovered = interaction.hovered
                    == Some(HoverTarget::ClipFadeHandle {
                        track_id: clip.track_id,
                        clip_id: clip.clip_id,
                        side,
                    });
                let inset = ((rect.width() * 0.5) - 0.5).clamp(0.0, 4.0);
                let hx = if rect.width() > 1.0 {
                    (self.origin.x + fade.handle_x).clamp(rect.left() + inset, rect.right() - inset)
                } else {
                    rect.center().x
                };
                let handle_center = pos2(hx, (rect.top() + 5.0).min(rect.center().y));
                let color = if hovered {
                    self.theme.hover_accent
                } else {
                    self.theme.clip_fade
                };
                painter.circle(
                    handle_center,
                    if hovered { 4.8 } else { 3.5 },
                    if hovered { color } else { self.theme.header },
                    Stroke::new(1.25, color),
                );
            }
        };
        if let Some(fade_in) = clip.fade_in {
            draw_fade(fade_in, FadeSide::Incoming);
        }
        if let Some(fade_out) = clip.fade_out {
            draw_fade(fade_out, FadeSide::Outgoing);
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
        if let Some(fade_out) = clip.fade_out
            && fade_out.handle_visible
        {
            let handle_left = (self.origin.x + fade_out.handle_x) - 8.0;
            right = right.min(handle_left);
        }
        if !decoration.is_empty() && width > 90.0 && right - rect.left() > 64.0 {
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

    /// Renders translucent ghost reference curves behind live curves in the Graph Editor.
    fn ghost_curves(self, snapshot: &TimelineViewSnapshot) {
        if snapshot.ghost_curve_segments.is_empty() {
            return;
        }
        let mut batch = Batch::new(self);
        let ghost_color = self.theme.ghost_curve;
        let width = 1.25;
        for segment in &snapshot.ghost_curve_segments {
            let color = if segment.origin().contains(SegmentOriginFlags::EXTRAPOLATED) {
                alpha(ghost_color, 0.48)
            } else {
                ghost_color
            };
            match *segment {
                VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => {
                    batch.dashed_cubic([p0, p1, p2, p3], color, width, 5.0, 3.0);
                }
                VisibleCurveSegment::Line { p0, p1, .. } => {
                    batch.dashed_stroke([p0, p1], color, width, 5.0, 3.0);
                }
                VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                    batch.dashed_stroke([p0, p1, p2], color, width, 5.0, 3.0);
                }
                VisibleCurveSegment::Polyline {
                    point_start,
                    point_len,
                    ..
                } => {
                    if let Some(points) = snapshot
                        .ghost_polyline_points
                        .get(point_start..point_start.saturating_add(point_len))
                    {
                        batch.dashed_stroke(points.iter().copied(), color, width, 5.0, 3.0);
                    }
                }
            }
        }
        batch.flush();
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
                let (base, _) = self.curve_style(
                    snapshot,
                    Some(index),
                    curve.track_id,
                    curve.track_id.index(),
                );
                let color = alpha(base, opacity);
                for span in snapshot.m4_spans_for(index) {
                    // A constant run still needs one physical pixel of coverage.
                    let pad = ((batch.feather - (span.max_y - span.min_y)) * 0.5).max(0.0);
                    let rect = self.rect([span.x0, span.min_y - pad], [span.x1, span.max_y + pad]);
                    batch.mesh.add_colored_rect(rect, color);
                }
            }
        }
        for curve_index in 0..snapshot.curve_count() {
            let Some(curve) = snapshot.curve_ranges(curve_index) else {
                continue;
            };
            let (base, flags) = self.curve_style(
                snapshot,
                Some(curve_index),
                curve.track_id,
                curve.track_id.index(),
            );
            let width = if flags.contains(CurveVisualFlags::PINNED)
                && !flags.contains(CurveVisualFlags::ISOLATION_DIMMED)
            {
                1.65
            } else {
                1.15
            };
            for strip in snapshot.m4_strips_for(curve_index) {
                if let Some(points) = snapshot
                    .m4_points
                    .get(strip.point_start..strip.point_start.saturating_add(strip.point_len))
                {
                    batch.stroke(points.iter().copied(), alpha(base, 0.82), width);
                }
            }
        }
        batch.flush();

        // Advance a monotonic cursor across `curve_offsets` so every segment resolves its
        // `GraphSeriesKind` & `CurveVisualFlags` in O(1) while preserving exact snapshot order.
        let mut curve_cursor = 0usize;
        let curve_count = snapshot.curve_count();
        for (index, segment) in snapshot.curve_segments.iter().enumerate() {
            while curve_cursor < curve_count
                && snapshot
                    .curve_ranges(curve_cursor)
                    .is_some_and(|r| r.curve_segments.end <= index)
            {
                curve_cursor += 1;
            }
            let curve_idx = (curve_cursor < curve_count)
                .then_some(curve_cursor)
                .filter(|&ci| {
                    snapshot
                        .curve_ranges(ci)
                        .is_some_and(|r| r.curve_segments.contains(&index))
                });
            let selected = snapshot.interaction.is_curve_segment_selected(index);
            let track_id = segment.track_id();
            let token = segment.color_token();
            let (base_color, flags) = self.curve_style(snapshot, curve_idx, track_id, token);
            let extrapolated = segment.origin().contains(SegmentOriginFlags::EXTRAPOLATED);
            let pinned = flags.contains(CurveVisualFlags::PINNED)
                && !flags.contains(CurveVisualFlags::ISOLATION_DIMMED);
            let color = if extrapolated {
                alpha(base_color, 0.48)
            } else {
                base_color
            };
            let width = if selected {
                2.6
            } else if pinned {
                2.3
            } else if flags.contains(CurveVisualFlags::ISOLATION_DIMMED) {
                1.2
            } else {
                1.8
            };

            if extrapolated {
                match *segment {
                    VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => {
                        batch.dashed_cubic([p0, p1, p2, p3], color, width, 6.0, 4.0);
                    }
                    VisibleCurveSegment::Line { p0, p1, .. } => {
                        batch.dashed_stroke([p0, p1], color, width, 6.0, 4.0);
                    }
                    VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                        batch.dashed_stroke([p0, p1, p2], color, width, 6.0, 4.0);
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
                            batch.dashed_stroke(points.iter().copied(), color, width, 6.0, 4.0);
                        }
                    }
                }
            } else {
                match *segment {
                    VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => {
                        batch.flush();
                        let pts = [p0, p1, p2, p3].map(|p| self.point(p));
                        if pinned {
                            self.painter.add(CubicBezierShape::from_points_stroke(
                                pts,
                                false,
                                Color32::TRANSPARENT,
                                Stroke::new(width + 2.6, alpha(color, 0.22)),
                            ));
                        }
                        self.painter.add(CubicBezierShape::from_points_stroke(
                            pts,
                            false,
                            Color32::TRANSPARENT,
                            Stroke::new(width, color),
                        ));
                    }
                    VisibleCurveSegment::Line { p0, p1, .. } => {
                        if pinned {
                            batch.stroke([p0, p1], alpha(color, 0.22), width + 2.6);
                        }
                        batch.stroke([p0, p1], color, width);
                    }
                    VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                        if pinned {
                            batch.stroke([p0, p1, p2], alpha(color, 0.22), width + 2.6);
                        }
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
                            if pinned {
                                batch.stroke(
                                    points.iter().copied(),
                                    alpha(color, 0.22),
                                    width + 2.6,
                                );
                            }
                            batch.stroke(points.iter().copied(), color, width);
                        }
                    }
                }
            }

            // Cycle seam ticks on extrapolated cycle boundaries
            let eps = segment.endpoints();
            if eps.start.contains(SegmentEndpointFlags::CYCLE_SEAM)
                || eps.end.contains(SegmentEndpointFlags::CYCLE_SEAM)
            {
                let (start_pt, end_pt) = match *segment {
                    VisibleCurveSegment::CubicBezier { p0, p3, .. } => (Some(p0), Some(p3)),
                    VisibleCurveSegment::Line { p0, p1, .. } => (Some(p0), Some(p1)),
                    VisibleCurveSegment::Step { p0, p2, .. } => (Some(p0), Some(p2)),
                    VisibleCurveSegment::Polyline {
                        point_start,
                        point_len,
                        ..
                    } => {
                        let pts = snapshot
                            .polyline_points
                            .get(point_start..point_start.saturating_add(point_len));
                        (
                            pts.and_then(|s| s.first().copied()),
                            pts.and_then(|s| s.last().copied()),
                        )
                    }
                };
                let tick_color = alpha(base_color, 0.68);
                if eps.start.contains(SegmentEndpointFlags::CYCLE_SEAM)
                    && let Some(pt) = start_pt
                {
                    batch.stroke(
                        [[pt[0], pt[1] - 4.5], [pt[0], pt[1] + 4.5]],
                        tick_color,
                        1.2,
                    );
                }
                if eps.end.contains(SegmentEndpointFlags::CYCLE_SEAM)
                    && let Some(pt) = end_pt
                {
                    batch.stroke(
                        [[pt[0], pt[1] - 4.5], [pt[0], pt[1] + 4.5]],
                        tick_color,
                        1.2,
                    );
                }
            }
        }
        batch.flush();
    }

    fn quat_discontinuities(
        self,
        snapshot: &TimelineViewSnapshot,
        pane_top: f32,
        pane_bottom: f32,
        canvas_w: f32,
    ) {
        if snapshot.quat_discontinuities.is_empty() {
            return;
        }
        let mut batch = Batch::new(self);
        for disc in &snapshot.quat_discontinuities {
            if !(0.0..=canvas_w).contains(&disc.x_px) {
                continue;
            }
            let color = match disc.kind {
                QuatDiscontinuityKind::DoubleCoverHermiteFlip => self.theme.quat_seam_warn,
                QuatDiscontinuityKind::DoubleCoverAutoAligned => self.theme.quat_seam_info,
            };
            batch.dashed_stroke(
                [[disc.x_px, pane_top + 18.0], [disc.x_px, pane_bottom]],
                alpha(color, 0.45),
                1.0,
                4.0,
                4.0,
            );
            let badge_center = self.point([disc.x_px, pane_top + 11.0]);
            let pill = Rect::from_center_size(badge_center, vec2(22.0, 14.0));
            self.painter
                .rect_filled(pill, 4, alpha(self.theme.header, 0.94));
            self.outline(pill, color, 4);
            self.painter.text(
                badge_center,
                Align2::CENTER_CENTER,
                "±q",
                FontId::monospace(9.5),
                color,
            );
        }
        batch.flush();
    }

    fn graph_controls(self, snapshot: &TimelineViewSnapshot) {
        let interaction = &snapshot.interaction;
        let mut arm_batch = Batch::new(self);
        for handle in &interaction.tangent_handles {
            let hovered = interaction.hovered
                == Some(HoverTarget::TangentHandle {
                    track_id: handle.track_id,
                    key_id: handle.key_id,
                    side: handle.side,
                });
            let mode_color = self.theme.tangent_color(handle.tangent_mode);
            let color = if hovered {
                self.theme.hover_accent
            } else {
                mode_color
            };
            let arm_width = if hovered { 1.5 } else { 1.1 };
            let weighted = handle.weighted();
            if weighted {
                self.line(
                    handle.knot_px,
                    handle.handle_px,
                    alpha(color, 0.82),
                    arm_width,
                );
            } else {
                arm_batch.dashed_stroke(
                    [handle.knot_px, handle.handle_px],
                    alpha(color, 0.72),
                    arm_width,
                    3.0,
                    3.0,
                );
            }
            let radius = if hovered { 5.0 } else { 4.0 };
            let fill = if weighted {
                if hovered {
                    alpha(color, 0.88)
                } else {
                    alpha(mode_color, 0.78)
                }
            } else if handle.selected() && !hovered {
                alpha(mode_color, 0.20)
            } else {
                self.theme.canvas
            };
            self.painter.circle(
                self.point(handle.handle_px),
                radius,
                fill,
                Stroke::new(if hovered { 1.5 } else { 1.2 }, color),
            );
        }
        arm_batch.flush();

        let mut batch = Batch::new(self);
        batch
            .reserve_diamonds(2 * (snapshot.graph_keys.len() + interaction.dense_graph_keys.len()));
        let hovered = interaction.hovered.and_then(HoverTarget::key);
        let keys = snapshot
            .graph_keys
            .iter()
            .enumerate()
            .map(|(i, key)| (key, interaction.is_graph_key_selected(i), false));
        let dense = interaction
            .dense_graph_keys
            .iter()
            .enumerate()
            .map(|(i, key)| (key, interaction.is_dense_graph_key_selected(i), true));
        for (key, selected, is_dense) in keys.chain(dense) {
            let is_hovered = hovered == Some((key.track_id, key.key_id));
            let isolated_dim = !selected
                && !is_hovered
                && (0..snapshot.curve_count()).any(|ci| {
                    snapshot
                        .curve_ranges(ci)
                        .is_some_and(|r| r.track_id == key.track_id)
                        && snapshot
                            .curve_flags(ci)
                            .contains(CurveVisualFlags::ISOLATION_DIMMED)
                });
            let lod_alpha = if selected || is_hovered || is_dense {
                1.0
            } else {
                let base_lod = f32::from(
                    snapshot
                        .curve_key_lod_alpha_for_track(key.track_id)
                        .unwrap_or(255),
                ) / 255.0;
                if isolated_dim {
                    base_lod * 0.20
                } else {
                    base_lod
                }
            };
            if lod_alpha <= 0.01 {
                continue;
            }
            let base_color = if is_hovered {
                self.theme.hover_accent
            } else if selected {
                self.theme.selection
            } else if let Some(tint) = self.theme.keyframe_type_color(key.key_type) {
                tint
            } else {
                self.track_color(snapshot, key.track_id, key.track_id.index())
            };
            let base_outline = if selected && is_hovered {
                self.theme.selection
            } else {
                self.theme.canvas
            };
            let color = if lod_alpha < 0.999 {
                alpha(base_color, lod_alpha)
            } else {
                base_color
            };
            let outline = if lod_alpha < 0.999 {
                alpha(base_outline, lod_alpha)
            } else {
                base_outline
            };
            batch.key_typed(
                key.position_px,
                key.interpolation,
                key.key_type,
                outline,
                outline,
                5.0,
            );
            batch.key_typed(
                key.position_px,
                key.interpolation,
                key.key_type,
                color,
                outline,
                3.5,
            );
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
                    alpha(self.theme.grid, 0.24),
                    1.0,
                );
            }
        }
        if let Some(y) = zero {
            self.line(
                [0.0, y as f32],
                [w, y as f32],
                alpha(self.theme.grid, 0.65),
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
                FontId::proportional(11.0),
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
        self.painter
            .rect_filled(rect, 4, alpha(self.theme.header, 0.92));
        self.outline(rect, self.theme.border, 4);
        self.painter
            .galley(rect.min + vec2(6.0, 3.0), galley, self.theme.muted_text);
    }

    fn overlays(self, viewport: &Viewport2D, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        let (w, h) = viewport.canvas_px;
        let theme = self.theme;
        let panes = viewport.pane_y_ranges();
        let primary_ruler = viewport.layout.ruler_height_px.min(h);
        let ruler = viewport.effective_ruler_height_px().min(h);

        // SubSequence Context Curtains darkening outside the active parent clip window
        if let Some((cx0, cx1)) = snapshot.context_range_x_px {
            let a = cx0.clamp(0.0, w);
            let b = cx1.clamp(0.0, w);
            if a > 0.0 {
                self.fill([0.0, ruler], [a, h], theme.subseq_curtain, 0);
                self.line([a, ruler], [a, h], alpha(theme.border, 0.85), 1.0);
            }
            if b < w {
                self.fill([b, ruler], [w, h], theme.subseq_curtain, 0);
                self.line([b, ruler], [b, h], alpha(theme.border, 0.85), 1.0);
            }
        }

        // Slip / Slide / Trim Media Handle Boundary Rails
        if let Some((mx0, mx1)) = snapshot.clip_media_bounds_px
            && let Some((top, bottom)) = panes.dopesheet.filter(|(t, b)| t < b)
        {
            let mut batch = Batch::new(self);
            for (edge_x, dir) in [(mx0, 1.0_f32), (mx1, -1.0_f32)] {
                if (0.0..=w).contains(&edge_x) {
                    batch.dashed_stroke(
                        [[edge_x, top], [edge_x, bottom]],
                        theme.clip_media_wall,
                        1.4,
                        5.0,
                        3.0,
                    );
                    self.line(
                        [edge_x, top + 2.0],
                        [edge_x + dir * 6.0, top + 2.0],
                        theme.clip_media_wall,
                        1.5,
                    );
                    self.line(
                        [edge_x, bottom - 2.0],
                        [edge_x + dir * 6.0, bottom - 2.0],
                        theme.clip_media_wall,
                        1.5,
                    );
                }
            }
            batch.flush();
        }

        // Subtle vertical hover time cursor across ruler and canvas
        if let Some(hover_time) = snapshot.interaction.hover_time
            && (0.0..=w).contains(&hover_time.x_px)
        {
            let x = hover_time.x_px;
            self.line([x, 0.0], [x, h], alpha(theme.muted_text, 0.24), 1.0);
            if ruler >= 12.0 {
                self.line(
                    [x, (ruler - 5.0).max(0.0)],
                    [x, ruler],
                    alpha(theme.text, 0.65),
                    1.25,
                );
            }
        }

        // Razor / Blade snapped cut preview line
        if let Some(guide) = snapshot.interaction.razor_guide
            && (0.0..=w).contains(&guide.x_px)
        {
            let color = if guide.allowed {
                theme.razor_line
            } else {
                theme.razor_blocked
            };
            let y0 = guide.y_top.clamp(0.0, h);
            let y1 = guide.y_bottom.clamp(y0, h);
            self.line([guide.x_px, y0], [guide.x_px, y1], color, 1.6);
            self.painter.add(Shape::convex_polygon(
                vec![
                    self.point([guide.x_px - 4.0, y0]),
                    self.point([guide.x_px + 4.0, y0]),
                    self.point([guide.x_px, y0 + 5.0]),
                ],
                color,
                Stroke::NONE,
            ));
        }

        // Translucent ghost key markers during live / duplicate drags
        if !snapshot.ghost_keys.is_empty() {
            if let Some((top, bottom)) = panes.dopesheet.filter(|(t, b)| t < b) {
                let pinned_h = snapshot
                    .pinned_rows_height_px
                    .clamp(0.0, (bottom - top).max(0.0));
                let sticky_bottom = top + pinned_h;
                let draw_ghost_band =
                    |clip_top: f32, clip_bottom: f32, want_pinned: Option<bool>| {
                        if clip_bottom <= clip_top {
                            return;
                        }
                        let pane = self
                            .painter
                            .with_clip_rect(self.rect([0.0, clip_top], [w, clip_bottom]));
                        let mut batch = Batch::new(Canvas {
                            painter: &pane,
                            ..self
                        });
                        for ghost in &snapshot.ghost_keys {
                            if want_pinned.is_some_and(|want| {
                                is_track_row_pinned(snapshot, ghost.track_id) != want
                            }) {
                                continue;
                            }
                            if let Some(y) = ghost.sheet_y_px {
                                let pts = diamond(self.point([ghost.x_px, y]), 4.4);
                                batch.path.clear();
                                batch.path.add_line_loop(&pts);
                                batch.path.fill_and_stroke(
                                    batch.feather,
                                    alpha(theme.ghost_key, 0.35),
                                    &PathStroke::new(1.0, theme.ghost_key),
                                    &mut batch.mesh,
                                );
                            }
                        }
                        batch.flush();
                    };
                if pinned_h > 0.5 {
                    draw_ghost_band(sticky_bottom, bottom, Some(false));
                    draw_ghost_band(top, sticky_bottom, Some(true));
                } else {
                    draw_ghost_band(top, bottom, None);
                }
            }
            if let Some((top, bottom)) = panes.graph.filter(|(t, b)| t < b) {
                let pane = self
                    .painter
                    .with_clip_rect(self.rect([0.0, top], [w, bottom]));
                let mut batch = Batch::new(Canvas {
                    painter: &pane,
                    ..self
                });
                for ghost in &snapshot.ghost_keys {
                    if let Some(y) = ghost.graph_y_px {
                        let pts = diamond(self.point([ghost.x_px, y]), 4.4);
                        batch.path.clear();
                        batch.path.add_line_loop(&pts);
                        batch.path.fill_and_stroke(
                            batch.feather,
                            alpha(theme.ghost_key, 0.35),
                            &PathStroke::new(1.0, theme.ghost_key),
                            &mut batch.mesh,
                        );
                    }
                }
                batch.flush();
            }
        }

        if !snapshot.ripple_ghosts_px.is_empty()
            && let Some((pane_top, pane_bottom)) = panes.dopesheet.filter(|(t, b)| t < b)
        {
            let pinned_h = snapshot
                .pinned_rows_height_px
                .clamp(0.0, (pane_bottom - pane_top).max(0.0));
            let sticky_bottom = pane_top + pinned_h;
            for ghost in &snapshot.ripple_ghosts_px {
                let pinned = is_track_row_pinned(snapshot, ghost.track_id);
                let (clip_top, clip_bottom) = if pinned_h > 0.5 {
                    if pinned {
                        (pane_top, sticky_bottom)
                    } else {
                        (sticky_bottom, pane_bottom)
                    }
                } else {
                    (pane_top, pane_bottom)
                };
                if clip_bottom <= clip_top {
                    continue;
                }
                let pane = self
                    .painter
                    .with_clip_rect(self.rect([0.0, clip_top], [w, clip_bottom]));
                let panel = Canvas {
                    painter: &pane,
                    ..self
                };
                let top = ghost.row_y + 4.0;
                let bottom = ghost.row_y + ghost.height - 4.0;
                if top < bottom {
                    let x0 = ghost.x0.max(0.0);
                    let x1 = ghost.x1.min(w);
                    panel.fill([x0, top], [x1, bottom], alpha(theme.snap, 0.14), 3);
                    let mut x = x0;
                    while x < x1 {
                        for y in [top, bottom] {
                            panel.line(
                                [x, y],
                                [(x + 5.0).min(x1), y],
                                alpha(theme.snap, 0.72),
                                1.0,
                            );
                        }
                        x += 9.0;
                    }
                }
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
                self.outline(rect, theme.marquee_stroke, 1);
            }
        }

        // Horizontal magnetic value-snap guide in Graph pane
        if let Some(guide) = snapshot.value_snap_guide_px
            && let Some((top, bottom)) = panes.graph.filter(|(t, b)| t < b)
            && (top..=bottom).contains(&guide.y_px)
        {
            self.line([0.0, guide.y_px], [w, guide.y_px], theme.value_snap, 1.0);
            let mut val_label = StackLabel::<32>::new();
            let _ = write!(val_label, "{:.3}", guide.value);
            let galley = self.painter.layout_no_wrap(
                val_label.as_str().to_owned(),
                FontId::monospace(10.0),
                theme.value_snap,
            );
            let pos = self.point([6.0, (guide.y_px - galley.size().y - 3.0).max(top + 2.0)]);
            let bg = Rect::from_min_size(pos, galley.size()).expand2(vec2(3.0, 1.0));
            self.painter.rect_filled(bg, 3, alpha(theme.canvas, 0.90));
            self.painter.galley(pos, galley, theme.value_snap);
        }

        let mut label = StackLabel::<64>::new();
        for guide in &snapshot.snap_guides_px {
            self.line([guide.x_px, 0.0], [guide.x_px, h], theme.snap, 1.0);
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, guide.tick, &mut label);
            self.text([guide.x_px + 4.0, ruler + 3.0], theme.snap, label.as_str());
        }

        // Playhead line + cap (or offscreen edge chevron)
        let x = snapshot.playhead_x_px;
        match snapshot.playhead_offscreen(w) {
            Ordering::Equal if (0.0..=w).contains(&x) => {
                self.line([x, 0.0], [x, h], theme.playhead, 1.4);
                if primary_ruler >= 12.0 {
                    let cap_top = viewport
                        .layout
                        .loop_bar_height_px()
                        .min((primary_ruler - 12.0).max(0.0));
                    self.fill(
                        [x - 6.0, cap_top],
                        [x + 6.0, cap_top + 7.0],
                        theme.playhead,
                        2,
                    );
                    self.painter.add(Shape::convex_polygon(
                        vec![
                            self.point([x - 6.0, cap_top + 6.0]),
                            self.point([x + 6.0, cap_top + 6.0]),
                            self.point([x, cap_top + 12.0]),
                        ],
                        theme.playhead,
                        Stroke::NONE,
                    ));
                }
            }
            Ordering::Less if primary_ruler >= 14.0 => {
                let cy = primary_ruler * 0.5;
                self.painter.add(Shape::convex_polygon(
                    vec![
                        self.point([2.0, cy]),
                        self.point([9.0, cy - 4.5]),
                        self.point([9.0, cy + 4.5]),
                    ],
                    alpha(theme.playhead, 0.85),
                    Stroke::NONE,
                ));
            }
            Ordering::Greater if primary_ruler >= 14.0 => {
                let cy = primary_ruler * 0.5;
                self.painter.add(Shape::convex_polygon(
                    vec![
                        self.point([w - 2.0, cy]),
                        self.point([w - 9.0, cy - 4.5]),
                        self.point([w - 9.0, cy + 4.5]),
                    ],
                    alpha(theme.playhead, 0.85),
                    Stroke::NONE,
                ));
            }
            _ => {}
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
    dash_scratch: Vec<[f32; 2]>,
    feather: f32,
}

impl<'a> Batch<'a> {
    fn new(canvas: Canvas<'a>) -> Self {
        Self {
            canvas,
            mesh: Mesh::default(),
            path: Path::default(),
            points: Vec::new(),
            dash_scratch: Vec::new(),
            feather: canvas.painter.pixels_per_point().recip(),
        }
    }

    fn reserve_diamonds(&mut self, count: usize) {
        if count > 0 {
            self.mesh.reserve_vertices(count * 9);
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

    /// Screen-space dashed stroke reusing `self.dash_scratch` & `self.points` (zero per-segment churn).
    fn dashed_stroke(
        &mut self,
        points: impl IntoIterator<Item = [f32; 2]>,
        color: Color32,
        width: f32,
        dash_px: f32,
        gap_px: f32,
    ) {
        self.dash_scratch.clear();
        self.dash_scratch.extend(points);
        if self.dash_scratch.len() < 2 {
            return;
        }
        let period = (dash_px + gap_px).max(1.0);
        let mut phase = 0.0_f32;
        let stroke = PathStroke::new(width, color);
        for i in 0..self.dash_scratch.len() - 1 {
            let a = self.dash_scratch[i];
            let b = self.dash_scratch[i + 1];
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len = dx.hypot(dy);
            if len <= 1e-4 {
                continue;
            }
            let inv = 1.0 / len;
            let ux = dx * inv;
            let uy = dy * inv;
            let mut pos = 0.0_f32;
            while pos < len {
                let in_period = phase % period;
                if in_period < dash_px {
                    let seg = (dash_px - in_period).min(len - pos);
                    let p0 = self.canvas.point([a[0] + ux * pos, a[1] + uy * pos]);
                    let p1 = self
                        .canvas
                        .point([a[0] + ux * (pos + seg), a[1] + uy * (pos + seg)]);
                    self.path.clear();
                    self.path.add_open_points(&[p0, p1]);
                    self.path.stroke_open(self.feather, &stroke, &mut self.mesh);
                    pos += seg;
                    phase += seg;
                } else {
                    let skip = (period - in_period).min(len - pos);
                    pos += skip;
                    phase += skip;
                }
            }
        }
    }

    fn dashed_cubic(
        &mut self,
        [p0, p1, p2, p3]: [[f32; 2]; 4],
        color: Color32,
        width: f32,
        dash_px: f32,
        gap_px: f32,
    ) {
        const STEPS: usize = 16;
        let mut pts = [[0.0_f32; 2]; STEPS + 1];
        for (i, slot) in pts.iter_mut().enumerate() {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            let b0 = u * u * u;
            let b1 = 3.0 * u * u * t;
            let b2 = 3.0 * u * t * t;
            let b3 = t * t * t;
            *slot = [
                b0 * p0[0] + b1 * p1[0] + b2 * p2[0] + b3 * p3[0],
                b0 * p0[1] + b1 * p1[1] + b2 * p2[1] + b3 * p3[1],
            ];
        }
        self.dashed_stroke(pts, color, width, dash_px, gap_px);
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

    /// Renders distinct semantic glyphs for all 5 [`KeyframeType`] classifications.
    fn key_typed(
        &mut self,
        point: [f32; 2],
        interpolation: Interpolation,
        key_type: KeyframeType,
        color: Color32,
        cutout: Color32,
        radius: f32,
    ) {
        let center = self.canvas.point(point);
        match key_type {
            KeyframeType::Keyframe => self.key(point, interpolation, color, radius),
            KeyframeType::Breakdown => {
                self.path.clear();
                self.path.add_circle(center, radius * 0.82);
                self.path.fill(self.feather, color, &mut self.mesh);
            }
            KeyframeType::Extreme => {
                let outer = diamond(center, radius * 1.12);
                self.polygon(&outer, color);
                if cutout != color {
                    let inner = diamond(center, radius * 0.52);
                    self.polygon(&inner, cutout);
                }
            }
            KeyframeType::Jitter => {
                // Emit 8 center-anchored convex triangles directly so the concave star
                // never relies on convex-only `Path::fill` fan triangulation.
                let star = four_point_star(center, radius * 1.15, radius * 0.42);
                let base = self.mesh.vertices.len() as u32;
                self.mesh.colored_vertex(center, color);
                for p in star {
                    self.mesh.colored_vertex(p, color);
                }
                for i in 0..8u32 {
                    self.mesh
                        .add_triangle(base, base + 1 + i, base + 1 + ((i + 1) % 8));
                }
            }
            KeyframeType::MovingHold => {
                self.mesh.add_colored_rect(
                    Rect::from_center_size(center, Vec2::splat(radius * 1.84)),
                    color,
                );
                if cutout != color {
                    self.mesh.add_colored_rect(
                        Rect::from_center_size(center, Vec2::splat(radius * 0.72)),
                        cutout,
                    );
                }
            }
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

fn four_point_star(center: Pos2, outer: f32, inner: f32) -> [Pos2; 8] {
    let diag = inner * core::f32::consts::FRAC_1_SQRT_2;
    [
        center + vec2(0.0, -outer),
        center + vec2(diag, -diag),
        center + vec2(outer, 0.0),
        center + vec2(diag, diag),
        center + vec2(0.0, outer),
        center + vec2(-diag, diag),
        center + vec2(-outer, 0.0),
        center + vec2(-diag, -diag),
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
    if !header.is_finite() || !header.is_positive() {
        let origin = pos2(header.left(), header.top());
        return Rect::from_min_max(origin, origin);
    }
    let panes = viewport.pane_y_ranges();
    let Some((top, bottom)) = panes.dopesheet.or(panes.graph).filter(|(t, b)| t < b) else {
        let origin = pos2(header.left(), header.top());
        return Rect::from_min_max(origin, origin);
    };
    let clipped = Rect::from_min_max(
        pos2(header.left(), header.top() + top),
        pos2(header.right(), header.top() + bottom),
    )
    .intersect(header);
    if !clipped.is_finite() || !clipped.is_positive() {
        let y = (header.top() + top).clamp(header.top(), header.bottom());
        return Rect::from_min_max(pos2(header.left(), y), pos2(header.right(), y));
    }
    clipped
}

/// The same header hit rectangles are used for painting and the widget's row controls.
#[derive(Clone, Copy)]
pub(crate) struct HeaderRowLayout {
    pub row: Rect,
    pub collapse: Option<Rect>,
    pub name: Rect,
    pub row_pin: Option<Rect>,
    pub pin: Option<Rect>,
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
    let pinnable = matches!(
        row.kind,
        VisibleTrackKind::Curve | VisibleTrackKind::Quat | VisibleTrackKind::Marker
    );
    let base_right = flags.map_or(header.right() - 4.0, |f| f[0].left() - 2.0);
    let pin = (pinnable && header.width() >= 166.0 && row.height_px >= 14.0).then(|| {
        Rect::from_center_size(
            pos2(base_right - 9.0, rect.center().y),
            vec2(16.0, row.height_px.min(20.0)),
        )
    });
    let row_pin = (header.width() >= 184.0 && row.height_px >= 14.0).then(|| {
        Rect::from_center_size(
            pos2(base_right - 27.0, rect.center().y),
            vec2(16.0, row.height_px.min(20.0)),
        )
    });
    let right = row_pin
        .map(|p| p.left() - 3.0)
        .or_else(|| pin.map(|p| p.left() - 3.0))
        .or_else(|| flags.map(|f| f[0].left() - 4.0))
        .unwrap_or(header.right() - 4.0);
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
        row_pin,
        pin,
        flags,
    }
}

/// Splits the Outliner rows viewport into `(sticky_clip, scroll_clip)` around `pinned_rows_height_px`.
pub(crate) fn header_row_clips(
    header: Rect,
    viewport: &Viewport2D,
    pinned_rows_height_px: f32,
) -> (Rect, Rect) {
    let full = header_rows_clip(header, viewport);
    let height = full.height();
    if !height.is_finite() || height <= 0.0 {
        let empty = Rect::from_min_max(full.min, pos2(full.right().max(full.left()), full.top()));
        return (empty, empty);
    }
    let pinned_h = if pinned_rows_height_px.is_finite() {
        pinned_rows_height_px.clamp(0.0, height.max(0.0))
    } else {
        0.0
    };
    let sticky_bottom = full.top() + pinned_h;
    let sticky = Rect::from_min_max(full.min, pos2(full.right(), sticky_bottom));
    let scroll = Rect::from_min_max(pos2(full.left(), sticky_bottom), full.max);
    (sticky, scroll)
}

pub(crate) fn render_headers(
    painter: &Painter,
    canvas: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
) {
    render_headers_with_state(painter, canvas, doc, viewport, snapshot, theme, None, None);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_headers_with_state(
    painter: &Painter,
    canvas: Rect,
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    snapshot: &TimelineViewSnapshot,
    theme: &TimelineTheme,
    outliner: Option<&OutlinerController>,
    renaming_track: Option<TrackId>,
) {
    let header = header_rect(canvas, viewport);
    if !header.is_finite() || !header.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(header);
    let primary_ruler = viewport.layout.ruler_height_px.min(header.height());
    let effective_ruler = viewport.effective_ruler_height_px().min(header.height());
    let secondary_h = (effective_ruler - primary_ruler).max(0.0);
    painter.rect_filled(header, 0, theme.canvas);
    let title_bar = Rect::from_min_size(header.min, vec2(header.width(), primary_ruler));
    painter.rect_filled(title_bar, 0, theme.header);
    painter.line_segment(
        [title_bar.left_bottom(), title_bar.right_bottom()],
        Stroke::new(
            1.0_f32,
            if secondary_h > 0.5 {
                alpha(theme.border, 0.55)
            } else {
                theme.border
            },
        ),
    );
    if primary_ruler >= 15.0 {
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
    if let Some(sec_mode) = viewport.secondary_ruler_mode
        && secondary_h > 0.5
    {
        let sec_bar = Rect::from_min_max(
            pos2(header.left(), header.top() + primary_ruler),
            pos2(header.right(), header.top() + effective_ruler),
        );
        painter.rect_filled(sec_bar, 0, theme.header);
        painter.rect_filled(sec_bar, 0, alpha(theme.canvas, 0.24));
        painter.line_segment(
            [sec_bar.left_bottom(), sec_bar.right_bottom()],
            Stroke::new(1.0_f32, theme.border),
        );
        if secondary_h >= 11.0 {
            let sec_label = match sec_mode {
                RulerMode::Seconds => "2ND · SECONDS",
                RulerMode::Frames => "2ND · FRAMES",
                RulerMode::Smpte { drop_frame: false } => "2ND · SMPTE",
                RulerMode::Smpte { drop_frame: true } => "2ND · SMPTE DF",
                RulerMode::Musical => "2ND · MUSICAL",
            };
            painter.text(
                pos2(header.left() + 10.0, sec_bar.center().y),
                Align2::LEFT_CENTER,
                sec_label,
                FontId::proportional(9.5),
                alpha(theme.muted_text, 0.85),
            );
        }
    }
    let full_rows_clip = header_rows_clip(header, viewport);
    let (sticky_clip, scroll_clip) =
        header_row_clips(header, viewport, snapshot.pinned_rows_height_px);
    let (pointer, pressed) = painter
        .ctx()
        .input(|i| (i.pointer.hover_pos(), i.pointer.primary_down()));
    let has_sticky = snapshot.pinned_rows_height_px > 0.5 && sticky_clip.height() > 0.5;
    let draw_header_rows = |band_clip: Rect, want_pinned: Option<bool>| {
        if !band_clip.is_positive() {
            return;
        }
        let rows_painter = painter.with_clip_rect(band_clip);
        for (index, &row) in snapshot.visible_rows.iter().enumerate() {
            if want_pinned.is_some_and(|want| row.row_pinned != want) {
                continue;
            }
            let Some(entry) = doc.track(row.track_id) else {
                continue;
            };
            let layout = header_row_layout(header, row);
            rows_painter.rect_filled(
                layout.row,
                0,
                theme.row_color(row, index, &snapshot.interaction),
            );
            if row.row_pinned {
                rows_painter.rect_filled(layout.row, 0, alpha(theme.selection, 0.045));
            }
            if row.inherited_muted || row.solo_dimmed {
                rows_painter.rect_filled(layout.row, 0, alpha(theme.canvas, 0.28));
            }
            // Left-edge 3px semantic ChannelRole / track accent bar
            let accent = theme.track_accent(&row);
            rows_painter.rect_filled(
                Rect::from_min_size(layout.row.min, vec2(3.0, layout.row.height())),
                0,
                if row.inherited_muted || row.solo_dimmed {
                    alpha(accent, 0.45)
                } else {
                    accent
                },
            );
            rows_painter.line_segment(
                [layout.row.left_bottom(), layout.row.right_bottom()],
                Stroke::new(1.0_f32, alpha(theme.border, 0.42)),
            );
            let rows_painter = rows_painter.with_clip_rect(layout.row.intersect(band_clip));
            let center = layout.row.center().y;
            if let Some(rect) = layout.collapse {
                let hovered = pointer
                    .is_some_and(|p| rect.contains(p) && rows_painter.clip_rect().contains(p));
                if hovered {
                    rows_painter.rect_filled(
                        rect.shrink(1.0),
                        4,
                        alpha(theme.selection, if pressed { 0.30 } else { 0.14 }),
                    );
                }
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
            if renaming_track != Some(row.track_id) {
                let name_painter = rows_painter.with_clip_rect(layout.name);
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
                if row.has_modifiers && name_right - layout.name.left() > 38.0 {
                    let badge = name_painter.text(
                        pos2(name_right - 1.0, center),
                        Align2::RIGHT_CENTER,
                        "fx",
                        FontId::monospace(10.0),
                        theme.modifier,
                    );
                    name_right = badge.left() - 4.0;
                }
                let name_left = layout.name.left() + 2.0;
                if name_right > name_left {
                    let raw_name = &entry.properties().name;
                    let name = if raw_name.is_empty() {
                        if row.kind == VisibleTrackKind::Group {
                            "Group"
                        } else {
                            "Track"
                        }
                    } else {
                        raw_name.as_str()
                    };
                    let text_color = if row.inherited_muted || row.solo_dimmed {
                        theme.muted_text
                    } else {
                        theme.text
                    };
                    let clipped = rows_painter.with_clip_rect(Rect::from_min_max(
                        pos2(name_left, layout.row.top()),
                        pos2(name_right, layout.row.bottom()),
                    ));
                    if let Some((m_start, m_end)) = row.name_match
                        && !raw_name.is_empty()
                        && (m_start as usize) < (m_end as usize)
                        && (m_end as usize) <= name.len()
                        && name.is_char_boundary(m_start as usize)
                        && name.is_char_boundary(m_end as usize)
                    {
                        let (s, e) = (m_start as usize, m_end as usize);
                        let mut job = LayoutJob::default();
                        let base_fmt = TextFormat {
                            font_id: FontId::proportional(12.0),
                            color: text_color,
                            ..Default::default()
                        };
                        let hi_fmt = TextFormat {
                            font_id: FontId::proportional(12.0),
                            color: theme.text,
                            background: theme.search_highlight,
                            ..Default::default()
                        };
                        if s > 0 {
                            job.append(&name[..s], 0.0, base_fmt.clone());
                        }
                        job.append(&name[s..e], 0.0, hi_fmt);
                        if e < name.len() {
                            job.append(&name[e..], 0.0, base_fmt);
                        }
                        let galley = clipped.layout_job(job);
                        let pos = pos2(name_left, center - galley.size().y * 0.5);
                        clipped.galley(pos, galley, text_color);
                    } else {
                        clipped.text(
                            pos2(name_left, center),
                            Align2::LEFT_CENTER,
                            name,
                            FontId::proportional(12.0),
                            text_color,
                        );
                    }
                }
            }
            // Sticky top-row pin toggle icon (distinct bar + upward arrow glyph)
            if let Some(row_pin_rect) = layout.row_pin {
                let pinned = row.row_pinned;
                let hovered = pointer.is_some_and(|p| {
                    row_pin_rect.contains(p) && rows_painter.clip_rect().contains(p)
                });
                if pinned || hovered {
                    rows_painter.rect_filled(
                        row_pin_rect.shrink(1.0),
                        3,
                        alpha(theme.selection, if pinned { 0.24 } else { 0.14 }),
                    );
                }
                let icon_color = if pinned {
                    theme.selection
                } else if hovered {
                    theme.text
                } else {
                    alpha(theme.muted_text, 0.50)
                };
                let c = row_pin_rect.center();
                rows_painter.line_segment(
                    [c + vec2(-3.8, -3.5), c + vec2(3.8, -3.5)],
                    Stroke::new(1.3, icon_color),
                );
                let tri = vec![c + vec2(0.0, -2.0), c + vec2(3.2, 3.0), c + vec2(-3.2, 3.0)];
                if pinned {
                    rows_painter.add(Shape::convex_polygon(tri, icon_color, Stroke::NONE));
                } else {
                    rows_painter.add(Shape::closed_line(tri, Stroke::new(1.1, icon_color)));
                }
            }
            // Curve Pin / Marker Ruler Pin button
            if let Some(pin_rect) = layout.pin {
                let pinned = match row.kind {
                    VisibleTrackKind::Curve | VisibleTrackKind::Quat => row.curve_pinned,
                    VisibleTrackKind::Marker => row.ruler_pinned,
                    _ => false,
                };
                let hovered = pointer
                    .is_some_and(|p| pin_rect.contains(p) && rows_painter.clip_rect().contains(p));
                let active_color = match row.kind {
                    VisibleTrackKind::Marker => theme.marker,
                    _ => theme.selection,
                };
                if pinned || hovered {
                    rows_painter.rect_filled(
                        pin_rect.shrink(1.0),
                        3,
                        alpha(active_color, if pinned { 0.24 } else { 0.14 }),
                    );
                }
                let icon_color = if pinned {
                    active_color
                } else if hovered {
                    theme.text
                } else {
                    alpha(theme.muted_text, 0.55)
                };
                let c = pin_rect.center();
                let pts = diamond(c, 3.6);
                if pinned {
                    rows_painter.add(Shape::convex_polygon(
                        pts.to_vec(),
                        icon_color,
                        Stroke::NONE,
                    ));
                } else {
                    rows_painter.add(Shape::closed_line(
                        pts.to_vec(),
                        Stroke::new(1.1, icon_color),
                    ));
                }
            }
            if let Some(rects) = layout.flags {
                let flags = [
                    (
                        OutlinerFlag::Muted,
                        "M",
                        outliner
                            .and_then(|o| {
                                o.painted_flag_override(row.track_id, OutlinerFlag::Muted)
                            })
                            .unwrap_or(row.muted),
                        row.inherited_muted,
                        theme.mute_active,
                    ),
                    (
                        OutlinerFlag::Solo,
                        "S",
                        outliner
                            .and_then(|o| o.painted_flag_override(row.track_id, OutlinerFlag::Solo))
                            .unwrap_or(row.solo),
                        false,
                        theme.solo_active,
                    ),
                    (
                        OutlinerFlag::Locked,
                        "L",
                        outliner
                            .and_then(|o| {
                                o.painted_flag_override(row.track_id, OutlinerFlag::Locked)
                            })
                            .unwrap_or(row.locked),
                        row.effective_locked,
                        theme.lock_active,
                    ),
                ];
                for (rect, (_flag, label, enabled, inherited, active_color)) in
                    rects.into_iter().zip(flags)
                {
                    let hovered = pointer
                        .is_some_and(|p| rect.contains(p) && rows_painter.clip_rect().contains(p));
                    if enabled || hovered {
                        let fill = if enabled {
                            alpha(active_color, if hovered { 0.34 } else { 0.24 })
                        } else {
                            alpha(theme.selection, if pressed { 0.28 } else { 0.14 })
                        };
                        rows_painter.rect_filled(rect.shrink(1.0), 4, fill);
                    }
                    let text_color = if enabled {
                        active_color
                    } else if inherited {
                        alpha(active_color, 0.55)
                    } else {
                        theme.muted_text
                    };
                    rows_painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        label,
                        FontId::proportional(10.0),
                        text_color,
                    );
                }
            }
        }
    };
    if has_sticky {
        draw_header_rows(scroll_clip, Some(false));
        draw_header_rows(sticky_clip, Some(true));
        let full_painter = painter.with_clip_rect(full_rows_clip);
        let divider_y = sticky_clip.bottom();
        if scroll_clip.height() > 0.0 {
            full_painter.rect_filled(
                Rect::from_min_max(
                    pos2(header.left(), divider_y),
                    pos2(
                        header.right(),
                        (divider_y + 3.0).min(full_rows_clip.bottom()),
                    ),
                ),
                0,
                alpha(theme.canvas, 0.30),
            );
        }
        full_painter.line_segment(
            [
                pos2(header.left(), divider_y),
                pos2(header.right(), divider_y),
            ],
            Stroke::new(1.25_f32, alpha(theme.border, 0.95)),
        );
    } else {
        draw_header_rows(full_rows_clip, None);
    }
    painter.line_segment(
        [header.right_top(), header.right_bottom()],
        Stroke::new(1.0_f32, theme.border),
    );
}

fn is_track_row_pinned(snapshot: &TimelineViewSnapshot, track_id: TrackId) -> bool {
    snapshot.pinned_rows_height_px > 0.0
        && snapshot
            .visible_rows
            .iter()
            .any(|r| r.row_pinned && r.track_id == track_id)
}

fn is_row_index_pinned(snapshot: &TimelineViewSnapshot, row_index: u32) -> bool {
    snapshot.pinned_rows_height_px > 0.0
        && snapshot
            .visible_rows
            .iter()
            .any(|r| r.row_pinned && r.row_index == row_index)
}

fn format_signed_delta_ticks<const N: usize>(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    sign: &str,
    abs_ticks: u128,
    out: &mut StackLabel<N>,
) {
    let timebase = doc.timebase();
    let rate = timebase.ticks_per_second;
    if rate <= 0 {
        let _ = write!(out, "{sign}{abs_ticks}t");
        return;
    }
    let rate_u = rate as u128;
    if viewport.ruler_mode.resolve_for_timebase(timebase) == RulerMode::Frames {
        let num = u128::from(timebase.frame_rate.num());
        let den = u128::from(timebase.frame_rate.den());
        if let Some(denom) = rate_u.checked_mul(den)
            && let Some(prod) = abs_ticks.checked_mul(num)
        {
            let frames = prod.saturating_add(denom / 2) / denom;
            let _ = write!(out, "{sign}{frames}f");
            return;
        }
        let _ = write!(out, "{sign}{abs_ticks}t");
    } else {
        let mut whole = abs_ticks / rate_u;
        let rem = abs_ticks % rate_u;
        let mut fraction = ((rem * 1_000_000_000) + (rate_u / 2)) / rate_u;
        if fraction == 1_000_000_000 {
            whole += 1;
            fraction = 0;
        }
        if fraction == 0 {
            let _ = write!(out, "{sign}{whole}s");
        } else {
            let mut digits = 9usize;
            while fraction.is_multiple_of(10) {
                fraction /= 10;
                digits -= 1;
            }
            let _ = write!(out, "{sign}{whole}.{fraction:0digits$}s");
        }
    }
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
                batch.dashed_stroke(
                    [[x, 70.], [x + 24., 70.]],
                    theme.extrapolated_dash,
                    1.4,
                    6.0,
                    4.0,
                );
            }
            assert!(batch.mesh.is_valid() && !batch.mesh.is_empty());
        };
        draw();
        assert_eq!(allocation_counter::measure(draw).bytes_total, 0);
    });
    output.textures_delta.clear();
}
