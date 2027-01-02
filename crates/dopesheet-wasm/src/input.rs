use super::{
    WasmStudio,
    abi::{checked_u8, js_error},
};
use dopesheet::interaction::{
    CursorHint, InputOutcome, Modifiers, PointerButton, TimelineCommand, TimelineInput, TimelineKey,
};
use dopesheet::{CaptureEffect, CoreError};
use wasm_bindgen::prelude::*;
#[wasm_bindgen]
impl WasmStudio {
    /// Button numbers follow `PointerEvent.button`. Middle pans and Alt-primary retains its edit modifiers.
    pub fn pointer_down(
        &mut self,
        x: f32,
        y: f32,
        button: f64,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let pointer_px = point(x, y)?;
            let mapped = pointer_button(checked_u8(button)?)?;
            if studio.active_button.is_some() {
                return Ok(false);
            }
            let outcome = studio.dispatch(TimelineInput::PointerDown {
                button: mapped,
                pointer_px,
                modifiers: modifiers(shift, ctrl, alt),
            })?;
            Ok(outcome.consumed)
        })
    }

    pub fn pointer_move(
        &mut self,
        x: f32,
        y: f32,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            Ok(studio
                .dispatch(TimelineInput::PointerMove {
                    pointer_px: point(x, y)?,
                    modifiers: modifiers(shift, ctrl, alt),
                })?
                .needs_redraw)
        })
    }

    pub fn pointer_up(
        &mut self,
        x: f32,
        y: f32,
        button: f64,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let mapped = pointer_button(checked_u8(button)?)?;
            if studio.active_button != Some(mapped) {
                return Ok(false);
            }
            // The session ends capture at the last valid point if pointer-up has no position.
            Ok(studio
                .dispatch(TimelineInput::PointerUp {
                    button: mapped,
                    pointer_px: (x, y),
                    modifiers: modifiers(shift, ctrl, alt),
                })?
                .needs_redraw)
        })
    }

    /// Cancels capture and any document-owned preview, for example after `pointercancel`.
    pub fn cancel_interaction(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            Ok(studio
                .dispatch(TimelineInput::KeyDown {
                    key: TimelineKey::Escape,
                    modifiers: Modifiers::default(),
                })?
                .needs_redraw)
        })
    }

    /// Applies CSS-pixel wheel deltas. Ctrl zooms time, Alt zooms graph values and Shift pans time.
    #[allow(clippy::too_many_arguments)]
    pub fn wheel(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let input = studio.workspace.session().wheel_input(
                point(x, y)?,
                point(dx, dy)?,
                modifiers(shift, ctrl, alt),
            );
            Ok(studio.dispatch(input)?.needs_redraw)
        })
    }

    /// Handles a `KeyboardEvent.code`. Hosts may map Command to `ctrl`.
    pub fn key_down(
        &mut self,
        code: &str,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let key = match code {
                "Escape" => return studio.cancel_interaction(),
                "KeyZ" => TimelineKey::KeyZ,
                "KeyY" => TimelineKey::KeyY,
                "KeyF" => TimelineKey::KeyF,
                "KeyA" => TimelineKey::KeyA,
                "KeyC" => TimelineKey::KeyC,
                "KeyV" => TimelineKey::KeyV,
                "KeyD" => TimelineKey::KeyD,
                "KeyR" => TimelineKey::KeyR,
                "KeyK" => TimelineKey::KeyK,
                "KeyS" => TimelineKey::KeyS,
                "BracketLeft" => TimelineKey::BracketLeft,
                "BracketRight" => TimelineKey::BracketRight,
                "Comma" => TimelineKey::Comma,
                "Period" => TimelineKey::Period,
                "Equal" | "NumpadAdd" | "+" => TimelineKey::Plus,
                "Minus" | "NumpadSubtract" | "-" => TimelineKey::Minus,
                "Digit0" => TimelineKey::Zero,
                "Backspace" => TimelineKey::Backspace,
                "Delete" => TimelineKey::Delete,
                "Space" => TimelineKey::Space,
                "ArrowLeft" => TimelineKey::Left,
                "ArrowRight" => TimelineKey::Right,
                "Home" => TimelineKey::Home,
                "End" => TimelineKey::End,
                _ => return Ok(false),
            };
            let modifiers = modifiers(shift, ctrl, alt);
            // Studio's Fit All also restores the graph value bounds. Respect
            // presets that bind F to a different command (e.g. Maya).
            if key == TimelineKey::KeyF
                && studio.workspace.session().key_map.resolve(key, modifiers)
                    == Some(TimelineCommand::FrameAll)
            {
                studio.fit_all()?;
                return Ok(true);
            }
            Ok(studio
                .dispatch(TimelineInput::KeyDown { key, modifiers })?
                .consumed)
        })
    }

    /// Execute a command independently of the current keyboard bindings.
    pub fn execute_command(&mut self, command_code: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let command = match checked_u8(command_code)? {
                0 => TimelineCommand::SelectAll,
                1 => TimelineCommand::ClearSelection,
                2 => TimelineCommand::CopySelection,
                3 => TimelineCommand::PasteAtPlayhead,
                4 => TimelineCommand::DuplicateSelection,
                #[cfg(feature = "nle")]
                5 => TimelineCommand::SplitAtPlayhead,
                6 => TimelineCommand::JumpPrevMarker,
                7 => TimelineCommand::JumpNextMarker,
                _ => return Err(js_error("invalid command code")),
            };
            let outcome = studio
                .workspace
                .execute_command(command)
                .map_err(js_error)?;
            Ok(outcome.consumed)
        })
    }

    pub fn cursor(&self) -> String {
        match self.workspace.session().cursor_hint() {
            CursorHint::Default => "default",
            CursorHint::Grab => "grab",
            CursorHint::Grabbing => "grabbing",
            CursorHint::ResizeEw => "ew-resize",
            CursorHint::ResizeNs => "ns-resize",
            CursorHint::ResizeNwse => "nwse-resize",
            CursorHint::ResizeNesw => "nesw-resize",
            CursorHint::Crosshair => "crosshair",
            CursorHint::Move => "move",
            CursorHint::AllScroll => "all-scroll",
            CursorHint::NotAllowed => "not-allowed",
        }
        .into()
    }
}

