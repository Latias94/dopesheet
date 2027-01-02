//! Pure-Rust (`#![forbid(unsafe_code)]`) `egui` timeline, dope sheet, and F-Curve widget suite
//! backed by [`dopesheet`] and [`dopesheet::studio`].
//!
//! Keep a [`TimelineWidget`] and reusable [`TimelineWidgetOutput`] per view and call
//! [`TimelineWidget::show_into`] each frame so [`PlaybackIntervals`] retains its capacity at `0 B`.
//! Set [`TimelineWidgetConfig::playback_drive`] to [`PlaybackDrive::Host`] when your engine owns
//! the frame clock, and inspect [`TimelineWidgetOutput::pending_transaction`] when running under
//! [`dopesheet::CommitPolicy::External`] or [`dopesheet::HistoryPolicy::External`]. For multi-view
//! layouts, advance a shared [`dopesheet::MultiViewHost`] once per frame and render each pane with
//! [`TimelineWidget::show_pane_into`].
//!
//! See the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md)
//! for engine Undo, playback clock, and GPU curve patterns.
//!
//! ```no_run
//! use dopesheet::view::Viewport2D;
//! use dopesheet::{DocId, DopesheetWorkspace};
//! use dopesheet_egui::{PlaybackDrive, TimelineWidget, TimelineWidgetOutput};
//!
//! # fn example(ui: &mut egui::Ui, dt_secs: f64) -> dopesheet::nle::PlanResult<()> {
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! let mut widget = TimelineWidget::new();
//! widget.config.playback_drive = PlaybackDrive::Host;
//! let mut out = TimelineWidgetOutput::default();
//!
//! // Advance host playback first, then render the widget and process user seeks in order.
//! let _traversal = workspace.step_playback(dt_secs)?;
//! widget.show_into(ui, &mut workspace, &mut out)?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod context_menu;
mod curve_field;
mod draw;
mod history_panel;
mod inspector;
mod theme;
mod widget;

pub use dopesheet::PlaybackIntervals;
pub use dopesheet::studio::{
    BreadcrumbBarModel, StudioContextAction, StudioRegion, TimelinePalette,
};
pub use dopesheet::{ClipFieldEdit, KeyFieldEdit, MarkerFieldEdit};

pub use context_menu::{ContextAction, ContextExecutionResult, ContextMenuState};
pub use curve_field::{CurveField, CurveFieldConfig, CurvePreset};
pub use dopesheet::format::{
    StackLabel, format_axis_value, format_playhead_readout, format_ruler_tick, format_unit_suffix,
};
pub use draw::{
    ClipContentPainter, render_drag_feedback, render_snapshot_to_painter,
    render_snapshot_to_painter_with_clip_painter,
};
pub use history_panel::TimelineHistoryPanel;
pub use inspector::TimelineInspector;
pub use theme::TimelineTheme;
pub use widget::{
    PlaybackDrive, TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput, show_breadcrumb_bar,
};

#[cfg(test)]
extern crate self as dopesheet_egui;

#[cfg(test)]
mod tests;
