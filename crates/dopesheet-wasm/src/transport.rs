use super::{WasmStudio, abi::js_error};
use dopesheet::BoundsScope;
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
            // This studio owns one pane. Mirroring an advanced shared clock
            // through adopt_state_preserving_revisions would count it as a seek.
            let rate = studio.ticks_per_second();
            studio
                .workspace
                .session_mut()
                .playback_mut()
                .step_seconds(dt_secs, rate)
                .map_err(js_error)?;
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
    pub fn stop_playback(&mut self) -> Result<(), JsValue> {
        self.mutate(|studio| {
            if studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                studio.workspace.editor().stop().map_err(js_error)?;
            }
            Ok(())
        })
    }

    pub fn seek(&mut self, tick: i64) {
        self.mutate(|studio| {
            if studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                studio.workspace.editor().seek(Tick(tick).into());
            }
        });
    }

    pub fn playhead_seek_revision(&self) -> u64 {
        self.workspace.playhead_seek_revision()
    }

    pub fn transport_revisions(&self) -> WasmTransportRevisions {
        let r = self.workspace.transport_revisions();
        WasmTransportRevisions {
            seek: r.seek,
            state: r.state,
            loop_range: r.loop_range,
            reset: r.reset,
        }
    }

    /// Whole ticks. Omit both arguments to clear the working extent.
    pub fn set_work_range(
        &mut self,
        start: Option<i64>,
        duration: Option<i64>,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            if !studio
                .workspace
                .edit_capabilities()
                .contains(EditCapabilities::TRANSPORT)
            {
                return Err(js_error("transport disabled"));
            }
            let range = match (start, duration) {
                (Some(t), Some(d)) => Some(TickRange::try_new(Tick(t), Tick(d)).map_err(js_error)?),
                (None, None) => None,
                _ => return Err(js_error("expected both start and duration")),
            };
            studio.workspace.set_work_range(range);
            Ok(())
        })
    }

    /// Closed bounds for the document (0), filtered tracks (1) or selection (2).
    pub fn time_bounds(&self, scope: f64) -> Result<Option<WasmTimeBounds>, JsValue> {
        let scope = match super::abi::checked_u8(scope)? {
            0 => BoundsScope::Document,
            1 => BoundsScope::Filtered,
            2 => BoundsScope::Selection,
            _ => return Err(js_error("invalid bounds scope")),
        };
        Ok(self
            .workspace
            .time_bounds(scope)
            .map_err(js_error)?
            .map(|b| WasmTimeBounds {
                min: b.min.floor_tick().0,
                min_subtick: b.min.raw_q64_64() as u64,
                max: b.max.floor_tick().0,
                max_subtick: b.max.raw_q64_64() as u64,
            }))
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
            if !enabled {
                studio.workspace.editor().set_loop_enabled(false);
                return Ok(());
            }
            if studio.workspace.session().loop_selection().is_some() {
                studio.workspace.editor().set_loop_enabled(true);
                return Ok(());
            }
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
            studio.workspace.editor().set_loop_range(Some(range));
            Ok(())
        })
    }

    pub fn loop_enabled(&self) -> bool {
        self.workspace.session().loop_enabled()
    }
    /// Projected canvas X coordinate of the playhead from the latest snapshot.
    pub fn playhead_x_px(&self) -> f32 {
        self.workspace.snapshot().playhead_x_px
    }

    /// Whole-tick floor of the playhead (a `bigint` in JavaScript).
    pub fn playhead_tick(&self) -> i64 {
        self.workspace
            .session()
            .playback()
            .playhead()
            .floor_tick()
            .as_i64()
    }

    /// Unsigned Q64.64 fractional limb of the playhead (a `bigint` in JavaScript).
    pub fn playhead_subtick(&self) -> u64 {
        self.workspace.session().playback().playhead().raw_q64_64() as u64
    }

    pub fn ticks_per_second(&self) -> i64 {
        self.workspace.doc().timebase().ticks_per_second
    }
}

#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmTransportRevisions {
    #[wasm_bindgen(readonly)]
    pub seek: u64,
    #[wasm_bindgen(readonly)]
    pub state: u64,
    #[wasm_bindgen(readonly)]
    pub loop_range: u64,
    #[wasm_bindgen(readonly)]
    pub reset: u64,
}

#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmTimeBounds {
    #[wasm_bindgen(readonly)]
    pub min: i64,
    #[wasm_bindgen(readonly)]
    pub min_subtick: u64,
    #[wasm_bindgen(readonly)]
    pub max: i64,
    #[wasm_bindgen(readonly)]
    pub max_subtick: u64,
}
