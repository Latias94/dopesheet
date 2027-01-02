//! Toolkit-agnostic studio color palette (SSOT for `egui`, `imgui`, and `web-playground`).

use alloc::string::String;
use core::fmt::Write as _;

use crate::curve::TangentMode;
use crate::model::{ChannelRole, KeyframeType};
use crate::view::{VisibleTrackKind, VisibleTrackRow};

/// Non-premultiplied 8-bit sRGBA color token usable in `no_std + alloc` hosts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[inline]
    pub const fn rgb(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
            a: 0xFF,
        }
    }

    #[inline]
    #[must_use]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    #[inline]
    #[must_use]
    pub fn mul_alpha(self, factor: f32) -> Self {
        let clamped = factor.clamp(0.0, 1.0);
        let a = ((f32::from(self.a) * clamped) + 0.5) as u8;
        Self { a, ..self }
    }

    #[inline]
    pub const fn to_u8_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    #[inline]
    pub fn to_f32_array(self) -> [f32; 4] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        ]
    }

    /// Packed `0xAABBGGRR` little-endian color (Dear `ImGui` / WebGL byte order).
    #[inline]
    pub const fn to_abgr_u32(self) -> u32 {
        ((self.a as u32) << 24) | ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }
}

/// Semantic studio color palette separating playhead, selection, tangent modes, channel axes,
/// keyframe semantic types, quaternion curves, NLE tools, and state badges across all desktop
/// and Web frontends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimelinePalette {
    // Surfaces & typography
    pub canvas: Rgba8,
    pub header: Rgba8,
    pub row: Rgba8,
    pub alternate_row: Rgba8,
    pub group_row: Rgba8,
    pub selected_row: Rgba8,
    pub hover_row: Rgba8,
    pub border: Rgba8,
    pub grid: Rgba8,
    pub grid_minor: Rgba8,
    pub text: Rgba8,
    pub muted_text: Rgba8,

    // Semantic interaction accents (playhead and selection intentionally split!)
    pub playhead: Rgba8,
    pub selection: Rgba8,
    pub selection_fill: Rgba8,
    pub hover_accent: Rgba8,
    pub snap: Rgba8,
    pub value_snap: Rgba8,
    pub retime: Rgba8,
    pub marquee_fill: Rgba8,
    pub marquee_stroke: Rgba8,
    pub constraint_wall: Rgba8,
    pub loop_active: Rgba8,
    pub loop_inactive: Rgba8,
    pub work_range: Rgba8,
    pub hold_span: Rgba8,
    pub ghost_key: Rgba8,

    // Track badges & domain entities
    pub mute_active: Rgba8,
    pub solo_active: Rgba8,
    pub lock_active: Rgba8,
    pub modifier: Rgba8,
    pub clip: Rgba8,
    pub clip_fade: Rgba8,
    pub crossfade: Rgba8,
    pub marker: Rgba8,

    // All 5 TangentMode handle colors
    pub tangent_auto_clamped: Rgba8,
    pub tangent_auto: Rgba8,
    pub tangent_vector: Rgba8,
    pub tangent_aligned: Rgba8,
    pub tangent_free: Rgba8,

    // ChannelRole X/Y/Z/W axis colors + 8-color colorblind-friendly cycle
    pub axis_x: Rgba8,
    pub axis_y: Rgba8,
    pub axis_z: Rgba8,
    pub axis_w: Rgba8,
    pub curve_colors: [Rgba8; 8],

    // v0.8 semantic tokens: keyframe types, infinity/ghosts, NLE razor/media walls,
    // quaternion graph series, subsequence curtains, search highlights, discrete & marker palettes
    pub key_breakdown: Rgba8,
    pub key_extreme: Rgba8,
    pub key_jitter: Rgba8,
    pub key_moving_hold: Rgba8,
    pub extrapolated_dash: Rgba8,
    pub ghost_curve: Rgba8,
    pub razor_line: Rgba8,
    pub razor_blocked: Rgba8,
    pub quat_x: Rgba8,
    pub quat_y: Rgba8,
    pub quat_z: Rgba8,
    pub quat_w: Rgba8,
    pub quat_velocity: Rgba8,
    pub quat_seam_info: Rgba8,
    pub quat_seam_warn: Rgba8,
    pub subseq_curtain: Rgba8,
    pub clip_media_wall: Rgba8,
    pub search_highlight: Rgba8,
    pub discrete_palette: [Rgba8; 8],
    pub marker_palette: [Rgba8; 8],
}

