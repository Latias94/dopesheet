use dopesheet::DocumentStamp;
use dopesheet::OutlinerCommand;
use dopesheet::TimelineEditor;
use dopesheet::error::Result;
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::SelectionIntent;
use dopesheet::interaction::{
    CursorHint, InputOutcome, Modifiers, PointerButton, TimelineInput, TimelineKey,
};
use dopesheet::interaction::{EditCapabilities as Caps, InputChanges, TimelineCommand};
use dopesheet::model::{TimelineDoc, TrackFlags};
use dopesheet::nle::PlanResult;
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::Viewport2D;

use dopesheet::view::{ViewMode, ViewRevisions, VisibleTrackRow, YAxisMode};
use dopesheet::{DopesheetWorkspace, MultiViewHost, SessionId, TickRange, TickReal, TrackId};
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

/// Selects the single-view clock. Controlled panes always use host time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackDrive {
    /// Advance once per egui frame using the stable frame delta.
    #[default]
    Widget,
    /// The host supplies time. Transport controls and user seeks remain active.
    Host,
}

/// Configuration shared by single-view and controlled timeline widgets.
#[derive(Clone, Copy, Debug)]
pub struct TimelineWidgetConfig {
    pub theme: TimelineTheme,
    pub playback_drive: PlaybackDrive,
    pub track_header_width: f32,
    /// Range to enable when Loop is clicked, or the visible time window by default.
    pub loop_range: Option<TickRange>,
}

impl Default for TimelineWidgetConfig {
    fn default() -> Self {
        Self {
            theme: TimelineTheme::default(),
            playback_drive: PlaybackDrive::default(),
            track_header_width: 228.0,
            loop_range: None,
        }
    }
}

/// Effects produced by a widget frame. Edits may await host approval.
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
    /// Revisions and row layout consumed by the last successful projection.
    pub layer_revisions: dopesheet::LayerRevisions,
    pub header_rows_revision: u64,
    pub row_metrics: dopesheet::view::RowMetrics,
    /// Net pointer capture transition across the entire frame.
    pub capture: dopesheet::CaptureEffect,
    /// Last successful publication in this frame, retained across subsequent input.
    pub committed: Option<dopesheet::CommitSummary>,
    /// Inspect `pending_transaction()` on the workspace or host and call
    /// `accept_pending()` or `reject_pending()` when this is true.
    pub pending_transaction: bool,
    pub view_stamp: Option<dopesheet::view::ViewStamp>,
    pub snapshot_identity: Option<dopesheet::view::SnapshotIdentity>,
    /// Publication consumed by the last successful projection.
    pub change_cursor: u64,
    pub captured_button: Option<dopesheet::interaction::PointerButton>,
}

impl TimelineWidgetOutput {
    /// Reset frame-local effects, keeping storage for bursts of seeks.
    pub fn clear(&mut self) {
        self.playback_intervals.clear();
        self.playback_interval = None;
        self.canvas_rect = None;
        self.canvas_hovered = false;
        self.needs_redraw = false;
        self.needs_tick = false;
        self.changes = InputChanges::default();
        self.updated_layers = dopesheet::UpdatedLayers::default();
        self.layer_revisions = dopesheet::LayerRevisions::default();
        self.header_rows_revision = 0;
        self.row_metrics = dopesheet::view::RowMetrics::default();
        self.capture = dopesheet::CaptureEffect::default();
        self.committed = None;
        self.pending_transaction = false;
        self.view_stamp = None;
        self.snapshot_identity = None;
        self.change_cursor = 0;
        self.captured_button = None;
    }

    // Only accumulated effects survive a layout retry. Each pass refreshes
    // bounds, revisions, capture and transport state from the live editor.
    fn sync_effects_from(&mut self, other: &Self) {
        self.needs_redraw = other.needs_redraw;
        self.changes = other.changes;
        self.updated_layers = other.updated_layers;
        if self.committed != other.committed {
            self.committed.clone_from(&other.committed);
        }
        self.playback_interval = other.playback_interval;
        // Both sides start empty each frame. Retries only append events, so
        // never copy the replayed prefix back into the widget's cache.
        let copied = self.playback_intervals.len();
        self.playback_intervals
            .extend(other.playback_intervals[copied..].iter().copied());
    }

