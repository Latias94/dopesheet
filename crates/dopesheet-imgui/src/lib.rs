//! Dear `ImGui` timeline and curve controls backed by [`dopesheet`].
//!
//! Keep a [`TimelineWidget`] and a [`dopesheet::DopesheetWorkspace`] per view,
//! then call [`TimelineWidget::show`] each frame. For custom layouts, draw a
//! prebuilt snapshot with [`render_snapshot_to_draw_list`].
//! For multiple panes, step a shared [`dopesheet::MultiViewHost`] once per frame
//! and draw each pane with [`TimelineWidget::show_pane`].

#![forbid(unsafe_code)]

mod context_menu;
mod curve_field;
mod draw;
mod format;
mod history_panel;
mod input;
mod inspector;
mod outliner;
mod theme;
mod view_access;
mod widget;

pub use context_menu::{ContextMenuAction, ContextMenuState};
pub use curve_field::{CurveField, CurveFieldConfig, CurvePreset};
pub use draw::{
    ClipContentPainter, render_snapshot_to_draw_list, render_snapshot_to_draw_list_with_painter,
};
pub use format::{StackLabel, format_axis_value, format_playhead_readout, format_ruler_tick};
pub use history_panel::TimelineHistoryPanel;
pub use inspector::{
    ClipFieldEdit, KeyFieldEdit, TimelineInspector, apply_clip_field_edit, apply_key_field_edit,
};
pub use theme::TimelineTheme;
pub use widget::{TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

#[cfg(test)]
mod tests;
