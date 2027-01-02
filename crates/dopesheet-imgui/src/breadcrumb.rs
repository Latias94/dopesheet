use dear_imgui_rs::{StyleColor, Ui};
use dopesheet::error::Result;
use dopesheet::studio::BreadcrumbBarModel;
use dopesheet::{DocId, SequenceWorkspace};

use crate::TimelineTheme;

/// Clickable sub-sequence navigation breadcrumb bar backed by [`BreadcrumbBarModel`].
#[derive(Clone, Copy, Debug, Default)]
pub struct BreadcrumbBar;

impl BreadcrumbBar {
    /// Renders `model` and returns the target depth to pop to when the user clicks
    /// the Back button or any ancestor breadcrumb item.
    pub fn show(
        &self,
        ui: &Ui,
        id: &str,
        model: &BreadcrumbBarModel,
        theme: &TimelineTheme,
    ) -> Option<usize> {
        if model.items.is_empty() {
            return None;
        }
        let _scope = ui.push_id(id);
        let mut target_depth = None;
        if model.can_pop() {
            let pop_depth = model.items.len().saturating_sub(2);
            if ui.small_button("< Up") {
                target_depth = Some(model.items[pop_depth].depth);
            }
            ui.same_line_with_spacing(0.0, 6.0);
        }
        let last_idx = model.items.len().saturating_sub(1);
        for (idx, item) in model.items.iter().enumerate() {
            if idx > 0 {
                ui.same_line_with_spacing(0.0, 4.0);
                ui.text_colored(
                    [
                        theme.muted_text.r,
                        theme.muted_text.g,
                        theme.muted_text.b,
                        theme.muted_text.a,
                    ],
                    ">",
                );
                ui.same_line_with_spacing(0.0, 4.0);
            }
            let _item_id = ui.push_id(idx as i32);
            let is_current = idx == last_idx;
            if is_current {
                let _bg = ui.push_style_color(
                    StyleColor::Button,
                    [
                        theme.selection_fill.r,
                        theme.selection_fill.g,
                        theme.selection_fill.b,
                        0.55,
                    ],
                );
                let _text = ui.push_style_color(
                    StyleColor::Text,
                    [theme.text.r, theme.text.g, theme.text.b, theme.text.a],
                );
                let _ = ui.small_button(item.label.as_str());
            } else if ui.small_button(item.label.as_str())
                && let Some(depth) = model.target_depth_for_click(idx)
            {
                target_depth = Some(depth);
            }
        }
        target_depth
    }

    /// Renders the breadcrumb trail for `sequence` and pops to the clicked ancestor depth.
    /// Returns `Ok(Some(doc_id))` when navigation switched active documents.
    pub fn show_sequence(
        &self,
        ui: &Ui,
        id: &str,
        sequence: &mut SequenceWorkspace,
        theme: &TimelineTheme,
    ) -> Result<Option<DocId>> {
        let pending = sequence.active_host().pending_transaction().is_some();
        let model = BreadcrumbBarModel::from_nav_stack(sequence.nav_stack());
        let clicked_depth = {
            let _disabled = ui.begin_disabled_with_cond(pending);
            self.show(ui, id, &model, theme)
        };
        if !pending && let Some(depth) = clicked_depth {
            if let Some(pane) = sequence.active_primary_pane() {
                let host = sequence.active_host_mut();
                let _ = host.cancel_gesture(pane);
                let _ = host.cancel_compound_edit();
            }
            let popped = sequence.pop_to_depth(depth)?;
            return Ok((popped > 0).then(|| sequence.active_doc_id()));
        }
        Ok(None)
    }
}
