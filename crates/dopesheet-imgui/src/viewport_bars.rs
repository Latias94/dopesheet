use dear_imgui_rs::{Key, MouseButton, MouseCursor, Ui};
use dopesheet::error::Result;
use dopesheet::interaction::TimelineSession;
use dopesheet::model::TimelineDoc;
use dopesheet::studio::ViewportBarsController;
use dopesheet::view::{RangeBarConfig, RangeBarHit};
use dopesheet::{DopesheetWorkspace, TimelineEditor};

use crate::TimelineTheme;
use crate::draw::Canvas;
use crate::theme::alpha;
use crate::widget::tooltip;

pub(crate) const TIME_BAR_HEIGHT_PX: f32 = 14.0;
pub(crate) const VALUE_BAR_WIDTH_PX: f32 = 14.0;
const MIN_THUMB_PX: f32 = 18.0;
const HANDLE_HIT_PX: f32 = 6.0;

/// Panic-safe, zero-allocation bridge giving a closure simultaneous `(&mut TimelineSession, &TimelineDoc)`
/// access over a [`TimelineEditor`] (used only on discrete pointer press / double-click events).
pub(crate) fn with_session_and_doc<R>(
    ws: &mut TimelineEditor<'_>,
    f: impl FnOnce(&mut TimelineSession, &TimelineDoc) -> R,
) -> R {
    struct Restore<'a, 'b> {
        ws: &'a mut TimelineEditor<'b>,
        session: Option<TimelineSession>,
    }
    impl Drop for Restore<'_, '_> {
        fn drop(&mut self) {
            if let Some(session) = self.session.take() {
                *self.ws.session_mut() = session;
            }
        }
    }
    let dummy = TimelineSession::new(ws.session().id(), ws.session().viewport);
    let session = core::mem::replace(ws.session_mut(), dummy);
    let mut guard = Restore {
        ws,
        session: Some(session),
    };
    let Restore { ws, session } = &mut guard;
    f(session.as_mut().expect("session held"), ws.doc())
}

/// Interactive horizontal `TimeRangeBar` and vertical `ValueRangeBar` widgets backed by
/// [`dopesheet::studio::ViewportBarsController`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewportRangeBars {
    controller: ViewportBarsController,
}

impl ViewportRangeBars {
    #[inline]
    pub const fn new() -> Self {
        Self {
            controller: ViewportBarsController::new(),
        }
    }

    #[inline]
    pub const fn controller(&self) -> &ViewportBarsController {
        &self.controller
    }

    #[inline]
    pub const fn is_dragging(&self) -> bool {
        self.controller.is_dragging()
    }

    pub fn cancel_all(&mut self, ws: &mut TimelineEditor<'_>) -> Result<bool> {
        let changed = self.controller.cancel_all(ws.session_mut())?;
        if changed {
            ws.sync_links()?;
        }
        Ok(changed)
    }

    /// Standalone helper to render and interact with the horizontal time range bar for a workspace.
    pub fn show_time_bar_workspace(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut DopesheetWorkspace,
        width: f32,
        theme: &TimelineTheme,
    ) -> Result<bool> {
        let origin = ui.cursor_screen_pos();
        let changed = self.show_time_bar(
            ui,
            id,
            &mut ws.editor(),
            origin,
            [width.max(1.0), TIME_BAR_HEIGHT_PX],
            theme,
        )?;
        ui.set_cursor_screen_pos([origin[0], origin[1] + TIME_BAR_HEIGHT_PX]);
        ui.dummy([0.0, 0.0]);
        Ok(changed)
    }

    /// Standalone helper to render and interact with the vertical value range bar for a workspace.
    pub fn show_value_bar_workspace(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut DopesheetWorkspace,
        height: f32,
        theme: &TimelineTheme,
    ) -> Result<bool> {
        let origin = ui.cursor_screen_pos();
        let changed = self.show_value_bar(
            ui,
            id,
            &mut ws.editor(),
            origin,
            [VALUE_BAR_WIDTH_PX, height.max(1.0)],
            theme,
        )?;
        ui.set_cursor_screen_pos([origin[0] + VALUE_BAR_WIDTH_PX, origin[1]]);
        ui.dummy([0.0, 0.0]);
        Ok(changed)
    }

