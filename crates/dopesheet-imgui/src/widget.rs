use dear_imgui_rs::{
    InvisibleButtonMouseButtons, InvisibleButtonOptions, ItemHoveredFlags, StyleColor, Ui,
};
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::{
    InputOutcome, LoopMode, Modifiers, PlayState, TimelineInput, TimelineKey,
};
use dopesheet::model::{TrackFlags, UnitTag};
use dopesheet::nle::PlanResult;
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{Tick, TickRange};
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::view::{ViewMode, VisibleTrackKind, VisibleTrackRow, YAxisMode};
use dopesheet::{DopesheetWorkspace, TrackId};

use crate::draw::{Canvas, PayloadLabel};
use crate::format::append_unit;
use crate::input::{CanvasInput, advance_playback};
use crate::theme::alpha;
use crate::{StackLabel, TimelineTheme, format_playhead_readout};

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
        let _scope = ui.push_id(id);
        let mut out = TimelineWidgetOutput::default();
        advance_playback(ui, ws, &mut out)?;
        self.toolbar(ui, ws, config, &mut out)?;
        self.show_canvas(ui, ws, ui.content_region_avail(), config, &mut out)?;
        out.needs_tick = ws.session().playback.state == PlayState::Playing;
        Ok(out)
    }

    /// Releases input capture and cancels a live edit when the host hides the widget.
    pub fn cancel_input(&mut self, ws: &mut DopesheetWorkspace) -> PlanResult<()> {
        self.input.cancel(ws, &mut TimelineWidgetOutput::default())
    }

    fn toolbar(
        &mut self,
        ui: &Ui,
        ws: &mut DopesheetWorkspace,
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
            self.cancel_input(ws)?;
            ws.session_mut().playback.state = PlayState::Paused;
            out.accept(&key(ws, TimelineKey::Home)?);
        }
        tooltip(ui, "Stop and rewind to the first item");
        toolbar.item(50.0);
        let range = ws.session().playback.loop_mode.range();
        if toggle(ui, "Loop", range.is_some(), 50.0, "Loop playback") {
            ws.session_mut().playback.loop_mode = if let Some(range) = range {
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
            self.cancel_input(ws)?;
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
        ws: &mut DopesheetWorkspace,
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
            self.cancel_input(ws)?;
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
        ws: &mut DopesheetWorkspace,
        size: [f32; 2],
        config: &TimelineWidgetConfig,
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
            InvisibleButtonOptions::new().mouse_buttons(InvisibleButtonMouseButtons::all()),
        );
        out.canvas_hovered = ui.is_item_hovered();
        self.input.update(ui, ws, canvas_origin, out)?;
        ws.rebuild_snapshot()?;
        let draw = ui.get_window_draw_list();
        let canvas = Canvas {
            draw: &draw,
            origin: canvas_origin,
            theme: &config.theme,
        };
        canvas.render(
            ui,
            &ws.session().viewport,
            ws.doc(),
            ws.snapshot(),
            config.payload_label,
        );
        if headers > 0.0 {
            let action = track_headers(ui, Canvas { origin, ..canvas }, headers, ws);
            ui.set_cursor_screen_pos([origin[0], origin[1] + height]);
            ui.dummy([0.0, 0.0]);
            if let Some(action) = action {
                apply_row_action(ws, action)?;
                out.needs_redraw = true;
            }
        }
        Ok(())
    }
}

fn key(ws: &mut DopesheetWorkspace, key: TimelineKey) -> PlanResult<InputOutcome> {
    ws.handle_input(TimelineInput::KeyDown {
        key,
        modifiers: Modifiers::default(),
    })
}

fn history_button(
    ui: &Ui,
    ws: &mut DopesheetWorkspace,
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
        out.needs_redraw |= if undo { ws.undo()? } else { ws.redo()? }.is_some();
    }
    Ok(())
}

fn toggle(ui: &Ui, label: &str, on: bool, width: f32, hint: &str) -> bool {
    let _active = on.then(|| ui.push_style_color(StyleColor::Button, [0.19, 0.31, 0.40, 1.0]));
    let clicked = ui.button_with_size(label, [width, 0.0]);
    tooltip(ui, hint);
    clicked
}

