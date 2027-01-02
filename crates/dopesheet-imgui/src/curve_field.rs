use dear_imgui_rs::Ui;
use dopesheet::curve::{Interpolation, KeyTangent, TangentMode};
use dopesheet::error::Result;
use dopesheet::interaction::plan_replace_curve_keys;
use dopesheet::model::{CurveKey, CurveTrack, TrackKind, UnitTag};
use dopesheet::nle::PlanResult;
use dopesheet::studio::{CurveFieldSpec, format_curve_value};
use dopesheet::time::{FLICKS_PER_SECOND, Tick};
use dopesheet::view::{TimelineViewSnapshot, ViewOverlayInput, Viewport2D, build_view_snapshot};
use dopesheet::{DocId, DopesheetWorkspace, TrackId};

use crate::draw::Canvas;
use crate::{
    StackLabel, TimelineTheme, TimelineWidget, TimelineWidgetConfig, TimelineWidgetOutput,
};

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

/// Pixel sizes, unit metadata, and palette for the inline preview and popup graph.
#[derive(Clone, Copy, Debug)]
pub struct CurveFieldConfig {
    pub preview_size: [f32; 2],
    pub editor_size: [f32; 2],
    pub theme: TimelineTheme,
    pub unit: UnitTag,
}

impl Default for CurveFieldConfig {
    fn default() -> Self {
        Self {
            preview_size: [200.0, 62.0],
            editor_size: [396.0, 234.0],
            theme: TimelineTheme::default(),
            unit: UnitTag::Normalized01,
        }
    }
}

impl CurveFieldConfig {
    /// Returns the headless [`CurveFieldSpec`] for [`Self::unit`].
    #[inline]
    pub const fn spec(&self) -> CurveFieldSpec {
        CurveFieldSpec::for_unit(self.unit)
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
    initial_viewport: Viewport2D,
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
        let viewport = Viewport2D::for_curve_field(&track)?;
        let mut ws = DopesheetWorkspace::try_new(doc_id, viewport)?;
        ws.session_mut().snap_config.enabled_time = false;
        ws.session_mut().snap_config.enabled_value = false;
        let track = ws.doc_mut().add_track(None, TrackKind::Curve(track))?;
        Ok(Self {
            ws,
            track,
            initial_keys,
            preview: TimelineViewSnapshot::default(),
            viewport,
            initial_viewport: viewport,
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

        let default_keys = preset.keys();
        let keys = if preset == CurvePreset::Reset {
            &self.initial_keys[..]
        } else {
            &default_keys[..]
        };
        let plan = plan_replace_curve_keys(self.ws.doc(), self.track, keys)?;
        self.ws.apply_outcome(plan, "Curve preset")?;
        let viewport = if preset == CurvePreset::Reset {
            self.initial_viewport
        } else {
            Viewport2D {
                time_min: START.into(),
                time_spanned: FLICKS_PER_SECOND as f64,
                value_min: -0.15,
                value_max: 1.32,
                ..self.viewport
            }
        };
        self.viewport = viewport;
        self.ws.session_mut().viewport = viewport;
        Ok(())
    }

    /// Draws a named preview and opens the editor on click. Returns `true` for a committed edit.
    pub fn show(&mut self, ui: &Ui, label: &str, config: &CurveFieldConfig) -> PlanResult<bool> {
        let _id = ui.push_id(label);
        let head = self.ws.doc().history_head();
        ui.text(label);
        if let Ok(curve) = self.ws.doc().curve_track(self.track)
            && let Some(&last_val) = curve.values().last()
        {
            let mut val_buf = StackLabel::<48>::new();
            format_curve_value(last_val, config.unit, &mut val_buf);
            ui.same_line();
            ui.text_disabled(val_buf.as_str());
        }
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
                show_range_bars: false,
                ..TimelineWidgetConfig::default()
            };
            self.editor.show_canvas(
                ui,
                &mut self.ws.editor(),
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_preset_keeps_ids_history_and_redo_and_reset_restores_preview() {
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(Tick(-30), -3., KeyTangent::default()))
            .unwrap();
        let mut field = CurveField::from_curve(DocId(35), curve).unwrap();
        let initial = field.viewport;
        field.apply_preset(CurvePreset::Linear).unwrap();
        let ids = field.curve().unwrap().dense_to_key().to_vec();
        assert_ne!(field.viewport, initial);
        assert_eq!(field.viewport, field.ws.session().viewport);
        field.apply_preset(CurvePreset::Overshoot).unwrap();
        field.ws.undo().unwrap().unwrap();
        let head = field.ws.stamp();
        field.apply_preset(CurvePreset::Linear).unwrap();
        assert_eq!(field.ws.stamp(), head);
        assert_eq!(field.curve().unwrap().dense_to_key(), ids);
        assert!(field.ws.can_redo());
        field.apply_preset(CurvePreset::Reset).unwrap();
        assert_eq!(field.viewport, initial);
        assert_eq!(field.ws.session().viewport, initial);
    }
}

#[test]
fn extreme_field_bounds_are_fallible_and_keep_endpoint_keys_visible() {
    let open = |points: &[(Tick, f64)]| {
        let mut curve = CurveTrack::default();
        for &(tick, value) in points {
            curve
                .insert_key(CurveKey::new(tick, value, KeyTangent::default()))
                .unwrap();
        }
        CurveField::from_curve(DocId(55), curve)
    };
    for tick in [Tick::MIN, Tick::MAX] {
        for value in [-f64::MAX, f64::MAX] {
            let field = open(&[(tick, value)]).unwrap();
            let viewport = field.viewport;
            assert!(
                viewport.time_min <= tick.into() && viewport.time_max().unwrap() >= tick.into()
            );
        }
    }
    assert!(open(&[(Tick::MIN, 0.), (Tick::MAX, 1.)]).is_err());
    assert!(open(&[(Tick(0), -f64::MAX), (Tick(1), f64::MAX)]).is_err());
}
