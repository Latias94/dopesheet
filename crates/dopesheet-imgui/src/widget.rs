use dear_imgui_rs::{
    InvisibleButtonMouseButtons, InvisibleButtonOptions, ItemHoveredFlags, MouseButton, StyleColor,
    Ui,
};
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::InputChanges;
use dopesheet::interaction::{InputOutcome, PlayState};
use dopesheet::nle::PlanResult;
use dopesheet::time::TickRange;
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{ViewMode, YAxisMode};
use dopesheet::{DopesheetWorkspace, MultiViewHost, SessionId};

use crate::context_menu::ContextMenuState;
use crate::draw::{Canvas, PayloadLabel};
use crate::input::{CanvasInput, advance_playback};
use crate::outliner::track_headers;
use crate::{ClipContentPainter, StackLabel, TimelineTheme, format_playhead_readout};
use dopesheet::TimelineEditor;
use dopesheet::view::Viewport2D;

/// Presentation options. The workspace owns view mode, zoom, and transport.
#[derive(Clone, Copy, Debug)]
pub struct TimelineWidgetConfig {
    pub theme: TimelineTheme,
    pub track_header_width: f32,
    /// Range used when Loop is first enabled. Defaults to the visible time window.
    pub loop_range: Option<TickRange>,
    /// Resolves host-owned clip or marker payloads to display names.
    pub payload_label: Option<PayloadLabel>,
}

impl Default for TimelineWidgetConfig {
    fn default() -> Self {
        Self {
            theme: TimelineTheme::default(),
            track_header_width: 220.0,
            loop_range: None,
            payload_label: None,
        }
    }
}

/// Effects produced in one frame. The workspace already applied any committed edits.
#[derive(Clone, Debug, Default)]
pub struct TimelineWidgetOutput {
    pub canvas_hovered: bool,
    pub needs_redraw: bool,
    pub needs_tick: bool,
    /// Latest transport traversal or seek, for hosts that sample on playback.
    pub playback_interval: Option<EvalInterval>,
    /// Traversals and seeks in input order, including multiple events per frame.
    pub playback_intervals: dopesheet::PlaybackIntervals,
    pub changes: InputChanges,
    /// Union of all layers projected during this frame.
    pub updated_layers: dopesheet::UpdatedLayers,
    /// Revisions and row layout consumed by the last successful projection.
    pub layer_revisions: dopesheet::LayerRevisions,
    pub header_rows_revision: u64,
    pub row_metrics: dopesheet::view::RowMetrics,
    /// Net pointer capture transition across the entire frame.
    pub capture: dopesheet::CaptureEffect,
    /// Last successful publication in this frame, retained across subsequent input.
    pub committed: Option<dopesheet::CommitSummary>,
    pub view_stamp: Option<dopesheet::view::ViewStamp>,
    pub snapshot_identity: Option<dopesheet::view::SnapshotIdentity>,
    /// Publication consumed by the last successful projection.
    pub change_cursor: u64,
    pub captured_button: Option<dopesheet::interaction::PointerButton>,
}

impl TimelineWidgetOutput {
    fn finish_capture(
        &mut self,
        target: &mut TimelineEditor<'_>,
        start: Option<dopesheet::interaction::PointerButton>,
    ) {
        use dopesheet::CaptureEffect;
        let pending = target.take_pending_capture_release();
        self.captured_button = target.captured_button();
        self.capture = match (pending, self.captured_button) {
            (CaptureEffect::Release(button), None) => CaptureEffect::Release(button),
            (_, end) => CaptureEffect::from_transition(start, end),
        };
    }

    fn project(&mut self, editor: &mut TimelineEditor<'_>) -> dopesheet::Result<()> {
        let (layers, snapshot) = editor.update_snapshot()?;
        self.updated_layers.or_assign(layers);
        self.layer_revisions = snapshot.layer_revisions;
        self.view_stamp = snapshot.view_stamp;
        self.snapshot_identity = snapshot.identity;
        self.change_cursor = snapshot.identity.map_or(0, |id| id.publish_rev);
        self.header_rows_revision = editor.header_rows_revision();
        self.row_metrics = editor.header_row_metrics();
        Ok(())
    }

