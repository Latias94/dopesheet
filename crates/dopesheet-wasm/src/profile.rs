use super::{
    WasmStudio,
    abi::{checked_u8, checked_u16, js_error},
};
use dopesheet::interaction::{AutoKeyMode, EditToolMode, PlayheadFollowMode, RetimePivotMode};
use dopesheet::studio::TimelinePalette;
use dopesheet::{EditCapabilities, KeyMap, Tick};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
impl WasmStudio {
    pub fn edit_capabilities(&self) -> u16 {
        self.workspace.edit_capabilities().bits()
    }

    pub fn retime_cage_enabled(&self) -> bool {
        self.workspace.session().retime_cage_enabled
    }

    /// Enables or disables the interactive multi-key retime cage overlay.
    /// Returns whether the flag changed; disabling cancels any active retime drag.
    pub fn set_retime_cage_enabled(&mut self, enabled: bool) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .set_retime_cage_enabled(enabled)
                .map_err(js_error)
        })
    }

    /// Enables or disables reduced motion (`0ms` viewport snap for discrete wheel/frame/page transitions).
    pub fn set_reduced_motion(&mut self, enabled: bool) {
        self.mutate(|studio| {
            studio.workspace.session_mut().profile.reduced_motion = enabled;
        });
    }

    pub fn reduced_motion(&self) -> bool {
        self.workspace.session().profile.reduced_motion
    }

    /// Playhead follow mode: `0` = Off, `1` = Page, `2` = Continuous.
    pub fn set_follow_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => PlayheadFollowMode::Off,
                1 => PlayheadFollowMode::Page,
                2 => PlayheadFollowMode::Continuous,
                _ => return Err(js_error("invalid follow mode")),
            };
            studio.workspace.session_mut().follow_mode = mode;
            Ok(())
        })
    }

    pub fn follow_mode(&self) -> u8 {
        match self.workspace.session().follow_mode {
            PlayheadFollowMode::Page => 1,
            PlayheadFollowMode::Continuous => 2,
            _ => 0,
        }
    }

    /// Active direct-manipulation tool mode:
    /// `0` = Select, `1` = Trim, `2` = Roll, `3` = Ripple, `4` = Razor, `5` = Slip, `6` = Slide.
    pub fn set_tool_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = decode_tool_mode(checked_u8(mode)?)?;
            let session = studio.workspace.session_mut();
            let leaving_razor =
                session.tool_mode == EditToolMode::Razor && mode != EditToolMode::Razor;
            session.tool_mode = mode;
            if leaving_razor {
                session.clear_razor_preview();
            }
            Ok(())
        })
    }

    pub fn tool_mode(&self) -> u8 {
        encode_tool_mode(self.workspace.session().tool_mode)
    }

    /// Sets NLE ripple preview presentation: `0` = `GhostOverlay` (populates buffers `68..=69`),
    /// `1` = `LiveReflow`.
    pub fn set_ripple_preview_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let preview = match checked_u8(mode)? {
                0 => dopesheet::nle::RipplePreviewMode::GhostOverlay,
                1 => dopesheet::nle::RipplePreviewMode::LiveReflow,
                _ => return Err(js_error("invalid ripple preview mode")),
            };
            studio.workspace.session_mut().ripple_options.preview = preview;
            Ok(())
        })
    }

    pub fn ripple_preview_mode(&self) -> u8 {
        match self.workspace.session().ripple_options.preview {
            dopesheet::nle::RipplePreviewMode::GhostOverlay => 0,
            dopesheet::nle::RipplePreviewMode::LiveReflow => 1,
        }
    }

    /// Auto-Key recording mode: `0` = Off, `1` = `ReplaceOnly`, `2` = `InsertOrReplace`.
    pub fn set_auto_key_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => AutoKeyMode::Off,
                1 => AutoKeyMode::ReplaceOnly,
                2 => AutoKeyMode::InsertOrReplace,
                _ => return Err(js_error("invalid auto key mode")),
            };
            studio.workspace.set_auto_key_mode(mode).map_err(js_error)
        })
    }

    /// Returns Auto-Key mode: `0` = Off, `1` = `ReplaceOnly`, `2` = `InsertOrReplace`.
    pub fn auto_key_mode(&self) -> u8 {
        match self.workspace.auto_key_mode().unwrap_or(AutoKeyMode::Off) {
            AutoKeyMode::ReplaceOnly => 1,
            AutoKeyMode::InsertOrReplace => 2,
            AutoKeyMode::Off | _ => 0,
        }
    }

    /// Retime cage pivot mode:
    /// `0` = `OppositeEdge`, `1` = `SelectionCenter`, `2` = `Playhead`, `3` = `Custom(tick)`.
    pub fn set_retime_pivot_mode(
        &mut self,
        mode: f64,
        custom_tick: Option<i64>,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => RetimePivotMode::OppositeEdge,
                1 => RetimePivotMode::SelectionCenter,
                2 => RetimePivotMode::Playhead,
                3 => RetimePivotMode::Custom(Tick(custom_tick.unwrap_or(0))),
                _ => return Err(js_error("invalid retime pivot mode")),
            };
            studio
                .workspace
                .set_retime_pivot_mode(mode)
                .map_err(js_error)
        })
    }

    /// Returns Retime cage pivot mode: `0` = `OppositeEdge`, `1` = `SelectionCenter`,
    /// `2` = `Playhead`, `3` = `Custom`.
    pub fn retime_pivot_mode(&self) -> u8 {
        match self
            .workspace
            .retime_pivot_mode()
            .unwrap_or(RetimePivotMode::OppositeEdge)
        {
            RetimePivotMode::SelectionCenter => 1,
            RetimePivotMode::Playhead => 2,
            RetimePivotMode::Custom(_) => 3,
            _ => 0,
        }
    }

    /// Returns the custom pivot tick when `retime_pivot_mode() == 3`, otherwise `None`.
    pub fn retime_pivot_custom_tick(&self) -> Option<i64> {
        match self.workspace.retime_pivot_mode().ok()? {
            RetimePivotMode::Custom(tick) => Some(tick.0),
            _ => None,
        }
    }

    /// Returns the canonical `dopesheet::studio::TimelinePalette` JSON tokens for a theme preset:
    /// `0` = Dark Studio, `1` = Light Studio, `2` = High Contrast.
    #[allow(clippy::unused_self)]
    pub fn palette_json(&self, preset: f64) -> Result<String, JsValue> {
        let palette = match checked_u8(preset)? {
            0 => TimelinePalette::dark_studio(),
            1 => TimelinePalette::light_studio(),
            2 => TimelinePalette::high_contrast(),
            _ => return Err(js_error("invalid palette preset")),
        };
        Ok(palette.to_json_string())
    }

    /// Switch keyboard bindings to Default (0), Blender (1), Maya (2), or DAW (3).
    pub fn set_key_map_preset(&mut self, preset: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let map = match checked_u8(preset)? {
                0 => KeyMap::default(),
                1 => KeyMap::blender(),
                2 => KeyMap::maya(),
                3 => KeyMap::daw(),
                _ => return Err(js_error("invalid key map preset")),
            };
            studio.workspace.set_key_map(map).map_err(js_error)
        })
    }

    /// Bits 0..9 enable selection, transport, keys, tangents, clips, markers,
    /// hierarchy, track properties, history and clipboard respectively.
    pub fn set_edit_capabilities(&mut self, bits: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let caps = EditCapabilities::from_bits(checked_u16(bits)?)
                .ok_or_else(|| js_error("unknown capability"))?;
            studio
                .workspace
                .set_edit_capabilities(caps)
                .map_err(js_error)?;
            Ok(())
        })
    }

    pub fn set_interaction_profile(
        &mut self,
        drag_threshold: f32,
        zoom_sensitivity: f32,
        pan_scale: f32,
        ruler_only: bool,
        shift_axis_lock: bool,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            use dopesheet::interaction::PlayheadHitMode;
            if ![drag_threshold, zoom_sensitivity, pan_scale]
                .iter()
                .all(|v| v.is_finite() && *v >= 0.)
            {
                return Err(js_error("invalid interaction profile"));
            }
            let profile = &mut studio.workspace.session_mut().profile;
            profile.drag_threshold_px = drag_threshold;
            profile.wheel_zoom_sensitivity = zoom_sensitivity;
            profile.wheel_pan_px_per_line = pan_scale;
            profile.playhead_hit_mode = if ruler_only {
                PlayheadHitMode::RulerOnly
            } else {
                PlayheadHitMode::GlobalPriority
            };
            profile.shift_axis_lock = shift_axis_lock;
            Ok(())
        })
    }

    /// Arrow modes are frame (0), fixed positive tick count (1), beat (2) and next key (3).
    pub fn set_arrow_step(&mut self, mode: f64, ticks: i64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            use dopesheet::interaction::ArrowStepMode;
            studio.workspace.session_mut().profile.arrow_step_mode = match checked_u8(mode)? {
                0 => ArrowStepMode::Frame,
                1 if ticks > 0 => ArrowStepMode::Tick(Tick(ticks)),
                2 => ArrowStepMode::Beat,
                3 => ArrowStepMode::NextKey,
                _ => return Err(js_error("invalid arrow step")),
            };
            Ok(())
        })
    }

    /// Tie breaks are earlier (0), later (1) and drag direction (2).
    pub fn set_snap_policy(
        &mut self,
        time: bool,
        value: bool,
        priority_first: bool,
        tie_break: f64,
        acquire_px: f32,
        release_px: f32,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            use dopesheet::interaction::{HysteresisPolicy, SnapRanking, SnapTieBreak};
            if !acquire_px.is_finite()
                || !release_px.is_finite()
                || acquire_px < 0.
                || release_px < acquire_px
            {
                return Err(js_error("invalid snap radii"));
            }
            let session = studio.workspace.session_mut();
            let policy = &mut session.profile.snap_policy;
            policy.tie_break = match checked_u8(tie_break)? {
                0 => SnapTieBreak::Earlier,
                1 => SnapTieBreak::Later,
                2 => SnapTieBreak::DragDirection,
                _ => return Err(js_error("invalid snap tie break")),
            };
            policy.ranking = if priority_first {
                SnapRanking::PriorityThenDistance
            } else {
                SnapRanking::DistanceThenPriority
            };
            policy.hysteresis = HysteresisPolicy {
                acquire_px,
                release_px,
            };
            session.snap_config.enabled_time = time;
            session.snap_config.enabled_value = value;
            Ok(())
        })
    }
}

pub(super) fn decode_tool_mode(code: u8) -> Result<EditToolMode, JsValue> {
    match code {
        0 => Ok(EditToolMode::Select),
        1 => Ok(EditToolMode::Trim),
        2 => Ok(EditToolMode::Roll),
        3 => Ok(EditToolMode::Ripple),
        4 => Ok(EditToolMode::Razor),
        5 => Ok(EditToolMode::Slip),
        6 => Ok(EditToolMode::Slide),
        _ => Err(js_error("invalid tool mode")),
    }
}

pub(super) fn encode_tool_mode(mode: EditToolMode) -> u8 {
    match mode {
        EditToolMode::Trim => 1,
        EditToolMode::Roll => 2,
        EditToolMode::Ripple => 3,
        EditToolMode::Razor => 4,
        EditToolMode::Slip => 5,
        EditToolMode::Slide => 6,
        _ => 0,
    }
}
