use core::fmt::Write as _;

use dear_imgui_rs::Ui;
use dopesheet::error::Result;
use dopesheet::transaction::HistoryStack;
use dopesheet::{DopesheetWorkspace, HistoryJumpStamp, MultiViewHost};

use crate::StackLabel;

/// Displays the retained edit history and jumps to an entry on click.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimelineHistoryPanel;

impl TimelineHistoryPanel {
    /// Shows a workspace's history in the current window. Returns whether a jump occurred.
    pub fn show(&self, ui: &Ui, id: &str, ws: &mut DopesheetWorkspace) -> Result<bool> {
        let _disabled = ui.begin_disabled_with_cond(
            !ws.edit_capabilities()
                .contains(dopesheet::EditCapabilities::HISTORY),
        );
        history_rows(ui, id, ws.history()).map_or(Ok(false), |(rendered_stamp, position)| {
            Self::jump_to(ws, rendered_stamp, position)
        })
    }

    /// Shows the shared history of a controlled multi-view host.
    pub fn show_host(&self, ui: &Ui, id: &str, host: &mut MultiViewHost) -> Result<bool> {
        history_rows(ui, id, host.history()).map_or(Ok(false), |(rendered_stamp, position)| {
            Ok(host
                .jump_history_stamped(rendered_stamp, position)?
                .is_some())
        })
    }

    /// Applies a click against the history stamp that was rendered. Position zero is the retained base.
    pub fn jump_to(
        ws: &mut DopesheetWorkspace,
        rendered_stamp: HistoryJumpStamp,
        target_position: usize,
    ) -> Result<bool> {
        Ok(ws
            .jump_history_stamped(rendered_stamp, target_position)?
            .is_some())
    }
}

fn history_rows(ui: &Ui, id: &str, history: &HistoryStack) -> Option<(HistoryJumpStamp, usize)> {
    let _scope = ui.push_id(id);
    ui.text("History");
    ui.separator();
    let Some(stamp) = history.jump_stamp() else {
        ui.text_disabled("History managed by host");
        return None;
    };
    // A press in one history state cannot activate a row rendered after a publication.
    let mut publication = StackLabel::<96>::new();
    let _ = write!(
        publication,
        "{:?}/{}/{}",
        stamp.doc.instance_id, stamp.doc.history_head.0, stamp.epoch
    );
    let _publication = ui.push_id(publication.as_str());
    let head_position = history.current_position();
    let mut clicked = None;
    for (position, label, _) in history_items(history) {
        let _row = ui.push_id(position as i32);
        let active = position == head_position;
        let marker = if active { ">" } else { " " };
        let mut row = StackLabel::<256>::new();
        let text = if write!(row, "{marker}  {label}").is_ok() {
            row.as_str()
        } else {
            label
        };
        if ui.selectable_config(text).selected(active).build() {
            clicked = Some((stamp, position));
        }
    }
    clicked
}

pub(crate) fn history_items(history: &HistoryStack) -> impl Iterator<Item = (usize, &str, bool)> {
    core::iter::once((0, "Start of history", true)).chain(
        history
            .entries_iter()
            .map(|entry| (entry.position, entry.label, entry.applied)),
    )
}
