use super::{
    WasmStudio,
    abi::{checked_u8, checked_u16, js_error},
};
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
