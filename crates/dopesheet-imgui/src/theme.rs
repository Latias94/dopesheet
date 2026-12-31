use dear_imgui_rs::Color;
use dopesheet::view::{VisibleTrackKind, VisibleTrackRow};

/// Colors used by the timeline canvas, track tree, and curve preview.
#[derive(Clone, Copy, Debug)]
pub struct TimelineTheme {
    pub canvas: Color,
    pub header: Color,
    pub row: Color,
    pub alternate_row: Color,
    pub group_row: Color,
    pub selected_row: Color,
    pub border: Color,
    pub grid: Color,
    pub text: Color,
    pub muted_text: Color,
    pub curve_colors: [Color; 6],
    pub clip: Color,
    pub marker: Color,
    pub crossfade: Color,
    pub playhead: Color,
    pub snap: Color,
    pub retime: Color,
    pub marquee: Color,
}

impl TimelineTheme {
    /// Cool paper surfaces with dark, saturated marks for daylight editing.
    pub const fn light_studio() -> Self {
        Self {
            canvas: rgb(0xF7_F9FC),
            header: rgb(0xE9_EEF5),
            row: rgb(0xF4_F7FB),
            alternate_row: rgb(0xEB_F0F7),
            group_row: rgb(0xDB_E3EE),
            selected_row: rgb(0xC5_DDF6),
            border: rgb(0xAC_BACC),
            grid: rgb(0x69_7A91),
            text: rgb(0x14_2136),
            muted_text: rgb(0x40_5066),
            curve_colors: [
                rgb(0x00_7057),
                rgb(0x15_53B0),
                rgb(0x72_3AAA),
                rgb(0x8B_5000),
                rgb(0x31_627B),
                rgb(0xAE_3149),
            ],
            clip: rgb(0x24_59A9),
            marker: rgb(0x87_348D),
            crossfade: rgb(0x1F_4886),
            playhead: rgb(0xAD_4000),
            snap: rgb(0x00_6464),
            retime: rgb(0x90_5500),

            ..Self::dark_studio()
        }
    }

    /// Bright marks and strong separators on near-black surfaces.
    pub const fn high_contrast() -> Self {
        Self {
            canvas: rgb(0x00_0000),
            header: rgb(0x0B_0D12),
            row: rgb(0x08_090C),
            alternate_row: rgb(0x18_1C24),
            group_row: rgb(0x28_2D38),
            selected_row: rgb(0x14_4068),
            border: rgb(0x78_879B),
            grid: rgb(0xA2_B0C4),
            text: rgb(0xFF_FFFF),
            muted_text: rgb(0xDB_E5F4),
            curve_colors: [
                rgb(0x52_FFC5),
                rgb(0x74_CFFF),
                rgb(0xD3_B4FF),
                rgb(0xFF_DE65),
                rgb(0xBB_E5FF),
                rgb(0xFF_929C),
            ],
            clip: rgb(0x82_BAFF),
            marker: rgb(0xF8_A9FF),
            crossfade: rgb(0xDB_F1FF),
            playhead: rgb(0xFF_B342),
            snap: rgb(0x4C_FFF6),
            retime: rgb(0xFF_F46D),

            ..Self::dark_studio()
        }
    }

    /// Dark studio palette for both full timelines and inline curve previews.
    pub const fn dark_studio() -> Self {
        Self {
            canvas: rgb(0x16_181D),
            header: rgb(0x1E_2128),
            row: rgb(0x19_1C22),
            alternate_row: rgb(0x1D_2027),
            group_row: rgb(0x25_2932),
            selected_row: rgb(0x2A_3541),
            border: rgb(0x34_3A46),
            grid: rgb(0x66_7183),
            text: rgb(0xEB_EDF2),
            muted_text: rgb(0xA8_B2C1),
            curve_colors: [
                rgb(0x6B_D7B5),
                rgb(0x7A_AFFF),
                rgb(0xC0_A4F8),
                rgb(0xF6_C579),
                rgb(0x8A_A7BD),
                rgb(0xF5_9A9B),
            ],
            clip: rgb(0x71_9AFE),
            marker: rgb(0xDE_9CF1),
            crossfade: rgb(0xA9_C9FF),
            playhead: rgb(0xFF_9E3D),
            snap: rgb(0x4C_E0D2),
            retime: rgb(0xF5_C451),
            marquee: rgba(111, 161, 250, 42),
        }
    }

    pub(crate) fn curve(self, token: u32) -> Color {
        self.curve_colors[token as usize % self.curve_colors.len()]
    }

    pub(crate) fn track(self, row: VisibleTrackRow) -> Color {
        match row.kind {
            VisibleTrackKind::Clip => self.clip,
            VisibleTrackKind::Marker => self.marker,
            VisibleTrackKind::Group => self.muted_text,
            _ => self.curve(row.color_token),
        }
    }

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

pub(crate) const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::new(
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    )
}

pub(crate) const fn rgb(hex: u32) -> Color {
    rgba((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255)
}

pub(crate) fn alpha(color: Color, factor: f32) -> Color {
    Color::new(
        color.r,
        color.g,
        color.b,
        (color.a * factor.clamp(0.0, 1.0)).clamp(0.0, 1.0),
    )
}
