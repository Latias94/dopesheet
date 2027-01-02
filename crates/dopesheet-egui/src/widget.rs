use std::time::Duration;

use dopesheet::DocumentStamp;
use dopesheet::OutlinerCommand;
use dopesheet::TimelineEditor;
use dopesheet::error::Result;
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::SelectionIntent;
use dopesheet::interaction::{
    AutoKeyMode, CursorHint, EditCapabilities as Caps, EditToolMode, HitTarget, InputChanges,
    InputOutcome, Modifiers, PlayheadFollowMode, PointerButton, RepaintHint, RetimePivotMode,
    TimelineCommand, TimelineInput, TimelineKey, TimelineSession, WheelGranularity,
};
use dopesheet::model::{TimelineDoc, TrackFlags, TrackKind};
use dopesheet::nle::PlanResult;
use dopesheet::studio::{
    BreadcrumbBarModel, DEFAULT_SPLIT_RATIO, DropZone, FilterChipState, FocusArbitration,
    FocusState, InlineRenameState, OutlinerAction, OutlinerController, OutlinerFlag, SplitLayout,
    StudioFocusRing, StudioRegion, ToolbarAction, ToolbarState, ViewportBarsController,
    key_allows_repeat,
};
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{
    CurveIsolationMode, ExtrapolationVisibility, QuatGraphMode, RangeBarConfig, RangeBarHit,
    TrackKindFilter, ViewMode, ViewRevisions, Viewport2D, VisibleTrackKind, VisibleTrackRow,
    YAxisMode,
};
use dopesheet::{
    ClipId, DopesheetWorkspace, MultiViewHost, SessionId, TickRange, TickReal, TrackId,
};
use egui::{
    Button, ComboBox, CursorIcon, Event, Id, Key, MouseWheelUnit, Pos2, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};

use crate::draw::{
    header_rect, header_row_clips, header_row_layout, header_rows_clip, render_drag_feedback,
    render_headers_with_state, render_timeline,
};
use crate::theme::alpha;
use crate::{
    ClipContentPainter, ContextMenuState, StackLabel, TimelineTheme, format_playhead_readout,
};

const RANGE_BAR_THICKNESS: f32 = 12.0;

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
    /// Whether to display interactive horizontal `TimeRangeBar` and vertical `ValueRangeBar`.
    pub show_range_bars: bool,
    /// Whether to show the v0.8 NLE tool, extrapolation, ghost, isolation, and quat-mode bar.
    pub show_studio_tools: bool,
}

impl Default for TimelineWidgetConfig {
    fn default() -> Self {
        Self {
            theme: TimelineTheme::default(),
            playback_drive: PlaybackDrive::default(),
            track_header_width: SplitLayout::default().header_width_px,
            loop_range: None,
            show_range_bars: true,
            show_studio_tools: true,
        }
    }
}

/// Renders a clickable `SubSequence` breadcrumb bar backed by [`BreadcrumbBarModel`].
/// Returns `Some(target_depth)` when the user clicks an ancestor breadcrumb to pop out.
pub fn show_breadcrumb_bar(
    ui: &mut Ui,
    model: &BreadcrumbBarModel,
    theme: &TimelineTheme,
) -> Option<usize> {
    if model.items.is_empty() {
        return None;
    }
    let mut target_depth = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (idx, item) in model.items.iter().enumerate() {
            let is_last = idx + 1 == model.items.len();
            if idx > 0 {
                ui.label(RichText::new("›").color(theme.muted_text));
            }
            if idx == 0 {
                // Crisp vector root icon (no font dependency)
                let (icon_rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                let p = ui.painter();
                let col = if is_last {
                    theme.muted_text
                } else {
                    theme.selection
                };
                let c = icon_rect.center();
                let roof = [
                    pos2(c.x - 4.5, c.y - 0.2),
                    pos2(c.x, c.y - 4.5),
                    pos2(c.x + 4.5, c.y - 0.2),
                ];
                p.add(egui::Shape::line(roof.to_vec(), Stroke::new(1.25, col)));
                p.rect_stroke(
                    Rect::from_min_max(pos2(c.x - 3.0, c.y - 0.2), pos2(c.x + 3.0, c.y + 4.0)),
                    0.5,
                    Stroke::new(1.15, col),
                    StrokeKind::Inside,
                );
            }
            if is_last {
                ui.label(RichText::new(&item.label).strong().color(theme.text));
            } else if ui
                .add(Button::new(RichText::new(&item.label).color(theme.selection)).frame(false))
                .on_hover_text("Return to this sequence level")
                .clicked()
            {
                target_depth = model.target_depth_for_click(idx);
            }
        }
        if model.can_pop() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("↑ Up")
                    .on_hover_text("Pop out one sub-sequence level")
                    .clicked()
                {
                    target_depth = Some(model.items.len().saturating_sub(2));
                }
            });
        }
    });
    target_depth
}