    pub(crate) fn accept(&mut self, outcome: &InputOutcome) {
        self.needs_redraw |= outcome.needs_redraw;
        self.needs_tick = outcome.needs_tick;
        self.changes.or_assign(outcome.changes);
        self.captured_button = outcome.captured_button;
        if outcome.committed.is_some() {
            self.committed.clone_from(&outcome.committed);
        }
        if let Some(interval) = outcome.playback_interval {
            self.playback_intervals.push(interval);
            self.playback_interval = outcome.playback_interval;
        }
    }
}

/// Per-view Dear `ImGui` input state. Keep one instance alongside each workspace.
#[derive(Debug, Default)]
pub struct TimelineWidget {
    input: CanvasInput,
    context_menu: ContextMenuState,
    y_mode: YAxisMode,
    split_ratio: Option<f32>,
    resizing: Option<Divider>,
    configured_width: Option<f32>,
    header_width: f32,
    filter_scratch: dopesheet::view::TrackFilter,
}

#[derive(Debug, Clone, Copy)]
enum Divider {
    Header(f32),
    Split(f32),
}

impl Divider {
    // Store the distance from the press to the line to avoid a jump on grab.
    fn hit(view: &Viewport2D, x: f32, y: f32) -> Option<Self> {
        let width = view.layout.header_width_px;
        if width > 0.0 && (x - width).abs() <= 4.0 {
            return Some(Self::Header(x - width));
        }
        if x >= width && matches!(view.mode, ViewMode::Split { .. }) {
            let (top, bottom) = view.pane_y_ranges().graph?;
            if bottom > top && (y - top).abs() <= 4.0 {
                return Some(Self::Split(y - top));
            }
        }
        None
    }

    fn drag(
        self,
        target: &mut TimelineEditor<'_>,
        x: f32,
        y: f32,
        width: f32,
    ) -> dopesheet::Result<f32> {
        let view = target.session().viewport;
        let ruler = view.layout.ruler_height_px;
        match self {
            Self::Header(offset) => {
                return Ok((x - offset)
                    .clamp(120.0, (width * 0.48).max(120.0))
                    .min(width - 1.0));
            }
            Self::Split(offset) if view.canvas_px.1 > ruler => {
                let ratio = Viewport2D::clamp_split_ratio(
                    (y - offset - ruler) / (view.canvas_px.1 - ruler),
                );
                target.mutate_viewport(|v| {
                    if let ViewMode::Split { split_ratio, .. } = &mut v.mode {
                        *split_ratio = ratio;
                    }
                })?;
            }
            Self::Split(_) => {}
        }
        Ok(view.layout.header_width_px)
    }
}

// Reconcile externally supplied modes before playback, readout or input validates the viewport.
fn reconcile_modes(editor: &mut TimelineEditor<'_>) -> dopesheet::Result<bool> {
    let viewport = editor.session().viewport;
    let ruler = viewport
        .ruler_mode
        .resolve_for_timebase(editor.doc().timebase());
    let mut mode = viewport.mode;
    if let ViewMode::Split { split_ratio, .. } = &mut mode {
        *split_ratio = Viewport2D::clamp_split_ratio(*split_ratio);
    }
    if mode == viewport.mode && ruler == viewport.ruler_mode {
        return Ok(false);
    }
    editor.mutate_viewport(|view| {
        view.mode = mode;
        view.ruler_mode = ruler;
    })
}

