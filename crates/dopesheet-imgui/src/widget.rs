use dear_imgui_rs::{
    InvisibleButtonMouseButtons, InvisibleButtonOptions, ItemHoveredFlags, MouseButton, StyleColor,
    Ui,
};
use dopesheet::eval::EvalInterval;
use dopesheet::interaction::{
    AutoKeyMode, EditToolMode, InputChanges, InputOutcome, PlayheadFollowMode, RepaintHint,
    RetimePivotMode, TimelineSession,
};
use dopesheet::model::TimelineDoc;
use dopesheet::nle::PlanResult;
use dopesheet::studio::{
    BreadcrumbBarModel, DEFAULT_SPLIT_RATIO, FilterChipState, FocusOwner, InlineRenameState,
    OutlinerController, SplitLayout, StudioFocusRing, StudioRegion, ToolbarAction, ToolbarState,
    apply_toolbar_action,
};
use dopesheet::time::TickRange;
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{
    CurveIsolationMode, ExtrapolationVisibility, QuatGraphMode, ViewMode, Viewport2D, YAxisMode,
};
use dopesheet::{
    ClipId, DocId, DocumentStamp, DopesheetWorkspace, MultiViewHost, SequenceWorkspace, SessionId,
    TimelineEditor, TrackId,
};

use crate::breadcrumb::BreadcrumbBar;
use crate::context_menu::ContextMenuState;
use crate::draw::{Canvas, PayloadLabel};
use crate::input::{CanvasInput, advance_playback, advance_view_only};
use crate::outliner::{
    OutlinerAction, filter_chip_bar, header_input, inline_rename_overlay, row_clip_band,
    track_headers,
};
use crate::viewport_bars::{TIME_BAR_HEIGHT_PX, VALUE_BAR_WIDTH_PX, ViewportRangeBars};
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
    /// Shows the interactive bottom `TimeRangeBar` and right Graph `ValueRangeBar`.
    pub show_range_bars: bool,
}

impl Default for TimelineWidgetConfig {
    fn default() -> Self {
        Self {
            theme: TimelineTheme::default(),
            playback_drive: PlaybackDrive::default(),
            track_header_width: SplitLayout::default().header_width_px,
            loop_range: None,
            payload_label: None,
            show_range_bars: true,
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
    /// Set when the user activates "Drill Into Sub-Sequence" from the context menu.
    pub drill_into_clip: Option<ClipId>,
    /// Active top-level Studio panel in the `Tab` / `Shift+Tab` focus ring.
    pub focused_region: StudioRegion,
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
        if let Some((_, clip_id, _)) = outcome.activated_clip {
            self.drill_into_clip = Some(clip_id);
        }
    }
}

/// Per-view Dear `ImGui` input state. Keep one instance alongside each workspace.
#[derive(Debug, Default)]
pub struct TimelineWidget {
    input: CanvasInput,
    context_menu: ContextMenuState,
    outliner: OutlinerController,
    flag_paint_stamp: Option<DocumentStamp>,
    inline_rename: InlineRenameState,
    rename_focus_pending: bool,
    rename_stamp: Option<DocumentStamp>,
    viewport_bars: ViewportRangeBars,
    focus_ring: StudioFocusRing,
    split_layout: SplitLayout,
    y_mode: YAxisMode,
    split_ratio: Option<f32>,
    resizing: Option<Divider>,
    configured_width: Option<f32>,
    filter_chips: FilterChipState,
    last_sequence_doc: Option<DocId>,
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
    let timebase = editor.doc().timebase();
    let ruler = viewport.ruler_mode.resolve_for_timebase(timebase);
    let secondary_ruler = viewport
        .secondary_ruler_mode
        .map(|mode| mode.resolve_for_timebase(timebase));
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

/// Panic-safe simultaneous `(&mut TimelineSession, &mut TimelineDoc)` bridge used strictly for
/// [`apply_toolbar_action`] on non-mutating-doc session actions.
fn with_session_and_doc_mut<R>(
    ws: &mut TimelineEditor<'_>,
    f: impl FnOnce(&mut TimelineSession, &mut TimelineDoc) -> R,
) -> R {
    struct Restore<'a, 'b> {
        ws: &'a mut TimelineEditor<'b>,
        session: Option<TimelineSession>,
    }
    impl Drop for Restore<'_, '_> {
        fn drop(&mut self) {
            if let Some(session) = self.session.take() {
                *self.ws.session_mut() = session;
            }
        }
    }
    let dummy = TimelineSession::new(ws.session().id(), ws.session().viewport);
    let session = core::mem::replace(ws.session_mut(), dummy);
    let mut guard = Restore {
        ws,
        session: Some(session),
    };
    let Restore { ws, session } = &mut guard;
    let doc = match ws {
        TimelineEditor::Workspace(w) => w.doc_mut(),
        TimelineEditor::Pane { host, .. } => host.doc_mut(),
    };
    f(session.as_mut().expect("session held"), doc)
}

impl TimelineWidget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current top-level Studio panel in the `Tab` / `Shift+Tab` focus ring.
    #[inline]
    pub const fn focus_ring(&self) -> &StudioFocusRing {
        &self.focus_ring
    }

