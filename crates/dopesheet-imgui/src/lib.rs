//! Dear `ImGui` timeline and F-Curve widget suite backed by [`dopesheet`].
//!
//! Keep one [`TimelineWidget`], [`TimelineWidgetOutput`], and [`dopesheet::DopesheetWorkspace`]
//! per single-view panel and call [`TimelineWidget::show_into`] each frame to reuse
//! [`PlaybackIntervals`] capacity at `0 B`. Inspect [`TimelineWidgetOutput::pending_transaction`]
//! (and [`dopesheet::DopesheetWorkspace::pending_transaction`] / `drain_undo_records`) under
//! [`dopesheet::CommitPolicy::External`] / [`dopesheet::HistoryPolicy::External`]. For
//! custom layouts, draw a prebuilt snapshot with [`render_snapshot_to_draw_list`]. For
//! synchronized multi-view layouts, advance a shared [`dopesheet::MultiViewHost`] once per frame
//! and render each pane with [`TimelineWidget::show_pane_into`], or navigate nested sub-sequences
//! with [`BreadcrumbBar`] and [`TimelineWidget::show_sequence_with_painter_into`].
//!
//! See the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md)
//! for engine Undo and playback clock recipes.
//!
//! ```no_run
//! use dopesheet::view::Viewport2D;
//! use dopesheet::{DocId, DopesheetWorkspace};
//! use dopesheet_imgui::{PlaybackDrive, TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};
//!
//! # fn example(ui: &dear_imgui_rs::Ui, dt_secs: f64) -> dopesheet::nle::PlanResult<()> {
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! let mut widget = TimelineWidget::new();
//! let mut out = TimelineWidgetOutput::default();
//! let config = TimelineWidgetConfig { playback_drive: PlaybackDrive::Host, ..Default::default() };
//!
//! // Each frame, process the host traversal before any seeks in out.playback_intervals.
//! let traversal = workspace.step_playback(dt_secs)?;
//! widget.show_into(ui, "timeline", &mut workspace, &config, &mut out)?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod breadcrumb;
mod context_menu;
mod curve_field;
mod draw;
mod history_panel;
mod input;
mod inspector;
mod outliner;
mod theme;
mod viewport_bars;
mod widget;

pub use breadcrumb::BreadcrumbBar;
pub use context_menu::{ContextMenuAction, ContextMenuState};
pub use curve_field::{CurveField, CurveFieldConfig, CurvePreset};
pub use dopesheet::PlaybackIntervals;
pub use dopesheet::format::{
    StackLabel, format_axis_value, format_playhead_readout, format_ruler_tick,
};
pub use dopesheet::studio::{
    BreadcrumbBarModel, CurveFieldSpec, FilterChipState, HistoryPanelModel, InlineRenameState,
    StudioFocusRing, StudioRegion, ToolbarAction, ToolbarState, ViewportBarsController,
};
pub use dopesheet::{ClipFieldEdit, KeyFieldEdit, MarkerFieldEdit};
pub use draw::{
    ClipContentPainter, render_snapshot_to_draw_list, render_snapshot_to_draw_list_with_painter,
};
pub use history_panel::TimelineHistoryPanel;
pub use inspector::{TimelineInspector, apply_clip_field_edit, apply_key_field_edit};
pub use theme::TimelineTheme;
pub use viewport_bars::ViewportRangeBars;
pub use widget::{PlaybackDrive, TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

#[cfg(test)]
mod tests;