impl TimelineWidget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the current window's remaining content. Give each instance a unique `ImGui` `id`.
    pub fn show(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut DopesheetWorkspace,
        config: &TimelineWidgetConfig,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_with_painter(ui, id, ws, config, None)
    }

    /// Shows a single-view timeline with optional host-drawn clip contents.
    pub fn show_with_painter(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut DopesheetWorkspace,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_view(ui, id, TimelineEditor::Workspace(ws), config, painter)
    }

    /// Shows a controlled pane whose transport is advanced once per frame by the host.
    pub fn show_pane(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
        config: &TimelineWidgetConfig,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_pane_with_painter(ui, id, host, pane, config, None)
    }

    /// Shows a controlled pane with optional host-drawn clip contents. Call
    /// [`MultiViewHost::step_playback`] once per frame before drawing the panes.
    pub fn show_pane_with_painter(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_view(ui, id, host.editor(pane)?, config, painter)
    }

    fn show_view(
        &mut self,
        ui: &Ui,
        id: &str,
        mut ws: TimelineEditor<'_>,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
    ) -> PlanResult<TimelineWidgetOutput> {
        let _scope = ui.push_id(id);
        // Toolbar and outliner commands can publish outside the input event loop.
        let stamp = ws.stamp();
        let before = ws.session().revisions();
        let old = ws.session().viewport;
        let playback = ws.playback();
        let preview = ws.doc().active_preview_stamp();
        // Input dispatch can consume a release queued by another pane.
        let start_button = match ws.take_pending_capture_release() {
            dopesheet::CaptureEffect::Release(button) => Some(button),
            _ => ws.captured_button(),
        };
        let mut out = TimelineWidgetOutput {
            needs_redraw: reconcile_modes(&mut ws)?,
            ..Default::default()
        };
        if let TimelineEditor::Workspace(workspace) = &mut ws {
            advance_playback(ui, workspace, &mut out)?;
        }
        self.toolbar(ui, &mut ws, config, &mut out)?;
        if config.track_header_width > 0.0 {
            let current = &ws.session().track_filter;
            self.filter_scratch
                .name_query
                .clone_from(&current.name_query);
            self.filter_scratch.animated_only = current.animated_only;
            self.filter_scratch.selected_only = current.selected_only;
            if filter_bar(ui, &mut self.filter_scratch) {
                self.input.cancel(&mut ws, &mut out)?;
                out.needs_redraw |= ws.set_track_filter(self.filter_scratch.clone())?;
            }
        }
        self.show_canvas(
            ui,
            &mut ws,
            ui.content_region_avail(),
            config,
            painter,
            &mut out,
        )?;
        let after = ws.session().revisions();
        let new = ws.session().viewport;
        out.changes.or_assign(InputChanges {
            document_changed: stamp != ws.stamp(),
            selection_changed: before.selection != after.selection,
            viewport_changed: old != new,
            zoom_changed: new.zoom_changed_from(&old),
            scroll_changed: old.scroll_y_px.to_bits() != new.scroll_y_px.to_bits(),
            visibility_changed: before.visibility != after.visibility,
            playhead_changed: before.playhead != after.playhead,
            playback_changed: playback.state != ws.playback().state
                || playback.loop_mode != ws.playback().loop_mode,
            preview_changed: preview != ws.doc().active_preview_stamp(),
            overlay_changed: before.overlay != after.overlay,
        });
        out.finish_capture(&mut ws, start_button);
        out.needs_tick = ws.session().playback.state == PlayState::Playing;
        Ok(out)
    }

    /// Releases input capture and cancels a live edit when the host hides the widget.
    pub fn cancel_input(&mut self, ws: &mut DopesheetWorkspace) -> PlanResult<()> {
        self.resizing = None;
        self.context_menu.close();
        self.input.cancel(
            &mut TimelineEditor::Workspace(ws),
            &mut TimelineWidgetOutput::default(),
        )
    }

    /// Releases input capture and cancels a live edit in a controlled pane.
    pub fn cancel_pane_input(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> PlanResult<()> {
        self.resizing = None;
        self.context_menu.close();
        self.input.cancel(
            &mut host.editor(pane)?,
            &mut TimelineWidgetOutput::default(),
        )
    }

    fn toolbar(
        &mut self,
        ui: &Ui,
        ws: &mut TimelineEditor<'_>,
        config: &TimelineWidgetConfig,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let mut toolbar = Toolbar::new(ui);
        let transport = ui.begin_disabled_with_cond(
            !ws.edit_capabilities()
                .contains(dopesheet::EditCapabilities::TRANSPORT),
        );
        let playing = ws.session().playback.state == PlayState::Playing;
        toolbar.item(60.0);
        if toggle(
            ui,
            if playing { "Pause" } else { "Play" },
            playing,
            60.0,
            "Play / Pause (Space)",
        ) {
            ws.toggle_playback();
            out.needs_redraw = true;
        }
        toolbar.item(52.0);
        if ui.button_with_size("Stop", [52.0, 0.0]) {
            self.input.cancel(ws, out)?;
            out.accept(&ws.stop()?);
        }
        tooltip(ui, "Stop and rewind to the first item");
        toolbar.item(50.0);
        let range = ws.session().playback.loop_mode.range();
        if toggle(ui, "Loop", range.is_some(), 50.0, "Loop playback") {
            ws.toggle_loop(config.loop_range);
            out.needs_redraw = true;
        }
        drop(transport);
        toolbar.item(108.0);
        let mut readout = StackLabel::<64>::new();
        format_playhead_readout(
            ws.doc().timebase(),
            ws.session().viewport.ruler_mode,
            ws.session().playback.playhead,
            &mut readout,
        );
        let [x, y] = ui.cursor_screen_pos();
        let height = ui.frame_height();
        ui.dummy([108.0, height]);
        ui.with_window_draw_list(|draw| {
            let _clip = draw.push_clip_rect([x, y], [x + 108.0, y + height], true);
            // Hosts can replace the default fixed-width font. Keep digit columns
            // aligned to the right edge even with proportional numerals.
            let digit_width = ui.calc_text_size("0")[0];
            let mut right = x + 108.0;
            let top = y + (height - ui.text_line_height()) * 0.5;
            for ch in readout.as_str().chars().rev() {
                let mut bytes = [0; 4];
                let glyph = ch.encode_utf8(&mut bytes);
                let width = ui.calc_text_size(&*glyph)[0];
                let advance = if ch.is_ascii_digit() {
                    digit_width
                } else {
                    width
                };
                right -= advance;
                draw.add_text(
                    [right + (advance - width) * 0.5, top],
                    config.theme.playhead,
                    glyph,
                );
                if right < x {
                    break;
                }
            }
        });
        toolbar.item(50.0);
        history_button(ui, ws, true, out)?;
        toolbar.item(50.0);
        history_button(ui, ws, false, out)?;
        self.view_controls(&mut toolbar, ws, out)?;
        let snap = &mut ws.session_mut().snap_config;
        for (label, enabled) in [
            ("Time Snap", &mut snap.enabled_time),
            ("Value Snap", &mut snap.enabled_value),
        ] {
            toolbar.item(84.0);
            if toggle(ui, label, *enabled, 84.0, label) {
                *enabled = !*enabled;
                out.needs_redraw = true;
            }
        }
        toolbar.item(60.0);
        let disabled = ui.begin_disabled_with_cond(
            !ws.edit_capabilities()
                .contains(dopesheet::EditCapabilities::KEY_EDIT),
        );
        let cage = ws.session().retime_cage_enabled;
        if toggle(
            ui,
            "Retime",
            cage,
            60.0,
            "Show the retime cage for selected keys",
        ) {
            out.needs_redraw |= ws.set_retime_cage_enabled(!cage)?;
        }
        drop(disabled);
        toolbar.item(66.0);
        if ui.button_with_size("Fit All", [66.0, 0.0]) {
            self.input.cancel(ws, out)?;
            out.needs_redraw |= ws.frame_all()?;
        }
        tooltip(
            ui,
            "Frame the entire timeline (Shift+F frames the selection by default)",
        );
        Ok(())
    }

    fn view_controls(
        &mut self,
        toolbar: &mut Toolbar<'_>,
        ws: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let mut view = match ws.session().viewport.mode {
            ViewMode::GraphEditor { y_mode } => {
                self.y_mode = y_mode;
                1
            }
            ViewMode::Split {
                split_ratio,
                y_mode,
            } => {
                self.split_ratio = Some(split_ratio);
                self.y_mode = y_mode;
                2
            }
            _ => 0,
        };
        let view_changed = toolbar.combo(
            68.0,
            "##view",
            &mut view,
            &["Dope", "Graph", "Split"],
            "View layout",
        );
        let mut axis = match self.y_mode {
            YAxisMode::Normalized => 1,
            YAxisMode::GroupedByUnit => 2,
            _ => 0,
        };
        let axis_changed = toolbar.combo(
            65.0,
            "##axis",
            &mut axis,
            &["Raw", "Norm", "Unit"],
            "Graph Y-axis scaling",
        );
        if view_changed || axis_changed {
            self.input.cancel(ws, out)?;
            self.y_mode = [
                YAxisMode::Raw,
                YAxisMode::Normalized,
                YAxisMode::GroupedByUnit,
            ][axis];
            out.needs_redraw |= ws.set_view_mode(match view {
                1 => ViewMode::GraphEditor {
                    y_mode: self.y_mode,
                },
                2 => ViewMode::Split {
                    split_ratio: self.split_ratio.unwrap_or(0.48),
                    y_mode: self.y_mode,
                },
                _ => ViewMode::DopeSheet,
            })?;
        }
        let modes = [
            RulerMode::Seconds,
            RulerMode::Frames,
            RulerMode::Smpte { drop_frame: false },
            RulerMode::Musical,
            RulerMode::Smpte { drop_frame: true },
        ];
        let labels = ["Sec", "Frames", "SMPTE", "Musical", "SMPTE DF"];
        let df = RulerMode::Smpte { drop_frame: true };
        let count = if df.resolve_for_timebase(ws.doc().timebase()) == df {
            5
        } else {
            4
        };
        let mut ruler = modes
            .iter()
            .position(|&mode| mode == ws.session().viewport.ruler_mode)
            .unwrap_or_default();
        if toolbar.combo(
            89.0,
            "##ruler",
            &mut ruler,
            &labels[..count],
            "Ruler time units",
        ) {
            out.needs_redraw |= ws.set_ruler_mode(modes[ruler])?;
        }
        Ok(())
    }

    pub(crate) fn show_canvas(
        &mut self,
        ui: &Ui,
        ws: &mut TimelineEditor<'_>,
        size: [f32; 2],
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let [width, height] = size.map(|side| if side.is_finite() { side.max(1.0) } else { 1.0 });
        if self.configured_width != Some(config.track_header_width) {
            self.configured_width = Some(config.track_header_width);
            self.header_width = config.track_header_width;
        }
        let mut headers = self
            .header_width
            .max(0.0)
            .min((width - 1.0).min((width * 0.48).max(120.0)));
        let origin = ui.cursor_screen_pos();
        let view = &mut ws.session_mut().viewport;
        view.canvas_px = (width - headers, height);
        view.layout.header_width_px = headers;
        let [mx, my] = ui.mouse_pos();
        let (x, y) = (mx - origin[0], my - origin[1]);
        let pressed = ui.is_mouse_clicked(MouseButton::Left);
        if !ui.is_window_focused() || !ui.is_mouse_pos_valid() {
            self.resizing = None;
        }
        let hovered = if ui.is_window_hovered()
            && (0.0..=width).contains(&x)
            && (0.0..=height).contains(&y)
            && (pressed || (!ui.is_any_item_active() && ws.captured_button().is_none()))
        {
            Divider::hit(&ws.session().viewport, x, y)
        } else {
            None
        };
        if pressed && let Some(divider) = hovered {
            self.input.cancel(ws, out)?;
            self.resizing = Some(divider);
        }
        let divider = self.resizing.or(hovered);
        if let Some(drag) = self.resizing {
            headers = drag.drag(ws, x, y, width)?;
            if matches!(drag, Divider::Header(_)) {
                self.header_width = headers;
            }
            out.needs_redraw = true;
        }
        if !ui.is_mouse_down(MouseButton::Left) {
            self.resizing = None;
        }
        let canvas_origin = [origin[0] + headers, origin[1]];
        let viewport = &mut ws.session_mut().viewport;
        viewport.canvas_px = (width - headers, height);
        viewport.layout.header_width_px = headers;
        ui.set_cursor_screen_pos(canvas_origin);
        ui.invisible_button_options(
            "##dopesheet-canvas",
            [width - headers, height],
            InvisibleButtonOptions::new().mouse_buttons(
                InvisibleButtonMouseButtons::LEFT | InvisibleButtonMouseButtons::MIDDLE,
            ),
        );
        out.canvas_hovered = divider.is_none() && ui.is_item_hovered();
        self.input.update(ui, ws, canvas_origin, out)?;
        if out.canvas_hovered
            && ui.is_mouse_clicked(MouseButton::Right)
            && !self.input.has_capture()
        {
            let [x, y] = ui.mouse_pos();
            let local_px = (x - canvas_origin[0], y - canvas_origin[1]);
            if self.context_menu.open(ws.doc(), ws.session(), local_px)? {
                ui.open_popup("##timeline-context");
            }
        }
        if headers > 0. {
            let [x, y] = ui.mouse_pos();
            let wheel = ui.io().mouse_wheel();
            if wheel != 0.
                && ui.is_window_hovered()
                && x >= origin[0]
                && x < canvas_origin[0]
                && y >= origin[1]
                && y < origin[1] + height
            {
                let changed = ws.scroll_tracks_wheel(-wheel * 40.)?;
                out.needs_redraw |= changed;
                out.changes.viewport_changed |= changed;
            }
        }
        out.project(ws)?;
        let row_action = ui.with_window_draw_list(|draw| {
            let canvas = Canvas {
                draw,
                origin: canvas_origin,
                theme: &config.theme,
            };
            canvas.render(
                ui,
                &ws.session().viewport,
                ws.doc(),
                ws.snapshot(),
                config.payload_label,
                painter,
            );
            if let Some(divider) = divider {
                use dear_imgui_rs::MouseCursor;
                match divider {
                    Divider::Header(_) => {
                        ui.set_mouse_cursor(Some(MouseCursor::ResizeEW));
                        canvas.line([0.0, 0.0], [0.0, height], config.theme.snap, 1.0);
                    }
                    Divider::Split(_) => {
                        ui.set_mouse_cursor(Some(MouseCursor::ResizeNS));
                        if let Some((top, _)) = ws.session().viewport.pane_y_ranges().graph {
                            canvas.line([0.0, top], [width - headers, top], config.theme.snap, 1.0);
                        }
                    }
                }
            }
            if headers > 0.0 {
                let action = track_headers(
                    ui,
                    Canvas { origin, ..canvas },
                    headers,
                    ws,
                    ws.header_rows(),
                );
                ui.set_cursor_screen_pos([origin[0], origin[1] + height]);
                ui.dummy([0.0, 0.0]);
                action
            } else {
                None
            }
        });
        let mut changed = false;
        if let Some(action) = row_action {
            let outcome = ws.execute_outliner_command(action)?;
            changed |= outcome.needs_redraw;
            out.accept(&outcome);
        }
        let stamp = ws.stamp();
        changed |= self.context_menu.show_popup(ui, ws)?;
        if stamp != ws.stamp() {
            out.committed = ws.last_commit().cloned();
        }
        if changed {
            out.project(ws)?;
            out.needs_redraw = true;
        }
        Ok(())
    }
}

