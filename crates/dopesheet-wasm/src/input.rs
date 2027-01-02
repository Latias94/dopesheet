use super::{
    WasmStudio,
    abi::{checked_u8, js_error},
};
use dopesheet::interaction::{
    CursorHint, InputOutcome, Modifiers, PointerButton, TimelineCommand, TimelineInput,
    TimelineKey, WheelGranularity,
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

    /// Dispatches a pointer double-click (for example, to insert a shape-preserving key on a
    /// Bézier curve segment or drill into a bound `SubSequence` clip).
    pub fn pointer_double_click(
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
            let outcome = studio.dispatch(TimelineInput::PointerDoubleClick {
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

    /// Clears transient canvas hover state (hovered target, hover time hairline, razor preview,
    /// and cursor hint) without cancelling active panel edits, compound edits, or curve sculpts.
    /// Returns `true` if any hover state changed.
    pub fn clear_hover(&mut self) -> bool {
        self.mutate(|studio| {
            let session = studio.workspace.session_mut();
            let overlay = session.overlay_input();
            let had_hover = overlay.hovered.is_some()
                || overlay.hover_time.is_some()
                || overlay.razor_preview.is_some()
                || session.cursor_hint() != CursorHint::Default;
            if had_hover {
                session.clear_hover();
            }
            had_hover
        })
    }

    /// Cancels capture and any document-owned preview, for example after `pointercancel`.
    pub fn cancel_interaction(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let compound_cancelled = studio.workspace.cancel_compound_edit().map_err(js_error)?;
            let pane = studio.workspace.active_pane();
            let outcome = studio
                .workspace
                .host_mut()
                .dispatch_input(
                    pane,
                    TimelineInput::KeyDown {
                        key: TimelineKey::Escape,
                        modifiers: Modifiers::default(),
                    },
                )
                .map_err(js_error)?;
            Ok(outcome.needs_redraw || compound_cancelled)
        })
    }

    /// Applies wheel deltas with an explicit `WheelGranularity` (`0`/omitted = Pixel, `1` = Line, `2` = Page).
    /// Ctrl zooms time, Alt zooms graph values, and Shift pans time.
    #[allow(clippy::too_many_arguments)]
    pub fn pointer_wheel(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        shift: bool,
        ctrl: bool,
        alt: bool,
        granularity: Option<f64>,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let granularity = match granularity {
                None => WheelGranularity::Pixel,
                Some(raw) => match checked_u8(raw)? {
                    0 => WheelGranularity::Pixel,
                    1 => WheelGranularity::Line,
                    2 => WheelGranularity::Page,
                    _ => return Err(js_error("invalid wheel granularity")),
                },
            };
            let input = studio.workspace.session().wheel_input_with_granularity(
                point(x, y)?,
                point(dx, dy)?,
                modifiers(shift, ctrl, alt),
                granularity,
            );
            Ok(studio.dispatch(input)?.needs_redraw)
        })
    }

    /// Applies CSS-pixel wheel deltas using `WheelGranularity::Pixel`.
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
        self.pointer_wheel(x, y, dx, dy, shift, ctrl, alt, None)
    }

    /// Whether OS key-repeat events for `KeyboardEvent.code` should be forwarded to `key_down`.
    #[allow(clippy::unused_self)]
    pub fn key_allows_repeat(&self, code: &str) -> bool {
        map_key_code(code).is_some_and(dopesheet::studio::key_allows_repeat)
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
            let Some(key) = map_key_code(code) else {
                return Ok(false);
            };
            let modifiers = modifiers(shift, ctrl, alt);
            if key == TimelineKey::Escape {
                let outcome = studio.dispatch(TimelineInput::KeyDown { key, modifiers })?;
                return Ok(outcome.consumed || outcome.needs_redraw);
            }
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
                #[cfg(feature = "nle")]
                8 => TimelineCommand::RippleDeleteSelection,
                #[cfg(feature = "nle")]
                9 => TimelineCommand::InsertGapAtPlayhead,
                10 => TimelineCommand::PopSubSequence,
                11 => TimelineCommand::ToggleRetimeCage,
                _ => return Err(js_error("invalid command code")),
            };
            let _ = studio.workspace.cancel_compound_edit();
            let seq_outcome = studio
                .workspace
                .execute_command(command)
                .map_err(js_error)?;
            if seq_outcome.drilled_into.is_some() || seq_outcome.popped_to.is_some() {
                studio.on_sequence_switched();
            }
            Ok(seq_outcome.input.consumed
                || seq_outcome.drilled_into.is_some()
                || seq_outcome.popped_to.is_some())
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
    pub(super) fn on_sequence_switched(&mut self) {
        self.reset_transient_panels();
        self.clear_projection();
        self.metrics = super::metrics::DocumentMetrics::read(self.workspace.doc());
    }

    fn dispatch(&mut self, input: TimelineInput) -> Result<InputOutcome, JsValue> {
        if matches!(
            input,
            TimelineInput::KeyDown {
                key: TimelineKey::Escape,
                ..
            }
        ) && self.workspace.active_compound_edit()
        {
            let _ = self.workspace.cancel_compound_edit().map_err(js_error)?;
            let pane = self.workspace.active_pane();
            let mut outcome = self
                .workspace
                .host_mut()
                .dispatch_input(pane, input)
                .map_err(js_error)?;
            outcome.consumed = true;
            outcome.needs_redraw = true;
            return Ok(outcome);
        }
        if matches!(
            input,
            TimelineInput::PointerDown { .. }
                | TimelineInput::PointerDoubleClick { .. }
                | TimelineInput::KeyDown { .. }
        ) {
            let _ = self.workspace.cancel_compound_edit();
        }
        let previous = self.workspace.session().viewport;
        let active_doc = self.workspace.sequences().active_doc_id();
        let result = self
            .workspace
            .dispatch_input(input)
            .map_err(js_error)
            .and_then(|seq_outcome| {
                let switched = seq_outcome.drilled_into.is_some()
                    || seq_outcome.popped_to.is_some()
                    || self.workspace.sequences().active_doc_id() != active_doc;
                if switched {
                    self.on_sequence_switched();
                    let mut out = seq_outcome.input;
                    out.consumed = true;
                    out.needs_redraw = true;
                    return Ok(out);
                }
                let viewport = self.workspace.session().viewport;
                if viewport != previous {
                    viewport.time_max().map_err(js_error)?;
                }
                Ok(seq_outcome.input)
            });
        match result {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                if self.workspace.sequences().active_doc_id() == active_doc {
                    self.workspace.session_mut().viewport = previous;
                }
                Err(error)
            }
        }
    }
}

fn map_key_code(code: &str) -> Option<TimelineKey> {
    Some(match code {
        "Escape" => TimelineKey::Escape,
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
        "KeyI" => TimelineKey::KeyI,
        "KeyM" => TimelineKey::KeyM,
        "KeyL" => TimelineKey::KeyL,
        "KeyO" => TimelineKey::KeyO,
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
        "ArrowUp" => TimelineKey::Up,
        "ArrowDown" => TimelineKey::Down,
        "Home" => TimelineKey::Home,
        "End" => TimelineKey::End,
        "F2" => TimelineKey::F2,
        "Tab" => TimelineKey::Tab,
        _ => return None,
    })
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