/// Effects produced by a widget frame. Edits may await host approval.
#[derive(Clone, Debug, Default)]
pub struct TimelineWidgetOutput {
    /// Data canvas in screen coordinates, excluding the header column.
    pub canvas_rect: Option<Rect>,
    pub canvas_hovered: bool,
    pub needs_redraw: bool,
    pub needs_tick: bool,
    /// Unified scheduling hint from the core session (`Idle`, `Continuous`, `AfterMs`).
    pub repaint_hint: RepaintHint,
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
    /// Set when the user double-clicked a clip or chose `Drill Into Sub-Sequence` from its menu.
    pub drill_into_clip: Option<ClipId>,
    /// Active keyboard focus region in [`StudioFocusRing`].
    pub active_region: StudioRegion,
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
        self.repaint_hint = RepaintHint::Idle;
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
        self.drill_into_clip = None;
    }

    fn sync_effects_from(&mut self, other: &Self) {
        self.needs_redraw = other.needs_redraw;
        self.changes = other.changes;
        self.updated_layers = other.updated_layers;
        if self.committed != other.committed {
            self.committed.clone_from(&other.committed);
        }
        self.playback_interval = other.playback_interval;
        if other.drill_into_clip.is_some() {
            self.drill_into_clip = other.drill_into_clip;
        }
        self.active_region = other.active_region;
        let copied = self.playback_intervals.len();
        self.playback_intervals
            .extend(other.playback_intervals[copied..].iter().copied());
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
        self.repaint_hint = self.repaint_hint.merge(outcome.repaint_hint);
        self.needs_tick = self.repaint_hint.needs_tick() || outcome.needs_tick;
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
    outliner: OutlinerController,
    inline_rename: InlineRenameState,
    inline_rename_just_started: bool,
    filter_chips: FilterChipState,
    search_box_id: Option<Id>,
    focus_ring: StudioFocusRing,
    bars: ViewportBarsController,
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
    reparent_stamp: Option<DocumentStamp>,
    flag_paint_stamp: Option<DocumentStamp>,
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

fn resolve_split(total_width: f32, preferred_header: f32) -> (SplitLayout, f32) {
    if preferred_header <= 0.0 {
        let layout = SplitLayout {
            header_width_px: 0.0,
            min_header_px: 0.0,
            max_header_px: 0.0,
            sash_width_px: 0.0,
            ..SplitLayout::default()
        };
        return (layout, 0.0);
    }
    let max_ratio_w = (total_width * 0.48).max(120.0);
    let layout = SplitLayout {
        header_width_px: preferred_header,
        min_header_px: 4.0,
        max_header_px: max_ratio_w.min(SplitLayout::default().max_header_px),
        ..SplitLayout::default()
    };
    let resolved = layout.resolve(total_width);
    (layout, resolved.header_x.1)
}

#[derive(Debug, Clone, Copy)]
enum Divider {
    Header(f32),
    Split(f32),
}

impl Divider {
    fn hit(
        split: SplitLayout,
        total_width: f32,
        view: &Viewport2D,
        x: f32,
        y: f32,
    ) -> Option<Self> {
        let regions = split.resolve(total_width);
        let width = regions.header_x.1;
        if width > 0.0 && x >= regions.sash_x.0 && x <= regions.sash_x.1 {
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

fn reconcile_modes(editor: &mut TimelineEditor<'_>) -> dopesheet::Result<bool> {
    let viewport = editor.session().viewport;
    let ruler = viewport
        .ruler_mode
        .resolve_for_timebase(editor.doc().timebase());
    let secondary_ruler = viewport
        .secondary_ruler_mode
        .map(|mode| mode.resolve_for_timebase(editor.doc().timebase()));
    let mut mode = viewport.mode;
    if let ViewMode::Split { split_ratio, .. } = &mut mode {
        *split_ratio = Viewport2D::clamp_split_ratio(*split_ratio);
    }
    if mode == viewport.mode
        && ruler == viewport.ruler_mode
        && secondary_ruler == viewport.secondary_ruler_mode
    {
        return Ok(false);
    }
    editor.mutate_viewport(|view| {
        view.mode = mode;
        view.ruler_mode = ruler;
        view.secondary_ruler_mode = secondary_ruler;
    })
}

impl TimelineWidget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Active keyboard focus region tracked by [`StudioFocusRing`].
    pub const fn active_region(&self) -> StudioRegion {
        self.focus_ring.active
    }

    /// Updates whether the enclosing Studio shell displays a breadcrumb bar (included in `Tab` cycling).
    pub fn set_has_breadcrumb(&mut self, has_breadcrumb: bool) {
        self.focus_ring.set_has_breadcrumb(has_breadcrumb);
    }

    /// Read-only view of the active inline track rename state.
    pub const fn inline_rename(&self) -> &InlineRenameState {
        &self.inline_rename
    }

    /// Programmatically begins inline track renaming in the Outliner.
    pub fn begin_inline_rename(&mut self, doc: &TimelineDoc, track: TrackId) -> bool {
        if self.inline_rename.begin(doc, track) {
            self.inline_rename_just_started = true;
            self.focus_ring.set(StudioRegion::Outliner);
            self.outliner.cancel_flag_paint();
            self.flag_paint_stamp = None;
            self.outliner.cancel_reparent_drag();
            self.reparent_stamp = None;
            true
        } else {
            false
        }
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
        self.outliner.cancel_reparent_drag();
        self.outliner.cancel_flag_paint();
        self.inline_rename.cancel();
        self.inline_rename_just_started = false;
        self.reparent_stamp = None;
        self.flag_paint_stamp = None;
        if self.bars.cancel_all(target.session_mut())? {
            target.sync_links()?;
        }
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
                self.frame_start_button = match target.take_pending_capture_release() {
                    dopesheet::CaptureEffect::Release(button) => Some(button),
                    _ => target.captured_button(),
                };
            } else {
                out.sync_effects_from(&self.frame_output);
            }
            out.needs_redraw |= reconcile_modes(target)?;
            if new_frame && matches!(target, TimelineEditor::Workspace(_)) {
                let dt = ui.input(|input| f64::from(input.stable_dt.max(0.0)));
                let playing_nonzero =
                    target.playback().is_playing() && target.playback().speed() != 0.0;
                if self.config.playback_drive == PlaybackDrive::Widget && playing_nonzero {
                    let ticks = TickReal::try_from_f64(
                        dt * target.doc().timebase().ticks_per_second as f64,
                    )?;
                    out.accept(target.dispatch_input(TimelineInput::TickDt(ticks))?);
                }
                if let TimelineEditor::Workspace(ws) = target
                    && (ws.session().view_repaint_hint().needs_tick() || playing_nonzero)
                {
                    let view_out = ws.advance_view(dt)?;
                    out.accept(view_out);
                }
            }
            if !self
                .bars
                .value_bar_interactive(target.session(), target.doc())
            {
                self.bars.pointer_up_value_bar();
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
            out.active_region = self.focus_ring.active;
            self.last_pending = pending;

            // Single scheduling source via RepaintHint — zero idle repaint spin!
            let hint = target.session().repaint_hint();
            out.repaint_hint = hint;
            out.needs_tick = hint.needs_tick();
            match hint {
                RepaintHint::Continuous => ui.ctx().request_repaint(),
                RepaintHint::AfterMs(ms) => {
                    ui.ctx()
                        .request_repaint_after(Duration::from_millis(u64::from(ms)));
                }
                RepaintHint::Idle => {
                    if out.needs_redraw {
                        ui.ctx().request_repaint();
                    }
                }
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
        let mut pending_action: Option<ToolbarAction> = None;
        let tb = ToolbarState::from_session(target.session());

        ui.horizontal_wrapped(|ui| -> PlanResult<()> {
            let transport = target.edit_capabilities().contains(Caps::TRANSPORT);
            let playing = target.playback().is_playing();
            if ui
                .add_enabled(
                    transport,
                    Button::selectable(playing, if playing { "Pause" } else { "Play" })
                        .min_size(vec2(52.0, 0.0)),
                )
                .on_hover_text("Play / pause (Space)")
                .clicked()
            {
                target.toggle_playback();
                out.needs_redraw = true;
            }
            if ui
                .add_enabled(transport, Button::new("Stop"))
                .on_hover_text("Stop and rewind to the first item")
                .clicked()
            {
                self.cancel_target(target)?;
                out.accept(target.stop()?);
            }
            if ui
                .add_enabled(transport, Button::selectable(tb.loop_enabled, "Loop"))
                .on_hover_text("Toggle loop playback")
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
                    Button::new(if undo { "Undo" } else { "Redo" }),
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
            self.view_controls(ui, target, out, &mut pending_action)?;
            let snap_btn = ui
                .selectable_label(tb.snap_enabled, "Snap")
                .on_hover_text("Toggle magnetic time & value snapping");
            if snap_btn.clicked() {
                pending_action = Some(ToolbarAction::ToggleSnap);
            }
            if ui
                .add_enabled(
                    target.edit_capabilities().contains(Caps::KEY_EDIT),
                    Button::selectable(tb.retime_cage_enabled, "Retime"),
                )
                .on_hover_text("Show the retime cage for selected keys")
                .clicked()
            {
                pending_action = Some(ToolbarAction::ToggleRetimeCage);
            }
            if ui
                .button("Fit All")
                .on_hover_text("Frame the timeline (Shift+F frames the selection)")
                .clicked()
            {
                self.cancel_target(target)?;
                out.needs_redraw |= target.frame_all()?;
            }
            Ok(())
        })
        .inner?;

        let wide_enough = ui.available_width() >= 540.0 && ui.available_height() >= 220.0;
        if self.config.show_studio_tools && wide_enough {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (mode, label, tip) in [
                    (EditToolMode::Select, "Select", "Select & transform tool"),
                    (EditToolMode::Trim, "Trim", "Trim clip edges"),
                    (EditToolMode::Roll, "Roll", "Roll edit adjacent clip seam"),
                    (EditToolMode::Ripple, "Ripple", "Ripple edit clips"),
                    (
                        EditToolMode::Razor,
                        "Razor",
                        "Blade cut clip at pointer (Shift+Click cuts all tracks)",
                    ),
                    (EditToolMode::Slip, "Slip", "Slip source media in-point"),
                    (
                        EditToolMode::Slide,
                        "Slide",
                        "Slide clip between neighboring trims",
                    ),
                ] {
                    if ui
                        .selectable_label(tb.tool_mode == mode, label)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        pending_action = Some(ToolbarAction::SetToolMode(mode));
                    }
                }
                ui.separator();
                let inf_label = match tb.extrapolation_visibility {
                    ExtrapolationVisibility::Always => "Inf: All",
                    ExtrapolationVisibility::NonHoldOnly => "Inf: Cycle",
                    ExtrapolationVisibility::Hidden | _ => "Inf: Off",
                };
                if ui
                    .selectable_label(
                        tb.extrapolation_visibility != ExtrapolationVisibility::Hidden,
                        inf_label,
                    )
                    .on_hover_text("Cycle pre/post-infinity extrapolation visibility")
                    .clicked()
                {
                    pending_action = Some(ToolbarAction::CycleExtrapolation);
                }
                let quat_label = match tb.quat_graph_mode {
                    QuatGraphMode::AngularVelocityDeg => "Q: °/s",
                    QuatGraphMode::AngularVelocityRad => "Q: r/s",
                    QuatGraphMode::ComponentsXyzw | _ => "Q: XYZW",
                };
                if ui
                    .button(quat_label)
                    .on_hover_text("Switch quaternion Graph Editor mode (XYZW / Angular Velocity)")
                    .clicked()
                {
                    let next = match tb.quat_graph_mode {
                        QuatGraphMode::ComponentsXyzw => QuatGraphMode::AngularVelocityDeg,
                        QuatGraphMode::AngularVelocityDeg => QuatGraphMode::AngularVelocityRad,
                        _ => QuatGraphMode::ComponentsXyzw,
                    };
                    pending_action = Some(ToolbarAction::SetQuatGraphMode(next));
                }
                let iso_label = match tb.curve_isolation {
                    CurveIsolationMode::Off => "Iso: Off",
                    CurveIsolationMode::SoloPinned => "Iso: Solo",
                    CurveIsolationMode::DimUnpinned | _ => "Iso: Dim",
                };
                if ui
                    .selectable_label(tb.curve_isolation != CurveIsolationMode::Off, iso_label)
                    .on_hover_text(format!(
                        "Cycle pinned curve isolation ({} pinned)",
                        tb.pinned_curve_count
                    ))
                    .clicked()
                {
                    pending_action = Some(ToolbarAction::CycleCurveIsolation);
                }
                if ui
                    .button("Ghost")
                    .on_hover_text("Capture current curves as translucent ghost reference")
                    .clicked()
                {
                    pending_action = Some(ToolbarAction::CaptureGhosts);
                }
                if tb.has_ghost_curves {
                    if ui
                        .selectable_label(tb.ghost_curves_visible, "Show Ghost")
                        .on_hover_text("Toggle ghost curve visibility")
                        .clicked()
                    {
                        pending_action = Some(ToolbarAction::ToggleGhosts);
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text("Clear ghost curves")
                        .clicked()
                    {
                        pending_action = Some(ToolbarAction::ClearGhosts);
                    }
                }
                if ui
                    .selectable_label(tb.show_clip_warp_overlay, "Warp")
                    .on_hover_text("Toggle on-clip TimeWarp speed-ramp overlay")
                    .clicked()
                {
                    pending_action = Some(ToolbarAction::ToggleClipWarpOverlay);
                }
                let follow_label = match tb.follow_mode {
                    PlayheadFollowMode::Off => "Follow: Off",
                    PlayheadFollowMode::Page => "Follow: Page",
                    PlayheadFollowMode::Continuous | _ => "Follow: Cont",
                };
                if ui
                    .selectable_label(tb.follow_mode != PlayheadFollowMode::Off, follow_label)
                    .on_hover_text("Cycle playhead auto-scroll follow mode")
                    .clicked()
                {
                    pending_action = Some(ToolbarAction::CycleFollowMode);
                }
                ui.separator();
                let auto_key_label = match tb.auto_key_mode {
                    AutoKeyMode::Off => "Auto-Key: Off",
                    AutoKeyMode::ReplaceOnly => "Auto-Key: Replace",
                    AutoKeyMode::InsertOrReplace | _ => "Auto-Key: Insert",
                };
                if ui
                    .add_enabled(
                        target.edit_capabilities().contains(Caps::KEY_EDIT),
                        Button::selectable(tb.auto_key_mode != AutoKeyMode::Off, auto_key_label),
                    )
                    .on_hover_text(
                        "Cycle Auto-Key mode (Off / Replace Existing / Insert or Replace)",
                    )
                    .clicked()
                {
                    let next = match tb.auto_key_mode {
                        AutoKeyMode::Off => AutoKeyMode::ReplaceOnly,
                        AutoKeyMode::ReplaceOnly => AutoKeyMode::InsertOrReplace,
                        AutoKeyMode::InsertOrReplace | _ => AutoKeyMode::Off,
                    };
                    pending_action = Some(ToolbarAction::SetAutoKeyMode(next));
                }
                let pivot_short = match tb.retime_pivot_mode {
                    RetimePivotMode::SelectionCenter => "Pivot: Center",
                    RetimePivotMode::Playhead => "Pivot: Head",
                    RetimePivotMode::Custom(_) => "Pivot: Custom",
                    RetimePivotMode::OppositeEdge | _ => "Pivot: Opp",
                };
                let playhead_tick = target.playback().playhead().floor_tick();
                let mut next_pivot = None;
                ComboBox::from_id_salt("retime-pivot")
                    .width(92.0)
                    .selected_text(pivot_short)
                    .show_ui(ui, |ui| {
                        for (choice, label) in [
                            (RetimePivotMode::OppositeEdge, "Opposite Edge"),
                            (RetimePivotMode::SelectionCenter, "Selection Center"),
                            (RetimePivotMode::Playhead, "Playhead"),
                            (RetimePivotMode::Custom(playhead_tick), "Custom (Playhead)"),
                        ] {
                            let is_selected = matches!(
                                (tb.retime_pivot_mode, choice),
                                (RetimePivotMode::OppositeEdge, RetimePivotMode::OppositeEdge)
                                    | (
                                        RetimePivotMode::SelectionCenter,
                                        RetimePivotMode::SelectionCenter
                                    )
                                    | (RetimePivotMode::Playhead, RetimePivotMode::Playhead)
                                    | (RetimePivotMode::Custom(_), RetimePivotMode::Custom(_))
                            );
                            if ui.selectable_label(is_selected, label).clicked() {
                                next_pivot = Some(choice);
                            }
                        }
                    });
                if let Some(pivot) = next_pivot {
                    pending_action = Some(ToolbarAction::SetRetimePivotMode(pivot));
                }
            });
        }

        if let Some(action) = pending_action {
            out.needs_redraw |=
                apply_editor_toolbar_action(target, action, self.config.loop_range)?;
        }
        Ok(())
    }

    fn view_controls(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
        pending_action: &mut Option<ToolbarAction>,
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
                    split_ratio: self.split_ratio.unwrap_or(DEFAULT_SPLIT_RATIO),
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
        let cur_secondary = target.session().viewport.secondary_ruler_mode;
        let mut next_secondary = cur_secondary;
        let sec_selected_text = match cur_secondary {
            None => "2nd: Off",
            Some(RulerMode::Seconds) => "2nd: Sec",
            Some(RulerMode::Frames) => "2nd: Frames",
            Some(RulerMode::Smpte { drop_frame: false }) => "2nd: SMPTE",
            Some(RulerMode::Smpte { drop_frame: true }) => "2nd: SMPTE DF",
            Some(RulerMode::Musical) => "2nd: Musical",
        };
        ComboBox::from_id_salt("secondary-ruler")
            .width(86.0)
            .selected_text(sec_selected_text)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut next_secondary, None, "Off");
                for mode in [
                    RulerMode::Seconds,
                    RulerMode::Frames,
                    RulerMode::Smpte { drop_frame: false },
                    RulerMode::Smpte { drop_frame: true },
                    RulerMode::Musical,
                ] {
                    let supported = mode.resolve_for_timebase(target.doc().timebase()) == mode;
                    ui.add_enabled_ui(supported, |ui| {
                        ui.selectable_value(&mut next_secondary, Some(mode), ruler_label(mode))
                            .on_disabled_hover_text(
                                "Drop-frame timecode requires 29.97 or 59.94 fps",
                            );
                    });
                }
            });
        if next_secondary != cur_secondary {
            *pending_action = Some(ToolbarAction::SetSecondaryRulerMode(next_secondary));
        }
        Ok(())
    }

    fn filters(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let wide_filters = ui.available_width() >= 540.0 && ui.available_height() >= 200.0;
        let changed = ui
            .horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                self.filter_chips = FilterChipState::from_filter(&target.session().track_filter);
                let chips = &mut self.filter_chips;
                ui.label(RichText::new("Outliner").color(self.config.theme.muted_text));
                let search_resp = ui.add(
                    TextEdit::singleline(&mut chips.name_query)
                        .desired_width(if wide_filters { 136.0 } else { 110.0 })
                        .hint_text("Search tracks"),
                );
                self.search_box_id = Some(search_resp.id);
                let mut changed = search_resp.changed();
                if !chips.name_query.is_empty()
                    && ui.button("×").on_hover_text("Clear search").clicked()
                {
                    chips.name_query.clear();
                    changed = true;
                }
                if wide_filters {
                    if ui
                        .selectable_label(chips.kind_mask.is_empty(), "All")
                        .on_hover_text("Show all track kinds")
                        .clicked()
                        && !chips.kind_mask.is_empty()
                    {
                        chips.toggle_kind(TrackKindFilter::ALL);
                        changed = true;
                    }
                    for (kind, label) in [
                        (TrackKindFilter::CURVE, "Curve"),
                        (TrackKindFilter::QUAT, "Quat"),
                        (TrackKindFilter::DISCRETE, "Disc"),
                        (TrackKindFilter::CLIP, "Clip"),
                        (TrackKindFilter::MARKER, "Mark"),
                    ] {
                        if ui
                            .selectable_label(chips.kind_mask.contains(kind), label)
                            .clicked()
                        {
                            chips.toggle_kind(kind);
                            changed = true;
                        }
                    }
                }
                if ui
                    .selectable_label(chips.animated_only, "Anim")
                    .on_hover_text("Show animated tracks")
                    .clicked()
                {
                    chips.toggle_animated_only();
                    changed = true;
                }
                if ui
                    .selectable_label(chips.selected_only, "Sel")
                    .on_hover_text("Show selected tracks and tracks owning selected items")
                    .clicked()
                {
                    chips.toggle_selected_only();
                    changed = true;
                }
                if wide_filters {
                    if ui
                        .selectable_label(chips.has_modifiers_only, "FX")
                        .on_hover_text("Show tracks with curve modifiers")
                        .clicked()
                    {
                        chips.toggle_modifiers_only();
                        changed = true;
                    }
                    let lock_label = match chips.locked_filter {
                        None => "Lock: All",
                        Some(true) => "Locked",
                        Some(false) => "Unlocked",
                    };
                    if ui
                        .selectable_label(chips.locked_filter.is_some(), lock_label)
                        .on_hover_text("Cycle lock filter (All / Locked / Unlocked)")
                        .clicked()
                    {
                        chips.cycle_locked_filter();
                        changed = true;
                    }
                    if chips.active_chip_count() > 0
                        && ui
                            .small_button("Reset")
                            .on_hover_text("Clear all filter chips")
                            .clicked()
                    {
                        chips.clear_all();
                        changed = true;
                    }
                }
                changed
            })
            .inner;
        if changed {
            self.cancel_target(target)?;
            target.set_track_filter(self.filter_chips.to_filter())?;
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

        // Reserve optional bottom TimeRangeBar and right-edge ValueRangeBar (respecting Normalized mode!).
        let show_time_bar = self.config.show_range_bars
            && self.config.track_header_width > 0.0
            && size.y >= 120.0
            && size.x >= 200.0;
        let has_graph_pane = matches!(
            target.session().viewport.mode,
            ViewMode::GraphEditor { .. } | ViewMode::Split { .. }
        );
        let value_bar_interactive = self
            .bars
            .value_bar_interactive(target.session(), target.doc());
        let show_value_bar = self.config.show_range_bars
            && self.config.track_header_width > 0.0
            && has_graph_pane
            && value_bar_interactive
            && size.y >= 140.0
            && size.x >= 300.0;

        let main_h = if show_time_bar {
            (size.y - RANGE_BAR_THICKNESS).max(1.0)
        } else {
            size.y
        };
        let main_w = if show_value_bar {
            (size.x - RANGE_BAR_THICKNESS).max(1.0)
        } else {
            size.x
        };

        let (split_layout, mut headers) = resolve_split(main_w, self.config.track_header_width);
        let view = &mut target.session_mut().viewport;
        view.canvas_px = ((main_w - headers).max(1.0), main_h);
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
        let range_bar_active = self.bars.is_dragging();
        let hovered = local
            .filter(|p| {
                focused
                    && ui.is_enabled()
                    && ui.rect_contains_pointer(full_rect)
                    && p.x <= main_w
                    && p.y <= main_h
                    && self.outliner.dragging_track().is_none()
                    && !self.outliner.is_painting_flags()
                    && !range_bar_active
                    && target.captured_button().is_none()
            })
            .and_then(|p| Divider::hit(split_layout, main_w, &target.session().viewport, p.x, p.y));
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
                    let (_, next) = resolve_split(main_w, (p.x - offset).max(4.0));
                    if next.to_bits() != headers.to_bits() && !pressed {
                        headers = next;
                        self.config.track_header_width = next;
                        out.needs_redraw = true;
                    }
                }
                Divider::Split(offset) => {
                    let ruler = target.session().viewport.effective_ruler_height_px();
                    if main_h > ruler && !pressed {
                        let ratio = Viewport2D::clamp_split_ratio(
                            (p.y - offset - ruler) / (main_h - ruler),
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
        let canvas = Rect::from_min_max(
            full_rect.min + vec2(headers, 0.0),
            full_rect.min + vec2(main_w, main_h),
        );
        let viewport = &mut target.session_mut().viewport;
        viewport.canvas_px = (canvas.width(), canvas.height());
        viewport.layout.header_width_px = headers;
        let response = ui.interact(
            canvas,
            ui.scope_id().with("timeline-canvas"),
            Sense::click_and_drag(),
        );
        out.canvas_rect = Some(canvas);
        out.canvas_hovered = divider.is_none() && !range_bar_active && response.hovered();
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
                && !range_bar_active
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
        self.canvas_input(
            ui,
            &response,
            target,
            out,
            divider.is_some() || range_bar_active,
        )?;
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
        if first_input && let Some(action) = menu_action {
            let res = self.context_menu.apply_studio(target, action)?;
            if res.published {
                out.needs_redraw = true;
                out.committed = target.last_commit().cloned();
            }
            if res.session_changed {
                out.needs_redraw = true;
            }
            if let Some(track) = res.begin_rename
                && inline_rename_edit_rect(canvas, target, track).is_some()
                && self.begin_inline_rename(target.doc(), track)
            {
                out.needs_redraw = true;
            }
            if let Some(clip) = res.drill_into_clip {
                out.drill_into_clip = Some(clip);
            }
        }
        if !response.context_menu_opened() {
            self.context_menu.clear_target();
        }
        if first_input {
            self.scroll_headers(ui, canvas, target, out)?;
        }
        out.project(target)?;
        if target.pending_transaction().is_none()
            && divider.is_none()
            && !range_bar_active
            && headers > 0.0
            && !self.inline_rename.is_active()
        {
            self.header_input(ui, canvas, target, first_input, out)?;
        } else {
            self.outliner.cancel_flag_paint();
            self.flag_paint_stamp = None;
            self.outliner.cancel_reparent_drag();
            self.reparent_stamp = None;
        }
        if divider.is_none()
            && !range_bar_active
            && (out.canvas_hovered || target.captured_button().is_some())
            && let Some(icon) = self.last_cursor
        {
            ui.ctx().set_cursor_icon(icon);
        }

        // Paint timeline, headers, live drag HUD, and active inline rename box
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
        if let Some(feedback) = target.session().active_drag_feedback() {
            render_drag_feedback(
                ui.painter(),
                canvas,
                target.doc(),
                viewport,
                feedback,
                theme,
            );
        }
        render_headers_with_state(
            ui.painter(),
            canvas,
            target.doc(),
            viewport,
            target.snapshot(),
            theme,
            Some(&self.outliner),
            self.inline_rename.active_track(),
        );
        if self.inline_rename.is_active() {
            if target.pending_transaction().is_none() && headers > 0.0 {
                self.inline_rename_overlay(ui, canvas, target, first_input, out)?;
            } else {
                self.inline_rename.cancel();
                self.inline_rename_just_started = false;
                out.needs_redraw = true;
            }
        }

        // Paint and interact with optional TimeRangeBar & ValueRangeBar
        if show_time_bar {
            let bar_rect = Rect::from_min_max(
                pos2(canvas.left(), canvas.bottom()),
                pos2(canvas.right(), full_rect.bottom()),
            );
            if headers > 0.0 {
                let corner = Rect::from_min_max(
                    pos2(full_rect.left(), canvas.bottom()),
                    pos2(canvas.left(), full_rect.bottom()),
                );
                ui.painter()
                    .rect_filled(corner, 0, self.config.theme.header);
                ui.painter().line_segment(
                    [corner.left_top(), corner.right_top()],
                    Stroke::new(1.0, self.config.theme.border),
                );
            }
            self.time_range_bar_ui(ui, bar_rect, target, first_input, out)?;
        } else if self.bars.time_drag().is_some() {
            self.bars.pointer_up_time_bar();
        }
        if show_value_bar {
            let panes = target.session().viewport.pane_y_ranges();
            if let Some((top, bottom)) = panes.graph.filter(|(t, b)| b - t >= 24.0) {
                let gutter = Rect::from_min_max(
                    pos2(canvas.right(), full_rect.top()),
                    pos2(full_rect.right(), full_rect.bottom()),
                );
                ui.painter()
                    .rect_filled(gutter, 0, self.config.theme.header);
                ui.painter().line_segment(
                    [gutter.left_top(), gutter.left_bottom()],
                    Stroke::new(1.0, self.config.theme.border),
                );
                let bar_rect = Rect::from_min_max(
                    pos2(canvas.right(), canvas.top() + top),
                    pos2(full_rect.right(), canvas.top() + bottom),
                );
                ui.painter().line_segment(
                    [bar_rect.left_top(), bar_rect.right_top()],
                    Stroke::new(1.0, self.config.theme.border),
                );
                self.value_range_bar_ui(ui, bar_rect, target, first_input, out)?;
            } else if self.bars.value_drag().is_some() {
                self.bars.pointer_up_value_bar();
            }
        } else if self.bars.value_drag().is_some() {
            self.bars.pointer_up_value_bar();
        }

        let viewport = &target.session().viewport;
        let theme = &self.config.theme;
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
                .line_segment([a, b], Stroke::new(1.5_f32, theme.selection));
        }

        // 3-zone reparent drag visual indicator
        if let Some(dragged) = self.outliner.dragging_track() {
            let header = header_rect(canvas, viewport);
            let pinned_h = target.snapshot().pinned_rows_height_px;
            let (sticky_clip, scroll_clip) = header_row_clips(header, viewport, pinned_h);
            if let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
                && let Some((row, zone)) = reparent_drop_target(
                    target.header_rows(),
                    dragged,
                    header,
                    sticky_clip,
                    scroll_clip,
                    pointer,
                )
            {
                let rect = header_row_layout(header, row).row;
                let clip = if row.row_pinned {
                    sticky_clip
                } else {
                    scroll_clip
                };
                let p = ui.painter().with_clip_rect(clip);
                match zone {
                    DropZone::Above => {
                        p.line_segment(
                            [
                                pos2(header.left() + 3.0, rect.top()),
                                pos2(header.right() - 3.0, rect.top()),
                            ],
                            Stroke::new(2.0_f32, theme.selection),
                        );
                    }
                    DropZone::Below => {
                        p.line_segment(
                            [
                                pos2(header.left() + 3.0, rect.bottom()),
                                pos2(header.right() - 3.0, rect.bottom()),
                            ],
                            Stroke::new(2.0_f32, theme.selection),
                        );
                    }
                    DropZone::InsideGroup => {
                        p.rect_filled(rect.shrink(1.0), 3, theme.selection_fill);
                        p.rect_stroke(
                            rect.shrink(1.0),
                            3,
                            Stroke::new(1.5_f32, theme.selection),
                            StrokeKind::Inside,
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn inline_rename_overlay(
        &mut self,
        ui: &mut Ui,
        canvas: Rect,
        target: &mut TimelineEditor<'_>,
        first_input: bool,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let Some(track_id) = self.inline_rename.active_track() else {
            return Ok(());
        };
        if target.pending_transaction().is_some()
            || !target.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
            || target.doc().ensure_track_editable(track_id).is_err()
        {
            self.inline_rename.cancel();
            self.inline_rename_just_started = false;
            out.needs_redraw = true;
            return Ok(());
        }
        let Some(edit_rect) = inline_rename_edit_rect(canvas, target, track_id) else {
            self.inline_rename.cancel();
            self.inline_rename_just_started = false;
            out.needs_redraw = true;
            return Ok(());
        };
        let id = ui.scope_id().with(("inline-rename", track_id));
        let response = ui.put(
            edit_rect,
            TextEdit::singleline(&mut self.inline_rename.buffer)
                .id(id)
                .desired_width(edit_rect.width()),
        );
        let just_started = self.inline_rename_just_started;
        if just_started {
            response.request_focus();
            self.inline_rename_just_started = false;
            return Ok(());
        }
        if !first_input {
            return Ok(());
        }
        let (enter, escape, focused) = ui.input(|i| {
            (
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Escape),
                i.focused,
            )
        });
        if escape || !focused {
            self.inline_rename.cancel();
            self.inline_rename_just_started = false;
            ui.memory_mut(|m| m.surrender_focus(id));
            out.needs_redraw = true;
        } else if enter || response.lost_focus() {
            match self.inline_rename.commit(target.doc()) {
                Ok(Some(delta)) => match target.apply_edit(&delta, "Rename track") {
                    Ok(Some(_)) => {
                        out.needs_redraw = true;
                        out.committed = target.last_commit().cloned();
                        out.project(target)?;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        self.inline_rename.cancel();
                        self.inline_rename_just_started = false;
                    }
                },
                Ok(None) => {}
                Err(_) => {
                    self.inline_rename.cancel();
                    self.inline_rename_just_started = false;
                }
            }
            ui.memory_mut(|m| m.surrender_focus(id));
            out.needs_redraw = true;
        }
        Ok(())
    }

    fn time_range_bar_ui(
        &mut self,
        ui: &Ui,
        rect: Rect,
        target: &mut TimelineEditor<'_>,
        first_input: bool,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        if !rect.is_positive() {
            return Ok(());
        }
        let config = RangeBarConfig {
            track_px: rect.width().max(1.0),
            min_thumb_px: 18.0_f32.min(rect.width().max(1.0)),
            handle_hit_px: 6.0,
        };
        let response = ui.interact(
            rect,
            ui.scope_id().with("time-range-bar"),
            Sense::click_and_drag(),
        );
        let pointer_x = ui
            .input(|i| i.pointer.interact_pos())
            .map(|p| (p.x - rect.left()).clamp(0.0, rect.width()));
        let blocked = target.pending_transaction().is_some() || !ui.is_enabled();

        if first_input {
            let mut changed = false;
            let cancel_requested = ui.input(|i| !i.focused || i.key_pressed(Key::Escape));
            let primary_down = ui.input(|i| i.pointer.primary_down());
            if self.bars.time_drag().is_some() {
                if blocked || cancel_requested {
                    changed |= self.bars.cancel_time_bar(target.session_mut())?;
                } else {
                    if let Some(x) = pointer_x {
                        changed |= self.bars.pointer_move_time_bar(target.session_mut(), x)?;
                    }
                    if !primary_down {
                        self.bars.pointer_up_time_bar();
                    }
                }
            } else if !blocked {
                if response.double_clicked_by(egui::PointerButton::Primary) {
                    changed |= with_session_and_doc(target, |session, doc| {
                        self.bars.double_click_time_bar(session, doc)
                    })?;
                } else if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(press_x) = ui
                        .input(|i| i.pointer.press_origin())
                        .map(|p| (p.x - rect.left()).clamp(0.0, rect.width()))
                    {
                        changed |= with_session_and_doc(target, |session, doc| {
                            self.bars
                                .pointer_down_time_bar(session, doc, config, press_x)
                        })?;
                    }
                    if self.bars.time_drag().is_some() {
                        if cancel_requested {
                            changed |= self.bars.cancel_time_bar(target.session_mut())?;
                        } else {
                            if let Some(x) = pointer_x {
                                changed |=
                                    self.bars.pointer_move_time_bar(target.session_mut(), x)?;
                            }
                            if !primary_down {
                                self.bars.pointer_up_time_bar();
                            }
                        }
                    }
                } else if response.clicked_by(egui::PointerButton::Primary)
                    && let Some(x) = pointer_x
                    && let Ok(pre_geom) =
                        self.bars
                            .time_bar_geometry(target.session(), target.doc(), config)
                    && matches!(
                        pre_geom.hit_test(x),
                        RangeBarHit::Before | RangeBarHit::After
                    )
                {
                    changed |= with_session_and_doc(target, |session, doc| {
                        self.bars.pointer_down_time_bar(session, doc, config, x)
                    })?;
                }
            }
            if changed {
                target.sync_links()?;
                out.needs_redraw = true;
            }
        }

        let Ok(geom) = self
            .bars
            .time_bar_geometry(target.session(), target.doc(), config)
        else {
            return Ok(());
        };
        let hover_hit = if response.hovered() {
            pointer_x.map(|x| geom.hit_test(x))
        } else {
            None
        };

        let theme = self.config.theme;
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0, theme.header);
        painter.line_segment(
            [rect.left_top(), rect.right_top()],
            Stroke::new(1.0, theme.border),
        );

        let time_drag = self.bars.time_drag();
        if let Some(drag) = time_drag {
            let icon = match drag.hit() {
                RangeBarHit::LeftHandle | RangeBarHit::RightHandle => CursorIcon::ResizeHorizontal,
                _ => CursorIcon::Grabbing,
            };
            ui.ctx().set_cursor_icon(icon);
        } else if let Some(hit) = hover_hit {
            match hit {
                RangeBarHit::LeftHandle | RangeBarHit::RightHandle => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
                RangeBarHit::Body => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                RangeBarHit::Before | RangeBarHit::After => {}
            }
        }

        let active = time_drag.is_some();
        let thumb_rect = Rect::from_min_max(
            pos2(rect.left() + geom.thumb_start_px, rect.top() + 2.0),
            pos2(rect.left() + geom.thumb_end_px, rect.bottom() - 2.0),
        );
        let fill = if active {
            alpha(theme.selection, 0.55)
        } else if matches!(
            hover_hit,
            Some(RangeBarHit::Body | RangeBarHit::LeftHandle | RangeBarHit::RightHandle)
        ) {
            alpha(theme.selection, 0.38)
        } else {
            alpha(theme.muted_text, 0.32)
        };
        painter.rect_filled(thumb_rect, 4, fill);
        let grip_color = |hit: RangeBarHit| {
            if time_drag.is_some_and(|d| d.hit() == hit) || hover_hit == Some(hit) {
                theme.hover_accent
            } else {
                alpha(theme.text, 0.65)
            }
        };
        for (x, hit) in [
            (thumb_rect.left() + 3.0, RangeBarHit::LeftHandle),
            (thumb_rect.right() - 3.0, RangeBarHit::RightHandle),
        ] {
            if thumb_rect.width() >= 14.0 {
                painter.line_segment(
                    [
                        pos2(x, thumb_rect.top() + 2.0),
                        pos2(x, thumb_rect.bottom() - 2.0),
                    ],
                    Stroke::new(1.5, grip_color(hit)),
                );
            }
        }
        Ok(())
    }

    fn value_range_bar_ui(
        &mut self,
        ui: &Ui,
        rect: Rect,
        target: &mut TimelineEditor<'_>,
        first_input: bool,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        if !rect.is_positive() {
            return Ok(());
        }
        let config = RangeBarConfig {
            track_px: rect.height().max(1.0),
            min_thumb_px: 18.0_f32.min(rect.height().max(1.0)),
            handle_hit_px: 6.0,
        };
        let response = ui.interact(
            rect,
            ui.scope_id().with("value-range-bar"),
            Sense::click_and_drag(),
        );
        let pointer_y = ui
            .input(|i| i.pointer.interact_pos())
            .map(|p| (rect.bottom() - p.y).clamp(0.0, rect.height()));
        let blocked = target.pending_transaction().is_some() || !ui.is_enabled();

        if first_input {
            let mut changed = false;
            let cancel_requested = ui.input(|i| !i.focused || i.key_pressed(Key::Escape));
            let primary_down = ui.input(|i| i.pointer.primary_down());
            if self.bars.value_drag().is_some() {
                if blocked || cancel_requested {
                    changed |= self.bars.cancel_value_bar(target.session_mut())?;
                } else {
                    if let Some(y) = pointer_y {
                        changed |= self.bars.pointer_move_value_bar(target.session_mut(), y)?;
                    }
                    if !primary_down {
                        self.bars.pointer_up_value_bar();
                    }
                }
            } else if !blocked {
                if response.double_clicked_by(egui::PointerButton::Primary) {
                    changed |= with_session_and_doc(target, |session, doc| {
                        self.bars.double_click_value_bar(session, doc)
                    })?;
                } else if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(press_y) = ui
                        .input(|i| i.pointer.press_origin())
                        .map(|p| (rect.bottom() - p.y).clamp(0.0, rect.height()))
                    {
                        changed |= with_session_and_doc(target, |session, doc| {
                            self.bars
                                .pointer_down_value_bar(session, doc, config, press_y)
                        })?;
                    }
                    if self.bars.value_drag().is_some() {
                        if cancel_requested {
                            changed |= self.bars.cancel_value_bar(target.session_mut())?;
                        } else {
                            if let Some(y) = pointer_y {
                                changed |=
                                    self.bars.pointer_move_value_bar(target.session_mut(), y)?;
                            }
                            if !primary_down {
                                self.bars.pointer_up_value_bar();
                            }
                        }
                    }
                } else if response.clicked_by(egui::PointerButton::Primary)
                    && let Some(y) = pointer_y
                    && let Ok(pre_geom) =
                        self.bars
                            .value_bar_geometry(target.session(), target.doc(), config)
                    && matches!(
                        pre_geom.hit_test(y),
                        RangeBarHit::Before | RangeBarHit::After
                    )
                {
                    changed |= with_session_and_doc(target, |session, doc| {
                        self.bars.pointer_down_value_bar(session, doc, config, y)
                    })?;
                }
            }
            if changed {
                target.sync_links()?;
                out.needs_redraw = true;
            }
        }

        let Ok(geom) = self
            .bars
            .value_bar_geometry(target.session(), target.doc(), config)
        else {
            return Ok(());
        };
        let hover_hit = if response.hovered() {
            pointer_y.map(|y| geom.hit_test(y))
        } else {
            None
        };

        let theme = self.config.theme;
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0, theme.header);
        painter.line_segment(
            [rect.left_top(), rect.left_bottom()],
            Stroke::new(1.0, theme.border),
        );

        let value_drag = self.bars.value_drag();
        if let Some(drag) = value_drag {
            let icon = match drag.hit() {
                RangeBarHit::LeftHandle | RangeBarHit::RightHandle => CursorIcon::ResizeVertical,
                _ => CursorIcon::Grabbing,
            };
            ui.ctx().set_cursor_icon(icon);
        } else if let Some(hit) = hover_hit {
            match hit {
                RangeBarHit::LeftHandle | RangeBarHit::RightHandle => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                }
                RangeBarHit::Body => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                RangeBarHit::Before | RangeBarHit::After => {}
            }
        }

        let active = value_drag.is_some();
        let thumb_rect = Rect::from_min_max(
            pos2(rect.left() + 2.0, rect.bottom() - geom.thumb_end_px),
            pos2(rect.right() - 2.0, rect.bottom() - geom.thumb_start_px),
        );
        let fill = if active {
            alpha(theme.selection, 0.55)
        } else if matches!(
            hover_hit,
            Some(RangeBarHit::Body | RangeBarHit::LeftHandle | RangeBarHit::RightHandle)
        ) {
            alpha(theme.selection, 0.38)
        } else {
            alpha(theme.muted_text, 0.32)
        };
        painter.rect_filled(thumb_rect, 4, fill);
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
            || self.outliner.dragging_track().is_some()
            || self.outliner.is_painting_flags()
            || self.inline_rename.is_active()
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
        blocked_by_chrome: bool,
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
            self.outliner.cancel_reparent_drag();
            self.outliner.cancel_flag_paint();
            self.inline_rename.cancel();
            self.inline_rename_just_started = false;
            self.hover_sample = None;
            let is_origin = target
                .pending_transaction()
                .is_some_and(|tx| tx.origin() == Some(target.session().id()));
            if is_origin && focused {
                let esc = ui.input(|input| {
                    input.events.iter().find_map(|event| match *event {
                        Event::Key {
                            key: Key::Escape,
                            pressed: true,
                            repeat: false,
                            modifiers: egui_modifiers,
                            ..
                        } => Some(modifiers(egui_modifiers)),
                        _ => None,
                    })
                });
                if let Some(mods) = esc {
                    let outcome = target.dispatch_input(TimelineInput::KeyDown {
                        key: TimelineKey::Escape,
                        modifiers: mods,
                    })?;
                    out.accept(outcome);
                    self.grabbed = target.captured_button().map(egui_button);
                }
            }
            return Ok(());
        }
        if !focused {
            out.accept(target.dispatch_input(TimelineInput::WindowBlur)?);
        }
        if !focused || !response.enabled() {
            self.cancel_target(target)?;
            return Ok(());
        }
        let eligible =
            !blocked_by_chrome && (response.hovered() || response.is_pointer_button_down_on());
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
        let live_focus = ui.memory(egui::Memory::focused);
        let text_focused = ui.ctx().text_edit_focused() && live_focus.is_some();
        let other_wants_kb = ui.ctx().egui_wants_keyboard_input() && !response.has_focus();
        let mut surrender_tab_focus = false;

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
                let focus_state = FocusState {
                    active_gesture: self.grabbed.is_some() || target.captured_button().is_some(),
                    active_text_input: text_focused || other_wants_kb,
                    open_popup: menu_open,
                    canvas_hovered: eligible && current.is_some_and(|p| response.rect.contains(p)),
                    canvas_focused: key_focus,
                };
                let focus_decision = FocusArbitration::decide_with_inline_rename(
                    focus_state,
                    self.inline_rename.is_active(),
                );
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
                            self.focus_ring.set(StudioRegion::TimelineCanvas);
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
                    } if eligible && self.grabbed.is_none() && focus_decision.allow_wheel_zoom => {
                        if let Some(pos) = current.filter(|&pos| response.rect.contains(pos)) {
                            let (granularity, points) = match unit {
                                MouseWheelUnit::Point => (WheelGranularity::Pixel, delta),
                                MouseWheelUnit::Line => (WheelGranularity::Line, delta * 40.0),
                                MouseWheelUnit::Page => {
                                    (WheelGranularity::Page, delta * response.rect.height())
                                }
                            };
                            let mods = modifiers(egui_modifiers);
                            let pointer_px = local(pos);
                            let input = target.session().wheel_input_with_granularity(
                                pointer_px,
                                (-points.x, -points.y),
                                mods,
                                granularity,
                            );
                            out.accept(target.dispatch_input(input)?);
                        }
                    }
                    Event::Copy if key_focus && focus_decision.allow_shortcuts && !menu_open => {
                        if copy {
                            out.accept(target.execute_command(TimelineCommand::CopySelection)?);
                            copy = false;
                        }
                    }
                    Event::Paste(_)
                        if key_focus && focus_decision.allow_shortcuts && !menu_open =>
                    {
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
                            && (self.grabbed.is_some() || target.captured_button().is_some());
                        if capture_escape && !repeat {
                            out.accept(target.execute_command(TimelineCommand::Cancel)?);
                            self.grabbed = target.captured_button().map(egui_button);
                            continue;
                        }
                        // Route Tab / Shift+Tab cleanly through StudioFocusRing without leaking into canvas
                        if key == Key::Tab && !repeat && !mods.ctrl && !mods.alt && !mods.command {
                            let tab_state = FocusState {
                                active_text_input: text_focused,
                                ..focus_state
                            };
                            if let Some(next_region) = FocusArbitration::handle_tab(
                                &mut self.focus_ring,
                                tab_state,
                                self.inline_rename.is_active(),
                                mods.shift,
                            ) {
                                surrender_tab_focus = true;
                                if next_region == StudioRegion::TimelineCanvas {
                                    request_focus = true;
                                }
                                out.needs_redraw = true;
                            }
                            continue;
                        }
                        // F2 begins inline track rename for the primary selected editable track
                        // only when its Outliner row has a visible input rect.
                        if key == Key::F2
                            && !repeat
                            && !menu_open
                            && !focus_state.active_gesture
                            && !text_focused
                            && !self.inline_rename.is_active()
                            && target.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
                            && let Some(track) = target.session().selection.primary_track()
                            && inline_rename_edit_rect(response.rect, target, track).is_some()
                            && self.begin_inline_rename(target.doc(), track)
                        {
                            out.needs_redraw = true;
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
                            && focus_decision.route_keyboard_to_canvas
                            && let Some(key) = timeline_key(key)
                            && (!repeat || key_allows_repeat(key))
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

        // Forward primary double-clicks AFTER PointerUp so cross-frame second-click Pending
        // gestures have already cleared before core handles PointerDoubleClick.
        if eligible
            && !menu_open
            && target.pending_transaction().is_none()
            && response.double_clicked_by(egui::PointerButton::Primary)
            && let Some(pos) = response.interact_pointer_pos()
            && response.rect.contains(pos)
        {
            let local_pt = local(pos);
            if let Ok(HitTarget::ClipBody { clip, .. }) =
                target.session().hit_test_point(target.doc(), local_pt)
            {
                out.drill_into_clip = Some(clip);
            }
            let mods = ui.input(|i| modifiers(i.modifiers));
            let outcome = target.dispatch_input(TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px: local_pt,
                modifiers: mods,
            })?;
            out.accept(outcome);
        }
        if surrender_tab_focus && !request_focus {
            ui.memory_mut(|m| {
                if let Some(fid) = m.focused() {
                    m.surrender_focus(fid);
                }
                if let Some(sid) = self.search_box_id {
                    m.surrender_focus(sid);
                }
            });
        }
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
        target: &mut TimelineEditor<'_>,
        first_input: bool,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let viewport = &target.session().viewport;
        let header = header_rect(canvas, viewport);
        let pinned_h = target.snapshot().pinned_rows_height_px;
        let (sticky_clip_raw, scroll_clip_raw) = header_row_clips(header, viewport, pinned_h);
        let sticky_clip = sticky_clip_raw.intersect(ui.clip_rect());
        let scroll_clip = scroll_clip_raw.intersect(ui.clip_rect());
        let clip = header_rows_clip(header, viewport).intersect(ui.clip_rect());
        let mut command_action: Option<OutlinerCommand> = None;
        let mut range_select: Option<Vec<TrackId>> = None;
        let mut started_reparent = None;
        let mut started_flag_paint: Option<(TrackId, OutlinerFlag, bool)> = None;
        let mut outliner_action: Option<OutlinerAction> = None;
        let mut toggle_curve_pin: Option<TrackId> = None;
        let mut toggle_ruler_pin: Option<TrackId> = None;
        let mut begin_rename: Option<TrackId> = None;
        let mut align_quat: Option<TrackId> = None;
        let stamp = target.stamp();
        let caps = target.edit_capabilities();
        let hierarchy_editable = caps.contains(Caps::HIERARCHY);
        if !hierarchy_editable {
            self.outliner.cancel_reparent_drag();
            self.reparent_stamp = None;
        }
        let rows: Vec<VisibleTrackRow> = target.header_rows().to_vec();
        let (pointer, primary_pressed, primary_down, primary_released, escape_pressed, focused) =
            ui.input(|input| {
                (
                    input.pointer.interact_pos(),
                    input.pointer.button_pressed(egui::PointerButton::Primary),
                    input.pointer.primary_down(),
                    input.pointer.button_released(egui::PointerButton::Primary),
                    input.key_pressed(Key::Escape),
                    input.focused,
                )
            });

        if first_input && (!focused || escape_pressed) {
            self.outliner.cancel_flag_paint();
            self.outliner.cancel_reparent_drag();
            self.flag_paint_stamp = None;
            self.reparent_stamp = None;
        }

        for &row in &rows {
            let layout = header_row_layout(header, row);
            let band_clip = if row.row_pinned {
                sticky_clip
            } else {
                scroll_clip
            };
            let row_clip = band_clip.intersect(layout.row);
            let id = ui.scope_id().with(("track", row.track_id));
            if let Some(rect) = layout.collapse
                && interact_rect(ui, rect, row_clip, id.with("collapse"), Sense::click())
                    .is_some_and(|response| response.clicked())
            {
                command_action = Some(OutlinerCommand::ToggleCollapsed(row.track_id));
            }
            if self.inline_rename.active_track() != Some(row.track_id)
                && let Some(response) = interact_rect(
                    ui,
                    layout.name,
                    row_clip,
                    id.with("name"),
                    Sense::click_and_drag(),
                )
            {
                if response.double_clicked_by(egui::PointerButton::Primary)
                    && caps.contains(Caps::TRACK_PROPERTIES)
                    && !row.effective_locked
                {
                    begin_rename = Some(row.track_id);
                } else if response.clicked() && caps.contains(Caps::SELECTION) {
                    self.focus_ring.set(StudioRegion::Outliner);
                    let mods = modifiers(ui.input(|input| input.modifiers));
                    if mods.shift {
                        let next = self.outliner.click_track(
                            &rows,
                            &target.session().selection,
                            row.track_id,
                            mods,
                        );
                        if next.tracks.is_empty() {
                            command_action = Some(OutlinerCommand::SelectTrack {
                                track: row.track_id,
                                intent: SelectionIntent::Extend,
                            });
                        } else {
                            range_select = Some(next.tracks);
                        }
                    } else {
                        let _ = self.outliner.click_track(
                            &rows,
                            &target.session().selection,
                            row.track_id,
                            mods,
                        );
                        let intent = if mods.ctrl || mods.command {
                            SelectionIntent::Toggle
                        } else {
                            SelectionIntent::Replace
                        };
                        command_action = Some(OutlinerCommand::SelectTrack {
                            track: row.track_id,
                            intent,
                        });
                    }
                }
                if response.drag_started_by(egui::PointerButton::Primary)
                    && hierarchy_editable
                    && !row.effective_locked
                {
                    started_reparent = Some(row.track_id);
                }
                response.context_menu(|ui| {
                    if ui
                        .add_enabled(
                            caps.contains(Caps::TRACK_PROPERTIES) && !row.effective_locked,
                            Button::new("Rename track").shortcut_text("F2"),
                        )
                        .clicked()
                    {
                        begin_rename = Some(row.track_id);
                        ui.close();
                    }
                    if ui
                        .add(Button::selectable(
                            row.row_pinned,
                            if row.row_pinned {
                                "Unpin row from top"
                            } else {
                                "Pin row to top"
                            },
                        ))
                        .clicked()
                    {
                        outliner_action = Some(OutlinerAction::TogglePinRow(row.track_id));
                        ui.close();
                    }
                    if matches!(row.kind, VisibleTrackKind::Curve | VisibleTrackKind::Quat)
                        && ui
                            .add(Button::selectable(row.curve_pinned, "Pin curve"))
                            .clicked()
                    {
                        toggle_curve_pin = Some(row.track_id);
                        ui.close();
                    }
                    match row.kind {
                        VisibleTrackKind::Marker => {
                            if ui
                                .add_enabled(
                                    caps.contains(Caps::TRACK_PROPERTIES) && !row.effective_locked,
                                    Button::selectable(row.ruler_pinned, "Pin to ruler"),
                                )
                                .clicked()
                            {
                                toggle_ruler_pin = Some(row.track_id);
                                ui.close();
                            }
                        }
                        VisibleTrackKind::Quat => {
                            if ui
                                .add_enabled(
                                    caps.contains(Caps::KEY_EDIT) && !row.effective_locked,
                                    Button::new("Align ±q hemispheres"),
                                )
                                .clicked()
                            {
                                align_quat = Some(row.track_id);
                                ui.close();
                            }
                        }
                        _ => {}
                    }
                    ui.separator();
                    for (direction, label) in [(false, "Move up"), (true, "Move down")] {
                        let move_action = adjacent_move(target.doc(), row.track_id, direction);
                        if ui
                            .add_enabled(
                                move_action.is_some()
                                    && hierarchy_editable
                                    && !row.effective_locked,
                                Button::new(label),
                            )
                            .clicked()
                        {
                            command_action = move_action;
                            ui.close();
                        }
                    }
                    for (flag, label, active) in track_flag_actions(row) {
                        if ui
                            .add_enabled(
                                flag_editable(target, row, flag),
                                Button::selectable(active, label),
                            )
                            .clicked()
                        {
                            command_action = Some(OutlinerCommand::ToggleFlag {
                                track: row.track_id,
                                flag,
                            });
                            ui.close();
                        }
                    }
                });
                if let Some(entry) = target.doc().track(row.track_id) {
                    response.on_hover_text(format!(
                        "{}\nDouble-click or F2 to rename · Drag to reorder",
                        entry.properties().name
                    ));
                }
            }
            if let Some(row_pin_rect) = layout.row_pin
                && let Some(response) = interact_rect(
                    ui,
                    row_pin_rect,
                    row_clip,
                    id.with("row-pin"),
                    Sense::click(),
                )
            {
                if response.clicked() {
                    outliner_action = Some(OutlinerAction::TogglePinRow(row.track_id));
                }
                response.on_hover_text(if row.row_pinned {
                    "Unpin row from top"
                } else {
                    "Pin row to top"
                });
            }
            if let Some(pin_rect) = layout.pin
                && let Some(response) =
                    interact_rect(ui, pin_rect, row_clip, id.with("pin"), Sense::click())
            {
                let tip = match row.kind {
                    VisibleTrackKind::Marker => "Pin marker track to Ruler Section Ribbon",
                    _ => "Pin curve in Graph Editor",
                };
                if response.clicked() {
                    match row.kind {
                        VisibleTrackKind::Curve | VisibleTrackKind::Quat => {
                            toggle_curve_pin = Some(row.track_id);
                        }
                        VisibleTrackKind::Marker
                            if caps.contains(Caps::TRACK_PROPERTIES) && !row.effective_locked =>
                        {
                            toggle_ruler_pin = Some(row.track_id);
                        }
                        _ => {}
                    }
                }
                response.on_hover_text(tip);
            }
            if let Some(rects) = layout.flags {
                let flag_defs = [
                    (
                        OutlinerFlag::Muted,
                        TrackFlags::MUTE,
                        "Mute track",
                        row.muted,
                    ),
                    (OutlinerFlag::Solo, TrackFlags::SOLO, "Solo track", row.solo),
                    (
                        OutlinerFlag::Locked,
                        TrackFlags::LOCKED,
                        "Lock track",
                        row.locked,
                    ),
                ];
                for (rect, (outliner_flag, track_flag, label, current_val)) in
                    rects.into_iter().zip(flag_defs)
                {
                    if !flag_editable(target, row, track_flag) {
                        continue;
                    }
                    if let Some(response) =
                        interact_rect(ui, rect, row_clip, id.with(label), Sense::click_and_drag())
                    {
                        if first_input && primary_pressed && response.is_pointer_button_down_on() {
                            started_flag_paint = Some((row.track_id, outliner_flag, !current_val));
                        }
                        response.on_hover_text(label);
                    }
                }
            }
        }

        if !first_input {
            return Ok(());
        }

        if let Some(track) = begin_rename {
            self.begin_inline_rename(target.doc(), track);
            out.needs_redraw = true;
        }
        if let Some(action) = outliner_action
            && apply_outliner_action(target, action)?
        {
            out.needs_redraw = true;
            out.project(target)?;
        }
        if let Some(track) = toggle_curve_pin {
            target.toggle_pin_curve(track);
            out.needs_redraw = true;
            out.project(target)?;
        }
        if let Some(track) = toggle_ruler_pin
            && let Some(delta) = OutlinerController::plan_toggle_ruler_pinned(target.doc(), track)?
            && target.apply_edit(&delta, "Toggle ruler pin")?.is_some()
        {
            out.needs_redraw = true;
            out.committed = target.last_commit().cloned();
            out.project(target)?;
        }
        if let Some(track) = align_quat {
            let delta = dopesheet::interaction::plan_align_quat_hemispheres(target.doc(), track)?;
            if !delta.forward_ops.is_empty()
                && target
                    .apply_edit(&delta, "Align quaternion hemispheres")?
                    .is_some()
            {
                out.needs_redraw = true;
                out.committed = target.last_commit().cloned();
                out.project(target)?;
            }
        }

        // Start or continue M/S/L Drag-Paint
        if let Some((track, flag, target_val)) = started_flag_paint {
            self.outliner
                .begin_flag_paint(target.doc(), track, flag, target_val);
            self.flag_paint_stamp = Some(stamp);
            out.needs_redraw = true;
        }
        if let Some(active_flag) = self.outliner.painting_flag() {
            if let Some(pos) = pointer
                && clip.contains(pos)
            {
                let bit = active_flag.to_track_flags();
                let mut visit = |want_pinned: bool, band_clip: Rect| -> bool {
                    if !band_clip.contains(pos) {
                        return false;
                    }
                    for &row in &rows {
                        if row.row_pinned != want_pinned {
                            continue;
                        }
                        let layout = header_row_layout(header, row);
                        if layout.row.intersect(band_clip).contains(pos)
                            && flag_editable(target, row, bit)
                        {
                            if self.outliner.paint_visit_track(target.doc(), row.track_id) {
                                out.needs_redraw = true;
                            }
                            return true;
                        }
                    }
                    false
                };
                if !visit(true, sticky_clip) {
                    let _ = visit(false, scroll_clip);
                }
            }
            if primary_released || !primary_down {
                let valid = self
                    .flag_paint_stamp
                    .take()
                    .is_some_and(|s| target.doc().validate_stamp(s).is_ok());
                if valid {
                    let outcome = self.outliner.finish_flag_paint(target.doc())?;
                    if target
                        .apply_outcome(outcome, "Toggle track flag")?
                        .is_some()
                    {
                        out.needs_redraw = true;
                        out.committed = target.last_commit().cloned();
                        out.project(target)?;
                    }
                } else {
                    self.outliner.cancel_flag_paint();
                }
            }
        }

        // Apply Shift range selection via OutlinerCommand so linked panes stay synced
        if let Some(tracks) = range_select {
            for (idx, track) in tracks.into_iter().enumerate() {
                let intent = if idx == 0 {
                    SelectionIntent::Replace
                } else {
                    SelectionIntent::Extend
                };
                out.accept(
                    target
                        .execute_outliner_command(OutlinerCommand::SelectTrack { track, intent })?,
                );
            }
            out.project(target)?;
        } else if let Some(action) = command_action {
            out.accept(target.execute_outliner_command(action)?);
            out.project(target)?;
        }

        // 3-zone reparent drag-and-drop finish or start (invalid drops cancel cleanly)
        if let Some(dragged) = self.outliner.dragging_track().filter(|_| primary_released) {
            let valid = self
                .reparent_stamp
                .take()
                .is_some_and(|s| target.doc().validate_stamp(s).is_ok());
            if valid
                && let Some((target_row, zone)) = pointer.and_then(|p| {
                    reparent_drop_target(&rows, dragged, header, sticky_clip, scroll_clip, p)
                })
            {
                match self
                    .outliner
                    .finish_reparent_drop(target.doc(), target_row.track_id, zone)
                {
                    Ok(outcome) => {
                        if target.apply_outcome(outcome, "Move track")?.is_some() {
                            out.needs_redraw = true;
                            out.committed = target.last_commit().cloned();
                            out.project(target)?;
                        }
                    }
                    Err(
                        dopesheet::CoreError::CycleDetected
                        | dopesheet::CoreError::LockedTrack(_)
                        | dopesheet::CoreError::EditRejected(_),
                    ) => {}
                    Err(err) => return Err(err.into()),
                }
            } else {
                self.outliner.cancel_reparent_drag();
            }
        }
        if primary_released || !primary_down {
            self.outliner.cancel_reparent_drag();
            self.reparent_stamp = None;
        } else if let Some(track) = started_reparent {
            self.outliner.begin_reparent_drag(track);
            self.reparent_stamp = Some(stamp);
        }
        Ok(())
    }
}

