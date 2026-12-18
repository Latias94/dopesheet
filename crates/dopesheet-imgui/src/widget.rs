use dear_imgui_rs::{
    InvisibleButtonMouseButtons, InvisibleButtonOptions, ItemHoveredFlags, MouseButton, StyleColor,
    Ui,
};
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::{
    InputOutcome, LoopMode, Modifiers, PlayState, TimelineInput, TimelineKey,
};
use dopesheet::nle::PlanResult;
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{Tick, TickRange};
use dopesheet::view::{ViewMode, YAxisMode};
use dopesheet::{DopesheetWorkspace, MultiViewHost, TimelinePaneView};

use crate::context_menu::ContextMenuState;
use crate::draw::{Canvas, PayloadLabel};
use crate::input::{CanvasInput, advance_playback};
use crate::outliner::{apply_row_action, track_headers};
use crate::view_access::ViewAccess;
use crate::{ClipContentPainter, StackLabel, TimelineTheme, format_playhead_readout};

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
#[derive(Clone, Copy, Debug, Default)]
pub struct TimelineWidgetOutput {
    pub canvas_hovered: bool,
    pub needs_redraw: bool,
    pub needs_tick: bool,
    /// Latest transport traversal or seek, for hosts that sample on playback.
    pub playback_interval: Option<EvalInterval>,
}

impl TimelineWidgetOutput {
    pub(crate) fn accept(&mut self, outcome: &InputOutcome) {
        self.needs_redraw |= outcome.needs_redraw;
        self.needs_tick = outcome.needs_tick;
        if outcome.playback_interval.is_some() {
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
    previous_loop: Option<TickRange>,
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
        let mut out = TimelineWidgetOutput::default();
        advance_playback(ui, ws, &mut out)?;
        self.show_view(ui, id, ViewAccess::Workspace(ws), config, painter, out)
    }

    /// Shows a controlled pane whose transport is advanced once per frame by the host.
    pub fn show_pane(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: &mut TimelinePaneView,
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
        pane: &mut TimelinePaneView,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
    ) -> PlanResult<TimelineWidgetOutput> {
        pane.sync_session(host)?;
        self.show_view(
            ui,
            id,
            ViewAccess::Pane(host, pane),
            config,
            painter,
            TimelineWidgetOutput::default(),
        )
    }

    fn show_view(
        &mut self,
        ui: &Ui,
        id: &str,
        mut ws: ViewAccess<'_>,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        mut out: TimelineWidgetOutput,
    ) -> PlanResult<TimelineWidgetOutput> {
        let _scope = ui.push_id(id);
        self.toolbar(ui, &mut ws, config, &mut out)?;
        if config.track_header_width > 0.0 {
            out.needs_redraw |= filter_bar(ui, &mut ws);
        }
        self.show_canvas(
            ui,
            &mut ws,
            ui.content_region_avail(),
            config,
            painter,
            &mut out,
        )?;
        out.needs_tick = ws.session().playback.state == PlayState::Playing;
        Ok(out)
    }

    /// Releases input capture and cancels a live edit when the host hides the widget.
    pub fn cancel_input(&mut self, ws: &mut DopesheetWorkspace) -> PlanResult<()> {
        self.context_menu.close();
        self.input.cancel(
            &mut ViewAccess::Workspace(ws),
            &mut TimelineWidgetOutput::default(),
        )
    }

    /// Releases input capture and cancels a live edit in a controlled pane.
    pub fn cancel_pane_input(
        &mut self,
        host: &mut MultiViewHost,
        pane: &mut TimelinePaneView,
    ) -> PlanResult<()> {
        self.context_menu.close();
        self.input.cancel(
            &mut ViewAccess::Pane(host, pane),
            &mut TimelineWidgetOutput::default(),
        )
    }

    fn toolbar(
        &mut self,
        ui: &Ui,
        ws: &mut ViewAccess<'_>,
        config: &TimelineWidgetConfig,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let mut toolbar = Toolbar::new(ui);
        let playing = ws.session().playback.state == PlayState::Playing;
        toolbar.item(60.0);
        if toggle(
            ui,
            if playing { "Pause" } else { "Play" },
            playing,
            60.0,
            "Play / Pause (Space)",
        ) {
            out.accept(&key(ws, TimelineKey::Space)?);
        }
        toolbar.item(52.0);
        if ui.button_with_size("Stop", [52.0, 0.0]) {
            self.input.cancel(ws, out)?;
            let mut playback = ws.session().playback;
            playback.state = PlayState::Paused;
            ws.set_playback(playback);
            out.accept(&key(ws, TimelineKey::Home)?);
        }
        tooltip(ui, "Stop and rewind to the first item");
        toolbar.item(50.0);
        let range = ws.session().playback.loop_mode.range();
        if toggle(ui, "Loop", range.is_some(), 50.0, "Loop playback") {
            let mut playback = ws.session().playback;
            playback.loop_mode = if let Some(range) = range {
                self.previous_loop = Some(range);
                LoopMode::None
            } else {
                let viewport = ws.session().viewport;
                let visible = viewport.time_max().ok().and_then(|end| {
                    let start = viewport.time_min.floor_tick();
                    let duration = Tick(i64::try_from(end.floor_tick().diff_i128(start)).ok()?);
                    TickRange::try_new(start, duration).ok()
                });
                self.previous_loop
                    .or(config.loop_range)
                    .or(visible)
                    .filter(|range| !range.is_empty())
                    .map_or(LoopMode::None, LoopMode::Range)
            };
            ws.set_playback(playback);
            out.needs_redraw = true;
        }
        toolbar.item(118.0);
        let mut readout = StackLabel::<64>::new();
        format_playhead_readout(
            ws.doc().timebase(),
            ws.session().viewport.ruler_mode,
            ws.session().playback.playhead,
            &mut readout,
        );
        ui.align_text_to_frame_padding();
        let ph = config.theme.playhead;
        ui.text_colored([ph.r, ph.g, ph.b, ph.a], &readout);
        toolbar.item(50.0);
        history_button(ui, ws, true, out)?;
        toolbar.item(50.0);
        history_button(ui, ws, false, out)?;
        self.view_controls(&mut toolbar, ws, out)?;
        toolbar.item(50.0);
        let snap = ws.session().snap_config.enabled_time || ws.session().snap_config.enabled_value;
        if toggle(ui, "Snap", snap, 50.0, "Toggle time and value snapping") {
            let config = &mut ws.session_mut().snap_config;
            config.enabled_time = !snap;
            config.enabled_value = !snap;
            out.needs_redraw = true;
        }
        toolbar.item(60.0);
        let cage = ws.session().retime_cage_enabled;
        if toggle(
            ui,
            "Retime",
            cage,
            60.0,
            "Show the retime cage for selected keys",
        ) {
            ws.session_mut().retime_cage_enabled = !cage;
            out.needs_redraw = true;
        }
        toolbar.item(66.0);
        if ui.button_with_size("Fit All", [66.0, 0.0]) {
            self.input.cancel(ws, out)?;
            let selection = core::mem::take(&mut ws.session_mut().selection);
            let fit = key(ws, TimelineKey::KeyF);
            ws.session_mut().selection = selection;
            out.accept(&fit?);
        }
        tooltip(ui, "Frame the entire timeline (F frames the selection)");
        Ok(())
    }

    fn view_controls(
        &mut self,
        toolbar: &mut Toolbar<'_>,
        ws: &mut ViewAccess<'_>,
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
            ws.session_mut().viewport.mode = match view {
                1 => ViewMode::GraphEditor {
                    y_mode: self.y_mode,
                },
                2 => ViewMode::Split {
                    split_ratio: self.split_ratio.unwrap_or(0.48),
                    y_mode: self.y_mode,
                },
                _ => ViewMode::DopeSheet,
            };
            out.needs_redraw = true;
        }
        let smpte = RulerMode::Smpte { drop_frame: false };
        let mut ruler = match ws.session().viewport.ruler_mode {
            RulerMode::Seconds => 0,
            RulerMode::Frames => 1,
            RulerMode::Smpte { .. } => 2,
            RulerMode::Musical => 3,
        };
        if toolbar.combo(
            89.0,
            "##ruler",
            &mut ruler,
            &["Sec", "Frames", "SMPTE", "Musical"],
            "Ruler time units",
        ) {
            ws.session_mut().viewport.ruler_mode = [
                RulerMode::Seconds,
                RulerMode::Frames,
                smpte,
                RulerMode::Musical,
            ][ruler];
            out.needs_redraw = true;
        }
        Ok(())
    }

