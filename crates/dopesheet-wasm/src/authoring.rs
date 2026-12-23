use super::{
    WasmStudio,
    abi::{checked_u8, js_error},
};
use dopesheet::curve::{
    BakeOptions, BakeStep, CurveModifier, SimplifyOptions, WaveBlend, WaveShape,
};
use dopesheet::curve::{estimate_bake_samples, plan_bake_curve, plan_simplify_curve};
use dopesheet::interaction::plan_set_curve_modifiers;
use dopesheet::model::preview::ReadView;
use dopesheet::{CommitKind, CoreError, FLICKS_PER_SECOND, Tick, TrackId};
use wasm_bindgen::prelude::*;
const STEPPED: CurveModifier = CurveModifier::Stepped {
    step_ticks: Tick(FLICKS_PER_SECOND / 5),
    offset_ticks: Tick::ZERO,
    range: None,
};
const WAVE: CurveModifier = CurveModifier::Wave {
    shape: WaveShape::Sine,
    blend: WaveBlend::Additive,
    period_ticks: FLICKS_PER_SECOND as f64 * 0.65,
    amplitude: 0.13,
    phase: 0.0,
    offset: 0.0,
    range: None,
};
#[wasm_bindgen]
impl WasmStudio {
    pub fn undo(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio.cancel_interaction()?;
            Ok(studio.workspace.undo().map_err(js_error)?.is_some())
        })
    }

    pub fn redo(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio.cancel_interaction()?;
            Ok(studio.workspace.redo().map_err(js_error)?.is_some())
        })
    }
    pub fn can_process_selection(&self) -> bool {
        self.workspace.primary_editable_curve().is_some()
    }
    pub fn simplify_selected_track(&mut self, max_error: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio.cancel_interaction()?;
            let track = studio.require_selected_curve()?;
            let plan = plan_simplify_curve(
                studio.workspace.doc(),
                track,
                None,
                &[],
                SimplifyOptions {
                    max_error,
                    ..Default::default()
                },
            )
            .map_err(js_error)?;
            Ok(studio
                .workspace
                .apply_outcome(plan, "Simplify curve")
                .map_err(js_error)?
                .is_some())
        })
    }

    /// Sample on the document frame grid with a separate authoring budget.
    pub fn bake_selected_track(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            const BUDGET: usize = 1_000_000;
            studio.cancel_interaction()?;
            let track = studio.require_selected_curve()?;
            let doc = studio.workspace.doc();
            let options = BakeOptions {
                max_output_keys: Some(BUDGET),
                ..BakeOptions::new(BakeStep::FrameRate(doc.timebase().frame_rate))
            };
            if estimate_bake_samples(doc, track, ReadView::Committed, options).map_err(js_error)?
                > BUDGET
            {
                return Err(js_error(CoreError::EditRejected(
                    "bake exceeds the studio key budget",
                )));
            }
            let plan =
                plan_bake_curve(doc, track, ReadView::Committed, options).map_err(js_error)?;
            Ok(studio
                .workspace
                .apply_outcome(plan, "Bake curve")
                .map_err(js_error)?
                .is_some())
        })
    }
    /// Bit 0 toggles Stepped and bit 1 toggles Wave on the studio's Pos.X curve.
    pub fn set_modifier_mode(&mut self, mode: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let mode = checked_u8(mode)?;
            if mode > 3 {
                return Err(js_error(CoreError::NonFiniteOrOutOfDomain("modifier mode")));
            }
            let track = studio
                .modifier_track
                .ok_or_else(|| js_error(CoreError::InvalidHandle("Pos.X track")))?;
            studio
                .workspace
                .doc()
                .ensure_track_editable(track)
                .map_err(js_error)?;
            if studio.modifier_mode() == Some(mode) {
                return Ok(false);
            }
            studio.cancel_interaction()?;
            let doc = studio.workspace.doc();
            let mut modifiers = doc
                .curve_track(track)
                .map_err(js_error)?
                .modifiers()
                .to_vec();
            modifiers.retain(|modifier| *modifier != STEPPED && *modifier != WAVE);
            modifiers.extend(
                [STEPPED, WAVE]
                    .into_iter()
                    .enumerate()
                    .filter_map(|(bit, modifier)| (mode & (1 << bit) != 0).then_some(modifier)),
            );
            let plan = plan_set_curve_modifiers(doc, track, modifiers).map_err(js_error)?;
            Ok(studio
                .workspace
                .apply_outcome(plan, "Set Pos.X modifiers")
                .map_err(js_error)?
                .is_some())
        })
    }
    pub fn modifier_mode(&self) -> Option<u8> {
        let curve = self
            .workspace
            .doc()
            .curve_track(self.modifier_track?)
            .ok()?;
        let modifiers = curve.modifiers();
        Some(u8::from(modifiers.contains(&STEPPED)) | (u8::from(modifiers.contains(&WAVE)) << 1))
    }
}
impl WasmStudio {
    fn require_selected_curve(&self) -> Result<TrackId, JsValue> {
        self.workspace
            .primary_editable_curve()
            .ok_or_else(|| js_error(CoreError::EditRejected("select a scalar curve track first")))
    }
}
#[wasm_bindgen]
impl WasmStudio {
    pub fn last_commit_kind_code(&self) -> u8 {
        let Some(commit) = self.workspace.last_commit() else {
            return 0;
        };
        match commit.kind {
            CommitKind::Undo => 1,
            CommitKind::Redo => 2,
            CommitKind::Edited => 3,
            CommitKind::Deleted => 4,
            CommitKind::Inserted => 5,
            CommitKind::Moved => 6,
            CommitKind::Trimmed => 7,
            CommitKind::Rolled => 8,
            CommitKind::Rippled => 9,
            CommitKind::Retimed => 10,
            CommitKind::TangentEdited => 11,
            CommitKind::Breakdown => 12,
            CommitKind::Reordered => 13,
            _ => u8::MAX,
        }
    }
    pub fn last_commit_label(&self) -> Option<String> {
        self.workspace
            .last_commit()
            .map(|commit| commit.label.clone())
    }
    pub fn last_commit_total_count(&self) -> usize {
        self.workspace
            .last_commit()
            .map_or(0, |commit| commit.counts.total())
    }
}
