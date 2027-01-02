use super::{
    WasmStudio,
    abi::{checked_u8, js_error},
    json::JsonWriter,
};
use dopesheet::model::{TimelineDoc, TrackFlags, TrackKind};
use dopesheet::studio::ViewportBarsController;
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{TimeRangeBar, ValueRangeBar, ViewMode, Viewport2D, YAxisMode};
use dopesheet::{
    CoreError, DenseCurveOutput, RangeBarConfig, RangeBarGeometry, Tick, TickReal, TimeBounds,
    TimeRangeDrag, ValueRangeDrag,
};
use wasm_bindgen::prelude::*;

/// Wrapper over [`ViewportBarsController`] that computes domains/interactivity via the canonical
/// headless controller and routes active drag mutations cleanly through `MultiViewHost`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct StudioViewportBars {
    controller: ViewportBarsController,
    time_drag: Option<(TimeRangeDrag, TickReal)>,
    value_drag: Option<(ValueRangeDrag, f64)>,
}

impl StudioViewportBars {
    pub(super) const fn new() -> Self {
        Self {
            controller: ViewportBarsController::new(),
            time_drag: None,
            value_drag: None,
        }
    }

    pub(super) fn pointer_up_time_bar(&mut self) -> bool {
        self.time_drag.take().is_some()
    }

    pub(super) fn pointer_up_value_bar(&mut self) -> bool {
        self.value_drag.take().is_some()
    }
}

#[wasm_bindgen]
impl WasmStudio {
    /// Resizes the canvas in logical CSS pixels while preserving the active `YAxisMode` (P2-13).
    pub fn resize(&mut self, width_px: f32, height_px: f32) -> Result<(), JsValue> {
        self.mutate(|studio| {
            if ![width_px, height_px]
                .into_iter()
                .all(|px| px.is_finite() && px > 0.0)
            {
                return Err(js_error(CoreError::NonFiniteOrOutOfDomain("canvas size")));
            }
            studio
                .workspace
                .mutate_viewport(|viewport| {
                    viewport.canvas_px = (width_px, height_px);
                    if matches!(viewport.mode, ViewMode::Split { .. }) {
                        viewport.mode = split_mode(*viewport);
                    }
                })
                .map_err(js_error)?;
            Ok(())
        })
    }

    pub fn fit_all(&mut self) -> Result<(), JsValue> {
        self.mutate(|studio| {
            studio.cancel_interaction()?;
            studio.fit_document().map_err(js_error)?;
            Ok(())
        })
    }

