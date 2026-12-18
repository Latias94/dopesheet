use dear_imgui_rs::Ui;
use dopesheet::curve::{Interpolation, KeyTangent, TangentMode};
use dopesheet::error::Result;
use dopesheet::model::{CurveKey, CurveTrack, TrackKind};
use dopesheet::nle::PlanResult;
use dopesheet::time::{FLICKS_PER_SECOND, Tick};
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::view::{
    TimelineViewSnapshot, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode, build_view_snapshot,
};
use dopesheet::{DocId, DopesheetWorkspace, TrackId};

use crate::draw::Canvas;
use crate::view_access::ViewAccess;
use crate::{TimelineTheme, TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput};

const START: Tick = Tick::ZERO;
const END: Tick = Tick(FLICKS_PER_SECOND);

/// Built-in one-second curves for seeding an inspector field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CurvePreset {
    Linear,
    #[default]
    EaseInOut,
    Overshoot,
    Constant,
    /// Restores the curve supplied to the constructor.
    Reset,
}

impl CurvePreset {
    fn keys(self) -> [CurveKey; 2] {
        let interpolation = match self {
            Self::Linear => Interpolation::Linear,
            Self::Constant => Interpolation::Constant,
            _ => Interpolation::CubicBezier,
        };
        let tangent = KeyTangent {
            interpolation,
            tangent_mode: TangentMode::Free,
            in_dt: -(FLICKS_PER_SECOND as f64) / 3.0,
            out_dt: FLICKS_PER_SECOND as f64 / 3.0,
            ..KeyTangent::default()
        };
        let end_tangent = KeyTangent {
            in_dv: if self == Self::Overshoot { 0.82 } else { 0.0 },
            ..tangent
        };
        [
            CurveKey::new(START, 0.0, tangent),
            CurveKey::new(END, 1.0, end_tangent),
        ]
    }
}

/// Pixel sizes and palette for the inline preview and popup graph.
#[derive(Clone, Copy, Debug)]
pub struct CurveFieldConfig {
    pub preview_size: [f32; 2],
    pub editor_size: [f32; 2],
    pub theme: TimelineTheme,
}

impl Default for CurveFieldConfig {
    fn default() -> Self {
        Self {
            preview_size: [200.0, 62.0],
            editor_size: [396.0, 234.0],
            theme: TimelineTheme::default(),
        }
    }
}

/// Self-contained curve inspector with live preview and a transactional graph editor.
#[derive(Debug)]
pub struct CurveField {
    ws: DopesheetWorkspace,
    track: TrackId,
    initial_keys: Vec<CurveKey>,
    preview: TimelineViewSnapshot,
    viewport: Viewport2D,
    editor: TimelineWidget,
    was_open: bool,
}

impl CurveField {
    /// Creates an inspector initialized from a built-in preset.
    pub fn new(doc_id: DocId, preset: CurvePreset) -> Result<Self> {
        let mut track = CurveTrack::default();
        for key in preset.keys() {
            track.insert_key(key)?;
        }
        Self::from_curve(doc_id, track)
    }