#[wasm_bindgen]
impl WasmStudio {
    /// Last mutation's net capture effect: unchanged (0), acquire (1), release (2).
    pub fn capture_effect_code(&self) -> u8 {
        match self.last_capture {
            CaptureEffect::Acquire(_) => 1,
            CaptureEffect::Release(_) => 2,
            _ => 0,
        }
    }

    /// DOM button number, or -1 when no button is captured.
    pub fn captured_button_code(&self) -> i32 {
        match self.active_button {
            None => -1,
            Some(PointerButton::Primary) => 0,
            Some(PointerButton::Middle) => 1,
            Some(PointerButton::Secondary) => 2,
        }
    }
}
impl WasmStudio {
    fn dispatch(&mut self, input: TimelineInput) -> Result<InputOutcome, JsValue> {
        let previous = self.workspace.session().viewport;
        let result = self
            .workspace
            .dispatch_input(input)
            .map_err(js_error)
            .and_then(|outcome| {
                let viewport = self.workspace.session().viewport;
                if viewport != previous {
                    viewport.time_max().map_err(js_error)?;
                }
                Ok(outcome)
            });
        match result {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                self.workspace.session_mut().viewport = previous;
                Err(error)
            }
        }
    }
}
fn point(x: f32, y: f32) -> Result<(f32, f32), JsValue> {
    if x.is_finite() && y.is_finite() {
        Ok((x, y))
    } else {
        Err(js_error(CoreError::NonFiniteOrOutOfDomain(
            "pointer coordinates or wheel delta",
        )))
    }
}

pub(super) fn pointer_button(button: u8) -> Result<PointerButton, JsValue> {
    match button {
        0 => Ok(PointerButton::Primary),
        1 => Ok(PointerButton::Middle),
        2 => Ok(PointerButton::Secondary),
        _ => Err(js_error(CoreError::NonFiniteOrOutOfDomain(
            "pointer button",
        ))),
    }
}

fn modifiers(shift: bool, ctrl: bool, alt: bool) -> Modifiers {
    Modifiers {
        shift,
        ctrl,
        alt,
        command: false,
    }
}
