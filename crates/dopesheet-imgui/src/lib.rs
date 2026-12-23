//! Dear `ImGui` timeline and F-Curve widget suite backed by [`dopesheet`].
//!
//! Keep one [`TimelineWidget`] and [`dopesheet::DopesheetWorkspace`] per single-view panel and
//! call [`TimelineWidget::show`] each frame. For custom layouts, draw a prebuilt snapshot with
//! [`render_snapshot_to_draw_list`]. For synchronized multi-view layouts, advance a shared
//! [`dopesheet::MultiViewHost`] once per frame and render each pane with
//! [`TimelineWidget::show_pane`].
//!
//! ```no_run
//! use dopesheet::view::Viewport2D;
//! use dopesheet::{DocId, DopesheetWorkspace};
//! use dopesheet_imgui::TimelineWidget;
//!
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! let mut widget = TimelineWidget::new();
//! // Inside your Dear ImGui frame:
//! // let output = widget.show(ui, &mut workspace)?;
//! # let _ = (&mut workspace, &mut widget);
//! ```

#![forbid(unsafe_code)]

mod context_menu;
mod curve_field;
mod draw;
mod history_panel;
mod input;
mod inspector;
mod outliner;
mod theme;

mod widget;
pub use dopesheet::PlaybackIntervals;
pub use dopesheet::{ClipFieldEdit, KeyFieldEdit, MarkerFieldEdit};

pub use context_menu::{ContextMenuAction, ContextMenuState};
pub use curve_field::{CurveField, CurveFieldConfig, CurvePreset};
pub use dopesheet::format::{
    StackLabel, format_axis_value, format_playhead_readout, format_ruler_tick,
};
pub use draw::{
    ClipContentPainter, render_snapshot_to_draw_list, render_snapshot_to_draw_list_with_painter,
};
pub use history_panel::TimelineHistoryPanel;
pub use inspector::{TimelineInspector, apply_clip_field_edit, apply_key_field_edit};
pub use theme::TimelineTheme;
pub use widget::{TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

#[cfg(test)]
mod tests;