    /// Mutable access to the Studio keyboard focus ring (e.g., to enable `has_breadcrumb`).
    #[inline]
    pub fn focus_ring_mut(&mut self) -> &mut StudioFocusRing {
        &mut self.focus_ring
    }

    /// Active focus owner resolved during the last canvas input update.
    #[inline]
    pub fn focus_owner(&self) -> FocusOwner {
        self.input.focus_owner()
    }

    /// Access to the inline outliner track-rename state.
    #[inline]
    pub const fn inline_rename(&self) -> &InlineRenameState {
        &self.inline_rename
    }

    /// Programmatically initiates inline track rename for `track`.
    pub fn begin_inline_rename(&mut self, doc: &TimelineDoc, track: dopesheet::TrackId) -> bool {
        if self.inline_rename.begin(doc, track) {
            self.rename_focus_pending = true;
            self.rename_stamp = Some(doc.stamp());
            self.context_menu.close();
            self.outliner.cancel_flag_paint();
            self.flag_paint_stamp = None;
            self.outliner.cancel_reparent_drag();
            true
        } else {
            false
        }
    }

    fn cancel_inline_rename(&mut self) {
        self.inline_rename.cancel();
        self.rename_focus_pending = false;
        self.rename_stamp = None;
    }

    fn clear_transient_state(&mut self) {
        self.resizing = None;
        self.context_menu.close();
        self.cancel_inline_rename();
        self.outliner.cancel_flag_paint();
        self.flag_paint_stamp = None;
        self.outliner.cancel_reparent_drag();
        self.viewport_bars = ViewportRangeBars::new();
        self.input.clear_transient();
    }

    fn is_track_visible_in_header(ws: &TimelineEditor<'_>, track: TrackId) -> bool {
        let panes = ws.session().viewport.pane_y_ranges();
        let Some((top, bottom)) = panes.dopesheet.or(panes.graph) else {
            return false;
        };
        if top >= bottom {
            return false;
        }
        let pinned_h = ws.snapshot().pinned_rows_height_px;
        ws.header_rows().iter().any(|&row| {
            let (band_top, band_bottom) = row_clip_band(row, top, bottom, pinned_h);
            row.track_id == track
                && row.row_y_px.max(band_top) < (row.row_y_px + row.height_px).min(band_bottom)
        })
    }