    pub fn frame_selection(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio.cancel_interaction()?;
            studio.workspace.frame_selection().map_err(js_error)
        })
    }

    /// Sets Dope Sheet (0), Graph (1), or Split (2) mode, preserving the current `YAxisMode`.
    pub fn set_view_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let viewport = studio.workspace.session().viewport;
            let y_mode = current_y_axis_mode(viewport.mode);
            let mode = match checked_u8(mode)? {
                0 => ViewMode::DopeSheet,
                1 => ViewMode::GraphEditor { y_mode },
                2 => split_mode(viewport),
                _ => return Err(js_error(CoreError::NonFiniteOrOutOfDomain("view mode"))),
            };
            studio.workspace.set_view_mode(mode).map_err(js_error)?;
            Ok(())
        })
    }

    /// Sets Graph Editor Y-axis mode: `0` = Raw, `1` = Normalized, `2` = `GroupedByUnit`.
    pub fn set_y_axis_mode(&mut self, mode: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let y_mode = match checked_u8(mode)? {
                0 => YAxisMode::Raw,
                1 => YAxisMode::Normalized,
                2 => YAxisMode::GroupedByUnit,
                _ => return Err(js_error(CoreError::NonFiniteOrOutOfDomain("y axis mode"))),
            };
            let current = studio.workspace.session().viewport.mode;
            let next = match current {
                ViewMode::GraphEditor { .. } => ViewMode::GraphEditor { y_mode },
                ViewMode::Split { split_ratio, .. } => ViewMode::Split {
                    split_ratio,
                    y_mode,
                },
                ViewMode::DopeSheet | _ => return Ok(false),
            };
            studio.workspace.set_view_mode(next).map_err(js_error)
        })
    }

    /// Returns Graph Editor Y-axis mode: `0` = Raw, `1` = Normalized, `2` = `GroupedByUnit`.
    pub fn y_axis_mode(&self) -> u8 {
        match current_y_axis_mode(self.workspace.session().viewport.mode) {
            YAxisMode::Normalized => 1,
            YAxisMode::GroupedByUnit => 2,
            YAxisMode::Raw | _ => 0,
        }
    }

    /// Sets Seconds (0), Frames (1), SMPTE (2), or Musical (3) ruler labels.
    pub fn set_ruler_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => RulerMode::Seconds,
                1 => RulerMode::Frames,
                2 => RulerMode::Smpte {
                    drop_frame: studio
                        .workspace
                        .doc()
                        .timebase()
                        .frame_rate
                        .to_smpte(0, true)
                        .is_ok(),
                },
                3 => RulerMode::Musical,
                _ => return Err(js_error(CoreError::NonFiniteOrOutOfDomain("ruler mode"))),
            };
            studio.workspace.set_ruler_mode(mode).map_err(js_error)?;
            Ok(())
        })
    }

    /// Returns primary ruler mode: `0` = Seconds, `1` = Frames, `2` = SMPTE, `3` = Musical.
    pub fn ruler_mode(&self) -> u8 {
        encode_primary_ruler_mode(self.workspace.session().viewport.ruler_mode)
    }

    /// Sets optional secondary ruler strip mode:
    /// `0` = None, `1` = Frames, `2` = Timecode (SMPTE), `3` = Seconds, `4` = Beats (Musical).
    pub fn set_secondary_ruler_mode(&mut self, mode: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => None,
                1 => Some(RulerMode::Frames),
                2 => Some(RulerMode::Smpte {
                    drop_frame: studio
                        .workspace
                        .doc()
                        .timebase()
                        .frame_rate
                        .to_smpte(0, true)
                        .is_ok(),
                }),
                3 => Some(RulerMode::Seconds),
                4 => Some(RulerMode::Musical),
                _ => {
                    return Err(js_error(CoreError::NonFiniteOrOutOfDomain(
                        "secondary ruler mode",
                    )));
                }
            };
            studio
                .workspace
                .set_secondary_ruler_mode(mode)
                .map_err(js_error)
        })
    }

    /// Returns secondary ruler mode: `0` = None, `1` = Frames, `2` = Timecode, `3` = Seconds, `4` = Beats.
    pub fn secondary_ruler_mode(&self) -> u8 {
        encode_secondary_ruler_mode(self.workspace.session().viewport.secondary_ruler_mode)
    }

    pub fn ruler_height_px(&self) -> f32 {
        self.workspace.session().viewport.layout.ruler_height_px
    }

    pub fn secondary_ruler_height_px(&self) -> f32 {
        self.workspace
            .session()
            .viewport
            .secondary_ruler_height_px()
    }

    pub fn effective_ruler_height_px(&self) -> f32 {
        self.workspace
            .session()
            .viewport
            .effective_ruler_height_px()
    }

    pub fn pinned_rows_height_px(&self) -> f32 {
        self.workspace.snapshot().pinned_rows_height_px
    }

    pub fn dopesheet_bottom_px(&self) -> Option<f32> {
        self.workspace
            .session()
            .viewport
            .pane_y_ranges()
            .dopesheet
            .map(|(_, bottom)| bottom)
    }

    pub fn graph_top_px(&self) -> Option<f32> {
        self.workspace
            .session()
            .viewport
            .pane_y_ranges()
            .graph
            .map(|(top, _)| top)
    }

    pub fn graph_value_min(&self) -> f64 {
        self.workspace.session().viewport.value_min
    }

    pub fn graph_value_max(&self) -> f64 {
        self.workspace.session().viewport.value_max
    }
}

