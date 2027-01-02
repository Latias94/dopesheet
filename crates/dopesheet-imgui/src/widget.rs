use dear_imgui_rs::{
    InvisibleButtonMouseButtons, InvisibleButtonOptions, ItemHoveredFlags, MouseButton, StyleColor,
    Ui,
};
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::{InputChanges, InputOutcome, RepaintHint};
use dopesheet::nle::PlanResult;
use dopesheet::studio::{DEFAULT_SPLIT_RATIO, OutlinerController, SplitLayout};
use dopesheet::time::TickRange;
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{ViewMode, Viewport2D, YAxisMode};
use dopesheet::{DopesheetWorkspace, MultiViewHost, SessionId, TimelineEditor};

use crate::context_menu::ContextMenuState;
use crate::draw::{Canvas, PayloadLabel};
use crate::input::{CanvasInput, advance_playback, advance_view_only};
use crate::outliner::{OutlinerAction, header_input, track_headers};
use crate::{ClipContentPainter, StackLabel, TimelineTheme, format_playhead_readout};

/// Chooses who advances a single-view workspace. Multi-view panes always use the host clock.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackDrive {
    /// Advance by the Dear `ImGui` frame delta while playing.
    #[default]
    Widget,
    /// Leave advancement to the host. Transport controls and seeks remain active.
    Host,
}

/// Presentation options. The workspace owns view mode, zoom, and transport.
#[derive(Clone, Copy, Debug)]
pub struct TimelineWidgetConfig {
    pub theme: TimelineTheme,
    /// Controls automatic advancement for single-view workspaces.
    pub playback_drive: PlaybackDrive,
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
            playback_drive: PlaybackDrive::default(),
            track_header_width: SplitLayout::default().header_width_px,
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
    /// Scheduling hint from the session (`Idle`, `Continuous`, or `AfterMs`).
    pub repaint_hint: RepaintHint,
    /// Derived from [`Self::repaint_hint`]: true while playing or animating the viewport.
    pub needs_tick: bool,
    /// Latest transport traversal or seek, for hosts that sample on playback.
    pub playback_interval: Option<EvalInterval>,
    /// Traversals and seeks produced by the widget in input order. Host steps are excluded.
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
    /// Reset frame effects while retaining storage for playback interval overflow.
    pub fn clear(&mut self) {
        self.playback_intervals.clear();
        *self = Self {
            playback_intervals: core::mem::take(&mut self.playback_intervals),
            ..Self::default()
        };
    }