    /// Access to the interactive horizontal/vertical viewport range-bar controller.
    #[inline]
    pub const fn viewport_bars(&self) -> &ViewportRangeBars {
        &self.viewport_bars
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

    /// Renders a multi-host [`SequenceWorkspace`] with an integrated clickable [`BreadcrumbBar`],
    /// handling breadcrumb pop-out, double-click drill-in on bound `SubSequence` clips, and
    /// context-menu `"Drill Into Sub-Sequence"` transitions while clearing transient widget state
    /// whenever active sub-sequence navigation switches documents.
    pub fn show_sequence_with_painter_into(
        &mut self,
        ui: &Ui,
        id: &str,
        sequence: &mut SequenceWorkspace,
        config: &TimelineWidgetConfig,
        painter: Option<&mut dyn ClipContentPainter>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let current_doc = sequence.active_doc_id();
        if self
            .last_sequence_doc
            .is_some_and(|prev| prev != current_doc)
        {
            self.clear_transient_state();
        }
        let nested = sequence.depth() > 0;
        self.focus_ring.set_has_breadcrumb(nested);
        let mut popped = false;
        if nested || sequence.doc_count() > 1 {
            let pending = sequence.active_host().pending_transaction().is_some();
            let clicked_depth = {
                let _scope = ui.push_id(id);
                let _disabled = ui.begin_disabled_with_cond(pending);
                let model = BreadcrumbBarModel::from_nav_stack(sequence.nav_stack());
                BreadcrumbBar.show(ui, "##seq-breadcrumb", &model, &config.theme)
            };
            if !pending && let Some(depth) = clicked_depth {
                if let Some(pane) = sequence.active_primary_pane() {
                    let _ = self.cancel_pane_input(sequence.active_host_mut(), pane);
                } else {
                    self.clear_transient_state();
                }
                if sequence.pop_to_depth(depth)? > 0 {
                    self.clear_transient_state();
                    self.focus_ring.set_has_breadcrumb(sequence.depth() > 0);
                    popped = true;
                }
            }
        }
        let Some(pane) = sequence.active_primary_pane() else {
            out.clear();
            if popped {
                out.needs_redraw = true;
                out.changes.document_changed = true;
            }
            self.last_sequence_doc = Some(sequence.active_doc_id());
            return Ok(());
        };
        let host = sequence.active_host_mut();
        self.show_pane_with_painter_into(ui, id, host, pane, config, painter, out)?;
        if popped {
            out.needs_redraw = true;
            out.changes.document_changed = true;
        }
        if let Some(clip_id) = out.drill_into_clip
            && let Some(track_id) = sequence.active_host().doc().clip_owner(clip_id)
            && sequence.drill_into_clip(pane, track_id, clip_id).is_ok()
        {
            self.clear_transient_state();
            self.focus_ring.set_has_breadcrumb(sequence.depth() > 0);
            out.needs_redraw = true;
            out.changes.document_changed = true;
        }
        self.last_sequence_doc = Some(sequence.active_doc_id());
        Ok(())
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
            self.filter_chips.name_query.clone_from(&current.name_query);
            self.filter_chips.animated_only = current.animated_only;
            self.filter_chips.selected_only = current.selected_only;
            self.filter_chips.has_modifiers_only = current.has_modifiers_only;
            self.filter_chips.locked_filter = current.locked_filter;
            self.filter_chips.kind_mask = current.kind_mask;
            if filter_chip_bar(ui, &mut self.filter_chips) {
                self.input.cancel(&mut ws, out)?;
                out.needs_redraw |= ws.set_track_filter(self.filter_chips.to_filter())?;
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
        out.focused_region = self.focus_ring.active;
        Ok(())
    }

    /// Releases input capture and cancels a live edit when the host hides the widget.
    pub fn cancel_input(&mut self, ws: &mut DopesheetWorkspace) -> PlanResult<()> {
        self.resizing = None;
        self.context_menu.close();
        self.cancel_inline_rename();
        self.outliner.cancel_flag_paint();
        self.flag_paint_stamp = None;
        self.outliner.cancel_reparent_drag();
        let mut editor = ws.editor();
        let _ = self.viewport_bars.cancel_all(&mut editor);
        self.input
            .cancel(&mut editor, &mut TimelineWidgetOutput::default())
    }

    /// Releases input capture and cancels a live edit in a controlled pane.
    pub fn cancel_pane_input(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> PlanResult<()> {
        self.resizing = None;
        self.context_menu.close();
        self.cancel_inline_rename();
        self.outliner.cancel_flag_paint();
        self.flag_paint_stamp = None;
        self.outliner.cancel_reparent_drag();
        let mut editor = host.editor(pane)?;
        let _ = self.viewport_bars.cancel_all(&mut editor);
        self.input
            .cancel(&mut editor, &mut TimelineWidgetOutput::default())
    }

    fn dispatch_toolbar_action(
        &mut self,
        ws: &mut TimelineEditor<'_>,
        config: &TimelineWidgetConfig,
        action: ToolbarAction,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        match action {
            ToolbarAction::ToggleLoop => {
                ws.toggle_loop(config.loop_range);
                out.needs_redraw = true;
            }
            ToolbarAction::SetViewMode(mode) => {
                self.input.cancel(ws, out)?;
                out.needs_redraw |= ws.set_view_mode(mode)?;
            }
            ToolbarAction::ToggleRetimeCage => {
                let next = !ws.session().retime_cage_enabled;
                out.needs_redraw |= ws.set_retime_cage_enabled(next)?;
            }
            ToolbarAction::SetSecondaryRulerMode(mode) => {
                out.needs_redraw |= ws.set_secondary_ruler_mode(mode)?;
            }
            ToolbarAction::SetAutoKeyMode(mode) => {
                if ws.auto_key_mode() != mode {
                    ws.set_auto_key_mode(mode);
                    out.needs_redraw = true;
                }
            }
            ToolbarAction::SetRetimePivotMode(mode) => {
                if ws.retime_pivot_mode() != mode {
                    ws.set_retime_pivot_mode(mode);
                    out.needs_redraw = true;
                }
            }
            other => {
                let changed = with_session_and_doc_mut(ws, |session, doc| {
                    apply_toolbar_action(session, doc, other)
                })?;
                if changed {
                    ws.sync_links()?;
                    out.needs_redraw = true;
                }
            }
        }
        Ok(())
    }

    fn toolbar(
        &mut self,
        ui: &Ui,
        ws: &mut TimelineEditor<'_>,
        config: &TimelineWidgetConfig,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let state = ToolbarState::from_session(ws.session());
        let mut toolbar = Toolbar::new(ui);
        let transport = ui.begin_disabled_with_cond(
            !ws.edit_capabilities()
                .contains(dopesheet::EditCapabilities::TRANSPORT),
        );
        let playing = ws.playback().is_playing();
        toolbar.item(56.0);
        if toggle(
            ui,
            if playing { "Pause" } else { "Play" },
            playing,
            56.0,
            "Play / Pause (Space)",
        ) {
            ws.toggle_playback();
            out.needs_redraw = true;
        }
        toolbar.item(46.0);
        if ui.button_with_size("Stop", [46.0, 0.0]) {
            self.input.cancel(ws, out)?;
            out.accept(&ws.stop()?);
        }
        tooltip(ui, "Stop and rewind to the first item");
        toolbar.item(46.0);
        if toggle(ui, "Loop", state.loop_enabled, 46.0, "Loop playback") {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleLoop, out)?;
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

        toolbar.item(46.0);
        history_button(ui, ws, true, out)?;
        toolbar.item(46.0);
        history_button(ui, ws, false, out)?;

        self.view_controls(&mut toolbar, ws, config, out)?;

        // On narrow panes (< 560px), tuck secondary v0.8 toggles into a compact popup so the
        // timeline canvas keeps generous vertical space.
        if toolbar.width < 560.0 {
            toolbar.item(48.0);
            if ui.button_with_size("More", [48.0, 0.0]) {
                ui.open_popup("##toolbar-more");
            }
            tooltip(ui, "Additional NLE & Graph Editor tools");
            if let Some(_popup) = ui.begin_popup("##toolbar-more") {
                if ui.menu_item_enabled_selected_no_shortcut("Snap", state.snap_enabled, true) {
                    self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleSnap, out)?;
                }
                if ui.menu_item("Cycle Infinity Extrapolation") {
                    self.dispatch_toolbar_action(
                        ws,
                        config,
                        ToolbarAction::CycleExtrapolation,
                        out,
                    )?;
                }
                if ui.menu_item("Cycle Curve Isolation") {
                    self.dispatch_toolbar_action(
                        ws,
                        config,
                        ToolbarAction::CycleCurveIsolation,
                        out,
                    )?;
                }
                if ui.menu_item("Capture Ghost Curves") {
                    self.dispatch_toolbar_action(ws, config, ToolbarAction::CaptureGhosts, out)?;
                }
                if state.has_ghost_curves
                    && ui.menu_item_enabled_selected_no_shortcut(
                        "Show Ghost Curves",
                        state.ghost_curves_visible,
                        true,
                    )
                {
                    self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleGhosts, out)?;
                }
                if ui.menu_item_enabled_selected_no_shortcut(
                    "Clip Warp Overlay",
                    state.show_clip_warp_overlay,
                    true,
                ) {
                    self.dispatch_toolbar_action(
                        ws,
                        config,
                        ToolbarAction::ToggleClipWarpOverlay,
                        out,
                    )?;
                }
                if ui.menu_item("Cycle Playhead Follow") {
                    self.dispatch_toolbar_action(ws, config, ToolbarAction::CycleFollowMode, out)?;
                }
                if ui.menu_item_enabled_selected_no_shortcut(
                    "Retime Cage",
                    state.retime_cage_enabled,
                    ws.edit_capabilities()
                        .contains(dopesheet::EditCapabilities::KEY_EDIT),
                ) {
                    self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleRetimeCage, out)?;
                }
                let next_auto_key = next_auto_key_mode(state.auto_key_mode);
                if ui.menu_item_enabled_selected_no_shortcut(
                    match state.auto_key_mode {
                        AutoKeyMode::Off => "Auto-Key: Off",
                        AutoKeyMode::ReplaceOnly => "Auto-Key: Replace",
                        AutoKeyMode::InsertOrReplace | _ => "Auto-Key: Insert/Replace",
                    },
                    state.auto_key_mode != AutoKeyMode::Off,
                    true,
                ) {
                    self.dispatch_toolbar_action(
                        ws,
                        config,
                        ToolbarAction::SetAutoKeyMode(next_auto_key),
                        out,
                    )?;
                }
                let playhead_tick = ws.playback().playhead().floor_tick();
                let next_pivot = next_retime_pivot_mode(state.retime_pivot_mode, playhead_tick);
                if ui.menu_item(match state.retime_pivot_mode {
                    RetimePivotMode::OppositeEdge => "Retime Pivot: Edge",
                    RetimePivotMode::SelectionCenter => "Retime Pivot: Center",
                    RetimePivotMode::Playhead => "Retime Pivot: Playhead",
                    RetimePivotMode::Custom(_) | _ => "Retime Pivot: Custom",
                }) {
                    self.dispatch_toolbar_action(
                        ws,
                        config,
                        ToolbarAction::SetRetimePivotMode(next_pivot),
                        out,
                    )?;
                }
                if ui.menu_item_enabled_selected_no_shortcut(
                    "Piv:Cust @ Head",
                    matches!(state.retime_pivot_mode, RetimePivotMode::Custom(_)),
                    true,
                ) {
                    self.dispatch_toolbar_action(
                        ws,
                        config,
                        ToolbarAction::SetRetimePivotMode(RetimePivotMode::Custom(playhead_tick)),
                        out,
                    )?;
                }
                if ui.menu_item("Fit All") {
                    self.input.cancel(ws, out)?;
                    out.needs_redraw |= ws.frame_all()?;
                }
            }
            return Ok(());
        }

        // v0.8 NLE Tool switcher (Select / Trim / Roll / Ripple / Razor / Slip / Slide).
        let tools = [
            EditToolMode::Select,
            EditToolMode::Trim,
            EditToolMode::Roll,
            EditToolMode::Ripple,
            EditToolMode::Razor,
            EditToolMode::Slip,
            EditToolMode::Slide,
        ];
        let tool_labels = ["Select", "Trim", "Roll", "Ripple", "Razor", "Slip", "Slide"];
        let mut tool_idx = tools
            .iter()
            .position(|&m| m == state.tool_mode)
            .unwrap_or(0);
        if toolbar.combo(72.0, "##tool", &mut tool_idx, &tool_labels, "NLE edit tool") {
            self.dispatch_toolbar_action(
                ws,
                config,
                ToolbarAction::SetToolMode(tools[tool_idx]),
                out,
            )?;
        }

        // Snap toggle (via ToolbarAction::ToggleSnap).
        toolbar.item(46.0);
        if toggle(
            ui,
            "Snap",
            state.snap_enabled,
            46.0,
            "Toggle time and value snapping",
        ) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleSnap, out)?;
        }

