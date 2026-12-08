//! Dear `ImGui` timeline and curve controls backed by [`dopesheet`].
//!
//! Keep a [`TimelineWidget`] and a [`dopesheet::DopesheetWorkspace`] per view,
//! then call [`TimelineWidget::show`] each frame. For custom layouts, draw a
//! prebuilt snapshot with [`render_snapshot_to_draw_list`].

#![forbid(unsafe_code)]

mod curve_field;
mod draw;
mod format;
mod input;
mod theme;
mod widget;

pub use curve_field::{CurveField, CurveFieldConfig, CurvePreset};
pub use draw::render_snapshot_to_draw_list;
pub use format::{StackLabel, format_axis_value, format_playhead_readout, format_ruler_tick};
pub use theme::TimelineTheme;
pub use widget::{TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

#[cfg(test)]
mod tests;