fn history_button(
    ui: &Ui,
    ws: &mut TimelineEditor<'_>,
    undo: bool,
    out: &mut TimelineWidgetOutput,
) -> PlanResult<()> {
    let (button, label) = if undo {
        ("Undo", ws.undo_label())
    } else {
        ("Redo", ws.redo_label())
    };
    let clicked = {
        let _disabled = ui.begin_disabled_with_cond(label.is_none());
        let clicked = ui.button_with_size(button, [50.0, 0.0]);
        tooltip(
            ui,
            label.unwrap_or(if undo {
                "Nothing to undo"
            } else {
                "Nothing to redo"
            }),
        );
        clicked
    };
    if clicked {
        use dopesheet::TimelineCommand;
        let command = if undo {
            TimelineCommand::Undo
        } else {
            TimelineCommand::Redo
        };
        out.accept(&ws.execute_command(command)?);
    }
    Ok(())
}

fn filter_bar(ui: &Ui, filter: &mut dopesheet::view::TrackFilter) -> bool {
    let mut toolbar = Toolbar::new(ui);

    let search_width = toolbar.width.clamp(1.0, 184.0);
    toolbar.item(search_width);
    ui.set_next_item_width(search_width);
    let mut changed = ui
        .input_text("##track-search", &mut filter.name_query)
        .hint("Search tracks")
        .build();
    toolbar.item(43.0);
    if toggle(
        ui,
        "Anim",
        filter.animated_only,
        43.0,
        "Show animated tracks",
    ) {
        filter.animated_only = !filter.animated_only;
        changed = true;
    }
    toolbar.item(37.0);
    if toggle(
        ui,
        "Sel",
        filter.selected_only,
        37.0,
        "Show selected tracks",
    ) {
        filter.selected_only = !filter.selected_only;
        changed = true;
    }
    changed
}