        // Infinity extrapolation visibility cycle.
        let extrap_label = match state.extrapolation_visibility {
            ExtrapolationVisibility::Always => "Inf:All",
            ExtrapolationVisibility::NonHoldOnly => "Inf:NonH",
            ExtrapolationVisibility::Hidden | _ => "Inf:Off",
        };
        toolbar.item(66.0);
        if toggle(
            ui,
            extrap_label,
            state.extrapolation_visibility != ExtrapolationVisibility::Hidden,
            66.0,
            "Cycle pre/post-infinity curve visibility",
        ) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::CycleExtrapolation, out)?;
        }

        // Quaternion Graph mode selector.
        let quat_modes = [
            QuatGraphMode::ComponentsXyzw,
            QuatGraphMode::AngularVelocityDeg,
            QuatGraphMode::AngularVelocityRad,
        ];
        let quat_labels = ["Q:XYZW", "Q:deg/s", "Q:rad/s"];
        let mut quat_idx = quat_modes
            .iter()
            .position(|&m| m == state.quat_graph_mode)
            .unwrap_or(0);
        if toolbar.combo(
            78.0,
            "##quat-mode",
            &mut quat_idx,
            &quat_labels,
            "Quaternion Graph Editor display mode",
        ) {
            self.dispatch_toolbar_action(
                ws,
                config,
                ToolbarAction::SetQuatGraphMode(quat_modes[quat_idx]),
                out,
            )?;
        }

        // Curve Pin Isolation cycle.
        let iso_label = match state.curve_isolation {
            CurveIsolationMode::Off => "Iso:Off",
            CurveIsolationMode::SoloPinned => "Iso:Solo",
            CurveIsolationMode::DimUnpinned | _ => "Iso:Dim",
        };
        toolbar.item(64.0);
        if toggle(
            ui,
            iso_label,
            state.curve_isolation != CurveIsolationMode::Off,
            64.0,
            "Cycle pinned curve isolation (Off / Solo Pinned / Dim Unpinned)",
        ) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::CycleCurveIsolation, out)?;
        }

        // Ghost Reference Curves (Capture / Show / Clear).
        toolbar.item(54.0);
        if ui.button_with_size("Ghost+", [54.0, 0.0]) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::CaptureGhosts, out)?;
        }
        tooltip(ui, "Capture ghost reference curves");
        if state.has_ghost_curves {
            toolbar.item(52.0);
            if toggle(
                ui,
                "Ghost",
                state.ghost_curves_visible,
                52.0,
                "Toggle ghost reference curve visibility",
            ) {
                self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleGhosts, out)?;
            }
            toolbar.item(26.0);
            if ui.button_with_size("Gx", [26.0, 0.0]) {
                self.dispatch_toolbar_action(ws, config, ToolbarAction::ClearGhosts, out)?;
            }
            tooltip(ui, "Clear ghost reference curves");
        }

        // On-clip TimeWarp overlay toggle.
        toolbar.item(48.0);
        if toggle(
            ui,
            "Warp",
            state.show_clip_warp_overlay,
            48.0,
            "Show on-clip TimeWarp speed-ramp overlay",
        ) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleClipWarpOverlay, out)?;
        }

        // Playhead Follow mode cycle.
        let follow_label = match state.follow_mode {
            PlayheadFollowMode::Off => "Flw:Off",
            PlayheadFollowMode::Page => "Flw:Pg",
            PlayheadFollowMode::Continuous | _ => "Flw:Cnt",
        };
        toolbar.item(60.0);
        if toggle(
            ui,
            follow_label,
            state.follow_mode != PlayheadFollowMode::Off,
            60.0,
            "Cycle playhead follow mode (Off / Page / Continuous)",
        ) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::CycleFollowMode, out)?;
        }

        // Auto-Key mode toggle (Off -> InsertOrReplace -> ReplaceOnly -> Off).
        let (ak_label, ak_hint) = match state.auto_key_mode {
            AutoKeyMode::Off => ("Auto:Off", "Auto-Key: Off (click for Insert/Replace)"),
            AutoKeyMode::ReplaceOnly => ("Auto:Rep", "Auto-Key: Replace Existing (click for Off)"),
            AutoKeyMode::InsertOrReplace | _ => (
                "Auto:Key",
                "Auto-Key: Insert or Replace (click for Replace Only)",
            ),
        };
        toolbar.item(66.0);
        if toggle(
            ui,
            ak_label,
            state.auto_key_mode != AutoKeyMode::Off,
            66.0,
            ak_hint,
        ) {
            self.dispatch_toolbar_action(
                ws,
                config,
                ToolbarAction::SetAutoKeyMode(next_auto_key_mode(state.auto_key_mode)),
                out,
            )?;
        }

        // Retime Cage toggle.
        toolbar.item(56.0);
        let disabled = ui.begin_disabled_with_cond(
            !ws.edit_capabilities()
                .contains(dopesheet::EditCapabilities::KEY_EDIT),
        );
        if toggle(
            ui,
            "Retime",
            state.retime_cage_enabled,
            56.0,
            "Show the retime cage for selected keys",
        ) {
            self.dispatch_toolbar_action(ws, config, ToolbarAction::ToggleRetimeCage, out)?;
        }
        drop(disabled);

        // Retime Cage horizontal pivot selector.
        let playhead_tick = ws.playback().playhead().floor_tick();
        let pivot_preview = match state.retime_pivot_mode {
            RetimePivotMode::OppositeEdge => "Piv:Edge",
            RetimePivotMode::SelectionCenter => "Piv:Ctr",
            RetimePivotMode::Playhead => "Piv:Head",
            RetimePivotMode::Custom(_) | _ => "Piv:Cust",
        };
        let mut next_pivot = None;
        toolbar.item(84.0);
        ui.set_next_item_width(84.0);
        if let Some(_combo) = ui.begin_combo("##retime-pivot", pivot_preview) {
            for (label, mode) in [
                ("Piv:Edge", RetimePivotMode::OppositeEdge),
                ("Piv:Ctr", RetimePivotMode::SelectionCenter),
                ("Piv:Head", RetimePivotMode::Playhead),
                ("Piv:Cust @ Head", RetimePivotMode::Custom(playhead_tick)),
            ] {
                let selected = matches!(
                    (state.retime_pivot_mode, mode),
                    (RetimePivotMode::OppositeEdge, RetimePivotMode::OppositeEdge)
                        | (
                            RetimePivotMode::SelectionCenter,
                            RetimePivotMode::SelectionCenter
                        )
                        | (RetimePivotMode::Playhead, RetimePivotMode::Playhead)
                        | (RetimePivotMode::Custom(_), RetimePivotMode::Custom(_))
                );
                if ui.selectable_config(label).selected(selected).build() {
                    next_pivot = Some(mode);
                }
            }
        }
        tooltip(
            ui,
            "Retime Cage scaling pivot (Opposite Edge / Selection Center / Playhead / Custom @ Playhead)",
        );
        if let Some(next_mode) = next_pivot {
            self.dispatch_toolbar_action(
                ws,
                config,
                ToolbarAction::SetRetimePivotMode(next_mode),
                out,
            )?;
        }

        toolbar.item(56.0);
        if ui.button_with_size("Fit All", [56.0, 0.0]) {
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
        config: &TimelineWidgetConfig,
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
            64.0,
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
            62.0,
            "##axis",
            &mut axis,
            &["Raw", "Norm", "Unit"],
            "Graph Y-axis scaling",
        );
        if view_changed || axis_changed {
            self.y_mode = [
                YAxisMode::Raw,
                YAxisMode::Normalized,
                YAxisMode::GroupedByUnit,
            ][axis];
            let next_mode = match view {
                1 => ViewMode::GraphEditor {
                    y_mode: self.y_mode,
                },
                2 => ViewMode::Split {
                    split_ratio: self.split_ratio.unwrap_or(DEFAULT_SPLIT_RATIO),
                    y_mode: self.y_mode,
                },
                _ => ViewMode::DopeSheet,
            };
            self.dispatch_toolbar_action(ws, config, ToolbarAction::SetViewMode(next_mode), out)?;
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
            84.0,
            "##ruler",
            &mut ruler,
            &labels[..count],
            "Ruler time units",
        ) {
            out.needs_redraw |= ws.set_ruler_mode(modes[ruler])?;
        }
        let sec_modes = [
            None,
            Some(RulerMode::Seconds),
            Some(RulerMode::Frames),
            Some(RulerMode::Smpte { drop_frame: false }),
            Some(RulerMode::Musical),
            Some(RulerMode::Smpte { drop_frame: true }),
        ];
        let sec_labels = [
            "2nd:Off", "2nd:Sec", "2nd:Frm", "2nd:TC", "2nd:Mus", "2nd:DF",
        ];
        let sec_count = count + 1;
        let mut sec_idx = sec_modes[..sec_count]
            .iter()
            .position(|&mode| mode == ws.session().viewport.secondary_ruler_mode)
            .unwrap_or(0);
        if toolbar.combo(
            74.0,
            "##secondary-ruler",
            &mut sec_idx,
            &sec_labels[..sec_count],
            "Optional secondary ruler time units",
        ) {
            self.dispatch_toolbar_action(
                ws,
                config,
                ToolbarAction::SetSecondaryRulerMode(sec_modes[sec_idx]),
                out,
            )?;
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
        let [total_w, total_h] =
            size.map(|side| if side.is_finite() { side.max(1.0) } else { 1.0 });
        let header_enabled = config.track_header_width > 0.0;
        if self.configured_width != Some(config.track_header_width) {
            self.configured_width = Some(config.track_header_width);
            self.split_layout.header_width_px = config.track_header_width.max(0.0);
        }
        let has_graph_pane = matches!(
            ws.session().viewport.mode,
            ViewMode::GraphEditor { .. } | ViewMode::Split { .. }
        );
        let time_bar_h = if config.show_range_bars && total_h > TIME_BAR_HEIGHT_PX + 60.0 {
            TIME_BAR_HEIGHT_PX
        } else {
            0.0
        };
        let height = (total_h - time_bar_h).max(1.0);
        let (mut headers, sash_x) =
            resolve_split_layout(self.split_layout, total_w, header_enabled);
        let value_bar_w = if config.show_range_bars
            && has_graph_pane
            && (total_w - headers) > VALUE_BAR_WIDTH_PX + 80.0
        {
            VALUE_BAR_WIDTH_PX
        } else {
            0.0
        };
        let width = (total_w - value_bar_w).max(headers + 1.0).min(total_w);

        let origin = ui.cursor_screen_pos();
        let viewport = &mut ws.session_mut().viewport;
        viewport.canvas_px = ((width - headers).max(1.0), height);
        viewport.layout.header_width_px = headers;
        let split_top = split_sash_top(viewport);
        let [mx, my] = ui.mouse_pos();
        let (x, y) = (mx - origin[0], my - origin[1]);
        let blocked = ws.pending_transaction().is_some();
        if blocked
            || !ui.is_window_focused()
            || !ui.is_mouse_pos_valid()
            || ws.captured_button().is_some()
            || self.viewport_bars.is_dragging()
        {
            self.resizing = None;
        }
        let mut hovered = None;
        if !blocked
            && ws.captured_button().is_none()
            && !self.viewport_bars.is_dragging()
            && ui.drag_drop_payload().is_none()
        {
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
                    [(width - headers).max(1.0), half * 2.0],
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
                    let (next, _) = resolve_split_layout(candidate, total_w, header_enabled);
                    if next.to_bits() != headers.to_bits() {
                        headers = next;
                        self.split_layout.header_width_px = next;
                        out.needs_redraw = true;
                    }
                }
                Divider::Split(offset) => {
                    let ruler = ws.session().viewport.effective_ruler_height_px();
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
        let canvas_w = (width - headers).max(1.0);
        let viewport = &mut ws.session_mut().viewport;
        viewport.canvas_px = (canvas_w, height);
        viewport.layout.header_width_px = headers;
        // Canvas starts at exact `headers` (`canvas_x == (header_w, width)` from SplitLayout).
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
        out.canvas_hovered =
            divider.is_none() && !self.viewport_bars.is_dragging() && canvas_hovered;
        // Cancel any active inline rename whose target row is hidden, locked, or stale before
        // input arbitration so FocusOwner::InlineRename can never trap keyboard shortcuts.
        if let Some(active_track) = self.inline_rename.active_track() {
            // Refresh header rows first so track filters, collapses, or scroll changes made since
            // last frame are reflected before FocusArbitration sees `inline_rename_active`.
            out.project(ws)?;
            let stale_stamp = self
                .rename_stamp
                .is_some_and(|expected| expected != ws.doc().stamp());
            let hidden_row = !Self::is_track_visible_in_header(ws, active_track);
            if headers <= 0.0
                || blocked
                || stale_stamp
                || hidden_row
                || !ws
                    .edit_capabilities()
                    .contains(dopesheet::EditCapabilities::TRACK_PROPERTIES)
                || ws.doc().ensure_track_editable(active_track).is_err()
            {
                self.cancel_inline_rename();
            }
        }
        self.input.update(
            ui,
            ws,
            canvas_origin,
            self.inline_rename.is_active(),
            &mut self.focus_ring,
            out,
        )?;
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
        // Interactive TimeRangeBar (bottom) and ValueRangeBar (right of Graph pane).
        let mut bar_changed = false;
        if time_bar_h > 0.0 && ws.captured_button().is_none() && self.resizing.is_none() {
            bar_changed |= self.viewport_bars.show_time_bar(
                ui,
                "##time-range-bar",
                ws,
                [canvas_origin[0], origin[1] + height],
                [canvas_w, time_bar_h],
                &config.theme,
            )?;
        }
        if value_bar_w > 0.0
            && ws.captured_button().is_none()
            && self.resizing.is_none()
            && let Some((g_top, g_bottom)) = ws
                .session()
                .viewport
                .pane_y_ranges()
                .graph
                .filter(|(t, b)| b - t >= 12.0)
        {
            bar_changed |= self.viewport_bars.show_value_bar(
                ui,
                "##value-range-bar",
                ws,
                [origin[0] + width, origin[1] + g_top],
                [value_bar_w, g_bottom - g_top],
                &config.theme,
            )?;
        }
        if bar_changed {
            out.needs_redraw = true;
        }

        out.project(ws)?;
        if let Some(active_track) = self.inline_rename.active_track() {
            let stale_stamp = self
                .rename_stamp
                .is_some_and(|expected| expected != ws.doc().stamp());
            if headers <= 0.0
                || blocked
                || stale_stamp
                || !Self::is_track_visible_in_header(ws, active_track)
                || !ws
                    .edit_capabilities()
                    .contains(dopesheet::EditCapabilities::TRACK_PROPERTIES)
                || ws.doc().ensure_track_editable(active_track).is_err()
            {
                self.cancel_inline_rename();
            }
        }
        let row_action = if !blocked
            && headers > 0.0
            && divider.is_none()
            && ws.captured_button().is_none()
            && !self.inline_rename.is_active()
        {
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
                    &mut self.flag_paint_stamp,
                    &mut self.inline_rename,
                    &mut self.rename_focus_pending,
                    &mut self.rename_stamp,
                )
            })
        } else {
            self.outliner.cancel_flag_paint();
            self.flag_paint_stamp = None;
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
                    self.focus_ring.set(StudioRegion::Outliner);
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
                OutlinerAction::Delta { delta, label } => match ws.apply_edit(&delta, label) {
                    Ok(Some(_)) => changed = true,
                    Ok(None) => {}
                    Err(err) => {
                        self.cancel_inline_rename();
                        return Err(err.into());
                    }
                },
                OutlinerAction::ToggleCurvePin(track) => {
                    let _ = ws.toggle_pin_curve(track);
                    changed = true;
                }
                OutlinerAction::TogglePinRow(track) => {
                    let _ = ws.toggle_pin_row(track);
                    changed = true;
                }
                OutlinerAction::BeginRename(track) => {
                    if Self::is_track_visible_in_header(ws, track)
                        && self.inline_rename.begin(ws.doc(), track)
                    {
                        self.rename_focus_pending = true;
                        self.rename_stamp = Some(ws.doc().stamp());
                        changed = true;
                    }
                }
            }
        }
        if ws.pending_transaction().is_none() && !self.inline_rename.is_active() {
            let popup = self.context_menu.show_popup(ui, ws)?;
            changed |= popup.changed;
            if let Some(track) = popup.begin_rename
                && Self::is_track_visible_in_header(ws, track)
                && self.begin_inline_rename(ws.doc(), track)
            {
                changed = true;
            }
            if let Some(clip_id) = popup.drill_into_clip {
                out.drill_into_clip = Some(clip_id);
            }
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
                track_headers(
                    ui,
                    Canvas { origin, ..canvas },
                    headers,
                    ws,
                    &self.outliner,
                    &self.inline_rename,
                );
                if time_bar_h > 0.0 {
                    // Fill bottom-left corner beneath the outliner to align flush with TimeRangeBar.
                    let corner = Canvas { origin, ..canvas };
                    corner.fill(
                        [0.0, height],
                        [headers, height + time_bar_h],
                        config.theme.header,
                        0.0,
                    );
                    corner.line([0.0, height], [headers, height], config.theme.border, 1.0);
                }
            }
            if value_bar_w > 0.0 && time_bar_h > 0.0 {
                let corner = Canvas { origin, ..canvas };
                corner.fill(
                    [width, height],
                    [total_w, height + time_bar_h],
                    config.theme.header,
                    0.0,
                );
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
                            canvas.line([0.0, top], [canvas_w, top], config.theme.snap, 1.0);
                        }
                    }
                }
            }
        });
        // Pass 2: render active `##inline-rename` InputText strictly AFTER opaque `track_headers`
        // so the inline editor is never occluded by header background fills.
        if ws.pending_transaction().is_none()
            && headers > 0.0
            && divider.is_none()
            && ws.captured_button().is_none()
            && self.inline_rename.is_active()
            && let Some(OutlinerAction::Delta { delta, label }) = inline_rename_overlay(
                ui,
                origin,
                headers,
                ws,
                &mut self.inline_rename,
                &mut self.rename_focus_pending,
                &mut self.rename_stamp,
            )
        {
            let before_rename = ws.stamp();
            match ws.apply_edit(&delta, label) {
                Ok(Some(_)) => {
                    if before_rename != ws.stamp() {
                        out.committed = ws.last_commit().cloned();
                    }
                    out.project(ws)?;
                    out.needs_redraw = true;
                }
                Ok(None) => {
                    out.needs_redraw = true;
                }
                Err(err) => {
                    self.cancel_inline_rename();
                    return Err(err.into());
                }
            }
        }
        if headers > 0.0 || time_bar_h > 0.0 {
            // Place item_rect_min at `[origin[0], origin[1] + height]` so `bottom - canvas_px.1 == origin[1]`
            // while reserving `time_bar_h` vertical space below the canvas.
            ui.set_cursor_screen_pos([origin[0], origin[1] + height]);
            ui.dummy([0.0, time_bar_h]);
        }
        Ok(())
    }
}

