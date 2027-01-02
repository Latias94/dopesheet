use dear_imgui_rs::{Id, Key, MouseButton, MouseCursor, PopupQueryFlags, Ui};
use dopesheet::interaction::{
    CursorHint, Modifiers, PointerButton, TimelineInput, TimelineKey, WheelGranularity,
};
use dopesheet::nle::PlanResult;
use dopesheet::studio::{
    FocusArbitration, FocusOwner, FocusState, StudioFocusRing, StudioRegion, key_allows_repeat,
};
use dopesheet::time::TickReal;
use dopesheet::view::{ViewRevisions, Viewport2D};
use dopesheet::{DocumentStamp, DopesheetWorkspace, LeaseId, TimelineEditor};

use crate::TimelineWidgetOutput;

const BUTTONS: [(MouseButton, PointerButton); 2] = [
    (MouseButton::Left, PointerButton::Primary),
    (MouseButton::Middle, PointerButton::Middle),
];

fn mouse_binding(button: PointerButton) -> (MouseButton, PointerButton) {
    let mouse = match button {
        PointerButton::Primary => MouseButton::Left,
        PointerButton::Middle => MouseButton::Middle,
        PointerButton::Secondary => MouseButton::Right,
    };
    (mouse, button)
}

#[derive(Debug, Default)]
pub(crate) struct CanvasInput {
    grabbed: Option<(MouseButton, PointerButton)>,
    hovered: bool,
    hover_sample: Option<HoverSample>,
    last_cursor: Option<CursorHint>,
    keyboard: Option<Id>,
    last_focus_owner: Option<FocusOwner>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HoverSample {
    position: (f32, f32),
    modifiers: Modifiers,
    document: DocumentStamp,
    preview: Option<(LeaseId, u64)>,
    view: ViewRevisions,
    viewport: Viewport2D,
    header_rows: u64,
}

impl HoverSample {
    fn new(ws: &TimelineEditor<'_>, position: (f32, f32), modifiers: Modifiers) -> Self {
        Self {
            position,
            modifiers,
            document: ws.doc().stamp(),
            preview: ws.doc().active_preview_stamp(),
            view: ws.session().revisions(),
            viewport: ws.session().viewport,
            header_rows: ws.header_rows_revision(),
        }
    }
}

// Storage belongs to the window, independent of the current widget's ID stack.
fn keyboard_owner_key() -> Id {
    Id::from(0x7d05_a321_u32)
}

impl CanvasInput {
    pub(crate) fn has_capture(&self) -> bool {
        self.grabbed.is_some()
    }

    pub(crate) fn focus_owner(&self) -> FocusOwner {
        self.last_focus_owner.unwrap_or(FocusOwner::None)
    }

    pub(crate) fn clear_transient(&mut self) {
        self.grabbed = None;
        self.hovered = false;
        self.hover_sample = None;
        self.last_cursor = None;
        self.keyboard = None;
        self.last_focus_owner = None;
    }