impl Default for TimelinePalette {
    fn default() -> Self {
        Self::dark_studio()
    }
}

impl TimelinePalette {
    /// Low-glare dark DCC studio palette with warm amber playhead and cool sky selection.
    pub const fn dark_studio() -> Self {
        Self {
            canvas: Rgba8::rgb(0x16_181D),
            header: Rgba8::rgb(0x1E_2128),
            row: Rgba8::rgb(0x19_1C22),
            alternate_row: Rgba8::rgb(0x1D_2027),
            group_row: Rgba8::rgb(0x25_2932),
            selected_row: Rgba8::rgb(0x27_3649),
            hover_row: Rgba8::rgb(0x23_2832),
            border: Rgba8::rgb(0x34_3A46),
            grid: Rgba8::rgb(0x66_7183),
            grid_minor: Rgba8::rgb(0x3B_4250),
            text: Rgba8::rgb(0xEB_EDF2),
            muted_text: Rgba8::rgb(0x9E_A8B8),

            playhead: Rgba8::rgb(0xFF_9E3D),
            selection: Rgba8::rgb(0x52_A8FF),
            selection_fill: Rgba8::rgba(82, 168, 255, 42),
            hover_accent: Rgba8::rgb(0xFF_E08A),
            snap: Rgba8::rgb(0x4C_E0D2),
            value_snap: Rgba8::rgb(0x9F_E870),
            retime: Rgba8::rgb(0xF5_C451),
            marquee_fill: Rgba8::rgba(82, 168, 255, 38),
            marquee_stroke: Rgba8::rgba(82, 168, 255, 210),
            constraint_wall: Rgba8::rgb(0xF2_6464),
            loop_active: Rgba8::rgb(0x4C_E0D2),
            loop_inactive: Rgba8::rgb(0x6E_7889),
            work_range: Rgba8::rgba(110, 130, 165, 36),
            hold_span: Rgba8::rgb(0x88_98B0),
            ghost_key: Rgba8::rgba(220, 228, 240, 128),

            mute_active: Rgba8::rgb(0xE0_6C75),
            solo_active: Rgba8::rgb(0xE5_C07B),
            lock_active: Rgba8::rgb(0x82_A0C2),
            modifier: Rgba8::rgb(0xB9_A4E8),
            clip: Rgba8::rgb(0x68_95F6),
            clip_fade: Rgba8::rgba(235, 242, 255, 190),
            crossfade: Rgba8::rgb(0xA9_C9FF),
            marker: Rgba8::rgb(0xDE_9CF1),

            tangent_auto_clamped: Rgba8::rgb(0x6B_D7B5),
            tangent_auto: Rgba8::rgb(0xF6_C579),
            tangent_vector: Rgba8::rgb(0xC0_A4F8),
            tangent_aligned: Rgba8::rgb(0x7A_AFFF),
            tangent_free: Rgba8::rgb(0xF5_9A9B),

            axis_x: Rgba8::rgb(0xEB_6E78),
            axis_y: Rgba8::rgb(0x6D_D18B),
            axis_z: Rgba8::rgb(0x64_A8F8),
            axis_w: Rgba8::rgb(0xE8_B862),
            curve_colors: [
                Rgba8::rgb(0x6B_D7B5),
                Rgba8::rgb(0x7A_AFFF),
                Rgba8::rgb(0xC0_A4F8),
                Rgba8::rgb(0xF6_C579),
                Rgba8::rgb(0xF5_9A9B),
                Rgba8::rgb(0x68_C8E8),
                Rgba8::rgb(0xB4_D678),
                Rgba8::rgb(0xE6_A2D8),
            ],

            key_breakdown: Rgba8::rgb(0x4C_D2E0),
            key_extreme: Rgba8::rgb(0xF2_7488),
            key_jitter: Rgba8::rgb(0x74_D680),
            key_moving_hold: Rgba8::rgb(0xB6_A6E8),
            extrapolated_dash: Rgba8::rgba(164, 178, 202, 122),
            ghost_curve: Rgba8::rgba(196, 208, 228, 138),
            razor_line: Rgba8::rgb(0xFF_B454),
            razor_blocked: Rgba8::rgb(0xF2_5C66),
            quat_x: Rgba8::rgb(0xEB_6E78),
            quat_y: Rgba8::rgb(0x6D_D18B),
            quat_z: Rgba8::rgb(0x64_A8F8),
            quat_w: Rgba8::rgb(0xE8_B862),
            quat_velocity: Rgba8::rgb(0xD6_98FF),
            quat_seam_info: Rgba8::rgb(0x66_C8E8),
            quat_seam_warn: Rgba8::rgb(0xFF_8F52),
            subseq_curtain: Rgba8::rgba(10, 12, 16, 136),
            clip_media_wall: Rgba8::rgba(242, 100, 100, 196),
            search_highlight: Rgba8::rgba(255, 206, 84, 96),
            discrete_palette: [
                Rgba8::rgb(0x5B_8CE2),
                Rgba8::rgb(0x4B_B89C),
                Rgba8::rgb(0xD9_8A4E),
                Rgba8::rgb(0xA7_76D8),
                Rgba8::rgb(0xD9_6B78),
                Rgba8::rgb(0x62_B4D8),
                Rgba8::rgb(0x9A_B85C),
                Rgba8::rgb(0xD4_7CB4),
            ],
            marker_palette: [
                Rgba8::rgb(0xDE_9CF1),
                Rgba8::rgb(0x5C_B8FF),
                Rgba8::rgb(0x58_D6A6),
                Rgba8::rgb(0xF6_C365),
                Rgba8::rgb(0xF4_7E7E),
                Rgba8::rgb(0x70_D4E8),
                Rgba8::rgb(0xB8_DC70),
                Rgba8::rgb(0xF2_9E6D),
            ],
        }
    }