/// Applies a [`ToolbarAction`] against `target` while keeping `MultiViewHost` pane links intact.
fn apply_editor_toolbar_action(
    target: &mut TimelineEditor<'_>,
    action: ToolbarAction,
    loop_range: Option<TickRange>,
) -> PlanResult<bool> {
    match action {
        ToolbarAction::SetToolMode(mode) => {
            if target.tool_mode() == mode {
                return Ok(false);
            }
            target.set_tool_mode(mode);
            Ok(true)
        }
        ToolbarAction::ToggleSnap => {
            let cfg = &mut target.session_mut().snap_config;
            let next = !(cfg.enabled_time || cfg.enabled_value);
            cfg.enabled_time = next;
            cfg.enabled_value = next;
            Ok(true)
        }
        ToolbarAction::CycleExtrapolation => {
            let next = match target.session().viewport.extrapolation_visibility {
                ExtrapolationVisibility::Always => ExtrapolationVisibility::NonHoldOnly,
                ExtrapolationVisibility::NonHoldOnly => ExtrapolationVisibility::Hidden,
                ExtrapolationVisibility::Hidden | _ => ExtrapolationVisibility::Always,
            };
            Ok(target.mutate_viewport(|v| v.extrapolation_visibility = next)?)
        }
        ToolbarAction::SetQuatGraphMode(mode) => {
            if target.session().viewport.quat_graph_mode == mode {
                return Ok(false);
            }
            Ok(target.mutate_viewport(|v| v.quat_graph_mode = mode)?)
        }
        ToolbarAction::CycleCurveIsolation => {
            let next = match target.session().curve_isolation {
                CurveIsolationMode::Off => CurveIsolationMode::SoloPinned,
                CurveIsolationMode::SoloPinned => CurveIsolationMode::DimUnpinned,
                CurveIsolationMode::DimUnpinned | _ => CurveIsolationMode::Off,
            };
            target.set_curve_isolation(next);
            Ok(true)
        }
        ToolbarAction::CaptureGhosts => {
            let mut tracks = Vec::new();
            let doc = target.doc();
            let session = target.session();
            let push_curve = |tracks: &mut Vec<TrackId>, t: TrackId| {
                if doc.curve_track(t).is_ok() && !tracks.contains(&t) {
                    tracks.push(t);
                }
            };
            for &t in &session.selection.tracks {
                push_curve(&mut tracks, t);
            }
            for &(t, _) in &session.selection.keys {
                push_curve(&mut tracks, t);
            }
            if tracks.is_empty() {
                for &t in session.pinned_curves.iter() {
                    push_curve(&mut tracks, t);
                }
            }
            if tracks.is_empty() {
                for (t, entry) in doc.tracks() {
                    if matches!(entry.kind(), TrackKind::Curve(_)) {
                        tracks.push(t);
                    }
                }
            }
            if tracks.is_empty() {
                return Ok(false);
            }
            Ok(target.capture_ghost_curves(&tracks)? > 0)
        }
        ToolbarAction::ToggleGhosts => {
            if target.session().ghost_curves().is_empty() {
                return Ok(false);
            }
            target.toggle_ghost_curves();
            Ok(true)
        }
        ToolbarAction::ClearGhosts => {
            if target.session().ghost_curves().is_empty() {
                return Ok(false);
            }
            target.clear_ghost_curves();
            Ok(true)
        }
        ToolbarAction::ToggleClipWarpOverlay => {
            let s = target.session_mut();
            s.show_clip_warp_overlay = !s.show_clip_warp_overlay;
            Ok(true)
        }
        ToolbarAction::CycleFollowMode => {
            let s = target.session_mut();
            s.follow_mode = match s.follow_mode {
                PlayheadFollowMode::Off => PlayheadFollowMode::Page,
                PlayheadFollowMode::Page => PlayheadFollowMode::Continuous,
                PlayheadFollowMode::Continuous | _ => PlayheadFollowMode::Off,
            };
            Ok(true)
        }
        ToolbarAction::ToggleLoop => {
            if !target.edit_capabilities().contains(Caps::TRANSPORT) {
                return Ok(false);
            }
            target.toggle_loop(loop_range);
            Ok(true)
        }
        ToolbarAction::ToggleRetimeCage => {
            let next = !target.session().retime_cage_enabled;
            Ok(target.set_retime_cage_enabled(next)?)
        }
        ToolbarAction::SetViewMode(mode) => Ok(target.set_view_mode(mode)?),
        ToolbarAction::SetAutoKeyMode(mode) => {
            if target.auto_key_mode() == mode {
                return Ok(false);
            }
            target.set_auto_key_mode(mode);
            Ok(true)
        }
        ToolbarAction::SetRetimePivotMode(mode) => {
            if target.retime_pivot_mode() == mode {
                return Ok(false);
            }
            target.set_retime_pivot_mode(mode);
            Ok(true)
        }
        ToolbarAction::SetSecondaryRulerMode(mode) => {
            let resolved = mode.map(|m| m.resolve_for_timebase(target.doc().timebase()));
            Ok(target.set_secondary_ruler_mode(resolved)?)
        }
    }
}