impl WasmStudio {
    pub(super) fn fit_document(&mut self) -> dopesheet::Result<()> {
        let viewport = fit_values(self.workspace.doc(), self.workspace.session().viewport)?;
        self.workspace.frame_all()?;
        let framed = &mut self.workspace.session_mut().viewport;
        framed.value_min = viewport.value_min;
        framed.value_max = viewport.value_max;
        framed.scroll_y_px = 0.;
        Ok(())
    }
}

pub(super) const fn current_y_axis_mode(mode: ViewMode) -> YAxisMode {
    match mode {
        ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
        ViewMode::DopeSheet | _ => YAxisMode::Raw,
    }
}

pub(super) fn fit_values(
    doc: &TimelineDoc,
    mut viewport: Viewport2D,
) -> dopesheet::Result<Viewport2D> {
    let mut min = -1.0_f64;
    let mut max = 1.0_f64;
    for (id, track) in doc.tracks() {
        if let TrackKind::Curve(curve) = track.kind()
            && !track.properties().flags.contains(TrackFlags::HIDDEN)
            && !doc.ancestors_of(id).any(|parent| {
                doc.track(parent)
                    .is_some_and(|t| t.properties().flags.contains(TrackFlags::HIDDEN))
            })
        {
            for &value in curve.values() {
                min = min.min(value);
                max = max.max(value);
            }
        }
    }
    let pad = (max / 2.0 - min / 2.0) * 0.22;
    viewport.value_min = (min - pad).max(-f64::MAX);
    viewport.value_max = (max + pad).min(f64::MAX);
    viewport.scroll_y_px = 0.;
    viewport.validate_for_projection()?;
    Ok(viewport)
}

pub(super) const fn encode_primary_ruler_mode(mode: RulerMode) -> u8 {
    match mode {
        RulerMode::Seconds => 0,
        RulerMode::Frames => 1,
        RulerMode::Smpte { .. } => 2,
        RulerMode::Musical => 3,
    }
}

pub(super) const fn encode_secondary_ruler_mode(mode: Option<RulerMode>) -> u8 {
    match mode {
        None => 0,
        Some(RulerMode::Frames) => 1,
        Some(RulerMode::Smpte { .. }) => 2,
        Some(RulerMode::Seconds) => 3,
        Some(RulerMode::Musical) => 4,
    }
}

fn is_value_bar_interactive(studio: &WasmStudio) -> bool {
    let session = studio.workspace.session();
    if session.viewport.pane_y_ranges().graph.is_none() {
        return false;
    }
    studio
        .viewport_bars
        .controller
        .value_bar_interactive(session, studio.workspace.doc())
}

pub(super) fn split_mode(viewport: Viewport2D) -> ViewMode {
    let body_height = (viewport.canvas_px.1 - viewport.effective_ruler_height_px()).max(1.0);
    ViewMode::Split {
        split_ratio: (viewport.layout.row_height_px * 7.5 / body_height).clamp(0.25, 0.68),
        y_mode: current_y_axis_mode(viewport.mode),
    }
}

/// A drag retains its original domain and viewport across projection updates.
#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmTimeRangeDrag(TimeRangeDrag);

/// A vertical graph range-bar drag anchored to its initial value domain.
#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmValueRangeDrag(ValueRangeDrag);

fn encode_bar_geometry_json(geom: RangeBarGeometry, interactive: bool, dragging: bool) -> String {
    let mut w = JsonWriter::with_capacity(220);
    w.begin_object();
    w.field_bool("interactive", interactive);
    w.field_bool("dragging", dragging);
    w.field_f32("thumb_start_px", geom.thumb_start_px);
    w.field_f32("thumb_end_px", geom.thumb_end_px);
    w.key("left_hit");
    w.begin_array();
    w.f32_val(geom.left_hit.0);
    w.f32_val(geom.left_hit.1);
    w.end_array();
    w.key("right_hit");
    w.begin_array();
    w.f32_val(geom.right_hit.0);
    w.f32_val(geom.right_hit.1);
    w.end_array();
    w.key("body_hit");
    w.begin_array();
    w.f32_val(geom.body_hit.0);
    w.f32_val(geom.body_hit.1);
    w.end_array();
    w.end_object();
    w.into_string()
}