const fn next_auto_key_mode(mode: AutoKeyMode) -> AutoKeyMode {
    match mode {
        AutoKeyMode::Off => AutoKeyMode::InsertOrReplace,
        AutoKeyMode::InsertOrReplace => AutoKeyMode::ReplaceOnly,
        AutoKeyMode::ReplaceOnly | _ => AutoKeyMode::Off,
    }
}

const fn next_retime_pivot_mode(
    mode: RetimePivotMode,
    playhead_tick: dopesheet::Tick,
) -> RetimePivotMode {
    match mode {
        RetimePivotMode::OppositeEdge => RetimePivotMode::SelectionCenter,
        RetimePivotMode::SelectionCenter => RetimePivotMode::Playhead,
        RetimePivotMode::Playhead => RetimePivotMode::Custom(playhead_tick),
        RetimePivotMode::Custom(_) | _ => RetimePivotMode::OppositeEdge,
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
        let clicked = ui.button_with_size(button, [46.0, 0.0]);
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

pub(crate) fn toggle(ui: &Ui, label: &str, on: bool, width: f32, hint: &str) -> bool {
    let _active = on.then(|| ui.push_style_color(StyleColor::Button, [0.20, 0.42, 0.62, 1.0]));
    let _active_hover =
        on.then(|| ui.push_style_color(StyleColor::ButtonHovered, [0.25, 0.49, 0.70, 1.0]));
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

pub(crate) struct Toolbar<'a> {
    pub ui: &'a Ui,
    pub start: f32,
    pub used: f32,
    pub width: f32,
}

impl<'a> Toolbar<'a> {
    pub(crate) fn new(ui: &'a Ui) -> Self {
        Self {
            ui,
            start: ui.cursor_pos()[0],
            used: 0.0,
            width: ui.content_region_avail()[0],
        }
    }

    pub(crate) fn item(&mut self, width: f32) {
        let spacing = 6.0;
        if self.used > 0.0 && self.used + spacing + width <= self.width {
            self.ui
                .same_line_with_spacing(self.start + self.used, spacing);
            self.used += spacing + width;
        } else {
            self.used = width;
        }
    }

    pub(crate) fn combo(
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