fn apply_outliner_action(
    target: &mut TimelineEditor<'_>,
    action: OutlinerAction,
) -> PlanResult<bool> {
    match target {
        TimelineEditor::Pane { host, pane } => {
            Ok(OutlinerController::apply_action(host, *pane, action)?)
        }
        TimelineEditor::Workspace(ws) => {
            let changed = OutlinerController::apply_session_action(ws.session_mut(), action);
            if changed {
                ws.reconcile_viewport()?;
            }
            Ok(changed)
        }
    }
}

fn reparent_drop_target(
    rows: &[VisibleTrackRow],
    dragged: TrackId,
    header: Rect,
    sticky_clip: Rect,
    scroll_clip: Rect,
    pointer: Pos2,
) -> Option<(VisibleTrackRow, DropZone)> {
    let find_in_band = |want_pinned: bool, band_clip: Rect| {
        if !band_clip.contains(pointer) {
            return None;
        }
        rows.iter()
            .copied()
            .filter(|row| row.row_pinned == want_pinned && row.track_id != dragged)
            .find_map(|row| {
                let rect = header_row_layout(header, row).row;
                rect.intersect(band_clip).contains(pointer).then(|| {
                    let zone = OutlinerController::compute_drop_zone(
                        rect.top(),
                        rect.height(),
                        pointer.y,
                        row.kind,
                    );
                    (row, zone)
                })
            })
    };
    find_in_band(true, sticky_clip).or_else(|| find_in_band(false, scroll_clip))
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
                vertical_arrows: true,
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
        Key::F2 => TimelineKey::F2,
        Key::Tab => TimelineKey::Tab,
        Key::A => TimelineKey::KeyA,
        Key::C => TimelineKey::KeyC,
        Key::V => TimelineKey::KeyV,
        Key::D => TimelineKey::KeyD,
        Key::R => TimelineKey::KeyR,
        Key::K => TimelineKey::KeyK,
        Key::S => TimelineKey::KeyS,
        Key::I => TimelineKey::KeyI,
        Key::M => TimelineKey::KeyM,
        Key::L => TimelineKey::KeyL,
        Key::O => TimelineKey::KeyO,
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
        Key::ArrowUp => TimelineKey::Up,
        Key::ArrowDown => TimelineKey::Down,
        _ => return None,
    })
}