    /// Cool paper surfaces with crisp high-contrast marks for daylight editing.
    pub const fn light_studio() -> Self {
        Self {
            canvas: Rgba8::rgb(0xF7_F9FC),
            header: Rgba8::rgb(0xE9_EEF5),
            row: Rgba8::rgb(0xF4_F7FB),
            alternate_row: Rgba8::rgb(0xEB_F0F7),
            group_row: Rgba8::rgb(0xDB_E3EE),
            selected_row: Rgba8::rgb(0xC5_DDF6),
            hover_row: Rgba8::rgb(0xE0_E8F2),
            border: Rgba8::rgb(0xAC_BACC),
            grid: Rgba8::rgb(0x69_7A91),
            grid_minor: Rgba8::rgb(0xC2_CEDC),
            text: Rgba8::rgb(0x14_2136),
            muted_text: Rgba8::rgb(0x46_5870),

            playhead: Rgba8::rgb(0xC6_4B00),
            selection: Rgba8::rgb(0x0E_63C8),
            selection_fill: Rgba8::rgba(14, 99, 200, 36),
            hover_accent: Rgba8::rgb(0x9E_5A00),
            snap: Rgba8::rgb(0x00_7373),
            value_snap: Rgba8::rgb(0x2A_7D2E),
            retime: Rgba8::rgb(0x90_5500),
            marquee_fill: Rgba8::rgba(14, 99, 200, 32),
            marquee_stroke: Rgba8::rgba(14, 99, 200, 210),
            constraint_wall: Rgba8::rgb(0xC8_2333),
            loop_active: Rgba8::rgb(0x00_7373),
            loop_inactive: Rgba8::rgb(0x7A_899E),
            work_range: Rgba8::rgba(120, 140, 170, 36),
            hold_span: Rgba8::rgb(0x60_738D),
            ghost_key: Rgba8::rgba(40, 56, 80, 120),

            mute_active: Rgba8::rgb(0xC0_3040),
            solo_active: Rgba8::rgb(0xA6_6E00),
            lock_active: Rgba8::rgb(0x3B_658E),
            modifier: Rgba8::rgb(0x69_3597),
            clip: Rgba8::rgb(0x24_59A9),
            clip_fade: Rgba8::rgba(20, 33, 54, 175),
            crossfade: Rgba8::rgb(0x1F_4886),
            marker: Rgba8::rgb(0x87_348D),

            tangent_auto_clamped: Rgba8::rgb(0x00_7057),
            tangent_auto: Rgba8::rgb(0x8B_5000),
            tangent_vector: Rgba8::rgb(0x72_3AAA),
            tangent_aligned: Rgba8::rgb(0x15_53B0),
            tangent_free: Rgba8::rgb(0xAE_3149),

            axis_x: Rgba8::rgb(0xC8_2838),
            axis_y: Rgba8::rgb(0x1C_7E3A),
            axis_z: Rgba8::rgb(0x16_5EC4),
            axis_w: Rgba8::rgb(0x9E_6200),
            curve_colors: [
                Rgba8::rgb(0x00_7057),
                Rgba8::rgb(0x15_53B0),
                Rgba8::rgb(0x72_3AAA),
                Rgba8::rgb(0x8B_5000),
                Rgba8::rgb(0xAE_3149),
                Rgba8::rgb(0x00_6A8E),
                Rgba8::rgb(0x4A_7818),
                Rgba8::rgb(0x8D_2C7A),
            ],

            key_breakdown: Rgba8::rgb(0x00_788E),
            key_extreme: Rgba8::rgb(0xBE_2444),
            key_jitter: Rgba8::rgb(0x22_7C38),
            key_moving_hold: Rgba8::rgb(0x63_48A8),
            extrapolated_dash: Rgba8::rgba(70, 88, 112, 122),
            ghost_curve: Rgba8::rgba(56, 72, 96, 128),
            razor_line: Rgba8::rgb(0xB8_5200),
            razor_blocked: Rgba8::rgb(0xC8_2333),
            quat_x: Rgba8::rgb(0xC8_2838),
            quat_y: Rgba8::rgb(0x1C_7E3A),
            quat_z: Rgba8::rgb(0x16_5EC4),
            quat_w: Rgba8::rgb(0x9E_6200),
            quat_velocity: Rgba8::rgb(0x76_2E9E),
            quat_seam_info: Rgba8::rgb(0x00_6D8C),
            quat_seam_warn: Rgba8::rgb(0xC4_4200),
            subseq_curtain: Rgba8::rgba(36, 48, 66, 68),
            clip_media_wall: Rgba8::rgba(200, 35, 51, 196),
            search_highlight: Rgba8::rgba(240, 176, 20, 116),
            discrete_palette: [
                Rgba8::rgb(0x2B_60B2),
                Rgba8::rgb(0x14_7A62),
                Rgba8::rgb(0xB2_5C1A),
                Rgba8::rgb(0x6B_3E9E),
                Rgba8::rgb(0xB6_3044),
                Rgba8::rgb(0x10_6F94),
                Rgba8::rgb(0x52_7E1C),
                Rgba8::rgb(0x9C_327A),
            ],
            marker_palette: [
                Rgba8::rgb(0x87_348D),
                Rgba8::rgb(0x14_62B8),
                Rgba8::rgb(0x0E_7C58),
                Rgba8::rgb(0xA4_6400),
                Rgba8::rgb(0xBE_2C38),
                Rgba8::rgb(0x00_6E88),
                Rgba8::rgb(0x4E_7B16),
                Rgba8::rgb(0xB8_4D18),
            ],
        }
    }

