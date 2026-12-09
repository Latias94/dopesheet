use dear_imgui_rs::{Key, MouseButton, MouseCursor, Ui};
use dopesheet::DopesheetWorkspace;
use dopesheet::interaction::{
    CursorHint, Modifiers, PlayState, PointerButton, TimelineInput, TimelineKey,
};
use dopesheet::nle::PlanResult;
use dopesheet::time::TickReal;

use crate::TimelineWidgetOutput;
use crate::view_access::ViewAccess;

const BUTTONS: [(MouseButton, PointerButton); 2] = [
    (MouseButton::Left, PointerButton::Primary),
    (MouseButton::Middle, PointerButton::Middle),
];

#[derive(Debug, Default)]
pub(crate) struct CanvasInput {
    grabbed: Option<(MouseButton, PointerButton)>,
    hovered: bool,
    keyboard: bool,
}

impl CanvasInput {
    pub(crate) fn has_capture(&self) -> bool {
        self.grabbed.is_some()
    }

    pub(crate) fn cancel(
        &mut self,
        ws: &mut ViewAccess<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        self.grabbed = None;
        self.hovered = false;
        self.keyboard = false;
        out.accept(&ws.handle_input(TimelineInput::WindowBlur)?);
        Ok(())
    }

    pub(crate) fn update(
        &mut self,
        ui: &Ui,
        ws: &mut ViewAccess<'_>,
        origin: [f32; 2],
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let mouse_valid = ui.is_mouse_pos_valid();
        if !ui.is_window_focused() || (!mouse_valid && self.grabbed.is_some()) {
            if self.keyboard || self.hovered || self.grabbed.is_some() {
                self.cancel(ws, out)?;
            }
            return Ok(());
        }
        let hovered = mouse_valid && ui.is_item_hovered();
        let io = ui.io();
        let modifiers = Modifiers {
            shift: io.key_shift(),
            ctrl: io.key_ctrl(),
            alt: io.key_alt(),
            command: io.key_super(),
        };
        let [x, y] = ui.mouse_pos();
        let pointer_px = (x - origin[0], y - origin[1]);
        for (mouse, button) in BUTTONS {
            if !ui.is_mouse_clicked(mouse) {
                continue;
            }
            self.keyboard = hovered;
            if hovered && self.grabbed.is_none() {
                let outcome = ws.handle_input(TimelineInput::PointerDown {
                    button,
                    pointer_px,
                    modifiers,
                })?;
                // Keep capture through release outside the canvas.
                self.grabbed = Some((mouse, button));
                out.accept(&outcome);
            }
        }
        if hovered || self.grabbed.is_some() || self.hovered {
            let pointer_px = if hovered || self.grabbed.is_some() {
                pointer_px
            } else {
                (-1.0, -1.0)
            };
            let outcome = ws.handle_input(TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            })?;
            if hovered || self.grabbed.is_some() {
                set_cursor(ui, outcome.cursor);
            }
            out.accept(&outcome);
        }
        self.hovered = hovered;
        if let Some((_, button)) = self
            .grabbed
            .filter(|(mouse, _)| ui.is_mouse_released(*mouse))
        {
            self.grabbed = None;
            out.accept(&ws.handle_input(TimelineInput::PointerUp {
                button,
                pointer_px,
                modifiers,
            })?);
        } else if self
            .grabbed
            .is_some_and(|(mouse, _)| !ui.is_mouse_down(mouse))
        {
            self.cancel(ws, out)?;
        }
        let wheel = (io.mouse_wheel_h(), io.mouse_wheel());
        if hovered && wheel != (0.0, 0.0) {
            // Pan/scroll moves the contents with the wheel. Zoom uses the positive wheel sign.
            let scroll =
                if modifiers.ctrl || modifiers.command || (modifiers.alt && !modifiers.shift) {
                    1.0
                } else {
                    -1.0
                };
            out.accept(&ws.handle_input(TimelineInput::Wheel {
                delta_x: -wheel.0 * 40.0,
                delta_y: scroll * wheel.1 * 40.0,
                pointer_px,
                modifiers,
            })?);
        }
        if (hovered || self.keyboard)
            && !io.want_text_input()
            && (self.has_capture() || !ui.is_any_item_active())
        {
            self.shortcuts(ui, ws, modifiers, out)?;
        }
        Ok(())
    }

    fn shortcuts(
        &mut self,
        ui: &Ui,
        ws: &mut ViewAccess<'_>,
        modifiers: Modifiers,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let pressed = |key| ui.is_key_pressed_with_repeat(key, false);
        if (modifiers.ctrl || modifiers.command) && self.grabbed.is_none() {
            if pressed(Key::Y) || (modifiers.shift && pressed(Key::Z)) {
                out.needs_redraw |= ws.redo()?;
            } else if pressed(Key::Z) {
                out.needs_redraw |= ws.undo()?;
            }
        }
        for (key, mapped) in [
            (Key::Space, TimelineKey::Space),
            (Key::Escape, TimelineKey::Escape),
            (Key::Delete, TimelineKey::Delete),
            (Key::Backspace, TimelineKey::Delete),
            (Key::Home, TimelineKey::Home),
            (Key::End, TimelineKey::End),
            (Key::F, TimelineKey::KeyF),
            (Key::LeftArrow, TimelineKey::Left),
            (Key::RightArrow, TimelineKey::Right),
        ] {
            if pressed(key) {
                out.accept(&ws.handle_input(TimelineInput::KeyDown {
                    key: mapped,
                    modifiers,
                })?);
                if mapped == TimelineKey::Escape {
                    self.grabbed = None;
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn advance_playback(
    ui: &Ui,
    ws: &mut DopesheetWorkspace,
    out: &mut TimelineWidgetOutput,
) -> PlanResult<()> {
    if ws.session().playback.state == PlayState::Playing {
        let elapsed =
            f64::from(ui.io().delta_time().max(0.0)) * ws.doc().timebase().ticks_per_second as f64;
        out.accept(&ws.handle_input(TimelineInput::TickDt(TickReal::try_from_f64(elapsed)?))?);
    }
    Ok(())
}

fn set_cursor(ui: &Ui, hint: CursorHint) {
    let cursor = match hint {
        CursorHint::Default | CursorHint::Crosshair => MouseCursor::Arrow,
        CursorHint::Grab | CursorHint::Grabbing => MouseCursor::Hand,
        CursorHint::ResizeEw => MouseCursor::ResizeEW,
        CursorHint::ResizeNs => MouseCursor::ResizeNS,
        CursorHint::Move => MouseCursor::ResizeAll,
    };
    ui.set_mouse_cursor(Some(cursor));
}
