use core::fmt::Write as _;

use dear_imgui_rs::{StyleColor, Ui};
use dopesheet::EditCapabilities;
use dopesheet::error::Result;
use dopesheet::studio::HistoryPanelModel;
use dopesheet::transaction::HistoryStack;
use dopesheet::{DopesheetWorkspace, HistoryJumpStamp, MultiViewHost, SessionId};

use crate::StackLabel;

/// Displays the retained edit history backed by [`dopesheet::studio::HistoryPanelModel`]
/// and jumps to any entry on click after validating [`HistoryJumpStamp`].
#[derive(Clone, Copy, Debug, Default)]
pub struct TimelineHistoryPanel;

impl TimelineHistoryPanel {
    /// Builds a bounded [`HistoryPanelModel`] snapshot from a [`HistoryStack`].
    pub fn model(history: &HistoryStack, max_entries: usize) -> HistoryPanelModel {
        HistoryPanelModel::from_history(history, max_entries)
    }

    /// Shows a workspace's history in the current window. Returns whether a jump occurred.
    pub fn show(&self, ui: &Ui, id: &str, ws: &mut DopesheetWorkspace) -> Result<bool> {
        let can_jump = ws.pending_transaction().is_none()
            && ws.edit_capabilities().contains(EditCapabilities::HISTORY);
        let _disabled = ui.begin_disabled_with_cond(!can_jump);
        let model = HistoryPanelModel::from_history(ws.history(), 0);
        history_rows(ui, id, &model).map_or(Ok(false), |(rendered_stamp, position)| {
            if !can_jump {
                return Ok(false);
            }
            Self::jump_to(ws, rendered_stamp, position)
        })
    }

    /// Shows the shared history of a controlled multi-view host.
    ///
    /// Interactions are gated by `host.pending_transaction().is_none()` and
    /// [`EditCapabilities::HISTORY`] (requiring at least one pane with `HISTORY` capability when
    /// panes exist on `host`).
    pub fn show_host(&self, ui: &Ui, id: &str, host: &mut MultiViewHost) -> Result<bool> {
        let has_history_cap = host.pane_ids().len() == 0
            || host.pane_ids().any(|pane_id| {
                host.pane(pane_id).is_some_and(|pane| {
                    pane.session()
                        .edit_capabilities()
                        .contains(EditCapabilities::HISTORY)
                })
            });
        let can_jump = host.pending_transaction().is_none() && has_history_cap;
        let _disabled = ui.begin_disabled_with_cond(!can_jump);
        let model = HistoryPanelModel::from_history(host.history(), 0);
        history_rows(ui, id, &model).map_or(Ok(false), |(rendered_stamp, position)| {
            if !can_jump {
                return Ok(false);
            }
            Ok(host
                .jump_history_stamped(rendered_stamp, position)?
                .is_some())
        })
    }

    /// Shows the shared history of a controlled multi-view host scoped to `pane`'s
    /// [`EditCapabilities::HISTORY`] and pending-transaction state.
    pub fn show_pane(
        &self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> Result<bool> {
        let has_history_cap = host.pane(pane).is_some_and(|p| {
            p.session()
                .edit_capabilities()
                .contains(EditCapabilities::HISTORY)
        });
        let can_jump = host.pending_transaction().is_none() && has_history_cap;
        let _disabled = ui.begin_disabled_with_cond(!can_jump);
        let model = HistoryPanelModel::from_history(host.history(), 0);
        history_rows(ui, id, &model).map_or(Ok(false), |(rendered_stamp, position)| {
            if !can_jump {
                return Ok(false);
            }
            Ok(host
                .editor(pane)?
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

fn history_rows(ui: &Ui, id: &str, model: &HistoryPanelModel) -> Option<(HistoryJumpStamp, usize)> {
    let _scope = ui.push_id(id);
    ui.text("History");
    ui.separator();
    let Some(stamp) = model.jump_stamp else {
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
    let mut clicked = None;
    for entry in &model.entries {
        let _row = ui.push_id(entry.index as i32);
        let marker = if entry.is_current { ">" } else { " " };
        let mut row = StackLabel::<256>::new();
        let text = if write!(row, "{marker}  {}", entry.label).is_ok() {
            row.as_str()
        } else {
            entry.label.as_str()
        };
        let _dim = entry
            .is_redo
            .then(|| ui.push_style_color(StyleColor::Text, [0.58, 0.62, 0.70, 0.80]));
        if ui
            .selectable_config(text)
            .selected(entry.is_current)
            .build()
        {
            clicked = Some((stamp, entry.index));
        }
    }
    clicked
}

#[cfg(test)]
pub(crate) fn history_items(history: &HistoryStack) -> impl Iterator<Item = (usize, &str, bool)> {
    core::iter::once((0, "Start of history", true)).chain(
        history
            .entries_iter()
            .map(|entry| (entry.position, entry.label, entry.applied)),
    )
}
