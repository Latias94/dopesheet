use super::{
    WasmStudio,
    abi::{checked_u8, checked_usize, js_error, track_id},
};
use dopesheet::TickReal;
use wasm_bindgen::prelude::*;
/// Reusable compiled scalar player bound to the studio publication at compile time.
#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmCurvePlan {
    plan: dopesheet::eval::CompiledCurvePlan,
    scratch: dopesheet::eval::PlaybackScratch,
}

#[wasm_bindgen]
impl WasmCurvePlan {
    /// The signed floor tick and unsigned fractional limb are JavaScript `BigInt` values.
    /// Pass zero for the fractional limb to sample an integer tick.
    pub fn evaluate(
        &mut self,
        studio: &WasmStudio,
        tick: i64,
        fraction: u64,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<(), JsValue> {
        let time = TickReal((i128::from(tick) << 64) | i128::from(fraction));
        self.plan
            .evaluate(
                studio.workspace.doc(),
                dopesheet::eval::PlaybackParams::new(time),
                &mut self.scratch,
                base,
                out,
            )
            .map_err(js_error)
    }
}

#[wasm_bindgen]
impl WasmStudio {
    /// Each request contains track index, generation, slot and blend (0 override, 1 additive).
    /// Supply one weight per request. Duplicate slots retain request order.
    pub fn compile_curve_plan(
        &self,
        requests: &[f64],
        weights: &[f64],
        slots: f64,
    ) -> Result<WasmCurvePlan, JsValue> {
        use dopesheet::eval::{BlendMode, CompiledCurvePlan, CurveEvalRequest, PlaybackScratch};
        let slots = checked_usize(slots)?;
        let (records, tail) = requests.as_chunks::<4>();
        if !tail.is_empty() || records.len() != weights.len() {
            return Err(js_error("invalid curve request layout"));
        }
        let requests = records
            .iter()
            .zip(weights)
            .map(|(&[index, generation, slot, blend], &weight)| {
                Ok(CurveEvalRequest {
                    track: track_id(index, generation)?,
                    slot: checked_usize(slot)?,
                    weight,
                    blend: match checked_u8(blend)? {
                        0 => BlendMode::Override,
                        1 => BlendMode::Additive,
                        _ => return Err(js_error("invalid curve blend")),
                    },
                })
            })
            .collect::<Result<Vec<_>, JsValue>>()?;
        let plan =
            CompiledCurvePlan::compile(self.workspace.doc(), &requests, slots).map_err(js_error)?;
        let mut scratch = PlaybackScratch::new();
        scratch.prepare(&plan.requirements()).map_err(js_error)?;
        Ok(WasmCurvePlan { plan, scratch })
    }
}
