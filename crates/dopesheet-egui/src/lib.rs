//! Pure-Rust (`#![forbid(unsafe_code)]`) `egui` timeline, dope sheet, and F-Curve widget suite
//! backed by [`dopesheet`].
//!
//! Keep a [`TimelineWidget`] per view. Single-view workspaces own their transport, while a
//! [`dopesheet::MultiViewHost`] advances shared playback once per frame across linked panes.
//!
//! ```no_run
//! use dopesheet::view::Viewport2D;
//! use dopesheet::{DocId, DopesheetWorkspace};
//! use dopesheet_egui::TimelineWidget;
//!
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! let mut widget = TimelineWidget::new();
//! // Inside your egui frame:
//! // let output = widget.show(ui, &mut workspace)?;
//! # let _ = (&mut workspace, &mut widget);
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
pub use dopesheet::{ClipFieldEdit, KeyFieldEdit, MarkerFieldEdit};

pub use context_menu::{ContextAction, ContextMenuState};
pub use curve_field::{CurveField, CurveFieldConfig, CurvePreset};
pub use dopesheet::format::{
    StackLabel, format_axis_value, format_playhead_readout, format_ruler_tick, format_unit_suffix,
};
pub use draw::{
    ClipContentPainter, render_snapshot_to_painter, render_snapshot_to_painter_with_clip_painter,
};
pub use history_panel::TimelineHistoryPanel;
pub use inspector::TimelineInspector;
pub use theme::TimelineTheme;
pub use widget::{PlaybackDrive, TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

#[cfg(test)]
extern crate self as dopesheet_egui;

#[cfg(test)]
mod tests;