    pub(crate) fn show_canvas(
        &mut self,
        ui: &Ui,
        ws: &mut ViewAccess<'_>,
        size: [f32; 2],
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let [width, height] = size.map(|side| if side.is_finite() { side.max(1.0) } else { 1.0 });
        let headers = config
            .track_header_width
            .max(0.0)
            .min((width - 1.0).min(width * 0.48));
        let origin = ui.cursor_screen_pos();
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
        out.canvas_hovered = ui.is_item_hovered();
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
        ws.rebuild_snapshot()?;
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
            if headers > 0.0 {
                let action = track_headers(ui, Canvas { origin, ..canvas }, headers, ws);
                ui.set_cursor_screen_pos([origin[0], origin[1] + height]);
                ui.dummy([0.0, 0.0]);
                action
            } else {
                None
            }
        });
        if let Some(action) = row_action {
            out.needs_redraw |= apply_row_action(ws, action)?;
        }
        out.needs_redraw |= self.context_menu.show_popup(ui, ws)?;
        Ok(())
    }
}

fn key(ws: &mut ViewAccess<'_>, key: TimelineKey) -> PlanResult<InputOutcome> {
    ws.handle_input(TimelineInput::KeyDown {
        key,
        modifiers: Modifiers::default(),
    })
}

fn history_button(
    ui: &Ui,
    ws: &mut ViewAccess<'_>,
    undo: bool,
    out: &mut TimelineWidgetOutput,
) -> PlanResult<()> {
    let (button, label) = if undo {
        ("Undo", ws.history().undo_label())
    } else {
        ("Redo", ws.history().redo_label())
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
        out.needs_redraw |= if undo { ws.undo()? } else { ws.redo()? };
    }
    Ok(())
}

fn filter_bar(ui: &Ui, ws: &mut ViewAccess<'_>) -> bool {
    let mut toolbar = Toolbar::new(ui);
    let filter = &mut ws.session_mut().track_filter;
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
