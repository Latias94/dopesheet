use dopesheet::DocumentStamp;
use dopesheet::TimelineEditor;
use dopesheet::error::{CoreError, Result};
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::{
    CursorHint, InputOutcome, LoopMode, Modifiers, PlayState, PointerButton, TimelineInput,
    TimelineKey,
};
use dopesheet::interaction::{EditCapabilities as Caps, InputChanges, TimelineCommand};
use dopesheet::model::{TimelineDoc, TrackFlags};
use dopesheet::nle::PlanResult;
use dopesheet::time::ruler::RulerMode;

use dopesheet::view::{ViewMode, VisibleTrackRow, YAxisMode};
use dopesheet::{DopesheetWorkspace, MultiViewHost, SessionId, Tick, TickRange, TickReal, TrackId};
use egui::{
    ComboBox, CursorIcon, Event, Id, Key, MouseWheelUnit, Pos2, Rect, Response, Sense, Ui, Vec2,
    pos2, vec2,
};

use crate::draw::{
    header_rect, header_row_layout, header_rows_clip, render_headers, render_timeline,
};
use crate::{
    ClipContentPainter, ContextMenuState, StackLabel, TimelineTheme, format_playhead_readout,
};

/// Configuration shared by single-view and controlled timeline widgets.
#[derive(Clone, Copy, Debug)]
pub struct TimelineWidgetConfig {
    pub theme: TimelineTheme,
    pub track_header_width: f32,
    /// Range to enable when Loop is clicked, or the visible time window by default.
    pub loop_range: Option<TickRange>,
}

impl Default for TimelineWidgetConfig {
    fn default() -> Self {
        Self {
            theme: TimelineTheme::default(),
            track_header_width: 228.0,
            loop_range: None,
        }
    }
}

/// Effects produced by a widget frame. Edits have already been published into history.
#[derive(Clone, Debug, Default)]
pub struct TimelineWidgetOutput {
    /// Data canvas in screen coordinates, excluding the header column.
    pub canvas_rect: Option<Rect>,
    pub canvas_hovered: bool,
    pub needs_redraw: bool,
    pub needs_tick: bool,
    /// Latest transport traversal or seek initiated by this widget.
    pub playback_interval: Option<EvalInterval>,
    /// Traversals and seeks in input order, including multiple events per frame.
    pub playback_intervals: dopesheet::PlaybackIntervals,
    pub changes: InputChanges,
    /// Union of all layers projected during this frame.
    pub updated_layers: dopesheet::UpdatedLayers,
    pub view_stamp: Option<dopesheet::view::ViewStamp>,
    pub snapshot_identity: Option<dopesheet::view::SnapshotIdentity>,
    /// Publication consumed by the last successful projection.
    pub change_cursor: u64,
    pub captured_button: Option<dopesheet::interaction::PointerButton>,
}

impl TimelineWidgetOutput {
    fn project(&mut self, editor: &mut TimelineEditor<'_>) -> Result<()> {
        let (layers, snapshot) = editor.update_snapshot()?;
        self.updated_layers.or_assign(layers);
        self.view_stamp = snapshot.view_stamp;
        self.snapshot_identity = snapshot.identity;
        self.change_cursor = snapshot.identity.map_or(0, |id| id.publish_rev);
        Ok(())
    }

    fn accept(&mut self, outcome: &InputOutcome) {
        self.needs_redraw |= outcome.needs_redraw;
        self.needs_tick = outcome.needs_tick;
        self.changes.or_assign(outcome.changes);
        self.captured_button = outcome.captured_button;
        if let Some(interval) = outcome.playback_interval {
            self.playback_intervals.push(interval);
            self.playback_interval = outcome.playback_interval;
        }
    }
}

/// Per-view timeline interaction state. Keep one widget alongside each workspace or pane.
#[derive(Debug, Default)]
pub struct TimelineWidget {
    pub config: TimelineWidgetConfig,
    context_menu: ContextMenuState,
    grabbed: Option<egui::PointerButton>,
    hovered: bool,
    last_frame: Option<u64>,
    last_input_frame: Option<u64>,
    frame_output: TimelineWidgetOutput,
    y_mode: YAxisMode,
    split_ratio: Option<f32>,
    previous_loop: Option<TickRange>,
    filter_scratch: dopesheet::view::TrackFilter,
    row_drag: Option<RowDrag>,
}