    fn finish_capture(
        &mut self,
        target: &mut TimelineEditor<'_>,
        start: Option<dopesheet::interaction::PointerButton>,
    ) {
        target.take_pending_capture_release();
        self.captured_button = target.captured_button();
        self.capture = dopesheet::CaptureEffect::from_transition(start, self.captured_button);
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
        self.repaint_hint = self.repaint_hint.merge(outcome.repaint_hint);
        self.needs_tick = self.repaint_hint.needs_tick() || outcome.needs_tick;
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
    outliner: OutlinerController,
    split_layout: SplitLayout,
    y_mode: YAxisMode,
    split_ratio: Option<f32>,
    resizing: Option<Divider>,
    configured_width: Option<f32>,
    filter_scratch: dopesheet::view::TrackFilter,
}

#[derive(Debug, Clone, Copy)]
enum Divider {
    Header(f32),
    Split(f32),
}

const SPLIT_SASH_HALF_HEIGHT: f32 = 4.0;

fn resolve_split_layout(base: SplitLayout, total_width: f32, enabled: bool) -> (f32, (f32, f32)) {
    if !enabled {
        return (0.0, (0.0, 0.0));
    }
    let mut layout = base;
    // Keep at least half the narrowest panel available for the timeline canvas.
    let narrow_max = (total_width * 0.48).max(120.0);
    layout.max_header_px = layout.max_header_px.min(narrow_max);
    layout.min_header_px = layout.min_header_px.min(layout.max_header_px);
    let regions = layout.resolve(total_width);
    (regions.header_x.1, regions.sash_x)
}

fn split_sash_top(view: &Viewport2D) -> Option<f32> {
    if matches!(view.mode, ViewMode::Split { .. }) {
        view.pane_y_ranges()
            .graph
            .filter(|(top, bottom)| top < bottom)
            .map(|(top, _)| top)
    } else {
        None
    }
}

fn sash(ui: &Ui, id: &str, pos: [f32; 2], size: [f32; 2]) -> (bool, bool) {
    if size.into_iter().any(|side| side <= 0.0) {
        return (false, false);
    }
    ui.set_cursor_screen_pos(pos);
    ui.invisible_button(id, size);
    (ui.is_item_hovered(), ui.is_item_activated())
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
        let mut out = TimelineWidgetOutput::default();
        self.show_into(ui, id, ws, config, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show`], clearing and reusing the caller's output each frame.
    pub fn show_into(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut DopesheetWorkspace,
        config: &TimelineWidgetConfig,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        self.show_with_painter_into(ui, id, ws, config, None, out)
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
        self.show_with_painter_into(ui, id, ws, config, painter, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show_with_painter`], clearing and reusing the caller's output each frame.
    pub fn show_with_painter_into(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut DopesheetWorkspace,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.show_view(ui, id, ws.editor(), config, painter, out)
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
        let mut out = TimelineWidgetOutput::default();
        self.show_pane_into(ui, id, host, pane, config, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show_pane`], clearing and reusing the caller's output each frame.
    pub fn show_pane_into(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
        config: &TimelineWidgetConfig,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        self.show_pane_with_painter_into(ui, id, host, pane, config, None, out)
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
        let mut out = TimelineWidgetOutput::default();
        self.show_pane_with_painter_into(ui, id, host, pane, config, painter, &mut out)?;
        Ok(out)
    }

    /// Like [`Self::show_pane_with_painter`], clearing and reusing the caller's output each frame.
    #[allow(clippy::too_many_arguments)]
    pub fn show_pane_with_painter_into(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        out.clear();
        self.show_view(ui, id, host.editor(pane)?, config, painter, out)
    }

    fn show_view(
        &mut self,
        ui: &Ui,
        id: &str,
        mut ws: TimelineEditor<'_>,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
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
        let pending = ws.pending_transaction().is_some();
        let disabled = ui.begin_disabled_with_cond(pending);
        out.needs_redraw = !pending && reconcile_modes(&mut ws)?;
        if !pending && let TimelineEditor::Workspace(workspace) = &mut ws {
            match config.playback_drive {
                PlaybackDrive::Widget => advance_playback(ui, workspace, out)?,
                PlaybackDrive::Host => advance_view_only(ui, workspace, out)?,
            }
        }
        self.toolbar(ui, &mut ws, config, out)?;
        drop(disabled);
        let disabled = ui.begin_disabled_with_cond(ws.pending_transaction().is_some());
        if config.track_header_width > 0.0 {
            let current = &ws.session().track_filter;
            self.filter_scratch
                .name_query
                .clone_from(&current.name_query);
            self.filter_scratch.animated_only = current.animated_only;
            self.filter_scratch.selected_only = current.selected_only;
            if filter_bar(ui, &mut self.filter_scratch) {
                self.input.cancel(&mut ws, out)?;
                out.needs_redraw |= ws.set_track_filter(self.filter_scratch.clone())?;
            }
        }
        drop(disabled);
        self.show_canvas(ui, &mut ws, ui.content_region_avail(), config, painter, out)?;
        let transport = ws.playback();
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
            playback_changed: playback.state() != transport.state()
                || playback.speed().to_bits() != transport.speed().to_bits()
                || playback.loop_mode() != transport.loop_mode(),
            preview_changed: preview != ws.doc().active_preview_stamp(),
            overlay_changed: before.overlay != after.overlay,
        });
        out.finish_capture(&mut ws, start_button);
        out.pending_transaction = ws.pending_transaction().is_some();
        out.repaint_hint = ws.session().repaint_hint();
        out.needs_tick = out.repaint_hint.needs_tick();
        Ok(())
    }

    /// Releases input capture and cancels a live edit when the host hides the widget.
    pub fn cancel_input(&mut self, ws: &mut DopesheetWorkspace) -> PlanResult<()> {
        self.resizing = None;
        self.context_menu.close();
        self.outliner.cancel_flag_paint();
        self.outliner.cancel_reparent_drag();
        self.input
            .cancel(&mut ws.editor(), &mut TimelineWidgetOutput::default())
    }

    /// Releases input capture and cancels a live edit in a controlled pane.
    pub fn cancel_pane_input(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> PlanResult<()> {
        self.resizing = None;
        self.context_menu.close();
        self.outliner.cancel_flag_paint();
        self.outliner.cancel_reparent_drag();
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
        let playing = ws.playback().is_playing();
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
        let range = ws.playback().loop_mode().range();
        if toggle(ui, "Loop", range.is_some(), 50.0, "Loop playback") {
            ws.toggle_loop(config.loop_range);
            out.needs_redraw = true;
        }
        drop(transport);
        let mut readout = StackLabel::<64>::new();
        let mode = ws.session().viewport.ruler_mode;
        format_playhead_readout(
            ws.doc().timebase(),
            mode,
            ws.playback().playhead(),
            &mut readout,
        );
        // Hosts can supply proportional digits. Reserve equal columns at the widest digit.
        let digit_width = (b'0'..=b'9')
            .map(|digit| {
                let mut bytes = [0; 4];
                ui.calc_text_size(&*char::from(digit).encode_utf8(&mut bytes))[0]
            })
            .fold(0.0, f32::max);
        let advance = |ch: char, measured: f32| {
            if ch.is_ascii_digit() {
                digit_width
            } else {
                measured
            }
        };
        let measure = |text: &str| {
            text.chars()
                .map(|ch| {
                    let mut bytes = [0; 4];
                    advance(ch, ui.calc_text_size(&*ch.encode_utf8(&mut bytes))[0])
                })
                .sum::<f32>()
        };
        let baseline = dopesheet::format::playhead_readout_baseline(mode);
        let width = measure(baseline).max(measure(readout.as_str())) + 8.0;
        toolbar.item(width);
        let [x, y] = ui.cursor_screen_pos();
        let height = ui.frame_height();
        ui.dummy([width, height]);
        ui.with_window_draw_list(|draw| {
            let _clip = draw.push_clip_rect([x, y], [x + width, y + height], true);
            let mut right = x + width - 4.0;
            let top = y + (height - ui.text_line_height()) * 0.5;
            for ch in readout.as_str().chars().rev() {
                let mut bytes = [0; 4];
                let glyph = ch.encode_utf8(&mut bytes);
                let width = ui.calc_text_size(&*glyph)[0];
                let advance = advance(ch, width);
                right -= advance;
                draw.add_text(
                    [right + (advance - width) * 0.5, top],
                    config.theme.playhead,
                    glyph,
                );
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
                    split_ratio: self.split_ratio.unwrap_or(DEFAULT_SPLIT_RATIO),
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
        let header_enabled = config.track_header_width > 0.0;
        if self.configured_width != Some(config.track_header_width) {
            self.configured_width = Some(config.track_header_width);
            self.split_layout.header_width_px = config.track_header_width.max(0.0);
        }
        let (mut headers, sash_x) = resolve_split_layout(self.split_layout, width, header_enabled);
        let origin = ui.cursor_screen_pos();
        let viewport = &mut ws.session_mut().viewport;
        viewport.canvas_px = (width - headers, height);
        viewport.layout.header_width_px = headers;
        let split_top = split_sash_top(viewport);
        let [mx, my] = ui.mouse_pos();
        let (x, y) = (mx - origin[0], my - origin[1]);
        let blocked = ws.pending_transaction().is_some();
        if blocked
            || !ui.is_window_focused()
            || !ui.is_mouse_pos_valid()
            || ws.captured_button().is_some()
        {
            self.resizing = None;
        }
        let mut hovered = None;
        if !blocked && ws.captured_button().is_none() && ui.drag_drop_payload().is_none() {
            // Header sash sits strictly inside the Header's trailing edge (never steals canvas px).
            if headers > 0.0 && sash_x.1 > sash_x.0 {
                let (over, active) = sash(
                    ui,
                    "##header-sash",
                    [origin[0] + sash_x.0, origin[1]],
                    [sash_x.1 - sash_x.0, height],
                );
                if over || active {
                    hovered = Some(Divider::Header(x - headers));
                }
                if active && ui.is_window_focused() {
                    self.resizing = hovered;
                }
            }
            if let Some(top) = split_top {
                let half = SPLIT_SASH_HALF_HEIGHT;
                let (over, active) = sash(
                    ui,
                    "##split-sash",
                    [origin[0] + headers, origin[1] + top - half],
                    [width - headers, half * 2.0],
                );
                if over || active {
                    hovered = Some(Divider::Split(y - top));
                }
                if active && ui.is_window_focused() {
                    self.resizing = hovered;
                }
            }
        }
        let divider = self.resizing.or(hovered);
        if !ui.is_mouse_clicked(MouseButton::Left)
            && let Some(drag) = self.resizing
        {
            match drag {
                Divider::Header(offset) => {
                    let mut candidate = self.split_layout;
                    candidate.header_width_px = (x - offset).max(4.0);
                    let (next, _) = resolve_split_layout(candidate, width, header_enabled);
                    if next.to_bits() != headers.to_bits() {
                        headers = next;
                        self.split_layout.header_width_px = next;
                        out.needs_redraw = true;
                    }
                }
                Divider::Split(offset) => {
                    let ruler = ws.session().viewport.layout.ruler_height_px;
                    if height > ruler {
                        let ratio =
                            Viewport2D::clamp_split_ratio((y - offset - ruler) / (height - ruler));
                        self.split_ratio = Some(ratio);
                        self.split_layout.vertical_split_ratio = ratio;
                        out.needs_redraw |= ws.mutate_viewport(|view| {
                            if let ViewMode::Split { split_ratio, .. } = &mut view.mode {
                                *split_ratio = ratio;
                            }
                        })?;
                    }
                }
            }
        }
        if !ui.is_mouse_down(MouseButton::Left) {
            self.resizing = None;
        }
        let canvas_origin = [origin[0] + headers, origin[1]];
        let viewport = &mut ws.session_mut().viewport;
        viewport.canvas_px = (width - headers, height);
        viewport.layout.header_width_px = headers;
        // Canvas starts at exact `headers` (`canvas_x == (header_w, total)` from SplitLayout).
        let left = headers.min(width);
        let buttons = InvisibleButtonOptions::new()
            .mouse_buttons(InvisibleButtonMouseButtons::LEFT | InvisibleButtonMouseButtons::MIDDLE);
        let canvas_item = |id, top: f32, bottom: f32| {
            if left >= width || top >= bottom {
                return false;
            }
            ui.set_cursor_screen_pos([origin[0] + left, origin[1] + top]);
            ui.invisible_button_options(id, [width - left, bottom - top], buttons);
            ui.is_item_hovered()
        };
        let canvas_hovered = if let Some(split) = split_sash_top(viewport) {
            let above = canvas_item(
                "##dopesheet-sheet-canvas",
                0.0,
                split - SPLIT_SASH_HALF_HEIGHT,
            );
            let below = canvas_item(
                "##dopesheet-graph-canvas",
                split + SPLIT_SASH_HALF_HEIGHT,
                height,
            );
            above || below
        } else {
            canvas_item("##dopesheet-canvas", 0.0, height)
        };
        out.canvas_hovered = divider.is_none() && canvas_hovered;
        self.input.update(ui, ws, canvas_origin, out)?;
        let blocked = ws.pending_transaction().is_some();
        if !blocked
            && out.canvas_hovered
            && ui.is_mouse_clicked(MouseButton::Right)
            && !self.input.has_capture()
        {
            let [x, y] = ui.mouse_pos();
            let local_px = (x - canvas_origin[0], y - canvas_origin[1]);
            if self.context_menu.open(ws.doc(), ws.session(), local_px)? {
                ui.open_popup("##timeline-context");
            }
        }
        if !blocked && headers > 0. {
            let [x, y] = ui.mouse_pos();
            let wheel = ui.io().mouse_wheel();
            if wheel != 0.
                && ws.captured_button().is_none()
                && self.resizing.is_none()
                && ui.drag_drop_payload().is_none()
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
        let row_action =
            if !blocked && headers > 0.0 && divider.is_none() && ws.captured_button().is_none() {
                ui.with_window_draw_list(|draw| {
                    header_input(
                        ui,
                        Canvas {
                            draw,
                            origin,
                            theme: &config.theme,
                        },
                        headers,
                        ws,
                        &mut self.outliner,
                    )
                })
            } else {
                None
            };
        let stamp = ws.stamp();
        let mut changed = false;
        if let Some(action) = row_action {
            match action {
                OutlinerAction::Command(cmd) => {
                    let outcome = ws.execute_outliner_command(cmd)?;
                    changed |= outcome.needs_redraw;
                    out.accept(&outcome);
                }
                OutlinerAction::Selection(next) => {
                    if *ws.session().selection != next {
                        *ws.session_mut().selection = next;
                        ws.sync_links()?;
                        changed = true;
                        out.changes.selection_changed = true;
                    }
                }
                OutlinerAction::Edit { outcome, label } => {
                    if ws.apply_outcome(outcome, label)?.is_some() {
                        changed = true;
                    }
                }
            }
        }
        if ws.pending_transaction().is_none() {
            changed |= self.context_menu.show_popup(ui, ws)?;
        }
        if stamp != ws.stamp() {
            out.committed = ws.last_commit().cloned();
        }
        if changed {
            out.project(ws)?;
            out.needs_redraw = true;
        }
        let drag_feedback = ws.session().active_drag_feedback();
        ui.with_window_draw_list(|draw| {
            let canvas = Canvas {
                draw,
                origin: canvas_origin,
                theme: &config.theme,
            };
            let viewport = &ws.session().viewport;
            canvas.render(
                ui,
                viewport,
                ws.doc(),
                ws.snapshot(),
                config.payload_label,
                painter,
            );
            if let Some(feedback) = drag_feedback {
                canvas.drag_feedback_hud(ui, viewport, ws.doc(), feedback);
            }
            if headers > 0.0 {
                track_headers(ui, Canvas { origin, ..canvas }, headers, ws, &self.outliner);
            }
            if let Some(divider) = divider {
                use dear_imgui_rs::MouseCursor;
                match divider {
                    Divider::Header(_) => {
                        ui.set_mouse_cursor(Some(MouseCursor::ResizeEW));
                        canvas.line([0.0, 0.0], [0.0, height], config.theme.snap, 1.0);
                    }
                    Divider::Split(_) => {
                        ui.set_mouse_cursor(Some(MouseCursor::ResizeNS));
                        if let Some((top, _)) = viewport.pane_y_ranges().graph {
                            canvas.line([0.0, top], [width - headers, top], config.theme.snap, 1.0);
                        }
                    }
                }
            }
        });
        if headers > 0.0 {
            ui.set_cursor_screen_pos([origin[0], origin[1] + height]);
            ui.dummy([0.0, 0.0]);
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
        let _disabled =
            ui.begin_disabled_with_cond(label.is_none() || ws.pending_transaction().is_some());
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
