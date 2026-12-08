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

    pub(crate) fn row_color(
        self,
        row: VisibleTrackRow,
        row_height: f32,
        ruler_height: f32,
        scroll: f32,
    ) -> Color {
        if row.selected {
            self.selected_row
        } else if row.kind == VisibleTrackKind::Group {
            self.group_row
        } else if (((row.row_y_px - ruler_height + scroll) / row_height).round() as i64) % 2 == 0 {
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