impl TimelineWidget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the available region and advances the single-view transport once per frame.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_target(ui, &mut TimelineEditor::Workspace(workspace), None)
    }

    /// Single-view timeline with host-owned clip media painting.
    pub fn show_with_painter(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
        clip_painter: &mut dyn ClipContentPainter,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_target(
            ui,
            &mut TimelineEditor::Workspace(workspace),
            Some(clip_painter),
        )
    }

    /// Shows a controlled pane. Advance shared playback with [`MultiViewHost::step_playback`]
    /// once in the host before showing the panes.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_target(ui, &mut host.editor(pane)?, None)
    }

    /// Controlled pane with host-owned clip media painting.
    pub fn show_pane_with_painter(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
        clip_painter: &mut dyn ClipContentPainter,
    ) -> PlanResult<TimelineWidgetOutput> {
        self.show_target(ui, &mut host.editor(pane)?, Some(clip_painter))
    }

    pub const fn context_menu(&self) -> &ContextMenuState {
        &self.context_menu
    }

    pub fn context_menu_mut(&mut self) -> &mut ContextMenuState {
        &mut self.context_menu
    }

    /// Cancels captured input when a single-view widget is hidden by the host.
    pub fn cancel_input(&mut self, workspace: &mut DopesheetWorkspace) -> PlanResult<()> {
        self.cancel_target(&mut TimelineEditor::Workspace(workspace))
    }

    /// Cancels captured input when a controlled pane is hidden by the host.
    pub fn cancel_pane_input(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> PlanResult<()> {
        self.cancel_target(&mut host.editor(pane)?)
    }

    fn cancel_target(&mut self, target: &mut TimelineEditor<'_>) -> PlanResult<()> {
        self.grabbed = None;
        self.hovered = false;
        self.row_drag = None;
        self.context_menu.clear_target();
        target.cancel_gesture()?;
        Ok(())
    }

    fn show_target(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        clip_painter: Option<&mut dyn ClipContentPainter>,
    ) -> PlanResult<TimelineWidgetOutput> {
        let id = (target.doc().instance_id(), target.session().id());
        ui.push_id(id, |ui| {
            // Toolbar and outliner commands can publish outside the input event loop.
            let stamp = target.stamp();
            let before = target.session().revisions();
            let playback = target.playback();
            let preview = target.doc().active_preview_stamp();
            let frame = frame_id(ui);
            let new_frame = self.last_frame != Some(frame);
            let mut out = if new_frame {
                self.last_frame = Some(frame);
                TimelineWidgetOutput::default()
            } else {
                self.frame_output.clone()
            };
            if new_frame
                && matches!(target, TimelineEditor::Workspace(_))
                && target.session().playback.state == PlayState::Playing
            {
                let dt = ui.input(|input| f64::from(input.stable_dt.max(0.0)));
                let ticks =
                    TickReal::try_from_f64(dt * target.doc().timebase().ticks_per_second as f64)?;
                out.accept(&target.dispatch_input(TimelineInput::TickDt(ticks))?);
            }
            self.toolbar(ui, target, &mut out)?;
            if self.config.track_header_width > 0.0 {
                self.filters(ui, target, &mut out)?;
            }
            let size = ui.available_size();
            self.canvas(ui, target, size, clip_painter, &mut out)?;
            out.needs_tick = target.session().playback.state == PlayState::Playing;
            if out.needs_tick || out.needs_redraw {
                ui.ctx().request_repaint();
            }
            let after = target.session().revisions();
            out.changes.or_assign(InputChanges {
                document_changed: stamp != target.stamp(),
                selection_changed: before.selection != after.selection,
                viewport_changed: before.viewport != after.viewport,
                visibility_changed: before.visibility != after.visibility,
                playhead_changed: before.playhead != after.playhead,
                playback_changed: playback.state != target.playback().state
                    || playback.loop_mode != target.playback().loop_mode,
                preview_changed: preview != target.doc().active_preview_stamp(),
                overlay_changed: before.overlay != after.overlay,
            });
            out.captured_button = target.captured_button();
            self.frame_output = out.clone();
            Ok(out)
        })
        .inner
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let drop_frame_supported = target.doc().timebase().frame_rate.to_smpte(0, true).is_ok();
        if !drop_frame_supported
            && matches!(
                target.session().viewport.ruler_mode,
                RulerMode::Smpte { drop_frame: true }
            )
        {
            target.session_mut().viewport.ruler_mode = RulerMode::Smpte { drop_frame: false };
            out.needs_redraw = true;
        }
        ui.horizontal_wrapped(|ui| -> PlanResult<()> {
            let transport = target.edit_capabilities().contains(Caps::TRANSPORT);
            let playing = target.session().playback.state == PlayState::Playing;
            if ui
                .add_enabled(
                    transport,
                    egui::Button::selectable(playing, if playing { "Pause" } else { "Play" }),
                )
                .on_hover_text("Play / pause (Space)")
                .clicked()
            {
                out.accept(&key_input(target, TimelineKey::Space)?);
            }
            if ui
                .add_enabled(transport, egui::Button::new("Stop"))
                .on_hover_text("Stop and rewind to the first item")
                .clicked()
            {
                self.cancel_target(target)?;
                target.pause();
                out.accept(&key_input(target, TimelineKey::Home)?);
            }
            let range = target.session().playback.loop_mode.range();
            if ui
                .add_enabled(transport, egui::Button::selectable(range.is_some(), "Loop"))
                .clicked()
            {
                let mut playback = target.session().playback;
                playback.loop_mode = if let Some(range) = range {
                    self.previous_loop = Some(range);
                    LoopMode::None
                } else {
                    let viewport = target.session().viewport;
                    let visible = viewport.time_max().ok().and_then(|end| {
                        let start = viewport.time_min.floor_tick();
                        let duration = i64::try_from(end.floor_tick().diff_i128(start)).ok()?;
                        TickRange::try_new(start, Tick(duration)).ok()
                    });
                    self.previous_loop
                        .or(self.config.loop_range)
                        .or(visible)
                        .filter(|range| !range.is_empty())
                        .map_or(LoopMode::None, LoopMode::Range)
                };
                target.set_playback(playback);
                out.needs_redraw = true;
            }
            let mut readout = StackLabel::<64>::new();
            format_playhead_readout(
                target.doc().timebase(),
                target.session().viewport.ruler_mode,
                target.session().playback.playhead,
                &mut readout,
            );
            ui.label(
                egui::RichText::new(readout.as_str())
                    .monospace()
                    .color(self.config.theme.playhead)
                    .size(13.0),
            );
            ui.separator();
            for undo in [true, false] {
                let label = if undo {
                    target.undo_label()
                } else {
                    target.redo_label()
                };
                let button = ui.add_enabled(
                    label.is_some(),
                    egui::Button::new(if undo { "Undo" } else { "Redo" }),
                );
                if button
                    .on_hover_text(label.unwrap_or(if undo {
                        "Nothing to undo"
                    } else {
                        "Nothing to redo"
                    }))
                    .clicked()
                {
                    self.cancel_target(target)?;
                    let command = if undo {
                        TimelineCommand::Undo
                    } else {
                        TimelineCommand::Redo
                    };
                    out.accept(&target.execute_command(command)?);
                }
            }
            ui.separator();
            self.view_controls(ui, target, out, drop_frame_supported)?;
            let config = &mut target.session_mut().snap_config;
            out.needs_redraw |= ui
                .toggle_value(&mut config.enabled_time, "Time Snap")
                .changed();
            out.needs_redraw |= ui
                .toggle_value(&mut config.enabled_value, "Value Snap")
                .changed();
            let cage = target.session().retime_cage_enabled;
            if ui
                .add_enabled(
                    target.edit_capabilities().contains(Caps::KEY_EDIT),
                    egui::Button::selectable(cage, "Retime"),
                )
                .on_hover_text("Show the retime cage for selected keys")
                .clicked()
            {
                target.session_mut().retime_cage_enabled = !cage;
                out.needs_redraw = true;
            }
            if ui
                .button("Fit All")
                .on_hover_text("Frame the timeline (Shift+F frames the selection by default)")
                .clicked()
            {
                self.cancel_target(target)?;
                out.needs_redraw |= target.frame_all()?;
            }
            Ok(())
        })
        .inner
    }

    fn view_controls(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
        drop_frame_supported: bool,
    ) -> PlanResult<()> {
        let mut view = match target.session().viewport.mode {
            ViewMode::GraphEditor { y_mode } => {
                self.y_mode = y_mode;
                1
            }
            ViewMode::Split {
                split_ratio,
                y_mode,
            } => {
                self.y_mode = y_mode;
                self.split_ratio = Some(split_ratio);
                2
            }
            _ => 0,
        };
        let before = (view, self.y_mode);
        ComboBox::from_id_salt("view")
            .width(64.0)
            .selected_text(["Dope", "Graph", "Split"][view])
            .show_ui(ui, |ui| {
                for (index, label) in ["Dope", "Graph", "Split"].into_iter().enumerate() {
                    ui.selectable_value(&mut view, index, label);
                }
            });
        let axis_label = |axis| match axis {
            YAxisMode::Normalized => "Norm",
            YAxisMode::GroupedByUnit => "Unit",
            _ => "Raw",
        };
        ComboBox::from_id_salt("axis")
            .width(52.0)
            .selected_text(axis_label(self.y_mode))
            .show_ui(ui, |ui| {
                for axis in [
                    YAxisMode::Raw,
                    YAxisMode::Normalized,
                    YAxisMode::GroupedByUnit,
                ] {
                    ui.selectable_value(&mut self.y_mode, axis, axis_label(axis));
                }
            });
        if before != (view, self.y_mode) {
            self.cancel_target(target)?;
            target.session_mut().viewport.mode = match view {
                1 => ViewMode::GraphEditor {
                    y_mode: self.y_mode,
                },
                2 => ViewMode::Split {
                    split_ratio: self.split_ratio.unwrap_or(0.54),
                    y_mode: self.y_mode,
                },
                _ => ViewMode::DopeSheet,
            };
            out.needs_redraw = true;
        }
        let mut ruler = target.session().viewport.ruler_mode;
        let ruler_label = |mode| match mode {
            RulerMode::Seconds => "Seconds",
            RulerMode::Frames => "Frames",
            RulerMode::Smpte { drop_frame: false } => "SMPTE",
            RulerMode::Smpte { drop_frame: true } => "SMPTE DF",
            RulerMode::Musical => "Musical",
        };
        ComboBox::from_id_salt("ruler")
            .width(80.0)
            .selected_text(ruler_label(ruler))
            .show_ui(ui, |ui| {
                for mode in [
                    RulerMode::Seconds,
                    RulerMode::Frames,
                    RulerMode::Smpte { drop_frame: false },
                    RulerMode::Smpte { drop_frame: true },
                    RulerMode::Musical,
                ] {
                    let supported = drop_frame_supported
                        || !matches!(mode, RulerMode::Smpte { drop_frame: true });
                    ui.add_enabled_ui(supported, |ui| {
                        ui.selectable_value(&mut ruler, mode, ruler_label(mode))
                            .on_disabled_hover_text(
                                "Drop-frame timecode requires 29.97 or 59.94 fps",
                            );
                    });
                }
            });
        if ruler != target.session().viewport.ruler_mode {
            target.session_mut().viewport.ruler_mode = ruler;
            out.needs_redraw = true;
        }
        Ok(())
    }

    fn filters(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let changed = ui
            .horizontal_wrapped(|ui| {
                let filter = &mut self.filter_scratch;
                let current = &target.session().track_filter;
                filter.name_query.clone_from(&current.name_query);
                filter.animated_only = current.animated_only;
                filter.selected_only = current.selected_only;
                ui.label(egui::RichText::new("Outliner").color(self.config.theme.muted_text));
                let mut changed = ui
                    .add(
                        egui::TextEdit::singleline(&mut filter.name_query)
                            .desired_width(150.0)
                            .hint_text("Search tracks"),
                    )
                    .changed();
                if ui
                    .add_enabled(!filter.name_query.is_empty(), egui::Button::new("Clear"))
                    .clicked()
                {
                    filter.name_query.clear();
                    changed = true;
                }
                if ui
                    .selectable_label(filter.animated_only, "Anim")
                    .on_hover_text("Show animated tracks")
                    .clicked()
                {
                    filter.animated_only = !filter.animated_only;
                    changed = true;
                }
                if ui
                    .selectable_label(filter.selected_only, "Sel")
                    .on_hover_text("Show selected tracks and tracks owning selected items")
                    .clicked()
                {
                    filter.selected_only = !filter.selected_only;
                    changed = true;
                }
                changed
            })
            .inner;
        if changed {
            self.cancel_target(target)?;
            target.set_track_filter(self.filter_scratch.clone())?;
            out.needs_redraw = true;
        }
        Ok(())
    }

    /// Compact canvas used by the inline curve editor.
    pub(crate) fn show_canvas(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
        size: Vec2,
    ) -> PlanResult<()> {
        let mut target = TimelineEditor::Workspace(workspace);

        self.canvas(
            ui,
            &mut target,
            size,
            None,
            &mut TimelineWidgetOutput::default(),
        )
    }

    fn canvas(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        size: Vec2,
        clip_painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let dimension = |value: f32| {
            if value.is_finite() {
                value.max(1.0)
            } else {
                1.0
            }
        };
        let size = vec2(dimension(size.x), dimension(size.y));
        let header_width = self
            .config
            .track_header_width
            .clamp(0.0, (size.x - 1.0).min(size.x * 0.48));
        let (full_rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let canvas = Rect::from_min_max(full_rect.min + vec2(header_width, 0.0), full_rect.max);
        let viewport = &mut target.session_mut().viewport;
        viewport.canvas_px = (canvas.width(), canvas.height());
        viewport.layout.header_width_px = header_width;
        let response = ui.interact(
            canvas,
            ui.scope_id().with("timeline-canvas"),
            Sense::click_and_drag(),
        );
        out.canvas_rect = Some(canvas);
        out.canvas_hovered = response.hovered();
        self.canvas_input(ui, &response, target, out)?;
        let mut menu_action = None;
        response.context_menu(|ui| {
            menu_action = self.context_menu.menu(ui, target.doc(), target.session());
        });
        if let Some(action) = menu_action {
            out.needs_redraw |= self.context_menu.apply(target, action)?;
        }
        self.scroll_headers(ui, canvas, target, out)?;
        out.project(target)?;
        if header_width > 0.0
            && let Some(action) = self.header_input(ui, canvas, target)
        {
            Self::apply_row_action(target, action)?;
            out.needs_redraw = true;
            out.project(target)?;
        }
        let viewport = &target.session().viewport;
        let theme = &self.config.theme;
        render_timeline(
            ui.painter(),
            canvas,
            target.doc(),
            viewport,
            target.snapshot(),
            theme,
            clip_painter,
        );
        render_headers(
            ui.painter(),
            canvas,
            target.doc(),
            viewport,
            target.header_rows(),
            theme,
        );
        if let Some(drag) = self.row_drag {
            let header = header_rect(canvas, viewport);
            let clip = header_rows_clip(header, viewport);
            if let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
                && let Some((row, after)) = drop_row(
                    target.header_rows(),
                    target.doc(),
                    drag.track,
                    header,
                    clip,
                    pointer,
                )
            {
                let rect = header_row_layout(header, row).row;
                let y = if after { rect.bottom() } else { rect.top() };
                ui.painter().with_clip_rect(clip).line_segment(
                    [pos2(header.left() + 3.0, y), pos2(header.right() - 3.0, y)],
                    egui::Stroke::new(2.0_f32, theme.snap),
                );
            }
        }
        Ok(())
    }

    fn scroll_headers(
        &self,
        ui: &Ui,
        canvas: Rect,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        if self.grabbed.is_some()
            || self.row_drag.is_some()
            || !ui.is_enabled()
            || !ui.input(|input| input.focused)
        {
            return Ok(());
        }
        let header = header_rect(canvas, &target.session().viewport);
        let rows = header_rows_clip(header, &target.session().viewport);
        let (pointer, dy) = ui.input(|input| {
            let dy = input
                .events
                .iter()
                .filter_map(|event| match event {
                    Event::MouseWheel { unit, delta, .. } => Some(
                        delta.y
                            * match unit {
                                MouseWheelUnit::Point => 1.0,
                                MouseWheelUnit::Line => 40.0,
                                MouseWheelUnit::Page => rows.height(),
                            },
                    ),
                    _ => None,
                })
                .sum::<f32>();
            (input.pointer.hover_pos(), dy)
        });
        if dy != 0.
            && pointer.is_some_and(|point| rows.contains(point) && ui.rect_contains_pointer(rows))
        {
            let changed = target.scroll_tracks(-dy)?;
            out.needs_redraw |= changed;
            out.changes.viewport_changed |= changed;
        }
        Ok(())
    }

    fn canvas_input(
        &mut self,
        ui: &Ui,
        response: &Response,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let (focused, pointer) = ui.input(|input| (input.focused, input.pointer.interact_pos()));
        let frame = frame_id(ui);
        if self.last_input_frame == Some(frame) {
            return Ok(());
        }
        self.last_input_frame = Some(frame);
        self.grabbed = target.captured_button().map(egui_button);
        if !focused {
            out.accept(&target.dispatch_input(TimelineInput::WindowBlur)?);
        }
        if !focused || !response.enabled() {
            self.cancel_target(target)?;
            return Ok(());
        }
        let eligible = response.hovered() || response.is_pointer_button_down_on();
        let local = |point: Pos2| {
            (
                point.x - response.rect.left(),
                point.y - response.rect.top(),
            )
        };
        let mut current = pointer;
        let mut key_focus = response.has_focus();
        let menu_open = response.context_menu_opened();
        let mut request_focus = false;
        let mut cursor = None;
        ui.input(|input| -> PlanResult<()> {
            for event in &input.events {
                match *event {
                    Event::PointerMoved(pos) => {
                        current = Some(pos);
                        if self.grabbed.is_some() || (eligible && response.rect.contains(pos)) {
                            let outcome = target.dispatch_input(TimelineInput::PointerMove {
                                pointer_px: local(pos),
                                modifiers: modifiers(input.modifiers),
                            })?;
                            cursor = Some(cursor_icon(outcome.cursor));
                            out.accept(&outcome);
                        }
                    }
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: egui_modifiers,
                    } => {
                        current = Some(pos);
                        let mods = modifiers(egui_modifiers);
                        if pressed
                            && eligible
                            && response.rect.contains(pos)
                            && self.grabbed.is_none()
                        {
                            request_focus = true;
                            key_focus = true;
                            if button == egui::PointerButton::Secondary {
                                self.context_menu.lock_target(
                                    target.doc(),
                                    target.session(),
                                    local(pos),
                                )?;
                            } else if let Some(mapped) = pointer_button(button) {
                                let outcome =
                                    target.dispatch_input(TimelineInput::PointerDown {
                                        button: mapped,
                                        pointer_px: local(pos),
                                        modifiers: mods,
                                    })?;
                                self.grabbed = outcome.captured_button.map(egui_button);
                                out.accept(&outcome);
                            }
                        } else if !pressed && self.grabbed == Some(button) {
                            self.grabbed = None;
                            if let Some(mapped) = pointer_button(button) {
                                out.accept(&target.dispatch_input(TimelineInput::PointerUp {
                                    button: mapped,
                                    pointer_px: local(pos),
                                    modifiers: mods,
                                })?);
                            }
                        } else if pressed && !response.rect.contains(pos) {
                            key_focus = false;
                        }
                    }
                    Event::PointerGone => {
                        current = None;
                        if self.grabbed.is_some() {
                            self.cancel_target(target)?;
                        }
                    }
                    Event::MouseWheel {
                        unit,
                        delta,
                        modifiers: egui_modifiers,
                        ..
                    } if eligible && self.grabbed.is_none() => {
                        if let Some(pos) = current.filter(|&pos| response.rect.contains(pos)) {
                            let points = delta
                                * match unit {
                                    MouseWheelUnit::Point => 1.0,
                                    MouseWheelUnit::Line => 40.0,
                                    MouseWheelUnit::Page => response.rect.height(),
                                };
                            let mods = modifiers(egui_modifiers);
                            let pointer_px = local(pos);
                            let input = target.session().wheel_input(
                                pointer_px,
                                (-points.x, -points.y),
                                mods,
                            );
                            out.accept(&target.dispatch_input(input)?);
                        }
                    }
                    Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers: egui_modifiers,
                        ..
                    } if key_focus && !menu_open => {
                        let mods = modifiers(egui_modifiers);
                        if let Some(key) = timeline_key(key) {
                            out.accept(&target.dispatch_input(TimelineInput::KeyDown {
                                key,
                                modifiers: mods,
                            })?);
                            if key == TimelineKey::Escape {
                                self.grabbed = None;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        })?;
        if request_focus {
            response.request_focus();
        }
        if let Some(icon) = cursor {
            ui.ctx().set_cursor_icon(icon);
        }
        if self
            .grabbed
            .is_some_and(|button| !ui.input(|input| input.pointer.button_down(button)))
        {
            self.cancel_target(target)?;
        }
        if self.grabbed.is_none() && (eligible || self.hovered) {
            let pointer_px = current
                .filter(|&pos| eligible && response.rect.contains(pos))
                .map_or((-1.0, -1.0), local);
            let outcome = target.dispatch_input(TimelineInput::PointerMove {
                pointer_px,
                modifiers: ui.input(|input| modifiers(input.modifiers)),
            })?;
            if eligible {
                ui.ctx().set_cursor_icon(cursor_icon(outcome.cursor));
            }
            out.accept(&outcome);
        }
        self.hovered = eligible;
        Ok(())
    }

    fn header_input(
        &mut self,
        ui: &Ui,
        canvas: Rect,
        target: &TimelineEditor<'_>,
    ) -> Option<RowAction> {
        let viewport = &target.session().viewport;
        let header = header_rect(canvas, viewport);
        let clip = header_rows_clip(header, viewport).intersect(ui.clip_rect());
        let mut action = None;
        let mut started = None;
        let stamp = target.stamp();
        let caps = target.edit_capabilities();
        let editable = caps.contains(Caps::HIERARCHY);
        if !editable {
            self.row_drag = None;
        }
        let rows = target.header_rows();
        for &row in rows {
            let layout = header_row_layout(header, row);
            let id = ui.scope_id().with(("track", row.track_id));
            if let Some(rect) = layout.collapse
                && interact_rect(ui, rect, clip, id.with("collapse"), Sense::click())
                    .is_some_and(|response| response.clicked())
            {
                action = Some(RowAction::Collapse(row.track_id));
            }
            if let Some(response) = interact_rect(
                ui,
                layout.name,
                clip,
                id.with("name"),
                Sense::click_and_drag(),
            ) {
                if response.clicked() && caps.contains(Caps::SELECTION) {
                    let mods = ui.input(|input| input.modifiers);
                    action = Some(RowAction::Select(row.track_id, mods.ctrl || mods.command));
                }
                if response.drag_started_by(egui::PointerButton::Primary)
                    && editable
                    && !row.effective_locked
                {
                    started = Some(RowDrag {
                        track: row.track_id,
                        stamp,
                    });
                }
                response.context_menu(|ui| {
                    for (direction, label) in [(false, "Move up"), (true, "Move down")] {
                        let move_action = adjacent_move(target.doc(), row.track_id, direction);
                        if ui
                            .add_enabled(
                                move_action.is_some() && editable && !row.effective_locked,
                                egui::Button::new(label),
                            )
                            .clicked()
                        {
                            action = move_action;
                            ui.close();
                        }
                    }
                });
                if let Some(entry) = target.doc().track(row.track_id) {
                    response.on_hover_text(format!(
                        "{}\nDrag to reorder siblings",
                        entry.properties().name
                    ));
                }
            }
            if let Some(rects) = layout.flags {
                for ((rect, flag), label) in rects
                    .into_iter()
                    .zip([TrackFlags::MUTE, TrackFlags::SOLO, TrackFlags::LOCKED])
                    .zip(["Mute track", "Solo track", "Lock track"])
                {
                    if caps.contains(Caps::TRACK_PROPERTIES)
                        && (!row.effective_locked
                            || (row.locked
                                && flag == TrackFlags::LOCKED
                                && target
                                    .doc()
                                    .track(row.track_id)
                                    .and_then(dopesheet::model::TrackEntry::parent)
                                    .is_none_or(|p| target.doc().ensure_track_editable(p).is_ok())))
                        && interact_rect(ui, rect, clip, id.with(label), Sense::click())
                            .is_some_and(|response| response.on_hover_text(label).clicked())
                    {
                        action = Some(RowAction::Flag(row.track_id, flag, label));
                    }
                }
            }
        }
        let released =
            ui.input(|input| input.pointer.button_released(egui::PointerButton::Primary));
        let pointer = ui.input(|input| input.pointer.interact_pos());
        if let Some(drag) = self.row_drag.filter(|_| released)
            && let Some((row, after)) = pointer
                .and_then(|point| drop_row(rows, target.doc(), drag.track, header, clip, point))
        {
            let before = if after {
                next_sibling(target.doc(), row.track_id, drag.track)
            } else {
                Some(row.track_id)
            };
            action = Some(RowAction::Move {
                track: drag.track,
                before,
                stamp: drag.stamp,
            });
        }
        if released || !ui.input(|input| input.pointer.primary_down()) {
            self.row_drag = None;
        } else if started.is_some() {
            self.row_drag = started;
        }
        action
    }

    fn apply_row_action(target: &mut TimelineEditor<'_>, action: RowAction) -> Result<()> {
        match action {
            RowAction::Select(track, toggle) => {
                use dopesheet::interaction::SelectionIntent;
                target.session_mut().selection.select_track(
                    track,
                    if toggle {
                        SelectionIntent::Toggle
                    } else {
                        SelectionIntent::Replace
                    },
                );
            }
            RowAction::Collapse(track) => {
                target.toggle_collapsed(track)?;
            }
            RowAction::Flag(track, flag, label) => {
                target.apply_outcome(
                    dopesheet::interaction::plan_toggle_track_flag(target.doc(), track, flag)?,
                    label,
                )?;
            }
            RowAction::Sibling(track, forward) => {
                target.move_sibling(track, forward)?;
            }
            RowAction::Move {
                track,
                before,
                stamp,
            } => {
                target.doc().validate_stamp(stamp)?;
                let parent = target
                    .doc()
                    .track(track)
                    .ok_or(CoreError::InvalidHandle("track"))?
                    .parent();
                let index = siblings(target.doc(), track)
                    .ok_or(CoreError::InvalidHandle("siblings"))?
                    .iter()
                    .filter(|&&id| id != track)
                    .take_while(|&&id| Some(id) != before)
                    .count();
                target.move_track(track, parent, index)?;
            }
        }
        Ok(())
    }
}

fn interact_rect(ui: &Ui, rect: Rect, clip: Rect, id: Id, sense: Sense) -> Option<Response> {
    let rect = rect.intersect(clip);
    rect.is_positive().then(|| ui.interact(rect, id, sense))
}

#[derive(Clone, Copy, Debug)]
struct RowDrag {
    track: TrackId,
    stamp: DocumentStamp,
}

#[derive(Clone, Copy, Debug)]
enum RowAction {
    Sibling(TrackId, bool),
    Select(TrackId, bool),
    Collapse(TrackId),
    Flag(TrackId, TrackFlags, &'static str),
    Move {
        track: TrackId,
        before: Option<TrackId>,
        stamp: DocumentStamp,
    },
}

fn siblings(doc: &TimelineDoc, track: TrackId) -> Option<&[TrackId]> {
    let tree = doc.track_tree();
    Some(match tree.get(track)?.parent() {
        Some(parent) => tree.children_of(parent)?,
        None => tree.roots(),
    })
}

fn next_sibling(doc: &TimelineDoc, track: TrackId, exclude: TrackId) -> Option<TrackId> {
    let siblings = siblings(doc, track)?;
    let index = siblings.iter().position(|&id| id == track)?;
    siblings[index + 1..]
        .iter()
        .copied()
        .find(|&id| id != exclude)
}

fn adjacent_move(doc: &TimelineDoc, track: TrackId, down: bool) -> Option<RowAction> {
    let list = siblings(doc, track)?;
    let i = list.iter().position(|&id| id == track)?;
    (if down { i + 1 < list.len() } else { i > 0 }).then_some(RowAction::Sibling(track, down))
}
fn drop_row(
    rows: &[VisibleTrackRow],
    doc: &TimelineDoc,
    track: TrackId,
    header: Rect,
    clip: Rect,
    pointer: Pos2,
) -> Option<(VisibleTrackRow, bool)> {
    if !clip.contains(pointer) {
        return None;
    }
    let parent = doc.track(track)?.parent();
    rows.iter()
        .copied()
        .filter(|row| {
            row.track_id != track
                && doc
                    .track(row.track_id)
                    .is_some_and(|entry| entry.parent() == parent)
        })
        .find_map(|row| {
            let rect = header_row_layout(header, row).row;
            rect.contains(pointer)
                .then_some((row, pointer.y > rect.center().y))
        })
}

fn key_input(target: &mut TimelineEditor<'_>, key: TimelineKey) -> PlanResult<InputOutcome> {
    target.dispatch_input(TimelineInput::KeyDown {
        key,
        modifiers: Modifiers::default(),
    })
}

fn modifiers(mods: egui::Modifiers) -> Modifiers {
    Modifiers {
        shift: mods.shift,
        ctrl: mods.ctrl,
        alt: mods.alt,
        command: mods.command,
    }
}

fn frame_id(ui: &Ui) -> u64 {
    // egui can discard the first layout pass and call the frame closure again.
    // The cumulative count includes those passes, so subtract the in-frame count.
    ui.ctx().cumulative_pass_nr() - ui.ctx().output(|output| output.num_completed_passes as u64)
}

fn egui_button(button: PointerButton) -> egui::PointerButton {
    match button {
        PointerButton::Primary => egui::PointerButton::Primary,
        PointerButton::Secondary => egui::PointerButton::Secondary,
        PointerButton::Middle => egui::PointerButton::Middle,
    }
}
fn pointer_button(button: egui::PointerButton) -> Option<PointerButton> {
    match button {
        egui::PointerButton::Primary => Some(PointerButton::Primary),
        egui::PointerButton::Middle => Some(PointerButton::Middle),
        _ => None,
    }
}

fn timeline_key(key: Key) -> Option<TimelineKey> {
    Some(match key {
        Key::Space => TimelineKey::Space,
        Key::Escape => TimelineKey::Escape,
        Key::Delete | Key::Backspace => TimelineKey::Delete,
        Key::Home => TimelineKey::Home,
        Key::End => TimelineKey::End,
        Key::F => TimelineKey::KeyF,
        Key::Z => TimelineKey::KeyZ,
        Key::Y => TimelineKey::KeyY,
        Key::ArrowLeft => TimelineKey::Left,
        Key::ArrowRight => TimelineKey::Right,
        _ => return None,
    })
}

fn cursor_icon(hint: CursorHint) -> CursorIcon {
    match hint {
        CursorHint::Default => CursorIcon::Default,
        CursorHint::Crosshair => CursorIcon::Crosshair,
        CursorHint::Grab => CursorIcon::Grab,
        CursorHint::Grabbing => CursorIcon::Grabbing,
        CursorHint::ResizeEw => CursorIcon::ResizeHorizontal,
        CursorHint::ResizeNs => CursorIcon::ResizeVertical,
        CursorHint::Move => CursorIcon::Move,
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
