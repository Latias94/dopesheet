use super::{
    DocumentMetrics, WasmStudio,
    abi::{checked_u32, checked_usize, js_error},
    viewport::fit_values,
};
use dopesheet::binary::{DecodeLimits, decode_doc_with_limits, encode_doc};
use dopesheet::model::TrackKind;
use js_sys::Uint8Array;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
impl WasmStudio {
    /// Tighten the default byte limit without relaxing other decoder budgets.
    pub fn load_dsbin(&mut self, bytes: &[u8], max_bytes: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            studio.import(
                bytes,
                DecodeLimits {
                    max_input_bytes: checked_usize(max_bytes)?,
                    ..DecodeLimits::default()
                },
            )
        })
    }

    /// Each cap can only tighten the corresponding default decoder budget.
    #[allow(clippy::too_many_arguments)]
    pub fn load_dsbin_with_limits(
        &mut self,
        bytes: &[u8],
        max_input_bytes: f64,
        max_tracks: f64,
        max_total_keys: f64,
        max_total_clips: f64,
        max_total_markers: f64,
        max_modifiers_per_track: f64,
        max_string_bytes: f64,
        max_peak_memory_bytes: f64,
        max_validation_work_units: f64,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            studio.import(
                bytes,
                DecodeLimits {
                    max_input_bytes: checked_usize(max_input_bytes)?,
                    max_tracks: checked_usize(max_tracks)?,
                    max_total_keys: checked_usize(max_total_keys)?,
                    max_total_clips: checked_usize(max_total_clips)?,
                    max_total_markers: checked_usize(max_total_markers)?,
                    max_modifiers_per_track: checked_usize(max_modifiers_per_track)?,
                    max_string_bytes: checked_usize(max_string_bytes)?,
                    max_peak_memory_bytes: checked_usize(max_peak_memory_bytes)?,
                    max_validation_work_units: u64::from(checked_u32(max_validation_work_units)?),
                },
            )
        })
    }

    /// Returns a JS-owned copy of the committed document's binary archive.
    pub fn export_dsbin(&self) -> Result<Uint8Array, JsValue> {
        let bytes = encode_doc(self.workspace.doc()).map_err(js_error)?;
        Ok(Uint8Array::from(bytes.as_slice()))
    }
}

impl WasmStudio {
    fn import(&mut self, bytes: &[u8], caps: DecodeLimits) -> Result<(), JsValue> {
        let doc = decode_doc_with_limits(bytes, DecodeLimits::default().tighten(caps))
            .map_err(js_error)?;
        // The decoded document can be valid but too wide to frame. Finish all
        // fallible projection work before replacing the active workspace.
        let mut candidate = dopesheet::interaction::TimelineSession::new(
            self.workspace.session().id(),
            self.workspace.session().viewport,
        );
        candidate.frame_all(&doc).map_err(js_error)?;
        let mut viewport = fit_values(&doc, candidate.viewport).map_err(js_error)?;

        viewport.ruler_mode = viewport.ruler_mode.resolve_for_timebase(doc.timebase());
        viewport.secondary_ruler_mode = viewport
            .secondary_ruler_mode
            .map(|mode| mode.resolve_for_timebase(doc.timebase()));
        let modifier_track = doc.tracks().find_map(|(id, track)| {
            (track.properties().name == "Pos.X" && matches!(track.kind(), TrackKind::Curve(_)))
                .then_some(id)
        });
        self.reset_transient_panels();
        self.workspace.reload_doc(doc, viewport).map_err(js_error)?;
        self.workspace.session_mut().clear_hover();
        self.modifier_track = modifier_track;
        self.initialization_error = None;
        self.demo_loop = None;
        self.metrics = DocumentMetrics::read(self.workspace.doc());
        self.clear_projection();
        self.stop_playback()?;
        Ok(())
    }
}