    /// Maximum-legibility palette on pure black surfaces.
    pub const fn high_contrast() -> Self {
        Self {
            canvas: Rgba8::rgb(0x00_0000),
            header: Rgba8::rgb(0x0B_0D12),
            row: Rgba8::rgb(0x08_090C),
            alternate_row: Rgba8::rgb(0x14_1820),
            group_row: Rgba8::rgb(0x22_2733),
            selected_row: Rgba8::rgb(0x14_4068),
            hover_row: Rgba8::rgb(0x1E_2430),
            border: Rgba8::rgb(0x88_98AE),
            grid: Rgba8::rgb(0xA2_B0C4),
            grid_minor: Rgba8::rgb(0x4E_5868),
            text: Rgba8::rgb(0xFF_FFFF),
            muted_text: Rgba8::rgb(0xDB_E5F4),

            playhead: Rgba8::rgb(0xFF_B342),
            selection: Rgba8::rgb(0x66_C2FF),
            selection_fill: Rgba8::rgba(102, 194, 255, 56),
            hover_accent: Rgba8::rgb(0xFF_F078),
            snap: Rgba8::rgb(0x4C_FFF6),
            value_snap: Rgba8::rgb(0x88_FF70),
            retime: Rgba8::rgb(0xFF_F46D),
            marquee_fill: Rgba8::rgba(102, 194, 255, 52),
            marquee_stroke: Rgba8::rgb(0x66_C2FF),
            constraint_wall: Rgba8::rgb(0xFF_5C6C),
            loop_active: Rgba8::rgb(0x4C_FFF6),
            loop_inactive: Rgba8::rgb(0xA0_B0C4),
            work_range: Rgba8::rgba(160, 180, 210, 48),
            hold_span: Rgba8::rgb(0xC0_D0E4),
            ghost_key: Rgba8::rgba(255, 255, 255, 165),

            mute_active: Rgba8::rgb(0xFF_6E7A),
            solo_active: Rgba8::rgb(0xFF_E066),
            lock_active: Rgba8::rgb(0x8C_C8FF),
            modifier: Rgba8::rgb(0xE3_C5FF),
            clip: Rgba8::rgb(0x82_BAFF),
            clip_fade: Rgba8::rgb(0xFF_FFFF),
            crossfade: Rgba8::rgb(0xDB_F1FF),
            marker: Rgba8::rgb(0xF8_A9FF),

            tangent_auto_clamped: Rgba8::rgb(0x52_FFC5),
            tangent_auto: Rgba8::rgb(0xFF_DE65),
            tangent_vector: Rgba8::rgb(0xD3_B4FF),
            tangent_aligned: Rgba8::rgb(0x74_CFFF),
            tangent_free: Rgba8::rgb(0xFF_929C),

            axis_x: Rgba8::rgb(0xFF_6E7A),
            axis_y: Rgba8::rgb(0x62_FF96),
            axis_z: Rgba8::rgb(0x6E_BCFF),
            axis_w: Rgba8::rgb(0xFF_D666),
            curve_colors: [
                Rgba8::rgb(0x52_FFC5),
                Rgba8::rgb(0x74_CFFF),
                Rgba8::rgb(0xD3_B4FF),
                Rgba8::rgb(0xFF_DE65),
                Rgba8::rgb(0xFF_929C),
                Rgba8::rgb(0x7A_F0FF),
                Rgba8::rgb(0xB8_FF70),
                Rgba8::rgb(0xFF_A8F0),
            ],

            key_breakdown: Rgba8::rgb(0x4C_F4FF),
            key_extreme: Rgba8::rgb(0xFF_6C8E),
            key_jitter: Rgba8::rgb(0x78_FF88),
            key_moving_hold: Rgba8::rgb(0xD0_B4FF),
            extrapolated_dash: Rgba8::rgba(220, 232, 248, 152),
            ghost_curve: Rgba8::rgba(235, 242, 255, 168),
            razor_line: Rgba8::rgb(0xFF_CC4C),
            razor_blocked: Rgba8::rgb(0xFF_5262),
            quat_x: Rgba8::rgb(0xFF_6E7A),
            quat_y: Rgba8::rgb(0x62_FF96),
            quat_z: Rgba8::rgb(0x6E_BCFF),
            quat_w: Rgba8::rgb(0xFF_D666),
            quat_velocity: Rgba8::rgb(0xEA_B0FF),
            quat_seam_info: Rgba8::rgb(0x66_F0FF),
            quat_seam_warn: Rgba8::rgb(0xFF_9844),
            subseq_curtain: Rgba8::rgba(0, 0, 0, 176),
            clip_media_wall: Rgba8::rgb(0xFF_5C6C),
            search_highlight: Rgba8::rgba(255, 232, 72, 128),
            discrete_palette: [
                Rgba8::rgb(0x74_B8FF),
                Rgba8::rgb(0x52_FFC5),
                Rgba8::rgb(0xFF_B866),
                Rgba8::rgb(0xD3_B4FF),
                Rgba8::rgb(0xFF_7A8A),
                Rgba8::rgb(0x7A_F0FF),
                Rgba8::rgb(0xB8_FF70),
                Rgba8::rgb(0xFF_9AE2),
            ],
            marker_palette: [
                Rgba8::rgb(0xF8_A9FF),
                Rgba8::rgb(0x70_C8FF),
                Rgba8::rgb(0x64_FFBA),
                Rgba8::rgb(0xFF_DC6B),
                Rgba8::rgb(0xFF_7A80),
                Rgba8::rgb(0x72_F4FF),
                Rgba8::rgb(0xC6_FF74),
                Rgba8::rgb(0xFF_A870),
            ],
        }
    }

