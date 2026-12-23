use super::{WasmStudio, abi::js_error};
use dopesheet::interaction::LoopMode;
use dopesheet::{CoreError, EditCapabilities, Tick, TickRange};
use wasm_bindgen::prelude::*;
#[wasm_bindgen]
impl WasmStudio {
    pub fn step_playback(&mut self, dt_secs: f64) -> Result<(), JsValue> {
        self.mutate(|studio| {
            if !studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                return Ok(());
            }
            studio.workspace.step_playback(dt_secs).map_err(js_error)?;
            Ok(())
        })
    }
    pub fn toggle_play(&mut self) {
        self.mutate(|studio| {
            if studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                studio.workspace.editor().toggle_playback();
            }
        });
    }
    pub fn stop_playback(&mut self) {
        self.mutate(|studio| {
            if !studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                return;
            }
            studio.refresh_metrics();
            let playback = &mut studio.workspace.session_mut().playback;
            let start = playback
                .loop_mode
                .range()
                .map(TickRange::start)
                .or_else(|| studio.metrics.bounds.map(|(min, _)| min))
                .unwrap_or(Tick::ZERO);
            playback.stop_at(start.into());
        });
    }

    pub fn set_loop_enabled(&mut self, enabled: bool) -> Result<(), JsValue> {
        self.mutate(|studio| {
            if !studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                return Err(js_error("transport disabled"));
            }
            studio.refresh_metrics();
            let loop_mode = if enabled {
                let range = studio
                    .demo_loop
                    .or_else(|| {
                        let (min, max) = studio.metrics.bounds?;
                        let duration = max.checked_sub(min)?;
                        TickRange::try_new(min, duration)
                            .ok()
                            .filter(|range| !range.is_empty())
                    })
                    .ok_or_else(|| js_error(CoreError::EditRejected("no nonempty loop range")))?;
                LoopMode::Range(range)
            } else {
                LoopMode::None
            };
            studio.workspace.session_mut().playback.loop_mode = loop_mode;
            Ok(())
        })
    }

    pub fn loop_enabled(&self) -> bool {
        self.workspace
            .session()
            .playback
            .loop_mode
            .range()
            .is_some()
    }
    /// Projected canvas X coordinate of the playhead from the latest snapshot.
    pub fn playhead_x_px(&self) -> f32 {
        self.workspace.snapshot().playhead_x_px
    }

    /// Whole-tick floor of the playhead (a `bigint` in JavaScript).
    pub fn playhead_tick(&self) -> i64 {
        self.workspace
            .session()
            .playback
            .playhead
            .floor_tick()
            .as_i64()
    }

    /// Unsigned Q64.64 fractional limb of the playhead (a `bigint` in JavaScript).
    pub fn playhead_subtick(&self) -> u64 {
        self.workspace.session().playback.playhead.raw_q64_64() as u64
    }

    pub fn ticks_per_second(&self) -> i64 {
        self.workspace.doc().timebase().ticks_per_second
    }
}
