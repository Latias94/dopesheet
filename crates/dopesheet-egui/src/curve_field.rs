use dopesheet::curve::{Interpolation, KeyTangent, TangentMode};
use dopesheet::error::Result;
use dopesheet::model::{CurveKey, CurveTrack, TrackKind};
use dopesheet::nle::PlanResult;
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::view::{
    TimelineViewSnapshot, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode, build_view_snapshot,
};
use dopesheet::{DocId, DopesheetWorkspace, FLICKS_PER_SECOND, Tick, TrackId};
use egui::{Id, Rect, Sense, Ui, Vec2, Window, vec2};

use crate::draw::Canvas;
use crate::{TimelineTheme, TimelineWidget};

const START: Tick = Tick::ZERO;
const END: Tick = Tick(FLICKS_PER_SECOND);

/// Built-in one-second curves for parameter editing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CurvePreset {
    Linear,
    #[default]
    EaseInOut,
    Overshoot,
    Constant,
    /// Restores the authored keys supplied to the constructor.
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
        let end = KeyTangent {
            in_dv: if self == Self::Overshoot { 0.82 } else { 0.0 },
            ..tangent
        };
        [
            CurveKey::new(START, 0.0, tangent),
            CurveKey::new(END, 1.0, end),
        ]
    }
}

/// Sizes in egui logical points, and the palette for the field and popup graph.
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

/// Self-contained scalar F-Curve parameter with an inline preview and popup editor.
#[derive(Debug)]
pub struct CurveField {
    workspace: DopesheetWorkspace,
    track: TrackId,
    initial_keys: Vec<CurveKey>,
    preview: TimelineViewSnapshot,
    preview_viewport: Viewport2D,
    editor: TimelineWidget,
    open: bool,
}

impl CurveField {
    pub fn new(doc_id: DocId, preset: CurvePreset) -> Result<Self> {
        let mut curve = CurveTrack::default();
        for key in preset.keys() {
            curve.insert_key(key)?;
        }
        Self::from_curve(doc_id, curve)
    }

    pub fn from_curve(doc_id: DocId, curve: CurveTrack) -> Result<Self> {
        let initial_keys = curve
            .dense_to_key()
            .iter()
            .filter_map(|&id| curve.key(id))
            .collect();
        let viewport = curve_viewport(&curve);
        let mut workspace = DopesheetWorkspace::new(doc_id, viewport);
        workspace.session_mut().snap_config.enabled_time = false;
        workspace.session_mut().snap_config.enabled_value = false;
        let track = workspace
            .doc_mut()
            .add_track(None, TrackKind::Curve(curve))?;
        let mut editor = TimelineWidget::new();
        editor.config.track_header_width = 0.0;
        Ok(Self {
            workspace,
            track,
            initial_keys,
            preview: TimelineViewSnapshot::default(),
            preview_viewport: viewport,
            editor,
            open: false,
        })
    }

    /// Committed scalar curve, ready for sampling or copying into a host property.
    pub fn curve(&self) -> Result<&CurveTrack> {
        self.workspace.doc().curve_track(self.track)
    }

    /// Replaces the authored keys in a single transaction.
    pub fn apply_preset(&mut self, preset: CurvePreset) -> PlanResult<()> {
        self.editor.cancel_input(&mut self.workspace)?;
        let keys = preset.keys();
        let keys = if preset == CurvePreset::Reset {
            self.initial_keys.as_slice()
        } else {
            &keys
        };
        let curve = self.curve()?;
        if !curve
            .dense_to_key()
            .iter()
            .filter_map(|&key| curve.key(key))
            .eq(keys.iter().copied())
        {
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
            let delta = EditDelta::new(self.workspace.doc(), ops);
            self.workspace.apply_edit(&delta, "Curve preset")?;
        }
        self.fit_curve()?;
        Ok(())
    }