    #[inline]
    pub const fn tangent_color(&self, mode: TangentMode) -> Rgba8 {
        match mode {
            TangentMode::AutoClamped => self.tangent_auto_clamped,
            TangentMode::Auto => self.tangent_auto,
            TangentMode::Vector => self.tangent_vector,
            TangentMode::Aligned => self.tangent_aligned,
            TangentMode::Free => self.tangent_free,
        }
    }

    #[inline]
    pub const fn channel_role_color(&self, role: ChannelRole) -> Option<Rgba8> {
        match role {
            ChannelRole::AxisX | ChannelRole::ColorR => Some(self.axis_x),
            ChannelRole::AxisY | ChannelRole::ColorG => Some(self.axis_y),
            ChannelRole::AxisZ | ChannelRole::ColorB => Some(self.axis_z),
            ChannelRole::AxisW | ChannelRole::ColorA => Some(self.axis_w),
        }
    }

    /// Semantic fill override for non-default keyframe classifications.
    /// Returns `None` for standard [`KeyframeType::Keyframe`] so callers keep the track or selection accent.
    #[inline]
    pub const fn keyframe_type_color(&self, kt: KeyframeType) -> Option<Rgba8> {
        match kt {
            KeyframeType::Keyframe => None,
            KeyframeType::Breakdown => Some(self.key_breakdown),
            KeyframeType::Extreme => Some(self.key_extreme),
            KeyframeType::Jitter => Some(self.key_jitter),
            KeyframeType::MovingHold => Some(self.key_moving_hold),
        }
    }

