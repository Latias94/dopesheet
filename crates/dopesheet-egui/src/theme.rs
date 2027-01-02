use dopesheet::curve::TangentMode;
use dopesheet::model::{ChannelRole, KeyframeType};
use dopesheet::studio::{Rgba8, TimelinePalette};
use dopesheet::view::{HoverTarget, InteractionSnapshot, VisibleTrackKind, VisibleTrackRow};
use egui::{Color32, Context, Stroke, Visuals};

/// Studio palette shared by the timeline, outliner, and inline curve controls.
///
/// Backed by [`dopesheet::studio::TimelinePalette`] as the single source of truth across
/// `dopesheet-egui`, `dopesheet-imgui`, and `web-playground`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimelineTheme {
    palette: TimelinePalette,

    // Surfaces & typography
    pub canvas: Color32,
    pub header: Color32,
    pub row: Color32,
    pub alternate_row: Color32,
    pub group_row: Color32,
    pub selected_row: Color32,
    pub hover_row: Color32,
    pub border: Color32,
    pub grid: Color32,
    pub grid_minor: Color32,
    pub text: Color32,
    pub muted_text: Color32,

    // Semantic interaction accents (playhead warm amber vs selection cool sky)
    pub playhead: Color32,
    pub selection: Color32,
    pub selection_fill: Color32,
    pub hover_accent: Color32,
    pub snap: Color32,
    pub value_snap: Color32,
    pub retime: Color32,
    pub marquee: Color32,
    pub marquee_stroke: Color32,
    pub constraint_wall: Color32,
    pub loop_active: Color32,
    pub loop_inactive: Color32,
    pub work_range: Color32,
    pub hold_span: Color32,
    pub ghost_key: Color32,

    // Track badges & domain entities
    pub mute_active: Color32,
    pub solo_active: Color32,
    pub lock_active: Color32,
    pub modifier: Color32,
    pub clip: Color32,
    pub clip_fade: Color32,
    pub crossfade: Color32,
    pub marker: Color32,

    // All 5 TangentMode handle colors
    pub tangent_auto_clamped: Color32,
    pub tangent_auto: Color32,
    pub tangent_vector: Color32,
    pub tangent_aligned: Color32,
    pub tangent_free: Color32,

    // ChannelRole X/Y/Z/W axis colors + 8-color colorblind-friendly cycle
    pub axis_x: Color32,
    pub axis_y: Color32,
    pub axis_z: Color32,
    pub axis_w: Color32,
    pub curve_colors: [Color32; 8],

    // v0.8 semantic tokens: keyframe types, infinity/ghosts, NLE razor/media walls,
    // quaternion graph series, subsequence curtains, search highlights, discrete & marker palettes
    pub key_breakdown: Color32,
    pub key_extreme: Color32,
    pub key_jitter: Color32,
    pub key_moving_hold: Color32,
    pub extrapolated_dash: Color32,
    pub ghost_curve: Color32,
    pub razor_line: Color32,
    pub razor_blocked: Color32,
    pub quat_x: Color32,
    pub quat_y: Color32,
    pub quat_z: Color32,
    pub quat_w: Color32,
    pub quat_velocity: Color32,
    pub quat_seam_info: Color32,
    pub quat_seam_warn: Color32,
    pub subseq_curtain: Color32,
    pub clip_media_wall: Color32,
    pub search_highlight: Color32,
    pub discrete_palette: [Color32; 8],
    pub marker_palette: [Color32; 8],
}

impl TimelineTheme {
    /// Converts a toolkit-agnostic [`TimelinePalette`] into an `egui` theme.
    pub const fn from_palette(p: TimelinePalette) -> Self {
        Self {
            palette: p,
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
            curve_colors: map_palette8(p.curve_colors),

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
            discrete_palette: map_palette8(p.discrete_palette),
            marker_palette: map_palette8(p.marker_palette),
        }
    }

    /// Underlying toolkit-agnostic [`TimelinePalette`] SSOT.
    #[inline]
    pub const fn palette(&self) -> TimelinePalette {
        self.palette
    }

    /// Low-glare dark DCC studio palette with warm amber playhead and cool sky selection.
    pub const fn dark_studio() -> Self {
        Self::from_palette(TimelinePalette::dark_studio())
    }

    /// Cool paper surfaces with dark, saturated marks for daylight editing.
    pub const fn light_studio() -> Self {
        Self::from_palette(TimelinePalette::light_studio())
    }

    /// Bright marks and strong separators on near-black surfaces.
    pub const fn high_contrast() -> Self {
        Self::from_palette(TimelinePalette::high_contrast())
    }

    /// Resolves the semantic color for a Bézier [`TangentMode`].
    #[inline]
    pub const fn tangent_color(&self, mode: TangentMode) -> Color32 {
        match mode {
            TangentMode::AutoClamped => self.tangent_auto_clamped,
            TangentMode::Auto => self.tangent_auto,
            TangentMode::Vector => self.tangent_vector,
            TangentMode::Aligned => self.tangent_aligned,
            TangentMode::Free => self.tangent_free,
        }
    }