fn inline_rename_edit_rect(
    canvas: Rect,
    target: &TimelineEditor<'_>,
    track_id: TrackId,
) -> Option<Rect> {
    let viewport = &target.session().viewport;
    if viewport.layout.header_width_px <= 0.0 {
        return None;
    }
    let header = header_rect(canvas, viewport);
    let (sticky_clip, scroll_clip) =
        header_row_clips(header, viewport, target.snapshot().pinned_rows_height_px);
    let &row = target
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == track_id)?;
    let layout = header_row_layout(header, row);
    let clip = if row.row_pinned {
        sticky_clip
    } else {
        scroll_clip
    };
    let edit_rect = layout.name.intersect(clip).shrink2(vec2(1.0, 2.0));
    edit_rect.is_positive().then_some(edit_rect)
}

/// Panic-safe, zero-allocation bridge giving a closure simultaneous
/// `(&mut TimelineSession, &TimelineDoc)` access over a [`TimelineEditor`].
fn with_session_and_doc<R>(
    target: &mut TimelineEditor<'_>,
    f: impl FnOnce(&mut TimelineSession, &TimelineDoc) -> R,
) -> R {
    struct Restore<'a, 'b> {
        target: &'a mut TimelineEditor<'b>,
        session: Option<TimelineSession>,
    }
    impl Drop for Restore<'_, '_> {
        fn drop(&mut self) {
            if let Some(session) = self.session.take() {
                *self.target.session_mut() = session;
            }
        }
    }
    let dummy = TimelineSession::new(target.session().id(), target.session().viewport);
    let session = core::mem::replace(target.session_mut(), dummy);
    let mut guard = Restore {
        target,
        session: Some(session),
    };
    let Restore { target, session } = &mut guard;
    f(session.as_mut().expect("session held"), target.doc())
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
        CursorHint::Move => CursorIcon::Move,
        CursorHint::AllScroll => CursorIcon::AllScroll,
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
    let mut out = TimelineWidgetOutput::default();
    let mut mirror = TimelineWidgetOutput::default();
    out.playback_intervals.reserve(4);
    mirror.playback_intervals.reserve(4);
    let capacity = out.playback_intervals.capacity();
    let alloc = allocation_counter::measure(|| {
        for tick in [10, 20, 30] {
            out.accept(event(tick));
            mirror.sync_effects_from(&out);
            out.sync_effects_from(&mirror);
        }
        assert_eq!(out.playback_intervals.len(), 3);
        assert_eq!(out.playback_interval, Some(out.playback_intervals[2]));
        out.clear();
        mirror.clear();
    });
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(out.playback_intervals.capacity(), capacity);
}
