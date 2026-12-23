use dear_imgui_rs::{Key, MouseButton, MouseCursor, Ui};
use dopesheet::DopesheetWorkspace;
use dopesheet::interaction::{
    CursorHint, Modifiers, PlayState, PointerButton, TimelineInput, TimelineKey,
};
use dopesheet::nle::PlanResult;
use dopesheet::time::TickReal;

use crate::TimelineWidgetOutput;
use dopesheet::TimelineEditor;

const BUTTONS: [(MouseButton, PointerButton); 2] = [
    (MouseButton::Left, PointerButton::Primary),
    (MouseButton::Middle, PointerButton::Middle),
];

#[derive(Debug, Default)]
pub(crate) struct CanvasInput {
    grabbed: Option<(MouseButton, PointerButton)>,
    hovered: bool,
    last_pointer_px: Option<(f32, f32)>,
    last_modifiers: Modifiers,
    last_cursor: Option<CursorHint>,
    keyboard: bool,
}

impl CanvasInput {
    pub(crate) fn has_capture(&self) -> bool {
        self.grabbed.is_some()
    }

    pub(crate) fn cancel(
        &mut self,
        ws: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        self.grabbed = None;
        self.hovered = false;
        self.last_pointer_px = None;
        self.last_cursor = None;
        self.keyboard = false;
        let cancelled = ws.cancel_gesture()?;
        out.needs_redraw |= cancelled.gesture.is_some();
        out.changes.selection_changed |= cancelled.selection_changed;
        out.captured_button = None;
        Ok(())
    }

    pub(crate) fn update(
        &mut self,
        ui: &Ui,
        ws: &mut TimelineEditor<'_>,
        origin: [f32; 2],
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        self.grabbed = self
            .grabbed
            .filter(|(_, button)| Some(*button) == ws.captured_button());
        let mouse_valid = ui.is_mouse_pos_valid();
        if !ui.is_window_focused() || (!mouse_valid && self.grabbed.is_some()) {
            if self.keyboard || self.hovered || self.grabbed.is_some() {
                if !ui.is_window_focused() {
                    out.accept(&ws.dispatch_input(TimelineInput::WindowBlur)?);
                }
                self.cancel(ws, out)?;
            }
            return Ok(());
        }
        let hovered = mouse_valid && out.canvas_hovered;
        let io = ui.io();
        let modifiers = Modifiers {
            shift: io.key_shift(),
            ctrl: io.key_ctrl(),
            alt: io.key_alt(),
            command: io.key_super(),
        };
        let [x, y] = ui.mouse_pos();
        let pointer_px = (x - origin[0], y - origin[1]);
        let mut pressed_here = false;
        for (mouse, button) in BUTTONS {
            if !ui.is_mouse_clicked(mouse) {
                continue;
            }
            self.keyboard = hovered;
            if hovered && self.grabbed.is_none() {
                let outcome = ws.dispatch_input(TimelineInput::PointerDown {
                    button,
                    pointer_px,
                    modifiers,
                })?;
                // The down event already delivered this frame's sampled position.
                pressed_here = true;
                self.last_pointer_px = None;
                set_cursor(ui, outcome.cursor);
                self.grabbed = outcome.captured_button.map(|captured| (mouse, captured));
                out.accept(&outcome);
            }
        }
        if !pressed_here && (hovered || self.grabbed.is_some() || self.hovered) {
            let pointer_px = if hovered || self.grabbed.is_some() {
                pointer_px
            } else {
                (-1.0, -1.0)
            };
            if self.last_pointer_px != Some(pointer_px)
                || self.last_modifiers != modifiers
                || self.grabbed.is_some()
            {
                let outcome = ws.dispatch_input(TimelineInput::PointerMove {
                    pointer_px,
                    modifiers,
                })?;
                self.last_pointer_px = Some(pointer_px);
                self.last_modifiers = modifiers;
                self.last_cursor = Some(outcome.cursor);
                out.accept(&outcome);
            }
            if (hovered || self.grabbed.is_some())
                && let Some(cursor) = self.last_cursor
            {
                set_cursor(ui, cursor);
            }
        }
        self.hovered = hovered;
        if let Some((_, button)) = self
            .grabbed
            .filter(|(mouse, _)| ui.is_mouse_released(*mouse))
        {
            self.grabbed = None;
            // Re-evaluate hover after releasing a drag, even at the same position.
            self.last_pointer_px = None;
            self.hovered = true;
            out.accept(&ws.dispatch_input(TimelineInput::PointerUp {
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
        if hovered && self.grabbed.is_none() && wheel != (0.0, 0.0) {
            let input =
                ws.session()
                    .wheel_input(pointer_px, (-wheel.0 * 40., -wheel.1 * 40.), modifiers);
            out.accept(&ws.dispatch_input(input)?);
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
        ws: &mut TimelineEditor<'_>,
        modifiers: Modifiers,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        for (key, mapped) in [
            (Key::Space, TimelineKey::Space),
            (Key::Escape, TimelineKey::Escape),
            (Key::Delete, TimelineKey::Delete),
            (Key::Backspace, TimelineKey::Backspace),
            (Key::A, TimelineKey::KeyA),
            (Key::C, TimelineKey::KeyC),
            (Key::V, TimelineKey::KeyV),
            (Key::D, TimelineKey::KeyD),
            (Key::R, TimelineKey::KeyR),
            (Key::K, TimelineKey::KeyK),
            (Key::S, TimelineKey::KeyS),
            (Key::LeftBracket, TimelineKey::BracketLeft),
            (Key::RightBracket, TimelineKey::BracketRight),
            (Key::Comma, TimelineKey::Comma),
            (Key::Period, TimelineKey::Period),
            (Key::Equal, TimelineKey::Plus),
            (Key::KeypadAdd, TimelineKey::Plus),
            (Key::Minus, TimelineKey::Minus),
            (Key::KeypadSubtract, TimelineKey::Minus),
            (Key::Key0, TimelineKey::Zero),
            (Key::Keypad0, TimelineKey::Zero),
            (Key::Home, TimelineKey::Home),
            (Key::End, TimelineKey::End),
            (Key::F, TimelineKey::KeyF),
            (Key::Z, TimelineKey::KeyZ),
            (Key::Y, TimelineKey::KeyY),
            (Key::LeftArrow, TimelineKey::Left),
            (Key::RightArrow, TimelineKey::Right),
        ] {
            let repeat = matches!(
                mapped,
                TimelineKey::Left | TimelineKey::Right | TimelineKey::Plus | TimelineKey::Minus
            );
            if ui.is_key_pressed_with_repeat(key, repeat) {
                out.accept(&ws.dispatch_input(TimelineInput::KeyDown {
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
        out.accept(&ws.dispatch_input(TimelineInput::TickDt(TickReal::try_from_f64(elapsed)?))?);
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