    /// Resolves a discrete payload color token (`0x8000_0000 | RRGGBB` = direct RGB24;
    /// otherwise deterministic index into [`Self::discrete_palette`]).
    #[inline]
    pub const fn discrete_color(&self, token: u32) -> Rgba8 {
        if (token & 0x8000_0000) != 0 {
            return Rgba8::rgb(token & 0x00FF_FFFF);
        }
        self.discrete_palette[(token as usize) % self.discrete_palette.len()]
    }

    /// Resolves a marker color token (`0` = default [`Self::marker`], `0x8000_0000 | RRGGBB` =
    /// direct RGB24, `1..=8` = curated [`Self::marker_palette`] cycle).
    #[inline]
    pub const fn marker_palette_color(&self, token: u32) -> Rgba8 {
        if token == 0 {
            return self.marker;
        }
        if (token & 0x8000_0000) != 0 {
            return Rgba8::rgb(token & 0x00FF_FFFF);
        }
        self.marker_palette[((token - 1) as usize) % self.marker_palette.len()]
    }

    /// Alias for [`Self::marker_palette_color`] matching ADR-0009 / Pillar 3.5 naming.
    #[inline]
    pub const fn marker_color(&self, token: u32) -> Rgba8 {
        self.marker_palette_color(token)
    }

    /// Resolves a quaternion Graph Editor series color (`0..=3` = X/Y/Z/W, otherwise velocity).
    #[inline]
    pub const fn quat_component_color(&self, comp: u8) -> Rgba8 {
        match comp {
            0 => self.quat_x,
            1 => self.quat_y,
            2 => self.quat_z,
            3 => self.quat_w,
            _ => self.quat_velocity,
        }
    }

    /// Resolves a track's semantic accent color using `ChannelRole` first, then `VisibleTrackKind`,
    /// then an 8-color deterministic cycle by track slot index.
    #[inline]
    pub const fn track_accent(&self, row: &VisibleTrackRow) -> Rgba8 {
        if let Some(role) = row.channel_role
            && let Some(color) = self.channel_role_color(role)
        {
            return color;
        }
        match row.kind {
            VisibleTrackKind::Group => self.muted_text,
            VisibleTrackKind::Clip => self.clip,
            VisibleTrackKind::Marker => self.marker,
            VisibleTrackKind::Curve | VisibleTrackKind::Quat | VisibleTrackKind::Discrete => {
                let idx = (row.track_id.raw().index as usize) % self.curve_colors.len();
                self.curve_colors[idx]
            }
        }
    }

