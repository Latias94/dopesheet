use dopesheet::error::{CoreError, Result};
use dopesheet::{DopesheetWorkspace, MultiViewHost, TimelinePaneView};
use egui::{PointerButton, Response, RichText, ScrollArea, Ui};

use crate::DocumentStamp;
use crate::widget::EditTarget;

#[derive(Clone, Copy, Debug)]
struct Jump {
    stamp: DocumentStamp,
    position: usize,
}

/// Chronological, clickable undo/redo history with a publication-stamped jump target.
#[derive(Debug, Default)]
pub struct TimelineHistoryPanel {
    rendered: Option<DocumentStamp>,
    pressed: Option<Jump>,
}

impl TimelineHistoryPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows the retained history, returning whether a jump published any steps.
    pub fn show(&mut self, ui: &mut Ui, workspace: &mut DopesheetWorkspace) -> Result<bool> {
        self.show_target(ui, &mut EditTarget::Single(workspace))
    }

    /// Shows the shared history and synchronizes the originating pane after a jump.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: &mut TimelinePaneView,
    ) -> Result<bool> {
        self.show_target(ui, &mut EditTarget::Pane { host, pane })
    }

    /// Applies a deferred click from the most recently rendered history list.
    /// The rendered document and history head must still match.
    pub fn jump_to(&self, workspace: &mut DopesheetWorkspace, position: usize) -> Result<bool> {
        let stamp = self
            .rendered
            .ok_or(CoreError::EditRejected("history has not been rendered"))?;
        EditTarget::Single(workspace).jump_history(stamp, position)
    }

    /// Applies a deferred history click to a controlled host.
    pub fn jump_to_pane(
        &self,
        host: &mut MultiViewHost,
        pane: &mut TimelinePaneView,
        position: usize,
    ) -> Result<bool> {
        let stamp = self
            .rendered
            .ok_or(CoreError::EditRejected("history has not been rendered"))?;
        EditTarget::Pane { host, pane }.jump_history(stamp, position)
    }

    fn show_target(&mut self, ui: &mut Ui, target: &mut EditTarget<'_>) -> Result<bool> {
        let stamp = DocumentStamp::capture(target.doc());
        // Pointer and keyboard input refer to the list displayed in the previous pass.
        let rendered_stamp = self.rendered.unwrap_or(stamp);
        let current = target.history().current_position();
        let entries = target.history().entries();
        let mut jump = None;
        let pressed = ui.input(|input| input.pointer.button_pressed(PointerButton::Primary));
        if pressed {
            self.pressed = None;
        }
        ui.heading("History");
        ui.push_id(("history", stamp.instance, target.session().id()), |ui| {
            ScrollArea::vertical()
                .max_height(176.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (position, label, applied) in std::iter::once((0, "Start of history", true))
                        .chain(
                            entries
                                .iter()
                                .map(|entry| (entry.position, entry.label, entry.applied)),
                        )
                    {
                        let text = RichText::new(label);
                        let text = if applied { text } else { text.weak() };
                        let response = ui
                            .push_id(position, |ui| {
                                ui.selectable_label(position == current, text)
                            })
                            .inner;
                        if pressed && response.contains_pointer() {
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
        });
        self.rendered = Some(stamp);
        if !ui.input(|input| input.pointer.primary_down()) {
            self.pressed = None;
        }
        if let Some(jump) = jump {
            target.jump_history(jump.stamp, jump.position)
        } else {
            Ok(false)
        }
    }

    fn click(&self, response: &Response, stamp: DocumentStamp, position: usize) -> Jump {
        if response.clicked_by(PointerButton::Primary)
            && let Some(jump) = self.pressed
        {
            return jump;
        }
        Jump { stamp, position }
    }
}