#[wasm_bindgen]
impl WasmStudio {
    /// Choose polyline (0), envelope (1), or both (2) for dense graph curves.
    pub fn set_dense_curve_output(&mut self, mode: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let output = match checked_u8(mode)? {
                0 => DenseCurveOutput::Polyline,
                1 => DenseCurveOutput::Envelope,
                2 => DenseCurveOutput::Both,
                _ => return Err(js_error("invalid dense curve output")),
            };
            studio
                .workspace
                .set_dense_curve_output(output)
                .map_err(js_error)
        })
    }

    // --- Headless `ViewportBarsController` JSON & Pointer Handlers ---

    pub fn time_bar_geometry_json(
        &self,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
    ) -> Result<String, JsValue> {
        let cfg = RangeBarConfig {
            track_px,
            min_thumb_px,
            handle_hit_px,
        };
        let session = self.workspace.session();
        let doc = self.workspace.doc();
        let geom = if let Some((drag, _)) = self.viewport_bars.time_drag {
            let vp = &session.viewport;
            let window = TimeBounds::new(vp.time_min, vp.time_max().map_err(js_error)?);
            TimeRangeBar::project(drag.domain(), window, cfg).map_err(js_error)?
        } else {
            self.viewport_bars
                .controller
                .time_bar_geometry(session, doc, cfg)
                .map_err(js_error)?
        };
        Ok(encode_bar_geometry_json(
            geom,
            true,
            self.viewport_bars.time_drag.is_some(),
        ))
    }

    pub fn value_bar_geometry_json(
        &self,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
    ) -> Result<String, JsValue> {
        let cfg = RangeBarConfig {
            track_px,
            min_thumb_px,
            handle_hit_px,
        };
        let session = self.workspace.session();
        let doc = self.workspace.doc();
        let interactive = is_value_bar_interactive(self);
        let geom = if let Some((drag, _)) = self.viewport_bars.value_drag {
            let vp = &session.viewport;
            ValueRangeBar::project(drag.domain(), [vp.value_min, vp.value_max], cfg)
                .map_err(js_error)?
        } else {
            self.viewport_bars
                .controller
                .value_bar_geometry(session, doc, cfg)
                .map_err(js_error)?
        };
        Ok(encode_bar_geometry_json(
            geom,
            interactive,
            self.viewport_bars.value_drag.is_some(),
        ))
    }

    pub fn time_bar_pointer_down(
        &mut self,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
        pointer_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let cfg = RangeBarConfig {
                track_px,
                min_thumb_px,
                handle_hit_px,
            };
            let domain = studio
                .viewport_bars
                .controller
                .time_bar_domain(studio.workspace.session(), studio.workspace.doc())
                .map_err(js_error)?;
            let tps = studio.workspace.doc().timebase().ticks_per_second.max(1);
            if let Some(drag) = studio
                .workspace
                .begin_time_range_drag(domain, cfg, pointer_px)
                .map_err(js_error)?
            {
                let base_min = TickReal::from(Tick((tps / 1000).max(1))).0 as u128;
                let start_window = TimeRangeBar::cancel_drag(&drag);
                let start_span = start_window.max.0.abs_diff(start_window.min.0);
                let domain_span = drag.domain().max.0.abs_diff(drag.domain().min.0);
                let clamped = base_min
                    .min(start_span)
                    .min(domain_span / 2)
                    .max(1)
                    .min(domain_span)
                    .min(i128::MAX as u128);
                studio.viewport_bars.time_drag = Some((drag, TickReal(clamped as i128)));
                Ok(true)
            } else {
                studio
                    .workspace
                    .jump_time_range_bar(domain, cfg, pointer_px)
                    .map_err(js_error)
            }
        })
    }

    pub fn time_bar_pointer_move(&mut self, pointer_px: f32) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let Some((drag, min_span)) = studio.viewport_bars.time_drag else {
                return Ok(false);
            };
            let domain_span = drag.domain().max.0.abs_diff(drag.domain().min.0);
            let clamped_min = TickReal(
                (min_span.0.max(1) as u128)
                    .min(domain_span.max(1))
                    .min(i128::MAX as u128) as i128,
            );
            studio
                .workspace
                .apply_time_range_drag(&drag, pointer_px, clamped_min)
                .map_err(js_error)
        })
    }

    pub fn time_bar_pointer_up(&mut self) -> bool {
        self.viewport_bars.pointer_up_time_bar()
    }

    pub fn time_bar_cancel(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let Some((drag, _)) = studio.viewport_bars.time_drag.take() else {
                return Ok(false);
            };
            let orig = TimeRangeBar::cancel_drag(&drag);
            let (host, pane) = studio.workspace.parts_mut();
            host.set_time_window(pane, orig).map_err(js_error)
        })
    }

    pub fn time_bar_double_click(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio.viewport_bars.time_drag = None;
            if studio.workspace.frame_all().map_err(js_error)? {
                return Ok(true);
            }
            if let Some(work) = studio.workspace.session().work_range() {
                let mut changed = false;
                studio
                    .workspace
                    .mutate_viewport(|vp| {
                        let before = *vp;
                        let _ = vp.frame_ticks(work.start(), work.end(), true);
                        changed = *vp != before;
                    })
                    .map_err(js_error)?;
                return Ok(changed);
            }
            Ok(false)
        })
    }

    pub fn value_bar_pointer_down(
        &mut self,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
        pointer_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            if !is_value_bar_interactive(studio) {
                studio.viewport_bars.value_drag = None;
                return Ok(false);
            }
            let cfg = RangeBarConfig {
                track_px,
                min_thumb_px,
                handle_hit_px,
            };
            let domain = studio
                .viewport_bars
                .controller
                .value_bar_domain(studio.workspace.session(), studio.workspace.doc());
            if let Some(drag) = studio
                .workspace
                .begin_value_range_drag(domain, cfg, pointer_px)
                .map_err(js_error)?
            {
                let start_window = ValueRangeBar::cancel_drag(&drag);
                let start_span = (start_window[1] - start_window[0]).abs();
                let domain_span = (drag.domain()[1] - drag.domain()[0]).abs();
                let scale = start_span
                    .max(start_window[0].abs())
                    .max(start_window[1].abs());
                let floor = (f64::EPSILON * scale.max(1e-18)).max(f64::MIN_POSITIVE);
                let min_span = (domain_span * 1e-4)
                    .min(start_span)
                    .min(domain_span * 0.5)
                    .max(floor)
                    .min(start_span)
                    .min(domain_span);
                studio.viewport_bars.value_drag = Some((drag, min_span));
                Ok(true)
            } else {
                studio
                    .workspace
                    .jump_value_range_bar(domain, cfg, pointer_px)
                    .map_err(js_error)
            }
        })
    }

    pub fn value_bar_pointer_move(&mut self, pointer_px: f32) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            if !is_value_bar_interactive(studio) {
                studio.viewport_bars.value_drag = None;
                return Ok(false);
            }
            let Some((drag, min_span)) = studio.viewport_bars.value_drag else {
                return Ok(false);
            };
            studio
                .workspace
                .apply_value_range_drag(&drag, pointer_px, min_span)
                .map_err(js_error)
        })
    }

    pub fn value_bar_pointer_up(&mut self) -> bool {
        self.viewport_bars.pointer_up_value_bar()
    }

    pub fn value_bar_cancel(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let Some((drag, _)) = studio.viewport_bars.value_drag.take() else {
                return Ok(false);
            };
            let orig = ValueRangeBar::cancel_drag(&drag);
            studio
                .workspace
                .mutate_viewport(|vp| {
                    vp.value_min = orig[0];
                    vp.value_max = orig[1];
                })
                .map_err(js_error)
        })
    }

    pub fn value_bar_double_click(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio.viewport_bars.value_drag = None;
            if !is_value_bar_interactive(studio) {
                return Ok(false);
            }
            let fitted = fit_values(studio.workspace.doc(), studio.workspace.session().viewport)
                .map_err(js_error)?;
            studio
                .workspace
                .mutate_viewport(|vp| {
                    vp.value_min = fitted.value_min;
                    vp.value_max = fitted.value_max;
                })
                .map_err(js_error)
        })
    }

    // --- Direct Range-Bar Primitives ---

    /// Pixel pairs for thumb, left handle, right handle, and body hit regions.
    pub fn time_range_bar(
        &self,
        min: i64,
        max: i64,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
    ) -> Result<Vec<f32>, JsValue> {
        let bar = self
            .workspace
            .time_range_bar(
                TimeBounds::new(Tick(min).into(), Tick(max).into()),
                RangeBarConfig {
                    track_px,
                    min_thumb_px,
                    handle_hit_px,
                },
            )
            .map_err(js_error)?;
        Ok(vec![
            bar.thumb_start_px,
            bar.thumb_end_px,
            bar.left_hit.0,
            bar.left_hit.1,
            bar.right_hit.0,
            bar.right_hit.1,
            bar.body_hit.0,
            bar.body_hit.1,
        ])
    }

    pub fn begin_time_range_drag(
        &self,
        min: i64,
        max: i64,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
        x_px: f32,
    ) -> Result<Option<WasmTimeRangeDrag>, JsValue> {
        self.workspace
            .begin_time_range_drag(
                TimeBounds::new(Tick(min).into(), Tick(max).into()),
                RangeBarConfig {
                    track_px,
                    min_thumb_px,
                    handle_hit_px,
                },
                x_px,
            )
            .map(|drag| drag.map(WasmTimeRangeDrag))
            .map_err(js_error)
    }

    pub fn apply_time_range_drag(
        &mut self,
        drag: &WasmTimeRangeDrag,
        x_px: f32,
        min_span: i64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .apply_time_range_drag(&drag.0, x_px, Tick(min_span).into())
                .map_err(js_error)
        })
    }

    pub fn jump_time_range_bar(
        &mut self,
        min: i64,
        max: i64,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
        x_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .jump_time_range_bar(
                    TimeBounds::new(Tick(min).into(), Tick(max).into()),
                    RangeBarConfig {
                        track_px,
                        min_thumb_px,
                        handle_hit_px,
                    },
                    x_px,
                )
                .map_err(js_error)
        })
    }

    /// Pixel pairs for thumb, left handle, right handle, and body hit regions on the graph value axis.
    pub fn value_range_bar(
        &self,
        min: f64,
        max: f64,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
    ) -> Result<Vec<f32>, JsValue> {
        let bar = self
            .workspace
            .value_range_bar(
                [min, max],
                RangeBarConfig {
                    track_px,
                    min_thumb_px,
                    handle_hit_px,
                },
            )
            .map_err(js_error)?;
        Ok(vec![
            bar.thumb_start_px,
            bar.thumb_end_px,
            bar.left_hit.0,
            bar.left_hit.1,
            bar.right_hit.0,
            bar.right_hit.1,
            bar.body_hit.0,
            bar.body_hit.1,
        ])
    }

    pub fn begin_value_range_drag(
        &self,
        min: f64,
        max: f64,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
        y_px: f32,
    ) -> Result<Option<WasmValueRangeDrag>, JsValue> {
        self.workspace
            .begin_value_range_drag(
                [min, max],
                RangeBarConfig {
                    track_px,
                    min_thumb_px,
                    handle_hit_px,
                },
                y_px,
            )
            .map(|drag| drag.map(WasmValueRangeDrag))
            .map_err(js_error)
    }

    pub fn apply_value_range_drag(
        &mut self,
        drag: &WasmValueRangeDrag,
        y_px: f32,
        min_span: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .apply_value_range_drag(&drag.0, y_px, min_span)
                .map_err(js_error)
        })
    }

    pub fn jump_value_range_bar(
        &mut self,
        min: f64,
        max: f64,
        track_px: f32,
        min_thumb_px: f32,
        handle_hit_px: f32,
        y_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .jump_value_range_bar(
                    [min, max],
                    RangeBarConfig {
                        track_px,
                        min_thumb_px,
                        handle_hit_px,
                    },
                    y_px,
                )
                .map_err(js_error)
        })
    }
}
