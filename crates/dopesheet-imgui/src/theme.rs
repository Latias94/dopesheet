use dear_imgui_rs::Color;
use dopesheet::TrackId;
use dopesheet::curve::TangentMode;
use dopesheet::model::{ChannelRole, KeyframeType};
use dopesheet::studio::{Rgba8, TimelinePalette};
use dopesheet::view::{GraphSeriesKind, TimelineViewSnapshot, VisibleTrackKind, VisibleTrackRow};

/// Colors used by the timeline canvas, track tree, and curve preview.
///
/// Backed by [`dopesheet::studio::TimelinePalette`] so `dopesheet-egui`, `dopesheet-imgui`,
/// and `dopesheet-wasm` share one single source of truth for semantic studio tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineTheme {
    // Surfaces & typography
    pub canvas: Color,
    pub header: Color,
    pub row: Color,
    pub alternate_row: Color,
    pub group_row: Color,
    pub selected_row: Color,
    pub hover_row: Color,
    pub border: Color,
    pub grid: Color,
    pub grid_minor: Color,
    pub text: Color,
    pub muted_text: Color,

    // Semantic interaction accents (playhead and selection intentionally split)
    pub playhead: Color,
    pub selection: Color,
    pub selection_fill: Color,
    pub hover_accent: Color,
    pub snap: Color,
    pub value_snap: Color,
    pub retime: Color,
    pub marquee: Color,
    pub marquee_stroke: Color,
    pub constraint_wall: Color,
    pub loop_active: Color,
    pub loop_inactive: Color,
    pub work_range: Color,
    pub hold_span: Color,
    pub ghost_key: Color,

    // Track badges & domain entities
    pub mute_active: Color,
    pub solo_active: Color,
    pub lock_active: Color,
    pub modifier: Color,
    pub clip: Color,
    pub clip_fade: Color,
    pub crossfade: Color,
    pub marker: Color,

    // All 5 TangentMode handle colors
    pub tangent_auto_clamped: Color,
    pub tangent_auto: Color,
    pub tangent_vector: Color,
    pub tangent_aligned: Color,
    pub tangent_free: Color,

    // ChannelRole X/Y/Z/W axis colors + 8-color colorblind-friendly cycle
    pub axis_x: Color,
    pub axis_y: Color,
    pub axis_z: Color,
    pub axis_w: Color,
    pub curve_colors: [Color; 8],

    // v0.8 semantic tokens: keyframe types, infinity/ghosts, NLE razor/media walls,
    // quaternion graph series, subsequence curtains, search highlights, discrete & marker palettes
    pub key_breakdown: Color,
    pub key_extreme: Color,
    pub key_jitter: Color,
    pub key_moving_hold: Color,
    pub extrapolated_dash: Color,
    pub ghost_curve: Color,
    pub razor_line: Color,
    pub razor_blocked: Color,
    pub quat_x: Color,
    pub quat_y: Color,
    pub quat_z: Color,
    pub quat_w: Color,
    pub quat_velocity: Color,
    pub quat_seam_info: Color,
    pub quat_seam_warn: Color,
    pub subseq_curtain: Color,
    pub clip_media_wall: Color,
    pub search_highlight: Color,
    pub discrete_palette: [Color; 8],
    pub marker_palette: [Color; 8],
}