fn tooltip(ui: &Ui, text: &str) {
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

#[derive(Clone, Copy)]
enum RowAction {
    Select(TrackId),
    Collapse(TrackId),
    Flag(TrackId, TrackFlags, &'static str),
}

fn track_headers(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &DopesheetWorkspace,
) -> Option<RowAction> {
    let viewport = &ws.session().viewport;
    let theme = panel.theme;
    let height = viewport.canvas_px.1;
    let ruler = viewport.layout.ruler_height_px.min(height);
    let panes = viewport.pane_y_ranges();
    let _panel_clip = panel
        .draw
        .push_clip_rect(panel.origin, panel.point([width, height]), true);
    panel.fill([0.0, 0.0], [width, height], theme.canvas, 0.0);
    panel.fill([0.0, 0.0], [width, ruler], theme.header, 0.0);
    panel.line([0.0, ruler], [width, ruler], theme.border, 1.0);
    if width >= 90.0 && ruler >= ui.text_line_height() {
        let title = if panes.dopesheet.is_some() {
            "TRACKS"
        } else {
            "CHANNELS"
        };
        panel.text(
            [12.0, (ruler - ui.text_line_height()) * 0.5],
            theme.muted_text,
            title,
        );
    }
    let mut action = None;
    if let Some((top, bottom)) = panes.dopesheet.filter(|(top, bottom)| top < bottom) {
        let min = panel.point([0.0, top]);
        let max = panel.point([width, bottom]);
        let _clip = ui.push_clip_rect(min, max, true);
        for &row in &ws.snapshot().visible_rows {
            action = track_row(ui, panel, width, row, ws).or(action);
        }
        if panes.graph.is_some() {
            panel.line([0.0, bottom], [width, bottom], theme.border, 1.0);
        }
    } else {
        graph_legend(ui, panel, ruler, width, ws);
    }
    panel.line([width - 0.5, 0.0], [width - 0.5, height], theme.border, 1.0);
    action
}

fn track_row(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    row: VisibleTrackRow,
    ws: &DopesheetWorkspace,
) -> Option<RowAction> {
    let props = ws.doc().track(row.track_id)?.properties();
    let theme = panel.theme;
    let viewport = &ws.session().viewport;
    let top = row.row_y_px;
    let bottom = top + row.height_px;
    let center = top.midpoint(bottom);
    let flags_start = if width >= 144.0 {
        width - 63.0
    } else {
        width - 3.0
    };
    let content_x = (10.0 + row.depth as f32 * 12.0).min((flags_start - 28.0).max(0.0));
    panel.fill(
        [0.0, top],
        [width, bottom],
        theme.row_color(
            row,
            viewport.layout.row_height_px,
            viewport.layout.ruler_height_px,
            viewport.scroll_y_px,
        ),
        0.0,
    );
    panel.line(
        [0.0, bottom],
        [width, bottom],
        alpha(theme.border, 0.55),
        1.0,
    );
    let _slot = ui.push_id(row.track_id.index() as i32);
    let _generation = ui.push_id(row.track_id.generation() as i32);
    let group = row.kind == VisibleTrackKind::Group;
    let mut action = None;
    let start = if group { content_x + 14.0 } else { content_x };
    if group {
        let x = content_x + 3.0;
        let points = if row.collapsed {
            [[x, center - 4.0], [x + 4.0, center], [x, center + 4.0]]
        } else {
            [
                [x - 1.0, center - 2.0],
                [x + 3.0, center + 2.0],
                [x + 7.0, center - 2.0],
            ]
        };
        panel.stroke(points, theme.muted_text, 1.5);
        ui.set_cursor_screen_pos(panel.point([content_x, top]));
        if ui.invisible_button("##collapse", [14.0, row.height_px]) {
            action = Some(RowAction::Collapse(row.track_id));
        }
    }
    if flags_start > start + 1.0 {
        ui.set_cursor_screen_pos(panel.point([start, top]));
        if ui.invisible_button("##select", [flags_start - start, row.height_px]) {
            action = Some(RowAction::Select(row.track_id));
        }
        if !props.name.is_empty() {
            tooltip(ui, &props.name);
        }
    }
    let text_height = ui.text_line_height();
    let y = center - text_height * 0.5;
    let color = if row.muted {
        theme.muted_text
    } else {
        theme.text
    };
    panel.fill(
        [start + 1.0, center - 3.0],
        [start + 7.0, center + 3.0],
        theme.track(row),
        2.0,
    );
    let mut unit = StackLabel::<32>::new();
    append_unit(row.unit, &mut unit);
    let unit_width = ui.calc_text_size(unit.as_str())[0] + 10.0;
    let name_left = start + 13.0;
    let mut name_right = flags_start - 3.0;
    if row.unit != UnitTag::Unitless && name_right - name_left > unit_width + 32.0 {
        panel.fill(
            [name_right - unit_width, y - 1.0],
            [name_right, y + text_height + 1.0],
            theme.header,
            4.0,
        );
        panel.text([name_right - unit_width + 5.0, y], theme.muted_text, &unit);
        name_right -= unit_width + 5.0;
    }
    if name_right > name_left {
        let _name_clip = panel.draw.push_clip_rect(
            panel.point([name_left, top]),
            panel.point([name_right, bottom]),
            true,
        );
        let name = if props.name.is_empty() {
            if group { "Group" } else { "Track" }
        } else {
            &props.name
        };
        panel.text([name_left, y], color, name);
    }
    if width >= 144.0 {
        for (index, (label, flag, hint)) in [
            ("M", TrackFlags::MUTE, "Mute track"),
            ("S", TrackFlags::SOLO, "Solo track"),
            ("L", TrackFlags::LOCKED, "Lock track"),
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = props.flags.contains(flag);
            let x = flags_start + index as f32 * 19.0;
            let button_height = row.height_px.min(20.0);
            ui.set_cursor_screen_pos(panel.point([x, center - button_height * 0.5]));
            if ui.invisible_button(label, [17.0, button_height]) {
                action = Some(RowAction::Flag(row.track_id, flag, hint));
            }
            if enabled || ui.is_item_hovered() {
                panel.fill(
                    [x, center - button_height * 0.5],
                    [x + 17.0, center + button_height * 0.5],
                    if enabled {
                        theme.selected_row
                    } else {
                        theme.header
                    },
                    3.0,
                );
            }
            panel.text(
                [x + (17.0 - ui.calc_text_size(label)[0]) * 0.5, y],
                if enabled {
                    theme.snap
                } else {
                    theme.muted_text
                },
                label,
            );
            tooltip(ui, hint);
        }
    }
    action
}

fn graph_legend(ui: &Ui, panel: Canvas<'_, '_>, top: f32, width: f32, ws: &DopesheetWorkspace) {
    if width < 60.0 {
        return;
    }
    let mut y = top + 14.0;
    let session = ws.session();
    for (id, entry) in ws.doc().tracks() {
        if !matches!(entry.kind(), dopesheet::model::TrackKind::Curve(_))
            || entry.properties().flags.contains(TrackFlags::HIDDEN)
            || ws.doc().ancestors_of(id).any(|parent| {
                session.collapsed_tracks.contains(&parent)
                    || ws
                        .doc()
                        .track(parent)
                        .is_some_and(|entry| entry.properties().flags.contains(TrackFlags::HIDDEN))
            })
        {
            continue;
        }
        panel.fill(
            [12.0, y + 5.0],
            [20.0, y + 11.0],
            panel.theme.curve(id.index()),
            2.0,
        );
        panel.text([28.0, y], panel.theme.text, &entry.properties().name);
        y += ui.text_line_height() + 9.0;
        if y > session.viewport.canvas_px.1 {
            break;
        }
    }
}

fn apply_row_action(ws: &mut DopesheetWorkspace, action: RowAction) -> PlanResult<()> {
    match action {
        RowAction::Select(id) => {
            let selection = &mut ws.session_mut().selection;
            selection.clear();
            selection.tracks.push(id);
        }
        RowAction::Collapse(id) => {
            let collapsed = &mut ws.session_mut().collapsed_tracks;
            if let Some(index) = collapsed.iter().position(|&track| track == id) {
                collapsed.remove(index);
            } else {
                collapsed.push(id);
            }
        }
        RowAction::Flag(track, flag, label) => {
            if let Some(entry) = ws.doc().track(track) {
                let mut properties = entry.properties().clone();
                properties.flags.set(flag, !properties.flags.contains(flag));
                let delta = EditDelta::new(
                    ws.doc(),
                    vec![EditOp::SetTrackProperties { track, properties }],
                );
                ws.apply_edit(&delta, label)?;
            }
        }
    }
    Ok(())
}