fn toggle(ui: &Ui, label: &str, on: bool, width: f32, hint: &str) -> bool {
    let _active = on.then(|| ui.push_style_color(StyleColor::Button, [0.19, 0.31, 0.40, 1.0]));
    let clicked = ui.button_with_size(label, [width, 0.0]);
    tooltip(ui, hint);
    clicked
}

pub(crate) fn tooltip(ui: &Ui, text: &str) {
    if ui.is_item_hovered_with_flags(
        ItemHoveredFlags::ALLOW_WHEN_DISABLED | ItemHoveredFlags::DELAY_SHORT,
    ) {
        ui.set_tooltip(text);
    }
}

struct Toolbar<'a> {
    ui: &'a Ui,
    start: f32,
    used: f32,
    width: f32,
}

impl<'a> Toolbar<'a> {
    fn new(ui: &'a Ui) -> Self {
        Self {
            ui,
            start: ui.cursor_pos()[0],
            used: 0.0,
            width: ui.content_region_avail()[0],
        }
    }

    fn item(&mut self, width: f32) {
        let spacing = 6.0;
        if self.used > 0.0 && self.used + spacing + width <= self.width {
            self.ui
                .same_line_with_spacing(self.start + self.used, spacing);
            self.used += spacing + width;
        } else {
            self.used = width;
        }
    }

