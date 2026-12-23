use super::{
    WasmStudio,
    abi::{checked_u8, js_error},
};
use dopesheet::CoreError;
use dopesheet::model::{TimelineDoc, TrackFlags, TrackKind};
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{ViewMode, Viewport2D, YAxisMode};
use wasm_bindgen::prelude::*;
#[wasm_bindgen]
impl WasmStudio {
    pub fn resize(&mut self, width_px: f32, height_px: f32) -> Result<(), JsValue> {
        self.mutate(|studio| {
            if ![width_px, height_px]
                .into_iter()
                .all(|px| px.is_finite() && px > 0.0)
            {
                return Err(js_error(CoreError::NonFiniteOrOutOfDomain("canvas size")));
            }
            let viewport = &mut studio.workspace.session_mut().viewport;
            viewport.canvas_px = (width_px, height_px);
            if matches!(viewport.mode, ViewMode::Split { .. }) {
                viewport.mode = split_mode(*viewport);
            }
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

    /// Sets Dope Sheet (0), Graph (1), or Split (2) mode.
    pub fn set_view_mode(&mut self, mode: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let viewport = studio.workspace.session().viewport;
            let mode = match checked_u8(mode)? {
                0 => ViewMode::DopeSheet,
                1 => ViewMode::GraphEditor {
                    y_mode: YAxisMode::Raw,
                },
                2 => split_mode(viewport),
                _ => return Err(js_error(CoreError::NonFiniteOrOutOfDomain("view mode"))),
            };
            studio.cancel_interaction()?;
            let viewport = &mut studio.workspace.session_mut().viewport;
            viewport.mode = mode;
            viewport.scroll_y_px = 0.0;
            Ok(())
        })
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
            studio.workspace.session_mut().viewport.ruler_mode = mode;
            Ok(())
        })
    }
    pub fn ruler_height_px(&self) -> f32 {
        self.workspace.session().viewport.layout.ruler_height_px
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
pub(super) fn split_mode(viewport: Viewport2D) -> ViewMode {
    let body_height = (viewport.canvas_px.1 - viewport.layout.ruler_height_px).max(1.0);
    ViewMode::Split {
        split_ratio: (viewport.layout.row_height_px * 7.5 / body_height).clamp(0.25, 0.68),
        y_mode: YAxisMode::Raw,
    }
}