    pub(crate) fn cancel(
        &mut self,
        ws: &mut TimelineEditor<'_>,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        self.grabbed = None;
        self.hovered = false;
        self.hover_sample = None;
        self.last_cursor = None;
        self.keyboard = None;
        out.captured_button = None;
        if ws.pending_transaction().is_some_and(|tx| {
            tx.preview_stamp().is_some() && tx.origin() == Some(ws.session().id())
        }) {
            return Ok(());
        }
        let cancelled = ws.cancel_gesture()?;
        out.needs_redraw |= cancelled.gesture.is_some();
        out.changes.selection_changed |= cancelled.selection_changed;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        ui: &Ui,
        ws: &mut TimelineEditor<'_>,
        origin: [f32; 2],
        inline_rename_active: bool,
        focus_ring: &mut StudioFocusRing,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        let canvas_id = ui.get_id("##dopesheet-canvas");
        if ws.pending_transaction().is_some() {
            self.hover_sample = None;
            if !ui.is_window_focused() {
                self.clear_keyboard(ui, canvas_id);
            } else if ws
                .pending_transaction()
                .is_some_and(|tx| tx.origin() == Some(ws.session().id()))
                && ui.is_key_pressed_with_repeat(Key::Escape, false)
            {
                let io = ui.io();
                let modifiers = Modifiers {
                    shift: io.key_shift(),
                    ctrl: io.key_ctrl(),
                    alt: io.key_alt(),
                    command: io.key_super(),
                };
                out.accept(&ws.dispatch_input(TimelineInput::KeyDown {
                    key: TimelineKey::Escape,
                    modifiers,
                })?);
                self.grabbed = ws.captured_button().map(mouse_binding);
            }
            return Ok(());
        }
        let owner_key = keyboard_owner_key();
        self.grabbed = ws.captured_button().map(mouse_binding);
        let mouse_valid = ui.is_mouse_pos_valid();
        if !ui.is_window_focused() || (!mouse_valid && self.grabbed.is_some()) {
            self.clear_keyboard(ui, canvas_id);
            if self.hovered || self.grabbed.is_some() {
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
        let click = [MouseButton::Left, MouseButton::Middle, MouseButton::Right]
            .into_iter()
            .any(|button| ui.is_mouse_clicked(button));
        if self.grabbed.is_some() || (click && hovered) {
            self.keyboard = Some(canvas_id);
            focus_ring.set(StudioRegion::TimelineCanvas);
            ui.with_current_state_storage(|mut storage| {
                storage.set_int(owner_key, canvas_id.raw() as i32);
            });
        } else if click || self.keyboard != Some(canvas_id) {
            self.clear_keyboard(ui, canvas_id);
        }
        let mut pressed_here = false;
        for (mouse, button) in BUTTONS {
            if !ui.is_mouse_clicked(mouse) {
                continue;
            }
            if hovered && self.grabbed.is_none() {
                if mouse == MouseButton::Left && ui.is_mouse_double_clicked(mouse) {
                    let dbl = ws.dispatch_input(TimelineInput::PointerDoubleClick {
                        button,
                        pointer_px,
                        modifiers,
                    })?;
                    self.hover_sample = None;
                    self.last_cursor = Some(dbl.cursor);
                    if let Some((_, clip_id, _)) = dbl.activated_clip {
                        out.drill_into_clip = Some(clip_id);
                    }
                    out.accept(&dbl);
                    if dbl.consumed || ws.pending_transaction().is_some() {
                        pressed_here = true;
                        if ws.pending_transaction().is_some() {
                            return Ok(());
                        }
                        continue;
                    }
                }
                let outcome = ws.dispatch_input(TimelineInput::PointerDown {
                    button,
                    pointer_px,
                    modifiers,
                })?;
                // The down event already delivered this frame's sampled position.
                pressed_here = true;
                self.hover_sample = None;
                self.last_cursor = Some(outcome.cursor);
                self.grabbed = outcome.captured_button.map(mouse_binding);
                out.accept(&outcome);
                if ws.pending_transaction().is_some() {
                    return Ok(());
                }
            }
        }
        if let Some((_, button)) = self
            .grabbed
            .filter(|(mouse, _)| ui.is_mouse_released(*mouse))
        {
            self.grabbed = None;
            // Re-evaluate hover after releasing a drag, even at the same position.
            self.hover_sample = None;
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
        if ws.pending_transaction().is_some() {
            return Ok(());
        }
        let mut owner = self.keyboard == Some(canvas_id)
            && ui.with_current_state_storage(|storage| {
                storage.get_int(owner_key, 0) as u32 == canvas_id.raw()
            });
        let mut focus_state = FocusState {
            active_gesture: self.has_capture(),
            active_text_input: io.want_text_input()
                || (!self.has_capture() && ui.is_any_item_active()),
            open_popup: ui.is_popup_open_with_flags("", PopupQueryFlags::ANY_POPUP),
            canvas_hovered: hovered,
            canvas_focused: owner,
        };

        // Route plain Tab / Shift+Tab across StudioFocusRing when no gesture/rename/text/popup
        // owns focus, ignoring Ctrl+Tab / Alt+Tab / Super+Tab OS & ImGui window switchers.
        let mut tab_consumed = false;
        let plain_tab = !modifiers.ctrl && !modifiers.alt && !modifiers.command;
        if plain_tab
            && ui.is_key_pressed_with_repeat(Key::Tab, false)
            && let Some(next_region) = FocusArbitration::handle_tab(
                focus_ring,
                focus_state,
                inline_rename_active,
                modifiers.shift,
            )
        {
            tab_consumed = true;
            if next_region == StudioRegion::TimelineCanvas {
                self.keyboard = Some(canvas_id);
                ui.with_current_state_storage(|mut storage| {
                    storage.set_int(owner_key, canvas_id.raw() as i32);
                });
                owner = true;
            } else {
                self.clear_keyboard(ui, canvas_id);
                owner = false;
            }
            focus_state.canvas_focused = owner;
            out.needs_redraw = true;
        }

        let focus = FocusArbitration::decide_with_inline_rename(focus_state, inline_rename_active);
        self.last_focus_owner = Some(focus.owner);

        let wheel = (io.mouse_wheel_h(), io.mouse_wheel());
        if focus.allow_wheel_zoom && self.grabbed.is_none() && wheel != (0.0, 0.0) {
            let input = ws.session().wheel_input_with_granularity(
                pointer_px,
                (-wheel.0 * 40.0, -wheel.1 * 40.0),
                modifiers,
                WheelGranularity::Line,
            );
            out.accept(&ws.dispatch_input(input)?);
            if ws.pending_transaction().is_some() {
                return Ok(());
            }
        }
        // In a shared ImGui window with multiple timelines, require explicit canvas ownership
        // alongside FocusArbitration so destructive keys never leak to an unfocused hovered canvas.
        if owner && focus.allow_shortcuts {
            self.shortcuts(ui, ws, modifiers, tab_consumed, out)?;
            if ws.pending_transaction().is_some() {
                return Ok(());
            }
        }
        if !pressed_here && (hovered || self.grabbed.is_some() || self.hovered) {
            let position = if hovered || self.grabbed.is_some() {
                pointer_px
            } else {
                (-1.0, -1.0)
            };
            let sample = HoverSample::new(ws, position, modifiers);
            if self.hover_sample != Some(sample) || self.grabbed.is_some() {
                let outcome = ws.dispatch_input(TimelineInput::PointerMove {
                    pointer_px: position,
                    modifiers,
                })?;
                self.hover_sample = Some(HoverSample::new(ws, position, modifiers));
                self.last_cursor = Some(outcome.cursor);
                out.accept(&outcome);
            }
        }
        if (hovered || self.grabbed.is_some())
            && let Some(cursor) = self.last_cursor
        {
            set_cursor(ui, cursor);
        }
        self.hovered = hovered;
        Ok(())
    }

    fn clear_keyboard(&mut self, ui: &Ui, canvas_id: Id) {
        ui.with_current_state_storage(|mut storage| {
            let key = keyboard_owner_key();
            if storage.get_int(key, 0) as u32 == canvas_id.raw() {
                storage.set_int(key, 0);
            }
        });
        self.keyboard = None;
    }

    fn shortcuts(
        &mut self,
        ui: &Ui,
        ws: &mut TimelineEditor<'_>,
        modifiers: Modifiers,
        tab_consumed: bool,
        out: &mut TimelineWidgetOutput,
    ) -> PlanResult<()> {
        for (key, mapped) in [
            (Key::Space, TimelineKey::Space),
            (Key::Escape, TimelineKey::Escape),
            (Key::Delete, TimelineKey::Delete),
            (Key::Backspace, TimelineKey::Backspace),
            (Key::F2, TimelineKey::F2),
            (Key::Tab, TimelineKey::Tab),
            (Key::A, TimelineKey::KeyA),
            (Key::C, TimelineKey::KeyC),
            (Key::V, TimelineKey::KeyV),
            (Key::D, TimelineKey::KeyD),
            (Key::R, TimelineKey::KeyR),
            (Key::K, TimelineKey::KeyK),
            (Key::S, TimelineKey::KeyS),
            (Key::I, TimelineKey::KeyI),
            (Key::M, TimelineKey::KeyM),
            (Key::L, TimelineKey::KeyL),
            (Key::O, TimelineKey::KeyO),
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
            (Key::UpArrow, TimelineKey::Up),
            (Key::DownArrow, TimelineKey::Down),
        ] {
            if key == Key::Tab
                && (tab_consumed || modifiers.ctrl || modifiers.alt || modifiers.command)
            {
                continue;
            }
            let repeat = key_allows_repeat(mapped);
            if ui.is_key_pressed_with_repeat(key, repeat) {
                out.accept(&ws.dispatch_input(TimelineInput::KeyDown {
                    key: mapped,
                    modifiers,
                })?);
                if mapped == TimelineKey::Escape || ws.pending_transaction().is_some() {
                    self.grabbed = ws.captured_button().map(mouse_binding);
                    break;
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
    let dt = f64::from(ui.io().delta_time().max(0.0));
    if ws.playback().is_playing() && ws.playback().speed() != 0.0 {
        let elapsed = dt * ws.doc().timebase().ticks_per_second as f64;
        out.accept(&ws.handle_input(TimelineInput::TickDt(TickReal::try_from_f64(elapsed)?))?);
    }
    if ws.session().view_repaint_hint().needs_tick() || ws.playback().is_playing() {
        let view_out = ws.advance_view(dt)?;
        out.accept(&view_out);
    }
    Ok(())
}

pub(crate) fn advance_view_only(
    ui: &Ui,
    ws: &mut DopesheetWorkspace,
    out: &mut TimelineWidgetOutput,
) -> PlanResult<()> {
    if ws.session().view_repaint_hint().needs_tick() {
        let dt = f64::from(ui.io().delta_time().max(0.0));
        let view_out = ws.advance_view(dt)?;
        out.accept(&view_out);
    }
    Ok(())
}

pub(crate) fn cursor_for_hint(hint: CursorHint) -> MouseCursor {
    match hint {
        CursorHint::Default | CursorHint::Crosshair => MouseCursor::Arrow,
        CursorHint::Grab | CursorHint::Grabbing => MouseCursor::Hand,
        CursorHint::ResizeEw => MouseCursor::ResizeEW,
        CursorHint::ResizeNs => MouseCursor::ResizeNS,
        CursorHint::ResizeNwse => MouseCursor::ResizeNWSE,
        CursorHint::ResizeNesw => MouseCursor::ResizeNESW,
        CursorHint::Move | CursorHint::AllScroll => MouseCursor::ResizeAll,
        CursorHint::NotAllowed => MouseCursor::NotAllowed,
    }
}

fn set_cursor(ui: &Ui, hint: CursorHint) {
    ui.set_mouse_cursor(Some(cursor_for_hint(hint)));
}