    fn combo(
        &mut self,
        width: f32,
        id: &str,
        index: &mut usize,
        options: &[&str],
        hint: &str,
    ) -> bool {
        self.item(width);
        self.ui.set_next_item_width(width);
        let changed = self.ui.combo_simple_string(id, index, options);
        tooltip(self.ui, hint);
        changed
    }
}

#[test]
fn widget_output_keeps_playback_and_seek_inline() {
    let event = |tick: i64| InputOutcome {
        playback_interval: Some(EvalInterval {
            start: dopesheet::Tick(tick).into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let alloc = allocation_counter::measure(|| {
        for i in 0..64 {
            let mut frame = TimelineWidgetOutput::default();
            frame.accept(&event(i));
            assert_eq!(frame.playback_intervals.len(), 1);
            frame.accept(&event(i + 1));
            assert_eq!(
                frame.clone().playback_intervals.as_slice(),
                &[
                    event(i).playback_interval.unwrap(),
                    event(i + 1).playback_interval.unwrap()
                ]
            );
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    let mut frame = TimelineWidgetOutput::default();
    for i in 0..5 {
        frame.accept(&event(i));
    }
    for (i, interval) in frame.playback_intervals.iter().enumerate() {
        assert_eq!(Some(*interval), event(i as i64).playback_interval);
    }
    assert_eq!(frame.playback_intervals.len(), 5);
}