    /// Resolves the semantic axis/color channel color for a [`ChannelRole`].
    #[inline]
    pub const fn channel_role_color(&self, role: ChannelRole) -> Option<Color32> {
        match role {
            ChannelRole::AxisX | ChannelRole::ColorR => Some(self.axis_x),
            ChannelRole::AxisY | ChannelRole::ColorG => Some(self.axis_y),
            ChannelRole::AxisZ | ChannelRole::ColorB => Some(self.axis_z),
            ChannelRole::AxisW | ChannelRole::ColorA => Some(self.axis_w),
        }
    }

    /// Semantic fill override for non-default [`KeyframeType`] markers.
    #[inline]
    pub const fn keyframe_type_color(&self, key_type: KeyframeType) -> Option<Color32> {
        match key_type {
            KeyframeType::Keyframe => None,
            KeyframeType::Breakdown => Some(self.key_breakdown),
            KeyframeType::Extreme => Some(self.key_extreme),
            KeyframeType::Jitter => Some(self.key_jitter),
            KeyframeType::MovingHold => Some(self.key_moving_hold),
        }
    }

    /// Resolves a marker color token via [`TimelinePalette::marker_color`].
    #[inline]
    pub const fn marker_color(&self, token: u32) -> Color32 {
        from_rgba8(self.palette.marker_color(token))
    }

    /// Resolves a discrete payload color token via [`TimelinePalette::discrete_color`].
    #[inline]
    pub const fn discrete_color(&self, token: u32) -> Color32 {
        from_rgba8(self.palette.discrete_color(token))
    }

    /// Resolves a quaternion Graph Editor series color (`0..=3` = X/Y/Z/W, otherwise velocity).
    #[inline]
    pub const fn quat_component_color(&self, component: u8) -> Color32 {
        from_rgba8(self.palette.quat_component_color(component))
    }

    /// Resolves a track's semantic accent color using [`ChannelRole`] first, then
    /// [`VisibleTrackKind`], then the 8-color deterministic curve cycle.
    #[inline]
    pub const fn track_accent(&self, row: &VisibleTrackRow) -> Color32 {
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

    /// Applies matching colors to ordinary egui widgets in a host-owned context.
    /// The timeline painter itself always uses the supplied theme.
    pub fn apply_visuals(self, ctx: &Context) {
        let luma = 0.2126 * f32::from(self.canvas.r())
            + 0.7152 * f32::from(self.canvas.g())
            + 0.0722 * f32::from(self.canvas.b());
        let mut visuals = if luma >= 128.0 {
            Visuals::light()
        } else {
            Visuals::dark()
        };
        visuals.override_text_color = Some(self.text);
        visuals.panel_fill = self.header;
        visuals.window_fill = self.header;
        visuals.extreme_bg_color = self.canvas;
        visuals.faint_bg_color = self.row;
        visuals.selection.bg_fill = self.selected_row;
        visuals.selection.stroke = Stroke::new(1.0_f32, self.selection);
        visuals.widgets.noninteractive.bg_fill = self.header;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.border);
        visuals.widgets.inactive.bg_fill = self.group_row;
        visuals.widgets.inactive.weak_bg_fill = self.group_row;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.border);
        visuals.widgets.hovered.bg_fill = self.hover_row;
        visuals.widgets.hovered.weak_bg_fill = self.hover_row;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.grid);
        visuals.widgets.active.bg_fill = self.selected_row;
        visuals.widgets.active.weak_bg_fill = self.selected_row;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.selection);
        ctx.set_visuals(visuals);
    }

    pub(crate) fn curve(self, token: u32) -> Color32 {
        self.curve_colors[token as usize % self.curve_colors.len()]
    }

    pub(crate) fn row_color(
        self,
        row: VisibleTrackRow,
        index: usize,
        interaction: &InteractionSnapshot,
    ) -> Color32 {
        let selected = interaction.is_row_selected(index);
        if interaction.hovered
            == Some(HoverTarget::Row {
                track_id: row.track_id,
            })
        {
            if selected {
                self.selected_row.lerp_to_gamma(self.selection, 0.24)
            } else {
                self.hover_row
            }
        } else if selected {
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

impl From<TimelinePalette> for TimelineTheme {
    fn from(palette: TimelinePalette) -> Self {
        Self::from_palette(palette)
    }
}

impl Default for TimelineTheme {
    fn default() -> Self {
        Self::dark_studio()
    }
}

const fn map_palette8(colors: [Rgba8; 8]) -> [Color32; 8] {
    [
        from_rgba8(colors[0]),
        from_rgba8(colors[1]),
        from_rgba8(colors[2]),
        from_rgba8(colors[3]),
        from_rgba8(colors[4]),
        from_rgba8(colors[5]),
        from_rgba8(colors[6]),
        from_rgba8(colors[7]),
    ]
}

pub(crate) const fn from_rgba8(color: Rgba8) -> Color32 {
    if color.a == 255 {
        Color32::from_rgb(color.r, color.g, color.b)
    } else {
        let alpha = color.a as u16;
        let red = ((color.r as u16 * alpha + 127) / 255) as u8;
        let green = ((color.g as u16 * alpha + 127) / 255) as u8;
        let blue = ((color.b as u16 * alpha + 127) / 255) as u8;
        Color32::from_rgba_premultiplied(red, green, blue, color.a)
    }
}

pub(crate) fn alpha(color: Color32, strength: f32) -> Color32 {
    color.gamma_multiply(strength.clamp(0.0, 1.0))
}