    /// Zero-dependency JSON serializer matching `dopesheet-wasm`'s `palette_json` contract
    /// (safe for `no_std + alloc` and `dopesheet-wasm --no-default-features`).
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(2400);
        out.push('{');
        let fields: [(&str, Rgba8); 62] = [
            ("canvas", self.canvas),
            ("header", self.header),
            ("row", self.row),
            ("alternate_row", self.alternate_row),
            ("group_row", self.group_row),
            ("selected_row", self.selected_row),
            ("hover_row", self.hover_row),
            ("border", self.border),
            ("grid", self.grid),
            ("grid_minor", self.grid_minor),
            ("text", self.text),
            ("muted_text", self.muted_text),
            ("playhead", self.playhead),
            ("selection", self.selection),
            ("selection_fill", self.selection_fill),
            ("hover_accent", self.hover_accent),
            ("snap", self.snap),
            ("value_snap", self.value_snap),
            ("retime", self.retime),
            ("marquee_fill", self.marquee_fill),
            ("marquee_stroke", self.marquee_stroke),
            ("constraint_wall", self.constraint_wall),
            ("loop_active", self.loop_active),
            ("loop_inactive", self.loop_inactive),
            ("work_range", self.work_range),
            ("hold_span", self.hold_span),
            ("ghost_key", self.ghost_key),
            ("mute_active", self.mute_active),
            ("solo_active", self.solo_active),
            ("lock_active", self.lock_active),
            ("modifier", self.modifier),
            ("clip", self.clip),
            ("clip_fade", self.clip_fade),
            ("crossfade", self.crossfade),
            ("marker", self.marker),
            ("tangent_auto_clamped", self.tangent_auto_clamped),
            ("tangent_auto", self.tangent_auto),
            ("tangent_vector", self.tangent_vector),
            ("tangent_aligned", self.tangent_aligned),
            ("tangent_free", self.tangent_free),
            ("axis_x", self.axis_x),
            ("axis_y", self.axis_y),
            ("axis_z", self.axis_z),
            ("axis_w", self.axis_w),
            ("key_breakdown", self.key_breakdown),
            ("key_extreme", self.key_extreme),
            ("key_jitter", self.key_jitter),
            ("key_moving_hold", self.key_moving_hold),
            ("extrapolated_dash", self.extrapolated_dash),
            ("ghost_curve", self.ghost_curve),
            ("razor_line", self.razor_line),
            ("razor_blocked", self.razor_blocked),
            ("quat_x", self.quat_x),
            ("quat_y", self.quat_y),
            ("quat_z", self.quat_z),
            ("quat_w", self.quat_w),
            ("quat_velocity", self.quat_velocity),
            ("quat_seam_info", self.quat_seam_info),
            ("quat_seam_warn", self.quat_seam_warn),
            ("subseq_curtain", self.subseq_curtain),
            ("clip_media_wall", self.clip_media_wall),
            ("search_highlight", self.search_highlight),
        ];
        for (name, color) in fields {
            let _ = write!(out, "\"{name}\":");
            push_css_color(&mut out, color);
            out.push(',');
        }
        push_css_array(
            &mut out,
            "axis_colors",
            &[self.axis_x, self.axis_y, self.axis_z, self.axis_w],
        );
        out.push(',');
        push_css_array(
            &mut out,
            "tangent_colors",
            &[
                self.tangent_auto_clamped,
                self.tangent_auto,
                self.tangent_vector,
                self.tangent_aligned,
                self.tangent_free,
            ],
        );
        out.push(',');
        push_css_array(&mut out, "curve_colors", &self.curve_colors);
        out.push(',');
        push_css_array(
            &mut out,
            "quat_colors",
            &[self.quat_x, self.quat_y, self.quat_z, self.quat_w],
        );
        out.push(',');
        push_css_array(&mut out, "discrete_palette", &self.discrete_palette);
        out.push(',');
        push_css_array(&mut out, "marker_palette", &self.marker_palette);
        out.push('}');
        out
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

fn push_css_array(out: &mut String, key: &str, colors: &[Rgba8]) {
    let _ = write!(out, "\"{key}\":[");
    for (i, &color) in colors.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_css_color(out, color);
    }
    out.push(']');
}