    /// Creates an inspector for an existing scalar curve.
    pub fn from_curve(doc_id: DocId, track: CurveTrack) -> Result<Self> {
        let initial_keys = track
            .dense_to_key()
            .iter()
            .filter_map(|&id| track.key(id))
            .collect();
        let start = track.times().first().copied().unwrap_or(START);
        let end = track.times().last().copied().unwrap_or(END);
        let span = (end.diff_i128(start) as f64).max(1.0);
        let (min, max) = track
            .values()
            .iter()
            .fold((0.0_f64, 1.0_f64), |(min, max), &value| {
                (min.min(value), max.max(value))
            });
        let viewport = Viewport2D {
            time_min: start.into(),
            time_spanned: span,
            value_min: min - 0.15,
            value_max: max + 0.32,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let mut ws = DopesheetWorkspace::new(doc_id, viewport);
        ws.session_mut().snap_config.enabled_time = false;
        ws.session_mut().snap_config.enabled_value = false;
        let track = ws.doc_mut().add_track(None, TrackKind::Curve(track))?;
        Ok(Self {
            ws,
            track,
            initial_keys,
            preview: TimelineViewSnapshot::default(),
            viewport,
            editor: TimelineWidget::new(),
            was_open: false,
        })
    }

    /// Returns the committed curve for sampling or copying into a host property.
    pub fn curve(&self) -> Result<&CurveTrack> {
        self.ws.doc().curve_track(self.track)
    }

    /// Replaces the authored keys in a single undoable edit.
    pub fn apply_preset(&mut self, preset: CurvePreset) -> PlanResult<()> {
        self.editor.cancel_input(&mut self.ws)?;
        let curve = self.curve()?;
        let default_keys = preset.keys();
        let keys = if preset == CurvePreset::Reset {
            &self.initial_keys[..]
        } else {
            &default_keys[..]
        };
        let ops = curve
            .dense_to_key()
            .iter()
            .map(|&id| EditOp::RemoveCurveKey {
                track: self.track,
                id,
            })
            .chain(keys.iter().map(|&key| EditOp::InsertCurveKey {
                track: self.track,
                key,
            }))
            .collect();
        let delta = EditDelta::new(self.ws.doc(), ops);
        self.ws.apply_edit(&delta, "Curve preset")?;
        let viewport = if preset == CurvePreset::Reset {
            self.viewport
        } else {
            Viewport2D {
                time_min: START.into(),
                time_spanned: FLICKS_PER_SECOND as f64,
                value_min: -0.15,
                value_max: 1.32,
                ..self.viewport
            }
        };
        self.ws.session_mut().viewport = viewport;
        Ok(())
    }

    /// Draws a named preview and opens the editor on click. Returns `true` for a committed edit.
    pub fn show(&mut self, ui: &Ui, label: &str, config: &CurveFieldConfig) -> PlanResult<bool> {
        let _id = ui.push_id(label);
        let head = self.ws.doc().history_head();
        ui.text(label);
        let size = config
            .preview_size
            .map(|side| if side.is_finite() { side.max(1.0) } else { 1.0 });
        let origin = ui.cursor_screen_pos();
        if ui.invisible_button("##preview", size) {
            ui.open_popup("Curve editor");
        }
        let hovered = ui.is_item_hovered();
        let open = if let Some(_popup) = ui.begin_popup("Curve editor") {
            ui.text(label);
            for (index, (name, preset)) in [
                ("Linear", CurvePreset::Linear),
                ("Ease In/Out", CurvePreset::EaseInOut),
                ("Overshoot", CurvePreset::Overshoot),
                ("Constant", CurvePreset::Constant),
                ("Reset", CurvePreset::Reset),
            ]
            .into_iter()
            .enumerate()
            {
                if index > 0 {
                    ui.same_line();
                }
                if ui.button(name) {
                    self.apply_preset(preset)?;
                }
            }
            let theme = TimelineWidgetConfig {
                theme: config.theme,
                track_header_width: 0.0,
                ..TimelineWidgetConfig::default()
            };
            self.editor.show_canvas(
                ui,
                &mut ViewAccess::Workspace(&mut self.ws),
                config.editor_size,
                &theme,
                None,
                &mut TimelineWidgetOutput::default(),
            )?;
            true
        } else {
            false
        };
        if self.was_open && !open {
            self.editor.cancel_input(&mut self.ws)?;
        }
        self.was_open = open;
        self.draw_preview(ui, origin, size, hovered, &config.theme)?;
        Ok(self.ws.doc().history_head() != head)
    }

    fn draw_preview(
        &mut self,
        ui: &Ui,
        origin: [f32; 2],
        [width, height]: [f32; 2],
        hovered: bool,
        theme: &TimelineTheme,
    ) -> Result<()> {
        let mut viewport = self.viewport;
        viewport.layout.ruler_height_px = 0.0;
        viewport.canvas_px = ((width - 20.0).max(1.0), (height - 12.0).max(1.0));
        let (w, h) = viewport.canvas_px;
        let view = self.ws.session().read_view();
        build_view_snapshot(
            self.ws.doc_mut(),
            view,
            &viewport,
            &ViewOverlayInput::default(),
            &mut self.preview,
        )?;
        ui.with_window_draw_list(|draw| {
            let panel = Canvas {
                draw,
                origin,
                theme,
            };
            let _clip = draw.push_clip_rect(origin, panel.point([width, height]), true);
            panel.fill(
                [0.0, 0.0],
                [width, height],
                if hovered {
                    theme.group_row
                } else {
                    theme.border
                },
                5.0,
            );
            if width > 2.0 && height > 2.0 {
                panel.fill([1.0, 1.0], [width - 1.0, height - 1.0], theme.canvas, 4.0);
            }
            let plot = Canvas {
                origin: panel.point([10.0, 6.0]),
                ..panel
            };
            for index in 1..4 {
                let x = w * index as f32 / 4.0;
                plot.line([x, 0.0], [x, h], theme.header, 1.0);
            }
            plot.line([0.0, h * 0.5], [w, h * 0.5], theme.header, 1.0);
            plot.curves(&self.preview);
        });
        Ok(())
    }
}