    fn finish_capture(
        &mut self,
        target: &mut TimelineEditor<'_>,
        start: Option<dopesheet::interaction::PointerButton>,
    ) {
        // The start button includes a release queued before this frame. Any
        // release queued since then belongs to the transition below.
        target.take_pending_capture_release();
        self.captured_button = target.captured_button();
        self.capture = dopesheet::CaptureEffect::from_transition(start, self.captured_button);
    }

    fn project(&mut self, editor: &mut TimelineEditor<'_>) -> Result<()> {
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

    fn accept(&mut self, outcome: InputOutcome) {
        self.needs_redraw |= outcome.needs_redraw;
        self.needs_tick = outcome.needs_tick;
        self.changes.or_assign(outcome.changes);
        self.captured_button = outcome.captured_button;
        if outcome.committed.is_some() {
            self.committed = outcome.committed;
        }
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
    hover_sample: Option<HoverSample>,
    last_cursor: Option<CursorIcon>,
    last_frame: Option<u64>,
    last_input_frame: Option<u64>,
    frame_output: TimelineWidgetOutput,
    last_pending: bool,
    frame_start_button: Option<PointerButton>,
    y_mode: YAxisMode,
    split_ratio: Option<f32>,
    resizing: Option<Divider>,
    filter_scratch: dopesheet::view::TrackFilter,
    row_drag: Option<RowDrag>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HoverSample {
    pointer_px: (f32, f32),
    modifiers: Modifiers,
    document: DocumentStamp,
    preview: Option<(dopesheet::LeaseId, u64)>,
    view: ViewRevisions,
    viewport: Viewport2D,
    header_rows: u64,
}

impl HoverSample {
    fn new(target: &TimelineEditor<'_>, pointer_px: (f32, f32), modifiers: Modifiers) -> Self {
        Self {
            pointer_px,
            modifiers,
            document: target.doc().stamp(),
            preview: target.doc().active_preview_stamp(),
            view: target.session().revisions(),
            viewport: target.session().viewport,
            header_rows: target.header_rows_revision(),
        }
    }
}

fn header_width(width: f32, preferred: f32) -> f32 {
    let canvas_min = if width >= 120.0 { 64.0 } else { width * 0.5 };
    preferred
        .max(0.0)
        .min((width - canvas_min).min((width * 0.48).max(120.0)))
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

    /// Shows a single-view timeline using the configured [`PlaybackDrive`].
    pub fn show(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
    ) -> PlanResult<TimelineWidgetOutput> {
        let mut out = TimelineWidgetOutput::default();
        self.show_into(ui, workspace, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show`], reusing the caller's interval storage across frames.
    pub fn show_into(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.show_target(ui, &mut workspace.editor(), None, out)
    }

    /// Shows a single-view timeline with host-owned media painting.
    pub fn show_with_painter(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
        clip_painter: &mut dyn ClipContentPainter,
    ) -> PlanResult<TimelineWidgetOutput> {
        let mut out = TimelineWidgetOutput::default();
        self.show_with_painter_into(ui, workspace, clip_painter, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show_with_painter`], reusing the caller's interval storage across frames.
    pub fn show_with_painter_into(
        &mut self,
        ui: &mut Ui,
        workspace: &mut DopesheetWorkspace,
        clip_painter: &mut dyn ClipContentPainter,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.show_target(ui, &mut workspace.editor(), Some(clip_painter), out)
    }

    /// Shows a controlled pane. Advance playback on the host before showing panes.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> PlanResult<TimelineWidgetOutput> {
        let mut out = TimelineWidgetOutput::default();
        self.show_pane_into(ui, host, pane, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show_pane`], reusing the caller's interval storage across frames.
    pub fn show_pane_into(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.show_target(ui, &mut host.editor(pane)?, None, out)
    }

    /// Shows a controlled pane with host-owned media painting and playback.
    pub fn show_pane_with_painter(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
        clip_painter: &mut dyn ClipContentPainter,
    ) -> PlanResult<TimelineWidgetOutput> {
        let mut out = TimelineWidgetOutput::default();
        self.show_pane_with_painter_into(ui, host, pane, clip_painter, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show_pane_with_painter`], reusing the caller's interval storage across frames.
    pub fn show_pane_with_painter_into(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
        clip_painter: &mut dyn ClipContentPainter,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.show_target(ui, &mut host.editor(pane)?, Some(clip_painter), out)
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
        self.hover_sample = None;
        self.last_cursor = None;
        self.row_drag = None;
        self.resizing = None;
        self.context_menu.clear_target();
        if !target.pending_transaction().is_some_and(|tx| {
            tx.preview_stamp().is_some() && tx.origin() == Some(target.session().id())
        }) {
            target.cancel_gesture()?;
        }
        Ok(())
    }

    fn show_target(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        clip_painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let id = (target.doc().instance_id(), target.session().id());
        ui.push_id(id, |ui| {
            // Toolbar and outliner commands can publish outside the input event loop.
            let stamp = target.stamp();
            let before = target.session().revisions();
            let old = target.session().viewport;
            let playback = target.playback();
            let preview = target.doc().active_preview_stamp();
            let frame = ui.ctx().cumulative_frame_nr();
            let new_frame = self.last_frame != Some(frame);
            if new_frame {
                self.last_frame = Some(frame);
                self.frame_output.clear();
                // Input dispatch can consume a release queued by another pane.
                self.frame_start_button = match target.take_pending_capture_release() {
                    dopesheet::CaptureEffect::Release(button) => Some(button),
                    _ => target.captured_button(),
                };
            } else {
                out.sync_effects_from(&self.frame_output);
            }
            out.needs_redraw |= reconcile_modes(target)?;
            if new_frame
                && self.config.playback_drive == PlaybackDrive::Widget
                && matches!(target, TimelineEditor::Workspace(_))
            {
                let dt = ui.input(|input| f64::from(input.stable_dt.max(0.0)));
                if target.playback().is_playing() {
                    let ticks = TickReal::try_from_f64(
                        dt * target.doc().timebase().ticks_per_second as f64,
                    )?;
                    out.accept(target.dispatch_input(TimelineInput::TickDt(ticks))?);
                }
                if let TimelineEditor::Workspace(ws) = target
                    && (ws.session().view_repaint_hint().needs_tick() || ws.playback().is_playing())
                {
                    let view_out = ws.advance_view(dt)?;
                    out.accept(view_out);
                }
            }
            if target.pending_transaction().is_some() {
                ui.disable();
            }
            self.toolbar(ui, target, out)?;
            if self.config.track_header_width > 0.0 {
                self.filters(ui, target, out)?;
            }
            let size = ui.available_size();
            self.canvas(ui, target, size, clip_painter, out)?;
            let pending = target.pending_transaction().is_some();
            out.needs_redraw |= pending != self.last_pending;
            out.pending_transaction = pending;
            self.last_pending = pending;
            out.needs_tick = target.session().repaint_hint().needs_tick();
            if out.needs_tick || out.needs_redraw {
                ui.ctx().request_repaint();
            }
            let after = target.session().revisions();
            let new = target.session().viewport;
            out.changes.or_assign(InputChanges {
                document_changed: stamp != target.stamp(),
                selection_changed: before.selection != after.selection,
                viewport_changed: old != new,
                zoom_changed: new.zoom_changed_from(&old),
                scroll_changed: old.scroll_y_px.to_bits() != new.scroll_y_px.to_bits(),
                visibility_changed: before.visibility != after.visibility,
                playhead_changed: before.playhead != after.playhead,
                playback_changed: playback.state() != target.playback().state()
                    || playback.speed().to_bits() != target.playback().speed().to_bits()
                    || playback.loop_mode() != target.playback().loop_mode(),
                preview_changed: preview != target.doc().active_preview_stamp(),
                overlay_changed: before.overlay != after.overlay,
            });
            out.finish_capture(target, self.frame_start_button);
            self.frame_output.sync_effects_from(out);
            Ok(())
        })
        .inner
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        ui.horizontal_wrapped(|ui| -> PlanResult<()> {
            let transport = target.edit_capabilities().contains(Caps::TRANSPORT);
            let playing = target.playback().is_playing();
            if ui
                .add_enabled(
                    transport,
                    egui::Button::selectable(playing, if playing { "Pause" } else { "Play" })
                        .min_size(vec2(52.0, 0.0)),
                )
                .on_hover_text("Play / pause (Space)")
                .clicked()
            {
                target.toggle_playback();
                out.needs_redraw = true;
            }
            if ui
                .add_enabled(transport, egui::Button::new("Stop"))
                .on_hover_text("Stop and rewind to the first item")
                .clicked()
            {
                self.cancel_target(target)?;
                out.accept(target.stop()?);
            }
            let range = target.playback().loop_mode().range();
            if ui
                .add_enabled(transport, egui::Button::selectable(range.is_some(), "Loop"))
                .clicked()
            {
                target.toggle_loop(self.config.loop_range);
                out.needs_redraw = true;
            }
            let mut readout = StackLabel::<64>::new();
            let mode = target.session().viewport.ruler_mode;
            format_playhead_readout(
                target.doc().timebase(),
                mode,
                target.playback().playhead(),
                &mut readout,
            );
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let color = self.config.theme.playhead;
            let baseline = dopesheet::format::playhead_readout_baseline(mode);
            let galley =
                ui.painter()
                    .layout_no_wrap(readout.as_str().to_owned(), font.clone(), color);
            let baseline_width = ui
                .painter()
                .layout_no_wrap(baseline.to_owned(), font, color)
                .size()
                .x;
            let width = baseline_width.max(galley.size().x) + 8.0;
            let height = ui.spacing().interact_size.y.max(galley.size().y);
            let (cell, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let pos = cell.right_center() - vec2(galley.size().x + 4.0, galley.size().y * 0.5);
            ui.painter().with_clip_rect(cell).galley(pos, galley, color);
            ui.separator();
            for undo in [true, false] {
                let label = if undo {
                    target.undo_label()
                } else {
                    target.redo_label()
                };
                let button = ui.add_enabled(
                    label.is_some() && target.pending_transaction().is_none(),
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
                    out.accept(target.execute_command(command)?);
                }
            }
            ui.separator();
            if target.pending_transaction().is_some() {
                ui.weak("Awaiting approval");
            }
            self.view_controls(ui, target, out)?;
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
                out.needs_redraw |= target.set_retime_cage_enabled(!cage)?;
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
            out.needs_redraw |= target.set_view_mode(match view {
                1 => ViewMode::GraphEditor {
                    y_mode: self.y_mode,
                },
                2 => ViewMode::Split {
                    split_ratio: self.split_ratio.unwrap_or(0.54),
                    y_mode: self.y_mode,
                },
                _ => ViewMode::DopeSheet,
            })?;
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
                    let supported = mode.resolve_for_timebase(target.doc().timebase()) == mode;
                    ui.add_enabled_ui(supported, |ui| {
                        ui.selectable_value(&mut ruler, mode, ruler_label(mode))
                            .on_disabled_hover_text(
                                "Drop-frame timecode requires 29.97 or 59.94 fps",
                            );
                    });
                }
            });
        if ruler != target.session().viewport.ruler_mode {
            out.needs_redraw |= target.set_ruler_mode(ruler)?;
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
                if !filter.name_query.is_empty()
                    && ui.button("×").on_hover_text("Clear search").clicked()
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
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.canvas(ui, &mut workspace.editor(), size, None, out)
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
        let (full_rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let mut headers = header_width(size.x, self.config.track_header_width);
        let view = &mut target.session_mut().viewport;
        view.canvas_px = (size.x - headers, size.y);
        view.layout.header_width_px = headers;
        let (pointer, pressed, down, focused) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.focused,
            )
        });
        let local = pointer.map(|p| p - full_rect.min);
        let first_input = self.last_input_frame != Some(ui.ctx().cumulative_frame_nr());
        if !focused || !ui.is_enabled() || local.is_none() {
            self.resizing = None;
        }
        let hovered = local
            .filter(|_| {
                focused
                    && ui.is_enabled()
                    && ui.rect_contains_pointer(full_rect)
                    && self.row_drag.is_none()
                    && target.captured_button().is_none()
            })
            .and_then(|p| Divider::hit(&target.session().viewport, p.x, p.y));
        if first_input
            && pressed
            && let Some(divider) = hovered
        {
            self.resizing = Some(divider);
        }
        let divider = self.resizing.or(hovered);
        if first_input && let (Some(drag), Some(p)) = (self.resizing, local) {
            match drag {
                Divider::Header(offset) => {
                    let next = header_width(size.x, (p.x - offset).max(4.0));
                    if next.to_bits() != headers.to_bits() && !pressed {
                        headers = next;
                        self.config.track_header_width = next;
                        out.needs_redraw = true;
                    }
                }
                Divider::Split(offset) => {
                    let ruler = target.session().viewport.layout.ruler_height_px;
                    if size.y > ruler && !pressed {
                        let ratio = Viewport2D::clamp_split_ratio(
                            (p.y - offset - ruler) / (size.y - ruler),
                        );
                        self.split_ratio = Some(ratio);
                        out.needs_redraw |= target.mutate_viewport(|v| {
                            if let ViewMode::Split { split_ratio, .. } = &mut v.mode {
                                *split_ratio = ratio;
                            }
                        })?;
                    }
                }
            }
        }
        if !down {
            self.resizing = None;
        }
        let canvas = Rect::from_min_max(full_rect.min + vec2(headers, 0.0), full_rect.max);
        let viewport = &mut target.session_mut().viewport;
        viewport.canvas_px = (canvas.width(), canvas.height());
        viewport.layout.header_width_px = headers;
        let response = ui.interact(
            canvas,
            ui.scope_id().with("timeline-canvas"),
            Sense::click_and_drag(),
        );
        out.canvas_rect = Some(canvas);
        out.canvas_hovered = divider.is_none() && response.hovered();
        if !response.context_menu_opened() {
            self.context_menu.clear_target();
        }
        if first_input
            && divider.is_some()
            && ui.input(|input| input.pointer.button_pressed(egui::PointerButton::Secondary))
        {
            self.context_menu.clear_target();
            egui::Popup::close_id(ui.ctx(), egui::Popup::context_menu(&response).get_id());
        }
        if first_input && target.pending_transaction().is_none() && response.secondary_clicked() {
            self.context_menu.clear_target();
            if divider.is_none()
                && target.captured_button().is_none()
                && let Some(pos) = response.interact_pointer_pos()
            {
                let local = pos - canvas.min;
                self.context_menu.lock_target(
                    target.doc(),
                    target.session(),
                    (local.x, local.y),
                )?;
            }
            if self.context_menu.hit().is_none() {
                egui::Popup::close_id(ui.ctx(), egui::Popup::context_menu(&response).get_id());
            }
        }
        self.canvas_input(ui, &response, target, out, divider.is_some())?;
        let mut menu_action = None;
        if target.pending_transaction().is_none() && self.context_menu.hit().is_some() {
            response.context_menu(|ui| {
                menu_action = self.context_menu.menu(
                    ui,
                    target.doc(),
                    target.session(),
                    target.clipboard().is_some(),
                );
            });
        }
        if first_input
            && let Some(action) = menu_action
            && self.context_menu.apply(target, action)?
        {
            out.needs_redraw = true;
            out.committed = target.last_commit().cloned();
        }
        if !response.context_menu_opened() {
            self.context_menu.clear_target();
        }
        if first_input {
            self.scroll_headers(ui, canvas, target, out)?;
        }
        out.project(target)?;
        if target.pending_transaction().is_none() && divider.is_none() && headers > 0.0 {
            let action = self.header_input(ui, canvas, target);
            if first_input && let Some(action) = action {
                out.accept(target.execute_outliner_command(action)?);
                out.project(target)?;
            }
        }
        if divider.is_none()
            && (out.canvas_hovered || target.captured_button().is_some())
            && let Some(icon) = self.last_cursor
        {
            ui.ctx().set_cursor_icon(icon);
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
            target.snapshot(),
            theme,
        );
        if let Some(divider) = divider {
            let (a, b, icon) = match divider {
                Divider::Header(_) => (
                    canvas.left_top(),
                    canvas.left_bottom(),
                    CursorIcon::ResizeHorizontal,
                ),
                Divider::Split(_) => {
                    let y =
                        canvas.top() + viewport.pane_y_ranges().graph.map_or(0.0, |pane| pane.0);
                    (
                        pos2(canvas.left(), y),
                        pos2(canvas.right(), y),
                        CursorIcon::ResizeVertical,
                    )
                }
            };
            ui.ctx().set_cursor_icon(icon);
            ui.painter()
                .line_segment([a, b], egui::Stroke::new(1.0_f32, theme.snap));
        }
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
            let changed = target.scroll_tracks_wheel(-dy)?;
            out.needs_redraw |= changed;
            out.changes.viewport_changed |= changed;
        }
        Ok(())
    }

    fn pointer_move(
        &mut self,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
        pointer_px: (f32, f32),
        modifiers: Modifiers,
    ) -> PlanResult<()> {
        let sample = HoverSample::new(target, pointer_px, modifiers);
        let exiting = pointer_px == (-1.0, -1.0) && self.grabbed.is_none();
        let already_outside = exiting
            && self
                .hover_sample
                .is_some_and(|last| last.pointer_px == pointer_px);
        if !already_outside && (self.hover_sample != Some(sample) || self.grabbed.is_some()) {
            let outcome = target.dispatch_input(TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            })?;
            self.hover_sample = Some(HoverSample::new(target, pointer_px, modifiers));
            self.last_cursor = Some(cursor_icon(outcome.cursor));
            out.accept(outcome);
        }
        Ok(())
    }

    fn canvas_input(
        &mut self,
        ui: &Ui,
        response: &Response,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
        on_divider: bool,
    ) -> PlanResult<()> {
        let (focused, pointer) = ui.input(|input| (input.focused, input.pointer.interact_pos()));
        let frame = ui.ctx().cumulative_frame_nr();
        if response.has_focus() {
            lock_canvas_focus(ui, response.id);
        }
        if self.last_input_frame == Some(frame) {
            return Ok(());
        }
        self.last_input_frame = Some(frame);
        self.grabbed = target.captured_button().map(egui_button);
        if target.pending_transaction().is_some() {
            self.row_drag = None;
            self.hover_sample = None;
            return Ok(());
        }
        if !focused {
            out.accept(target.dispatch_input(TimelineInput::WindowBlur)?);
        }
        if !focused || !response.enabled() {
            self.cancel_target(target)?;
            return Ok(());
        }
        let eligible = !on_divider && (response.hovered() || response.is_pointer_button_down_on());
        let local = |point: Pos2| {
            (
                point.x - response.rect.left(),
                point.y - response.rect.top(),
            )
        };
        let mut current = pointer;
        let mut key_focus = response.has_focus();
        let menu_open = egui::Popup::is_any_open(ui.ctx())
            || (response.secondary_clicked() && self.context_menu.hit().is_some());
        let mut request_focus = false;
        // egui 0.38 counts our focusable canvas as keyboard input too.
        let text_focused = ui.ctx().text_edit_focused();
        let keyboard_available =
            !text_focused && (!ui.ctx().egui_wants_keyboard_input() || response.has_focus());
        ui.input(|input| -> PlanResult<()> {
            let mut copy = input
                .events
                .iter()
                .any(|event| matches!(event, Event::Copy));
            let mut paste = input
                .events
                .iter()
                .any(|event| matches!(event, Event::Paste(_)));
            for event in &input.events {
                if target.pending_transaction().is_some() {
                    break;
                }
                match *event {
                    Event::PointerMoved(pos) => {
                        current = Some(pos);
                        if self.grabbed.is_some() || (eligible && response.rect.contains(pos)) {
                            self.pointer_move(target, out, local(pos), modifiers(input.modifiers))?;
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
                            if let Some(mapped) = pointer_button(button) {
                                let outcome =
                                    target.dispatch_input(TimelineInput::PointerDown {
                                        button: mapped,
                                        pointer_px: local(pos),
                                        modifiers: mods,
                                    })?;
                                self.grabbed = outcome.captured_button.map(egui_button);
                                self.last_cursor = Some(cursor_icon(outcome.cursor));
                                out.accept(outcome);
                            }
                        } else if !pressed && self.grabbed == Some(button) {
                            self.grabbed = None;
                            self.hover_sample = None;
                            if let Some(mapped) = pointer_button(button) {
                                out.accept(target.dispatch_input(TimelineInput::PointerUp {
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
                            out.accept(target.dispatch_input(input)?);
                        }
                    }
                    Event::Copy if key_focus && keyboard_available && !menu_open => {
                        if copy {
                            out.accept(target.execute_command(TimelineCommand::CopySelection)?);
                            copy = false;
                        }
                    }
                    Event::Paste(_) if key_focus && keyboard_available && !menu_open => {
                        if paste {
                            out.accept(target.execute_command(TimelineCommand::PasteAtPlayhead)?);
                            paste = false;
                        }
                    }
                    Event::Key {
                        key,
                        pressed: true,
                        repeat,
                        modifiers: egui_modifiers,
                        ..
                    } => {
                        let mods = modifiers(egui_modifiers);
                        let capture_escape = key == Key::Escape
                            && !text_focused
                            && (self.grabbed.is_some() || target.captured_button().is_some());
                        if capture_escape && !menu_open && !repeat {
                            out.accept(target.execute_command(TimelineCommand::Cancel)?);
                            self.grabbed = target.captured_button().map(egui_button);
                            continue;
                        }
                        let raw_clipboard = (mods.command || mods.ctrl)
                            && match key {
                                Key::C => input
                                    .events
                                    .iter()
                                    .any(|event| matches!(event, Event::Copy)),
                                Key::V => input
                                    .events
                                    .iter()
                                    .any(|event| matches!(event, Event::Paste(_))),
                                _ => false,
                            };
                        if !menu_open
                            && !raw_clipboard
                            && key_focus
                            && keyboard_available
                            && let Some(key) = timeline_key(key)
                            && (!repeat
                                || matches!(
                                    key,
                                    TimelineKey::Left
                                        | TimelineKey::Right
                                        | TimelineKey::Plus
                                        | TimelineKey::Minus
                                ))
                        {
                            out.accept(target.dispatch_input(TimelineInput::KeyDown {
                                key,
                                modifiers: mods,
                            })?);
                            if key == TimelineKey::Escape {
                                self.grabbed = target.captured_button().map(egui_button);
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
            lock_canvas_focus(ui, response.id);
        }

        if target.pending_transaction().is_some() {
            return Ok(());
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
            self.pointer_move(
                target,
                out,
                pointer_px,
                ui.input(|input| modifiers(input.modifiers)),
            )?;
        }
        self.hovered = eligible && current.is_some_and(|pos| response.rect.contains(pos));
        Ok(())
    }

    fn header_input(
        &mut self,
        ui: &Ui,
        canvas: Rect,
        target: &TimelineEditor<'_>,
    ) -> Option<OutlinerCommand> {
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
            let clip = clip.intersect(layout.row);
            let id = ui.scope_id().with(("track", row.track_id));
            if let Some(rect) = layout.collapse
                && interact_rect(ui, rect, clip, id.with("collapse"), Sense::click())
                    .is_some_and(|response| response.clicked())
            {
                action = Some(OutlinerCommand::ToggleCollapsed(row.track_id));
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
                    let intent = if mods.ctrl || mods.command {
                        SelectionIntent::Toggle
                    } else if mods.shift {
                        SelectionIntent::Extend
                    } else {
                        SelectionIntent::Replace
                    };
                    action = Some(OutlinerCommand::SelectTrack {
                        track: row.track_id,
                        intent,
                    });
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
                    for (flag, label, active) in track_flag_actions(row) {
                        if ui
                            .add_enabled(
                                flag_editable(target, row, flag),
                                egui::Button::selectable(active, label),
                            )
                            .clicked()
                        {
                            action = Some(OutlinerCommand::ToggleFlag {
                                track: row.track_id,
                                flag,
                            });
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
                for (rect, (flag, label, _)) in rects.into_iter().zip(track_flag_actions(row)) {
                    if flag_editable(target, row, flag)
                        && interact_rect(ui, rect, clip, id.with(label), Sense::click())
                            .is_some_and(|response| response.on_hover_text(label).clicked())
                    {
                        action = Some(OutlinerCommand::ToggleFlag {
                            track: row.track_id,
                            flag,
                        });
                    }
                }
            }
        }
        let released =
            ui.input(|input| input.pointer.button_released(egui::PointerButton::Primary));
        let pointer = ui.input(|input| input.pointer.interact_pos());
        if let Some(drag) = self.row_drag.filter(|_| released)
            && target.doc().validate_stamp(drag.stamp).is_ok()
            && let Some((row, after)) = pointer
                .and_then(|point| drop_row(rows, target.doc(), drag.track, header, clip, point))
        {
            let index = siblings(target.doc(), drag.track)?
                .iter()
                .filter(|&&id| id != drag.track)
                .position(|&id| id == row.track_id)?
                + usize::from(after);
            action = Some(OutlinerCommand::MoveTrack {
                track: drag.track,
                parent: target.doc().track(drag.track)?.parent(),
                index,
            });
        }
        if released || !ui.input(|input| input.pointer.primary_down()) {
            self.row_drag = None;
        } else if started.is_some() {
            self.row_drag = started;
        }
        action
    }
}

fn track_flag_actions(row: VisibleTrackRow) -> [(TrackFlags, &'static str, bool); 3] {
    [
        (TrackFlags::MUTE, "Mute track", row.muted),
        (TrackFlags::SOLO, "Solo track", row.solo),
        (TrackFlags::LOCKED, "Lock track", row.locked),
    ]
}

fn flag_editable(target: &TimelineEditor<'_>, row: VisibleTrackRow, flag: TrackFlags) -> bool {
    target.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
        && (!row.effective_locked
            || (flag == TrackFlags::LOCKED
                && row.locked
                && target
                    .doc()
                    .track(row.track_id)
                    .and_then(dopesheet::model::TrackEntry::parent)
                    .is_none_or(|parent| target.doc().ensure_track_editable(parent).is_ok())))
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

fn siblings(doc: &TimelineDoc, track: TrackId) -> Option<&[TrackId]> {
    let tree = doc.track_tree();
    Some(match tree.get(track)?.parent() {
        Some(parent) => tree.children_of(parent)?,
        None => tree.roots(),
    })
}

fn adjacent_move(doc: &TimelineDoc, track: TrackId, down: bool) -> Option<OutlinerCommand> {
    let list = siblings(doc, track)?;
    let i = list.iter().position(|&id| id == track)?;
    (if down { i + 1 < list.len() } else { i > 0 }).then_some(OutlinerCommand::MoveSibling {
        track,
        forward: down,
    })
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

fn modifiers(mods: egui::Modifiers) -> Modifiers {
    Modifiers {
        shift: mods.shift,
        ctrl: mods.ctrl,
        alt: mods.alt,
        command: mods.command,
    }
}

fn lock_canvas_focus(ui: &Ui, id: Id) {
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            id,
            egui::EventFilter {
                escape: true,
                horizontal_arrows: true,
                vertical_arrows: false,
                tab: false,
            },
        );
    });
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
        Key::Delete => TimelineKey::Delete,
        Key::Backspace => TimelineKey::Backspace,
        Key::A => TimelineKey::KeyA,
        Key::C => TimelineKey::KeyC,
        Key::V => TimelineKey::KeyV,
        Key::D => TimelineKey::KeyD,
        Key::R => TimelineKey::KeyR,
        Key::K => TimelineKey::KeyK,
        Key::S => TimelineKey::KeyS,
        Key::OpenBracket => TimelineKey::BracketLeft,
        Key::CloseBracket => TimelineKey::BracketRight,
        Key::Comma => TimelineKey::Comma,
        Key::Period => TimelineKey::Period,
        Key::Plus | Key::Equals => TimelineKey::Plus,
        Key::Minus => TimelineKey::Minus,
        Key::Num0 => TimelineKey::Zero,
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
        CursorHint::ResizeNwse => CursorIcon::ResizeNwSe,
        CursorHint::ResizeNesw => CursorIcon::ResizeNeSw,
        CursorHint::Move | CursorHint::AllScroll => CursorIcon::Move,
        CursorHint::NotAllowed => CursorIcon::NotAllowed,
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
            frame.accept(event(i));
            assert_eq!(frame.playback_intervals.len(), 1);
            frame.accept(event(i + 1));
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
        frame.accept(event(i));
    }
    for (i, interval) in frame.playback_intervals.iter().enumerate() {
        assert_eq!(Some(*interval), event(i as i64).playback_interval);
    }
    assert_eq!(frame.playback_intervals.len(), 5);
    let mut cache = TimelineWidgetOutput::default();
    cache.sync_effects_from(&frame);
    let alloc = allocation_counter::measure(|| {
        for _ in 0..32 {
            frame.clear();
            frame.sync_effects_from(&cache);
            cache.sync_effects_from(&frame);
            assert_eq!(frame.playback_intervals.len(), 5);
            cache.clear();
            cache.sync_effects_from(&frame);
        }
    });
    assert_eq!(alloc.bytes_total, 0);
}