impl TimelineTheme {
    /// Converts a toolkit-agnostic [`TimelinePalette`] into a Dear `ImGui` [`TimelineTheme`].
    pub const fn from_palette(p: TimelinePalette) -> Self {
        Self {
            canvas: from_rgba8(p.canvas),
            header: from_rgba8(p.header),
            row: from_rgba8(p.row),
            alternate_row: from_rgba8(p.alternate_row),
            group_row: from_rgba8(p.group_row),
            selected_row: from_rgba8(p.selected_row),
            hover_row: from_rgba8(p.hover_row),
            border: from_rgba8(p.border),
            grid: from_rgba8(p.grid),
            grid_minor: from_rgba8(p.grid_minor),
            text: from_rgba8(p.text),
            muted_text: from_rgba8(p.muted_text),

            playhead: from_rgba8(p.playhead),
            selection: from_rgba8(p.selection),
            selection_fill: from_rgba8(p.selection_fill),
            hover_accent: from_rgba8(p.hover_accent),
            snap: from_rgba8(p.snap),
            value_snap: from_rgba8(p.value_snap),
            retime: from_rgba8(p.retime),
            marquee: from_rgba8(p.marquee_fill),
            marquee_stroke: from_rgba8(p.marquee_stroke),
            constraint_wall: from_rgba8(p.constraint_wall),
            loop_active: from_rgba8(p.loop_active),
            loop_inactive: from_rgba8(p.loop_inactive),
            work_range: from_rgba8(p.work_range),
            hold_span: from_rgba8(p.hold_span),
            ghost_key: from_rgba8(p.ghost_key),

            mute_active: from_rgba8(p.mute_active),
            solo_active: from_rgba8(p.solo_active),
            lock_active: from_rgba8(p.lock_active),
            modifier: from_rgba8(p.modifier),
            clip: from_rgba8(p.clip),
            clip_fade: from_rgba8(p.clip_fade),
            crossfade: from_rgba8(p.crossfade),
            marker: from_rgba8(p.marker),

            tangent_auto_clamped: from_rgba8(p.tangent_auto_clamped),
            tangent_auto: from_rgba8(p.tangent_auto),
            tangent_vector: from_rgba8(p.tangent_vector),
            tangent_aligned: from_rgba8(p.tangent_aligned),
            tangent_free: from_rgba8(p.tangent_free),

            axis_x: from_rgba8(p.axis_x),
            axis_y: from_rgba8(p.axis_y),
            axis_z: from_rgba8(p.axis_z),
            axis_w: from_rgba8(p.axis_w),
            curve_colors: map_palette_8(p.curve_colors),

            key_breakdown: from_rgba8(p.key_breakdown),
            key_extreme: from_rgba8(p.key_extreme),
            key_jitter: from_rgba8(p.key_jitter),
            key_moving_hold: from_rgba8(p.key_moving_hold),
            extrapolated_dash: from_rgba8(p.extrapolated_dash),
            ghost_curve: from_rgba8(p.ghost_curve),
            razor_line: from_rgba8(p.razor_line),
            razor_blocked: from_rgba8(p.razor_blocked),
            quat_x: from_rgba8(p.quat_x),
            quat_y: from_rgba8(p.quat_y),
            quat_z: from_rgba8(p.quat_z),
            quat_w: from_rgba8(p.quat_w),
            quat_velocity: from_rgba8(p.quat_velocity),
            quat_seam_info: from_rgba8(p.quat_seam_info),
            quat_seam_warn: from_rgba8(p.quat_seam_warn),
            subseq_curtain: from_rgba8(p.subseq_curtain),
            clip_media_wall: from_rgba8(p.clip_media_wall),
            search_highlight: from_rgba8(p.search_highlight),
            discrete_palette: map_palette_8(p.discrete_palette),
            marker_palette: map_palette_8(p.marker_palette),
        }
    }

    /// Low-glare dark DCC studio palette with warm amber playhead and cool sky selection.
    pub const fn dark_studio() -> Self {
        Self::from_palette(TimelinePalette::dark_studio())
    }

    /// Cool paper surfaces with crisp high-contrast marks for daylight editing.
    pub const fn light_studio() -> Self {
        Self::from_palette(TimelinePalette::light_studio())
    }

    /// Maximum-legibility palette on pure black surfaces.
    pub const fn high_contrast() -> Self {
        Self::from_palette(TimelinePalette::high_contrast())
    }

    /// Semantic handle color for each of the 5 [`TangentMode`] variants.
    #[inline]
    pub const fn tangent_color(self, mode: TangentMode) -> Color {
        match mode {
            TangentMode::AutoClamped => self.tangent_auto_clamped,
            TangentMode::Auto => self.tangent_auto,
            TangentMode::Vector => self.tangent_vector,
            TangentMode::Aligned => self.tangent_aligned,
            TangentMode::Free => self.tangent_free,
        }
    }

    /// Semantic axis or RGB/A channel color derived from [`ChannelRole`].
    #[inline]
    pub const fn channel_role_color(self, role: ChannelRole) -> Option<Color> {
        match role {
            ChannelRole::AxisX | ChannelRole::ColorR => Some(self.axis_x),
            ChannelRole::AxisY | ChannelRole::ColorG => Some(self.axis_y),
            ChannelRole::AxisZ | ChannelRole::ColorB => Some(self.axis_z),
            ChannelRole::AxisW | ChannelRole::ColorA => Some(self.axis_w),
        }
    }

