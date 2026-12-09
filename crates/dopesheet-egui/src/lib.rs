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
pub use widget::{TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

use dopesheet::error::{CoreError, Result};
use dopesheet::model::{TimelineDoc, TrackFlags};
use dopesheet::{DocId, HistoryHeadId, InstanceId, TrackId};

/// Stamp deferred UI actions against both the logical document and its runtime instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DocumentStamp {
    doc: DocId,
    instance: InstanceId,
    head: HistoryHeadId,
}

impl DocumentStamp {
    fn capture(doc: &TimelineDoc) -> Self {
        Self {
            doc: doc.doc_id(),
            instance: doc.instance_id(),
            head: doc.history_head(),
        }
    }

    fn validate(self, doc: &TimelineDoc) -> Result<()> {
        if self.doc != doc.doc_id() {
            return Err(CoreError::DocumentMismatch {
                expected: self.doc,
                actual: doc.doc_id(),
            });
        }
        if self.instance != doc.instance_id() {
            return Err(CoreError::InstanceMismatch {
                expected: self.instance,
                actual: doc.instance_id(),
            });
        }
        if self.head != doc.history_head() {
            return Err(CoreError::HistoryHeadMismatch {
                expected: doc.history_head(),
                actual: self.head,
            });
        }
        Ok(())
    }
}

fn track_locked(doc: &TimelineDoc, track: TrackId) -> bool {
    std::iter::once(track)
        .chain(doc.ancestors_of(track))
        .any(|id| {
            doc.track(id)
                .is_some_and(|entry| entry.properties().flags.contains(TrackFlags::LOCKED))
        })
}

fn ensure_unlocked(doc: &TimelineDoc, track: TrackId) -> Result<()> {
    if doc.track(track).is_none() {
        return Err(CoreError::InvalidHandle("track"));
    }
    if track_locked(doc, track) {
        return Err(CoreError::EditRejected("track or ancestor is locked"));
    }
    Ok(())
}

#[cfg(test)]
extern crate self as dopesheet_egui;

#[cfg(test)]
mod tests;
