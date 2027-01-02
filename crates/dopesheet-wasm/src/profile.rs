use super::{
    WasmStudio,
    abi::{checked_u8, checked_u16, js_error},
};
use dopesheet::interaction::{EditToolMode, PlayheadFollowMode, RetimePivotMode};
use dopesheet::studio::{Rgba8, TimelinePalette};
use dopesheet::{EditCapabilities, KeyMap, Tick};
use std::fmt::Write as _;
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

    /// Active direct-manipulation tool mode: `0` = Select, `1` = Trim, `2` = Roll, `3` = Ripple, `4` = Razor.
    pub fn set_tool_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => EditToolMode::Select,
                1 => EditToolMode::Trim,
                2 => EditToolMode::Roll,
                3 => EditToolMode::Ripple,
                4 => EditToolMode::Razor,
                _ => return Err(js_error("invalid tool mode")),
            };
            studio.workspace.session_mut().tool_mode = mode;
            Ok(())
        })
    }

    pub fn tool_mode(&self) -> u8 {
        match self.workspace.session().tool_mode {
            EditToolMode::Trim => 1,
            EditToolMode::Roll => 2,
            EditToolMode::Ripple => 3,
            EditToolMode::Razor => 4,
            _ => 0,
        }
    }

    /// Retime cage pivot mode: `0` = `OppositeEdge`, `1` = `SelectionCenter`, `2` = `Playhead`.
    pub fn set_retime_pivot_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => RetimePivotMode::OppositeEdge,
                1 => RetimePivotMode::SelectionCenter,
                2 => RetimePivotMode::Playhead,
                _ => return Err(js_error("invalid retime pivot mode")),
            };
            studio.workspace.session_mut().retime_pivot_mode = mode;
            Ok(())
        })
    }

    pub fn retime_pivot_mode(&self) -> u8 {
        match self.workspace.session().retime_pivot_mode {
            RetimePivotMode::SelectionCenter => 1,
            RetimePivotMode::Playhead => 2,
            _ => 0,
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
        Ok(serialize_palette(&palette))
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

fn push_css_color(out: &mut String, color: Rgba8) {
    if color.a == 255 {
        let _ = write!(out, "\"#{:02x}{:02x}{:02x}\"", color.r, color.g, color.b);
    } else {
        let alpha = f32::from(color.a) / 255.0;
        let _ = write!(
            out,
            "\"rgba({},{},{},{:.3})\"",
            color.r, color.g, color.b, alpha
        );
    }
}

fn serialize_palette(p: &TimelinePalette) -> String {
    let mut out = String::with_capacity(1400);
    out.push('{');
    let fields: [(&str, Rgba8); 41] = [
        ("canvas", p.canvas),
        ("header", p.header),
        ("row", p.row),
        ("alternate_row", p.alternate_row),
        ("group_row", p.group_row),
        ("selected_row", p.selected_row),
        ("hover_row", p.hover_row),
        ("border", p.border),
        ("grid", p.grid),
        ("grid_minor", p.grid_minor),
        ("text", p.text),
        ("muted_text", p.muted_text),
        ("playhead", p.playhead),
        ("selection", p.selection),
        ("selection_fill", p.selection_fill),
        ("hover_accent", p.hover_accent),
        ("snap", p.snap),
        ("value_snap", p.value_snap),
        ("retime", p.retime),
        ("marquee_fill", p.marquee_fill),
        ("marquee_stroke", p.marquee_stroke),
        ("constraint_wall", p.constraint_wall),
        ("loop_active", p.loop_active),
        ("loop_inactive", p.loop_inactive),
        ("work_range", p.work_range),
        ("hold_span", p.hold_span),
        ("ghost_key", p.ghost_key),
        ("mute_active", p.mute_active),
        ("solo_active", p.solo_active),
        ("lock_active", p.lock_active),
        ("modifier", p.modifier),
        ("clip", p.clip),
        ("clip_fade", p.clip_fade),
        ("crossfade", p.crossfade),
        ("marker", p.marker),
        ("tangent_auto_clamped", p.tangent_auto_clamped),
        ("tangent_auto", p.tangent_auto),
        ("tangent_vector", p.tangent_vector),
        ("tangent_aligned", p.tangent_aligned),
        ("tangent_free", p.tangent_free),
        ("axis_x", p.axis_x),
    ];
    for (name, color) in fields {
        let _ = write!(out, "\"{name}\":");
        push_css_color(&mut out, color);
        out.push(',');
    }
    for (name, color) in [
        ("axis_y", p.axis_y),
        ("axis_z", p.axis_z),
        ("axis_w", p.axis_w),
    ] {
        let _ = write!(out, "\"{name}\":");
        push_css_color(&mut out, color);
        out.push(',');
    }
    out.push_str("\"axis_colors\":[");
    for (i, color) in [p.axis_x, p.axis_y, p.axis_z, p.axis_w].iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_css_color(&mut out, *color);
    }
    out.push_str("],\"tangent_colors\":[");
    for (i, color) in [
        p.tangent_auto_clamped,
        p.tangent_auto,
        p.tangent_vector,
        p.tangent_aligned,
        p.tangent_free,
    ]
    .iter()
    .enumerate()
    {
        if i > 0 {
            out.push(',');
        }
        push_css_color(&mut out, *color);
    }
    out.push_str("],\"curve_colors\":[");
    for (i, color) in p.curve_colors.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_css_color(&mut out, *color);
    }
    out.push_str("]}");
    out
}