    pub(crate) fn show_time_bar(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut TimelineEditor<'_>,
        origin: [f32; 2],
        size: [f32; 2],
        theme: &TimelineTheme,
    ) -> Result<bool> {
        let [w, h] = size;
        if !w.is_finite() || !h.is_finite() || w < 8.0 || h < 4.0 {
            return Ok(false);
        }
        let config = RangeBarConfig {
            track_px: w,
            min_thumb_px: MIN_THUMB_PX.min(w),
            handle_hit_px: HANDLE_HIT_PX,
        };
        let mut changed = false;
        let blocked = ws.pending_transaction().is_some();

        ui.set_cursor_screen_pos(origin);
        let _ = ui.invisible_button(id, [w, h]);
        let hovered = !blocked && ui.is_item_hovered();
        let [mx, _] = ui.mouse_pos();
        let local_x = (mx - origin[0]).clamp(0.0, w);

        if self.controller.time_drag().is_some() {
            if blocked || !ui.is_window_focused() || ui.is_key_pressed(Key::Escape) {
                changed |= self.controller.cancel_time_bar(ws.session_mut())?;
            } else if ui.is_mouse_down(MouseButton::Left) {
                changed |= self
                    .controller
                    .pointer_move_time_bar(ws.session_mut(), local_x)?;
            } else {
                self.controller.pointer_up_time_bar();
            }
        } else if hovered && ui.is_mouse_clicked(MouseButton::Left) {
            if ui.is_mouse_double_clicked(MouseButton::Left) {
                changed |= with_session_and_doc(ws, |session, doc| {
                    self.controller.double_click_time_bar(session, doc)
                })?;
            } else {
                changed |= with_session_and_doc(ws, |session, doc| {
                    self.controller
                        .pointer_down_time_bar(session, doc, config, local_x)
                })?;
            }
        }

        if changed {
            ws.sync_links()?;
        }

        let geom = self
            .controller
            .time_bar_geometry(ws.session(), ws.doc(), config)?;

        let hit = if hovered || self.controller.time_drag().is_some() {
            Some(geom.hit_test(local_x))
        } else {
            None
        };
        if let Some(h_region) = hit {
            let cursor = match h_region {
                RangeBarHit::LeftHandle | RangeBarHit::RightHandle => MouseCursor::ResizeEW,
                RangeBarHit::Body => MouseCursor::Hand,
                RangeBarHit::Before | RangeBarHit::After => MouseCursor::Arrow,
            };
            ui.set_mouse_cursor(Some(cursor));
        }
        if hovered && self.controller.time_drag().is_none() {
            tooltip(
                ui,
                "Time range bar: drag thumb to pan, edges to zoom, double-click to frame all",
            );
        }

        ui.with_window_draw_list(|draw| {
            let panel = Canvas {
                draw,
                origin,
                theme,
            };
            let _clip = draw.push_clip_rect(origin, panel.point([w, h]), true);
            panel.fill([0.0, 0.0], [w, h], theme.header, 0.0);
            panel.line([0.0, 0.0], [w, 0.0], alpha(theme.border, 0.7), 1.0);

            let pad_y = 2.0_f32.min((h - 2.0) * 0.25);
            let t0 = geom.thumb_start_px;
            let t1 = geom.thumb_end_px;
            let active = self.controller.time_drag().is_some();
            let thumb_col = if active {
                alpha(theme.selection, 0.62)
            } else if matches!(hit, Some(RangeBarHit::Body)) {
                alpha(theme.selection, 0.44)
            } else {
                alpha(theme.border, 0.85)
            };
            panel.fill([t0, pad_y], [t1, h - pad_y], thumb_col, 3.0);
            panel.outline(
                [t0, pad_y],
                [t1, h - pad_y],
                if active {
                    theme.selection
                } else {
                    alpha(theme.muted_text, 0.55)
                },
                3.0,
            );
            let grip_w = 3.0_f32.min((t1 - t0) * 0.2);
            if grip_w >= 1.5 {
                let left_col = if matches!(hit, Some(RangeBarHit::LeftHandle)) {
                    theme.hover_accent
                } else {
                    theme.muted_text
                };
                let right_col = if matches!(hit, Some(RangeBarHit::RightHandle)) {
                    theme.hover_accent
                } else {
                    theme.muted_text
                };
                panel.fill(
                    [t0 + 1.5, pad_y + 2.0],
                    [t0 + 1.5 + grip_w, h - pad_y - 2.0],
                    left_col,
                    1.0,
                );
                panel.fill(
                    [t1 - 1.5 - grip_w, pad_y + 2.0],
                    [t1 - 1.5, h - pad_y - 2.0],
                    right_col,
                    1.0,
                );
            }
        });

        Ok(changed)
    }

