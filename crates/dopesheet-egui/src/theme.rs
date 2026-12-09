use dopesheet::view::{VisibleTrackKind, VisibleTrackRow};
use egui::{Color32, Context, Stroke, Visuals};

/// Studio palette shared by the timeline, outliner, and inline curve controls.
#[derive(Clone, Copy, Debug)]
pub struct TimelineTheme {
    pub canvas: Color32,
    pub header: Color32,
    pub row: Color32,
    pub alternate_row: Color32,
    pub group_row: Color32,
    pub selected_row: Color32,
    pub border: Color32,
    pub grid: Color32,
    pub text: Color32,
    pub muted_text: Color32,
    pub curve_colors: [Color32; 6],
    pub clip: Color32,
    pub marker: Color32,
    pub crossfade: Color32,
    pub playhead: Color32,
    pub snap: Color32,
    pub retime: Color32,
    pub marquee: Color32,
    pub modifier: Color32,
}

impl TimelineTheme {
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
            marquee: Color32::from_rgba_premultiplied(18, 27, 41, 42),
            modifier: rgb(0xB9_A4E8),
        }
    }

    /// Applies matching colors to ordinary egui widgets in a host-owned context.
    /// The timeline painter itself always uses the supplied theme.
    pub fn apply_visuals(self, ctx: &Context) {
        let mut visuals = Visuals::dark();
        visuals.override_text_color = Some(self.text);
        visuals.panel_fill = self.header;
        visuals.window_fill = self.header;
        visuals.extreme_bg_color = self.canvas;
        visuals.faint_bg_color = self.row;
        visuals.selection.bg_fill = self.selected_row;
        visuals.selection.stroke = Stroke::new(1.0_f32, self.snap);
        visuals.widgets.noninteractive.bg_fill = self.header;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.border);
        visuals.widgets.inactive.bg_fill = self.group_row;
        visuals.widgets.inactive.weak_bg_fill = self.group_row;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.border);
        visuals.widgets.hovered.bg_fill = self.selected_row;
        visuals.widgets.hovered.weak_bg_fill = self.selected_row;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.grid);
        visuals.widgets.active.bg_fill = self.selected_row;
        visuals.widgets.active.weak_bg_fill = self.selected_row;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.snap);
        ctx.set_visuals(visuals);
    }

    pub(crate) fn curve(self, token: u32) -> Color32 {
        self.curve_colors[token as usize % self.curve_colors.len()]
    }

    pub(crate) fn track(self, row: VisibleTrackRow) -> Color32 {
        match row.kind {
            VisibleTrackKind::Clip => self.clip,
            VisibleTrackKind::Marker => self.marker,
            VisibleTrackKind::Group => self.muted_text,
            _ => self.curve(row.color_token),
        }
    }

    pub(crate) fn row_color(self, row: VisibleTrackRow, ruler: f32, scroll: f32) -> Color32 {
        if row.selected {
            self.selected_row
        } else if row.kind == VisibleTrackKind::Group {
            self.group_row
        } else if (((row.row_y_px - ruler + scroll) / row.height_px).round() as i64) % 2 == 0 {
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

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub(crate) fn alpha(color: Color32, strength: f32) -> Color32 {
    color.gamma_multiply(strength.clamp(0.0, 1.0))
}