    /// Draws the preview and opens its floating graph editor on click. Returns `true`
    /// for a committed edit, including Undo and Redo inside the editor.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        label: &str,
        config: &CurveFieldConfig,
    ) -> PlanResult<bool> {
        let head = self.workspace.doc().history_head();
        let id = ui.make_persistent_id(("curve-field", label, self.workspace.doc().instance_id()));
        ui.label(label);
        let size = vec2(
            config.preview_size[0].min(ui.available_width()).max(1.0),
            config.preview_size[1].max(1.0),
        );
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let was_open = self.open;
        if response.clicked() {
            self.open = !self.open;
        }
        let hovered = response.hovered();
        response.on_hover_text("Open curve editor");
        if self.open {
            self.show_popup(ui, label, id, rect, config)?;
        }
        if was_open && !self.open {
            self.editor.cancel_input(&mut self.workspace)?;
        }
        let changed = self.workspace.doc().history_head() != head;
        if changed {
            self.preview_viewport = curve_viewport(self.curve()?);
        }
        self.draw_preview(ui, rect, hovered, &config.theme)?;
        Ok(changed)
    }

    /// Closes the editor and releases any active gesture.
    pub fn close(&mut self) -> PlanResult<()> {
        self.open = false;
        self.editor.cancel_input(&mut self.workspace)
    }

    fn show_popup(
        &mut self,
        ui: &Ui,
        label: &str,
        id: Id,
        rect: Rect,
        config: &CurveFieldConfig,
    ) -> PlanResult<()> {
        let mut open = self.open;
        let size = vec2(
            config.editor_size[0].max(1.0),
            config.editor_size[1].max(1.0),
        );
        let output = Window::new(format!("{label} editor"))
            .id(id)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(rect.left_bottom())
            .default_width(size.x)
            .show(ui.ctx(), |ui| -> PlanResult<()> {
                ui.horizontal_wrapped(|ui| -> PlanResult<()> {
                    for (name, preset) in [
                        ("Linear", CurvePreset::Linear),
                        ("Ease In/Out", CurvePreset::EaseInOut),
                        ("Overshoot", CurvePreset::Overshoot),
                        ("Constant", CurvePreset::Constant),
                        ("Reset", CurvePreset::Reset),
                    ] {
                        if ui.button(name).clicked() {
                            self.apply_preset(preset)?;
                        }
                    }
                    if ui
                        .add_enabled(self.workspace.can_undo(), egui::Button::new("Undo"))
                        .clicked()
                    {
                        self.editor.cancel_input(&mut self.workspace)?;
                        self.workspace.undo()?;
                        self.fit_curve()?;
                    }
                    if ui
                        .add_enabled(self.workspace.can_redo(), egui::Button::new("Redo"))
                        .clicked()
                    {
                        self.editor.cancel_input(&mut self.workspace)?;
                        self.workspace.redo()?;
                        self.fit_curve()?;
                    }
                    Ok(())
                })
                .inner?;
                self.editor.config.theme = config.theme;
                self.editor.show_canvas(ui, &mut self.workspace, size)?;
                Ok(())
            });
        self.open = open;
        if let Some(output) = output
            && let Some(result) = output.inner
        {
            result?;
        }
        Ok(())
    }

    fn fit_curve(&mut self) -> Result<()> {
        self.preview_viewport = curve_viewport(self.curve()?);
        self.workspace.session_mut().viewport = self.preview_viewport;
        Ok(())
    }

    fn draw_preview(
        &mut self,
        ui: &Ui,
        rect: Rect,
        hovered: bool,
        theme: &TimelineTheme,
    ) -> Result<()> {
        let plot = rect.shrink2(Vec2::new(10.0, 6.0));
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(
            rect,
            5,
            if hovered || self.open {
                theme.selected_row
            } else {
                theme.border
            },
        );
        if !plot.is_positive() {
            return Ok(());
        }
        painter.rect_filled(rect.shrink(1.0), 4, theme.canvas);
        let mut viewport = self.preview_viewport;
        viewport.layout.ruler_height_px = 0.0;
        viewport.layout.header_width_px = 0.0;
        viewport.canvas_px = (plot.width(), plot.height());
        let read = self.workspace.session().read_view();
        build_view_snapshot(
            self.workspace.doc_mut(),
            read,
            &viewport,
            &ViewOverlayInput::default(),
            &mut self.preview,
        )?;
        let painter = painter.with_clip_rect(plot);
        let graph = Canvas {
            painter: &painter,
            origin: plot.min,
            theme,
        };
        for i in 1..4 {
            let x = plot.width() * i as f32 / 4.0;
            graph.line([x, 0.0], [x, plot.height()], theme.group_row, 1.0);
        }
        graph.line(
            [0.0, plot.height() * 0.5],
            [plot.width(), plot.height() * 0.5],
            theme.group_row,
            1.0,
        );
        graph.curves(&self.preview);
        Ok(())
    }
}

fn curve_viewport(curve: &CurveTrack) -> Viewport2D {
    let min_tick = curve.times().first().copied().unwrap_or(START);
    let max_tick = curve.times().last().copied().unwrap_or(END);
    let (min, max) = curve
        .values()
        .iter()
        .fold((0.0_f64, 1.0_f64), |(min, max), &value| {
            (min.min(value), max.max(value))
        });
    Viewport2D {
        time_min: min_tick.into(),
        time_spanned: (max_tick.diff_i128(min_tick) as f64).max(1.0),
        value_min: min - 0.15,
        value_max: max + 0.32,
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ..Viewport2D::default()
    }
}
