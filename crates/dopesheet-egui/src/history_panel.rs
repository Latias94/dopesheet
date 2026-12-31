use dopesheet::error::{CoreError, Result};
use dopesheet::{DopesheetWorkspace, MultiViewHost, SessionId};
use egui::{PointerButton, Response, RichText, ScrollArea, Ui};

use dopesheet::HistoryJumpStamp;
use dopesheet::TimelineEditor;
use dopesheet::transaction::HistoryStack;

#[derive(Clone, Copy, Debug)]
struct Jump {
    stamp: HistoryJumpStamp,
    position: usize,
}

/// Chronological, clickable undo/redo history with a publication-stamped jump target.
#[derive(Debug, Default)]
pub struct TimelineHistoryPanel {
    rendered: Option<HistoryJumpStamp>,
    pressed: Option<Jump>,
}

impl TimelineHistoryPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true for published jumps. A jump awaiting approval is available
    /// through [`DopesheetWorkspace::pending_transaction`] and returns false.
    pub fn show(&mut self, ui: &mut Ui, workspace: &mut DopesheetWorkspace) -> Result<bool> {
        self.show_target(ui, &mut TimelineEditor::Workspace(workspace))
    }

    /// Shows the shared history and synchronizes the originating pane after a jump.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> Result<bool> {
        self.show_target(ui, &mut host.editor(pane)?)
    }

    /// Applies a deferred click from the most recently rendered history list.
    /// The rendered document and history head must still match.
    pub fn jump_to(&self, workspace: &mut DopesheetWorkspace, position: usize) -> Result<bool> {
        let stamp = self
            .rendered
            .ok_or(CoreError::EditRejected("history has not been rendered"))?;
        workspace.doc().validate_stamp(stamp.doc)?;
        Ok(workspace.jump_history_stamped(stamp, position)?.is_some())
    }

    /// Applies a deferred history click to a controlled host.
    pub fn jump_to_pane(
        &self,
        host: &mut MultiViewHost,
        pane: SessionId,
        position: usize,
    ) -> Result<bool> {
        let stamp = self
            .rendered
            .ok_or(CoreError::EditRejected("history has not been rendered"))?;
        host.doc().validate_stamp(stamp.doc)?;
        Ok(host
            .editor(pane)?
            .jump_history_stamped(stamp, position)?
            .is_some())
    }

    fn show_target(&mut self, ui: &mut Ui, target: &mut TimelineEditor<'_>) -> Result<bool> {
        if target.history_policy() == dopesheet::HistoryPolicy::External {
            self.rendered = None;
            self.pressed = None;
            ui.heading("History");
            ui.weak("History is managed by the host");
            return Ok(false);
        }
        let stamp = target
            .history()
            .jump_stamp()
            .ok_or(CoreError::EditRejected("missing history stamp"))?;
        // Pointer and keyboard input refer to the list displayed in the previous pass.
        let rendered_stamp = self.rendered.unwrap_or(stamp);
        let current = target.history().current_position();

        let mut jump = None;
        let pressed = ui.input(|input| input.pointer.button_pressed(PointerButton::Primary));
        if pressed {
            self.pressed = None;
        }
        ui.heading("History");
        ui.push_id(
            ("history", stamp.doc.instance_id, target.session().id()),
            |ui| {
                if target.pending_transaction().is_some()
                    || !target
                        .edit_capabilities()
                        .contains(dopesheet::EditCapabilities::HISTORY)
                {
                    ui.disable();
                }
                ScrollArea::vertical()
                    .max_height(176.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (position, label, applied) in history_items(target.history()) {
                            let text = RichText::new(label);
                            let text = if applied { text } else { text.weak() };
                            let response = ui
                                .push_id(position, |ui| {
                                    ui.selectable_label(position == current, text)
                                })
                                .inner;
                            if pressed && response.enabled() && response.contains_pointer() {
                                self.pressed = Some(Jump {
                                    stamp: rendered_stamp,
                                    position,
                                });
                            }
                            if response.clicked() {
                                jump = Some(self.click(&response, rendered_stamp, position));
                            }
                        }
                    });
            },
        );
        self.rendered = Some(stamp);
        if !ui.input(|input| input.pointer.primary_down()) {
            self.pressed = None;
        }
        if let Some(jump) = jump {
            target.doc().validate_stamp(jump.stamp.doc)?;
            Ok(target
                .jump_history_stamped(jump.stamp, jump.position)?
                .is_some())
        } else {
            Ok(false)
        }
    }

    fn click(&self, response: &Response, stamp: HistoryJumpStamp, position: usize) -> Jump {
        if response.clicked_by(PointerButton::Primary)
            && let Some(jump) = self.pressed
        {
            return jump;
        }
        Jump { stamp, position }
    }
}

pub(crate) fn history_items(history: &HistoryStack) -> impl Iterator<Item = (usize, &str, bool)> {
    core::iter::once((0, "Start of history", true)).chain(
        history
            .entries_iter()
            .map(|entry| (entry.position, entry.label, entry.applied)),
    )
}