    /// Semantic fill override for non-default [`KeyframeType`] classifications.
    #[inline]
    pub const fn keyframe_type_color(self, kt: KeyframeType) -> Option<Color> {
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
    pub const fn discrete_color(self, token: u32) -> Color {
        if (token & 0x8000_0000) != 0 {
            return from_rgba8(Rgba8::rgb(token & 0x00FF_FFFF));
        }
        self.discrete_palette[(token as usize) % self.discrete_palette.len()]
    }

    /// Resolves a marker color token (`0` = default [`Self::marker`], `0x8000_0000 | RRGGBB` =
    /// direct RGB24, `1..=8` = curated [`Self::marker_palette`] cycle).
    #[inline]
    pub const fn marker_color(self, token: u32) -> Color {
        if token == 0 {
            return self.marker;
        }
        if (token & 0x8000_0000) != 0 {
            return from_rgba8(Rgba8::rgb(token & 0x00FF_FFFF));
        }
        self.marker_palette[((token - 1) as usize) % self.marker_palette.len()]
    }

    /// Resolves a quaternion Graph Editor series color (`0..=3` = X/Y/Z/W, otherwise velocity).
    #[inline]
    pub const fn quat_component_color(self, comp: u8) -> Color {
        match comp {
            0 => self.quat_x,
            1 => self.quat_y,
            2 => self.quat_z,
            3 => self.quat_w,
            _ => self.quat_velocity,
        }
    }

    /// Resolves the Graph Editor stroke color for a projected [`GraphSeriesKind`].
    #[inline]
    pub const fn graph_series_color(self, series: GraphSeriesKind, scalar_accent: Color) -> Color {
        match series {
            GraphSeriesKind::ScalarCurve => scalar_accent,
            GraphSeriesKind::QuatComponent(comp) => self.quat_component_color(comp),
            GraphSeriesKind::QuatAngularVelocity => self.quat_velocity,
        }
    }

    /// Resolves a track's semantic accent color using [`VisibleTrackRow::channel_role`] first,
    /// then [`VisibleTrackKind`], then the 8-color deterministic cycle by track slot index.
    #[inline]
    pub const fn track_accent(self, row: &VisibleTrackRow) -> Color {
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

    #[inline]
    pub(crate) fn curve(self, token: u32) -> Color {
        self.curve_colors[token as usize % self.curve_colors.len()]
    }

    #[inline]
    pub(crate) fn track_color_in_snapshot(
        self,
        snapshot: &TimelineViewSnapshot,
        track_id: TrackId,
        fallback_token: u32,
    ) -> (Color, f32) {
        if let Some(row) = snapshot
            .visible_rows
            .iter()
            .find(|r| r.track_id == track_id)
        {
            (self.track_accent(row), row_dim(row))
        } else {
            (self.curve(fallback_token), 1.0)
        }
    }

    #[inline]
    pub(crate) fn row_color(self, row: VisibleTrackRow, selected: bool) -> Color {
        if selected {
            self.selected_row
        } else if row.kind == VisibleTrackKind::Group {
            self.group_row
        } else if row.row_index.is_multiple_of(2) {
            self.row
        } else {
            self.alternate_row
        }
    }
}

impl Default for TimelineTheme {
    fn default() -> Self {
        Self::dark_studio()
    }
}

impl From<TimelinePalette> for TimelineTheme {
    #[inline]
    fn from(palette: TimelinePalette) -> Self {
        Self::from_palette(palette)
    }
}

const fn map_palette_8(src: [Rgba8; 8]) -> [Color; 8] {
    [
        from_rgba8(src[0]),
        from_rgba8(src[1]),
        from_rgba8(src[2]),
        from_rgba8(src[3]),
        from_rgba8(src[4]),
        from_rgba8(src[5]),
        from_rgba8(src[6]),
        from_rgba8(src[7]),
    ]
}

#[inline]
pub(crate) const fn from_rgba8(c: Rgba8) -> Color {
    Color::new(
        c.r as f32 / 255.0,
        c.g as f32 / 255.0,
        c.b as f32 / 255.0,
        c.a as f32 / 255.0,
    )
}

#[inline]
pub(crate) fn row_dim(row: &VisibleTrackRow) -> f32 {
    if row.inherited_muted {
        0.38
    } else if row.solo_dimmed {
        0.48
    } else {
        1.0
    }
}

#[inline]
pub(crate) fn alpha(color: Color, factor: f32) -> Color {
    Color::new(
        color.r,
        color.g,
        color.b,
        (color.a * factor.clamp(0.0, 1.0)).clamp(0.0, 1.0),
    )
}