    pub(crate) fn show_value_bar(
        &mut self,
        ui: &Ui,
        id: &str,
        ws: &mut TimelineEditor<'_>,
        origin: [f32; 2],
        size: [f32; 2],
        theme: &TimelineTheme,
    ) -> Result<bool> {
        let [w, h] = size;
        if !w.is_finite() || !h.is_finite() || w < 4.0 || h < 8.0 {
            return Ok(false);
        }
        let config = RangeBarConfig {
            track_px: h,
            min_thumb_px: MIN_THUMB_PX.min(h),
            handle_hit_px: HANDLE_HIT_PX,
        };
        let interactive = self
            .controller
            .value_bar_interactive(ws.session(), ws.doc());
        let blocked = ws.pending_transaction().is_some();
        let mut changed = false;

        ui.set_cursor_screen_pos(origin);
        let _ = ui.invisible_button(id, [w, h]);
        let hovered = !blocked && ui.is_item_hovered();
        let [_, my] = ui.mouse_pos();
        // ValueRangeBar uses bottom-up pixels (`0` at bottom of graph pane, `h` at top).
        let bottom_up_y = (origin[1] + h - my).clamp(0.0, h);

        if !interactive {
            if self.controller.value_drag().is_some() {
                self.controller.pointer_up_value_bar();
            }
        } else if self.controller.value_drag().is_some() {
            if blocked || !ui.is_window_focused() || ui.is_key_pressed(Key::Escape) {
                changed |= self.controller.cancel_value_bar(ws.session_mut())?;
            } else if ui.is_mouse_down(MouseButton::Left) {
                changed |= self
                    .controller
                    .pointer_move_value_bar(ws.session_mut(), bottom_up_y)?;
            } else {
                self.controller.pointer_up_value_bar();
            }
        } else if hovered && ui.is_mouse_clicked(MouseButton::Left) {
            if ui.is_mouse_double_clicked(MouseButton::Left) {
                changed |= with_session_and_doc(ws, |session, doc| {
                    self.controller.double_click_value_bar(session, doc)
                })?;
            } else {
                changed |= with_session_and_doc(ws, |session, doc| {
                    self.controller
                        .pointer_down_value_bar(session, doc, config, bottom_up_y)
                })?;
            }
        }

        if changed {
            ws.sync_links()?;
        }

        let geom = self
            .controller
            .value_bar_geometry(ws.session(), ws.doc(), config)?;

        let hit = if interactive && (hovered || self.controller.value_drag().is_some()) {
            Some(geom.hit_test(bottom_up_y))
        } else {
            None
        };
        if let Some(h_region) = hit {
            let cursor = match h_region {
                RangeBarHit::LeftHandle | RangeBarHit::RightHandle => MouseCursor::ResizeNS,
                RangeBarHit::Body => MouseCursor::Hand,
                RangeBarHit::Before | RangeBarHit::After => MouseCursor::Arrow,
            };
            ui.set_mouse_cursor(Some(cursor));
        }
        if hovered && self.controller.value_drag().is_none() {
            tooltip(
                ui,
                if interactive {
                    "Value range bar: drag thumb to pan Y, edges to zoom Y, double-click to fit Y"
                } else {
                    "Value range bar locked in Normalized Y-axis mode"
                },
            );
        }

        ui.with_window_draw_list(|draw| {
            let panel = Canvas {
                draw,
                origin,
                theme,
            };
            let _clip = draw.push_clip_rect(origin, panel.point([w, h]), true);
            panel.fill([0.0, 0.0], [w, h], theme.header, 0.0);
            panel.line([0.0, 0.0], [0.0, h], alpha(theme.border, 0.7), 1.0);

            let pad_x = 2.0_f32.min((w - 2.0) * 0.25);
            // Convert bottom-up `thumb_start_px..thumb_end_px` to screen top-down Y.
            let y_top = (h - geom.thumb_end_px).clamp(0.0, h);
            let y_bot = (h - geom.thumb_start_px).clamp(y_top, h);

            if !interactive {
                panel.fill(
                    [pad_x, pad_x],
                    [w - pad_x, (h - pad_x).max(pad_x)],
                    alpha(theme.border, 0.28),
                    3.0,
                );
                return;
            }

            let active = self.controller.value_drag().is_some();
            let thumb_col = if active {
                alpha(theme.selection, 0.62)
            } else if matches!(hit, Some(RangeBarHit::Body)) {
                alpha(theme.selection, 0.44)
            } else {
                alpha(theme.border, 0.85)
            };
            panel.fill([pad_x, y_top], [w - pad_x, y_bot], thumb_col, 3.0);
            panel.outline(
                [pad_x, y_top],
                [w - pad_x, y_bot],
                if active {
                    theme.selection
                } else {
                    alpha(theme.muted_text, 0.55)
                },
                3.0,
            );
            let grip_h = 3.0_f32.min((y_bot - y_top) * 0.2);
            if grip_h >= 1.5 {
                let top_col = if matches!(hit, Some(RangeBarHit::RightHandle)) {
                    theme.hover_accent
                } else {
                    theme.muted_text
                };
                let bot_col = if matches!(hit, Some(RangeBarHit::LeftHandle)) {
                    theme.hover_accent
                } else {
                    theme.muted_text
                };
                panel.fill(
                    [pad_x + 2.0, y_top + 1.5],
                    [w - pad_x - 2.0, y_top + 1.5 + grip_h],
                    top_col,
                    1.0,
                );
                panel.fill(
                    [pad_x + 2.0, y_bot - 1.5 - grip_h],
                    [w - pad_x - 2.0, y_bot - 1.5],
                    bot_col,
                    1.0,
                );
            }
        });

        Ok(changed)
    }
}
