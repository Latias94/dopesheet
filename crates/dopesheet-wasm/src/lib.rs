//! Browser bindings for a Dopesheet workspace and its renderer-independent snapshot.
//!
//! Snapshot extractors copy into caller-owned typed arrays. Lengths and strides
//! are measured in elements. See the crate README for the record layouts.

#![forbid(unsafe_code)]

use std::fmt::{Display, Write as _};

use dopesheet::binary::{DecodeLimits, decode_doc_with_limits, encode_doc};
use dopesheet::curve::{
    BakeOptions, BakeStep, CurveModifier, EasingDir, EasingKind, EasingSpec, Interpolation,
    KeyTangent, SimplifyOptions, TangentMode, WaveBlend, WaveShape,
};
use dopesheet::curve::{estimate_bake_samples, plan_bake_curve, plan_simplify_curve};
use dopesheet::format::{StackLabel, format_grid_label, format_playhead_readout};
use dopesheet::id::RawSlotId;
use dopesheet::interaction::{
    CursorHint, InputOutcome, LoopMode, Modifiers, PlayState, PointerButton, TimelineInput,
    TimelineKey,
};
use dopesheet::interaction::{
    SelectionIntent, plan_move_sibling, plan_set_curve_modifiers, plan_toggle_track_flag,
};
use dopesheet::model::TrackFlags;
use dopesheet::model::preview::ReadView;
use dopesheet::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, Marker,
    MarkerTrack, TimelineDoc, TrackKind, TrackProperties, TransitionCurve, UnitTag,
};
use dopesheet::nle::RipplePreviewMode;
use dopesheet::time::ruler::{RulerMode, TickTier};
use dopesheet::time::{SmallGrouping, TimeSigChange, TimeSigMap, Timebase};
use dopesheet::view::{
    SnapTargetKind, TangentSide, TimelineViewSnapshot, TrackFilter, ViewMode, Viewport2D,
    VisibleCurveSegment, VisibleTrackKind, VisibleTrackRow, YAxisMode,
};
use dopesheet::{
    CoreError, DocId, DopesheetWorkspace, FLICKS_PER_SECOND, FrameRate, HistoryHeadId, KeyId,
    PayloadId, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal, TrackId,
};
use dopesheet::{EditCapabilities, UpdatedLayers};
use js_sys::{Float32Array, Uint8Array, Uint32Array};
use wasm_bindgen::prelude::*;

const MOCAP_KEYS: usize = 100_000;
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

/// Rust alias for the studio exported to JavaScript as `WasmStudio`.
pub use WasmStudio as DopesheetStudio;

/// Single-view timeline editor and reusable snapshot bridge for JavaScript.
#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmStudio {
    workspace: DopesheetWorkspace,
    buffers: SnapshotBuffers,
    dirty: UpdatedLayers,
    metrics: DocumentMetrics,
    initialization_error: Option<CoreError>,
    active_button: Option<(u8, PointerButton)>,
    cursor: CursorHint,
    modifier_track: Option<TrackId>,
    demo_loop: Option<TickRange>,
}

/// Counts and timing for a completed snapshot rebuild.
#[derive(Debug)]
#[wasm_bindgen]
pub struct SnapshotStats {
    pub rows: usize,
    pub keys: usize,
    pub curve_segments: usize,
    pub m4_strips: usize,
    pub clips: usize,
    pub crossfades: usize,
    pub markers: usize,
    pub ruler_ticks: usize,
    pub rebuild_us: f64,
    pub total_doc_keys: usize,
    pub max_track_keys: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub is_playing: bool,
    readout: StackLabel<64>,
}

#[wasm_bindgen]
impl SnapshotStats {
    #[wasm_bindgen(getter)]
    pub fn playhead_readout(&self) -> String {
        self.readout.as_str().into()
    }
}

#[wasm_bindgen]
impl WasmStudio {
    /// Builds the studio scene in a split view using logical CSS pixels.
    pub fn new_studio_demo(width_px: f32, height_px: f32) -> Self {
        let mut viewport = Viewport2D::default();
        viewport.canvas_px = (
            positive_dimension(width_px, viewport.canvas_px.0),
            positive_dimension(height_px, viewport.canvas_px.1),
        );
        viewport.layout.row_height_px = 32.0;
        viewport.layout.ruler_height_px = 38.0;
        viewport.ruler_mode = RulerMode::Musical;
        viewport.mode = split_mode(viewport);

        match studio_demo() {
            Ok(demo) => {
                let mut studio = Self::from_doc(demo.doc, viewport);
                studio.modifier_track = Some(demo.position);
                studio.demo_loop = Some(demo.loop_range);
                let session = studio.workspace.session_mut();
                session.selection.tracks.push(demo.position);
                session.selection.keys.push((demo.position, demo.key));
                session.playback.playhead = seconds(3.4).into();
                session.playback.loop_mode = LoopMode::Range(demo.loop_range);
                if let Err(error) = studio.fit_document() {
                    studio.initialization_error = Some(error);
                }
                studio
            }
            Err(error) => {
                let mut studio = Self::from_doc(TimelineDoc::new(DocId(1)), viewport);
                studio.initialization_error = Some(error);
                studio
            }
        }
    }

    pub fn resize(&mut self, width_px: f32, height_px: f32) -> Result<(), JsValue> {
        if ![width_px, height_px]
            .into_iter()
            .all(|px| px.is_finite() && px > 0.0)
        {
            return Err(js_error(CoreError::NonFiniteOrOutOfDomain("canvas size")));
        }
        let viewport = &mut self.workspace.session_mut().viewport;
        viewport.canvas_px = (width_px, height_px);
        if matches!(viewport.mode, ViewMode::Split { .. }) {
            viewport.mode = split_mode(*viewport);
        }
        Ok(())
    }

    /// Button numbers follow `PointerEvent.button`. Middle pans and Alt-primary retains its edit modifiers.
    pub fn pointer_down(
        &mut self,
        x: f32,
        y: f32,
        button: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        let pointer_px = point(x, y)?;
        let mapped = pointer_button(button)?;
        if self.active_button.is_some() {
            return Ok(false);
        }
        let outcome = self.dispatch(TimelineInput::PointerDown {
            button: mapped,
            pointer_px,
            modifiers: modifiers(shift, ctrl, alt),
        })?;
        self.active_button = outcome.captured_button.map(|captured| (button, captured));
        Ok(outcome.consumed)
    }

    pub fn pointer_move(
        &mut self,
        x: f32,
        y: f32,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        Ok(self
            .dispatch(TimelineInput::PointerMove {
                pointer_px: point(x, y)?,
                modifiers: modifiers(shift, ctrl, alt),
            })?
            .needs_redraw)
    }

    pub fn pointer_up(
        &mut self,
        x: f32,
        y: f32,
        button: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        let Some((_, mapped)) = self
            .active_button
            .filter(|&(physical, _)| physical == button)
        else {
            return Ok(false);
        };
        self.active_button = None;
        // The session ends capture at the last valid point if pointer-up has no position.
        Ok(self
            .dispatch(TimelineInput::PointerUp {
                button: mapped,
                pointer_px: (x, y),
                modifiers: modifiers(shift, ctrl, alt),
            })?
            .needs_redraw)
    }

    /// Cancels capture and any document-owned preview, for example after `pointercancel`.
    pub fn cancel_interaction(&mut self) -> Result<bool, JsValue> {
        self.active_button = None;
        self.cursor = CursorHint::Default;
        Ok(self
            .dispatch(TimelineInput::KeyDown {
                key: TimelineKey::Escape,
                modifiers: Modifiers::default(),
            })?
            .needs_redraw)
    }

    /// Applies CSS-pixel wheel deltas. Ctrl zooms time, Alt zooms graph values and Shift pans time.
    #[allow(clippy::too_many_arguments)]
    pub fn wheel(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        let input = self.workspace.session().wheel_input(
            point(x, y)?,
            point(dx, dy)?,
            modifiers(shift, ctrl, alt),
        );
        Ok(self.dispatch(input)?.needs_redraw)
    }

    /// Handles a `KeyboardEvent.code`. Hosts may map Command to `ctrl`.
    pub fn key_down(
        &mut self,
        code: &str,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Result<bool, JsValue> {
        let key = match code {
            "Escape" => return self.cancel_interaction(),
            "KeyZ" => TimelineKey::KeyZ,
            "KeyY" => TimelineKey::KeyY,
            _ if ctrl || alt => return Ok(false),
            "KeyF" if !shift => {
                self.fit_all()?;
                return Ok(true);
            }
            "KeyF" => TimelineKey::KeyF,
            "Delete" | "Backspace" => TimelineKey::Delete,
            "Space" => TimelineKey::Space,
            "ArrowLeft" => TimelineKey::Left,
            "ArrowRight" => TimelineKey::Right,
            "Home" => TimelineKey::Home,
            "End" => TimelineKey::End,
            _ => return Ok(false),
        };
        Ok(self
            .dispatch(TimelineInput::KeyDown {
                key,
                modifiers: modifiers(shift, ctrl, alt),
            })?
            .consumed)
    }

    pub fn step_playback(&mut self, dt_secs: f64) -> Result<(), JsValue> {
        if !self
            .workspace
            .edit_capabilities()
            .contains(EditCapabilities::TRANSPORT)
        {
            return Ok(());
        }
        self.workspace.step_playback(dt_secs).map_err(js_error)?;
        Ok(())
    }
    pub fn toggle_play(&mut self) {
        if self
            .workspace
            .edit_capabilities()
            .contains(EditCapabilities::TRANSPORT)
        {
            self.workspace.editor().toggle_playback();
        }
    }
    pub fn stop_playback(&mut self) {
        if !self
            .workspace
            .edit_capabilities()
            .contains(EditCapabilities::TRANSPORT)
        {
            return;
        }
        self.refresh_metrics();
        let playback = &mut self.workspace.session_mut().playback;
        let start = playback
            .loop_mode
            .range()
            .map(TickRange::start)
            .or_else(|| self.metrics.bounds.map(|(min, _)| min))
            .unwrap_or(Tick::ZERO);
        playback.stop_at(start.into());
    }

    pub fn set_loop_enabled(&mut self, enabled: bool) -> Result<(), JsValue> {
        if !self
            .workspace
            .edit_capabilities()
            .contains(EditCapabilities::TRANSPORT)
        {
            return Err(js_error("transport disabled"));
        }
        self.refresh_metrics();
        let loop_mode = if enabled {
            let range = self
                .demo_loop
                .or_else(|| {
                    let (min, max) = self.metrics.bounds?;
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
        self.workspace.session_mut().playback.loop_mode = loop_mode;
        Ok(())
    }

    pub fn loop_enabled(&self) -> bool {
        self.workspace
            .session()
            .playback
            .loop_mode
            .range()
            .is_some()
    }

    pub fn undo(&mut self) -> Result<bool, JsValue> {
        self.cancel_interaction()?;
        Ok(self.workspace.undo().map_err(js_error)?.is_some())
    }

    pub fn redo(&mut self) -> Result<bool, JsValue> {
        self.cancel_interaction()?;
        Ok(self.workspace.redo().map_err(js_error)?.is_some())
    }

    pub fn fit_all(&mut self) -> Result<(), JsValue> {
        self.cancel_interaction()?;
        self.fit_document().map_err(js_error)?;
        Ok(())
    }

    pub fn frame_selection(&mut self) -> Result<bool, JsValue> {
        self.cancel_interaction()?;
        self.workspace.frame_selection().map_err(js_error)
    }

    /// Sets Dope Sheet (0), Graph (1), or Split (2) mode.
    pub fn set_view_mode(&mut self, mode: u8) -> Result<(), JsValue> {
        let viewport = self.workspace.session().viewport;
        let mode = match mode {
            0 => ViewMode::DopeSheet,
            1 => ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            2 => split_mode(viewport),
            _ => return Err(js_error(CoreError::NonFiniteOrOutOfDomain("view mode"))),
        };
        self.cancel_interaction()?;
        let viewport = &mut self.workspace.session_mut().viewport;
        viewport.mode = mode;
        viewport.scroll_y_px = 0.0;
        Ok(())
    }

    /// Sets Seconds (0), Frames (1), SMPTE (2), or Musical (3) ruler labels.
    pub fn set_ruler_mode(&mut self, mode: u8) -> Result<(), JsValue> {
        let mode = match mode {
            0 => RulerMode::Seconds,
            1 => RulerMode::Frames,
            2 => RulerMode::Smpte {
                drop_frame: self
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
        self.workspace.session_mut().viewport.ruler_mode = mode;
        Ok(())
    }

    pub fn set_track_filter(
        &mut self,
        query: &str,
        animated_only: bool,
        selected_only: bool,
    ) -> Result<(), JsValue> {
        self.cancel_interaction()?;
        self.workspace.session_mut().viewport.scroll_y_px = 0.0;
        self.workspace
            .set_track_filter(TrackFilter {
                name_query: query.trim().into(),
                animated_only,
                selected_only,
            })
            .map_err(js_error)?;
        Ok(())
    }

    /// Selects a track by its exact generational ID. Shift adds and Ctrl toggles.
    pub fn select_track(
        &mut self,
        index: u32,
        generation: u32,
        shift: bool,
        ctrl: bool,
    ) -> Result<(), JsValue> {
        if !self
            .workspace
            .edit_capabilities()
            .contains(EditCapabilities::SELECTION)
        {
            return Err(js_error("selection disabled"));
        }
        let track = TrackId::from_raw(index, generation);
        if self.workspace.doc().track(track).is_none() {
            return Err(js_error(CoreError::InvalidHandle("track")));
        }
        self.cancel_interaction()?;
        let intent = if ctrl {
            SelectionIntent::Toggle
        } else if shift {
            SelectionIntent::Extend
        } else {
            SelectionIntent::Replace
        };
        self.workspace
            .session_mut()
            .selection
            .select_track(track, intent);
        Ok(())
    }

    pub fn scroll_tracks(&mut self, delta: f32) -> Result<bool, JsValue> {
        self.workspace.scroll_tracks(delta).map_err(js_error)
    }

    pub fn move_sibling(
        &mut self,
        index: u32,
        generation: u32,
        forward: bool,
    ) -> Result<bool, JsValue> {
        let plan = plan_move_sibling(
            self.workspace.doc(),
            TrackId::from_raw(index, generation),
            forward,
        )
        .map_err(js_error)?;
        Ok(self
            .workspace
            .apply_outcome(plan, "Move track")
            .map_err(js_error)?
            .is_some())
    }
    /// Toggle mute (0), solo (1) or lock (2) on a live outliner row.
    pub fn toggle_track_flag(
        &mut self,
        index: u32,
        generation: u32,
        flag: u8,
    ) -> Result<bool, JsValue> {
        let flag = match flag {
            0 => TrackFlags::MUTE,
            1 => TrackFlags::SOLO,
            2 => TrackFlags::LOCKED,
            _ => return Err(js_error(CoreError::InvalidHandle("track flag"))),
        };
        let plan = plan_toggle_track_flag(
            self.workspace.doc(),
            TrackId::from_raw(index, generation),
            flag,
        )
        .map_err(js_error)?;
        Ok(self
            .workspace
            .apply_outcome(plan, "Toggle track flag")
            .map_err(js_error)?
            .is_some())
    }
    pub fn can_process_selection(&self) -> bool {
        self.workspace
            .edit_capabilities()
            .contains(EditCapabilities::KEY_EDIT)
            && self
                .selected_curve()
                .is_some_and(|id| self.workspace.doc().ensure_track_editable(id).is_ok())
    }

    pub fn simplify_selected_track(&mut self, max_error: f64) -> Result<bool, JsValue> {
        self.cancel_interaction()?;
        let track = self.require_selected_curve()?;
        let plan = plan_simplify_curve(
            self.workspace.doc(),
            track,
            None,
            &[],
            SimplifyOptions {
                max_error,
                ..Default::default()
            },
        )
        .map_err(js_error)?;
        Ok(self
            .workspace
            .apply_outcome(plan, "Simplify curve")
            .map_err(js_error)?
            .is_some())
    }

    /// Sample on the document frame grid with a separate authoring budget.
    pub fn bake_selected_track(&mut self) -> Result<bool, JsValue> {
        const BUDGET: usize = 1_000_000;
        self.cancel_interaction()?;
        let track = self.require_selected_curve()?;
        let doc = self.workspace.doc();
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
        let plan = plan_bake_curve(doc, track, ReadView::Committed, options).map_err(js_error)?;
        Ok(self
            .workspace
            .apply_outcome(plan, "Bake curve")
            .map_err(js_error)?
            .is_some())
    }
    /// Bit 0 toggles Stepped and bit 1 toggles Wave on the studio's Pos.X curve.
    pub fn set_modifier_mode(&mut self, mode: u8) -> Result<bool, JsValue> {
        if mode > 3 {
            return Err(js_error(CoreError::NonFiniteOrOutOfDomain("modifier mode")));
        }
        let track = self
            .modifier_track
            .ok_or_else(|| js_error(CoreError::InvalidHandle("Pos.X track")))?;
        self.workspace
            .doc()
            .ensure_track_editable(track)
            .map_err(js_error)?;
        if self.modifier_mode() == Some(mode) {
            return Ok(false);
        }
        self.cancel_interaction()?;
        let doc = self.workspace.doc();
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
        Ok(self
            .workspace
            .apply_outcome(plan, "Set Pos.X modifiers")
            .map_err(js_error)?
            .is_some())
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

    /// Replaces the document only after `.dsbin` validation succeeds under the supplied byte limit.
    pub fn load_dsbin(&mut self, bytes: &[u8], max_bytes: usize) -> Result<(), JsValue> {
        let doc = decode_limited(bytes, max_bytes).map_err(js_error)?;
        // The decoded document can be valid but too wide to frame. Finish all
        // fallible projection work before replacing the active workspace.
        let mut candidate = dopesheet::interaction::TimelineSession::new(
            self.workspace.session().id(),
            self.workspace.session().viewport,
        );
        candidate.frame_all(&doc).map_err(js_error)?;
        let viewport = fit_values(&doc, candidate.viewport).map_err(js_error)?;
        let modifier_track = doc.tracks().find_map(|(id, track)| {
            (track.properties().name == "Pos.X" && matches!(track.kind(), TrackKind::Curve(_)))
                .then_some(id)
        });
        self.workspace.reload_doc(doc).map_err(js_error)?;
        self.workspace.session_mut().viewport = viewport;
        self.modifier_track = modifier_track;
        self.active_button = None;
        self.cursor = CursorHint::Default;
        self.initialization_error = None;
        self.demo_loop = None;
        self.metrics = DocumentMetrics::read(self.workspace.doc());
        self.buffers.clear();
        self.dirty = UpdatedLayers::default();
        self.stop_playback();
        // Imported documents can have a different rate from the demo.
        if matches!(viewport.ruler_mode, RulerMode::Smpte { .. }) {
            self.set_ruler_mode(2)?;
        }
        Ok(())
    }

    /// Returns a JS-owned copy of the committed document's binary archive.
    pub fn export_dsbin(&self) -> Result<Uint8Array, JsValue> {
        let bytes = encode_doc(self.workspace.doc()).map_err(js_error)?;
        Ok(Uint8Array::from(bytes.as_slice()))
    }

    pub fn rebuild_snapshot(&mut self) -> Result<SnapshotStats, JsValue> {
        self.project(true)
    }

    /// Project changes since the last snapshot and repack only affected layers.
    /// Read `dirty_ranges` before the next update to synchronize retained arrays.
    pub fn update_snapshot(&mut self) -> Result<SnapshotStats, JsValue> {
        self.project(false)
    }

    /// Low/high u32 pairs for instance, document, history head, publication,
    /// preview sequence, preview owner and lease sequence. Empty before projection.
    pub fn snapshot_identity(&self) -> Vec<u32> {
        let Some(id) = self.workspace.snapshot().identity else {
            return Vec::new();
        };
        let (owner, lease) = match id.read_view {
            ReadView::Preview(lease) => (lease.owner.0, lease.lease_seq),
            _ => (0, 0),
        };
        [
            id.instance_id.as_u64(),
            id.doc_id.0,
            id.history_head.0,
            id.publish_rev,
            id.preview_seq,
            owner,
            lease,
        ]
        .into_iter()
        .flat_map(u64_words)
        .collect()
    }

    /// Bits 0 through 5 represent ruler, rows, geometry, curves, playhead and overlay.
    pub fn dirty_layers_mask(&self) -> u32 {
        let layers = self.dirty;
        u32::from(layers.ruler)
            | (u32::from(layers.rows) << 1)
            | (u32::from(layers.geometry) << 2)
            | (u32::from(layers.curves) << 3)
            | (u32::from(layers.playhead) << 4)
            | (u32::from(layers.overlay) << 5)
    }

    fn project(&mut self, force: bool) -> Result<SnapshotStats, JsValue> {
        if let Some(error) = &self.initialization_error {
            return Err(js_error(error));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        #[cfg(target_arch = "wasm32")]
        let started = performance_now();

        self.refresh_metrics();
        let layers = if force {
            self.workspace.rebuild_snapshot().map_err(js_error)?;
            UpdatedLayers::ALL
        } else {
            self.workspace.update_snapshot().map_err(js_error)?.0
        };
        let snapshot = self.workspace.snapshot();
        let doc = self.workspace.doc();
        self.buffers.clear_layers(layers);
        if layers.rows {
            self.buffers.pack_rows(doc, self.workspace.header_rows());
        }
        self.buffers.pack(doc, snapshot, layers);
        self.dirty = layers;

        let session = self.workspace.session();
        let mut readout = StackLabel::new();
        format_playhead_readout(
            doc.timebase(),
            session.viewport.ruler_mode,
            session.playback.playhead,
            &mut readout,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let rebuild_us = started.elapsed().as_secs_f64() * 1_000_000.0;
        #[cfg(target_arch = "wasm32")]
        let rebuild_us = (performance_now() - started) * 1000.0;

        Ok(SnapshotStats {
            rows: self.buffers.rows.len() / self.rows_stride(),
            keys: snapshot.dopesheet_keys.len(),
            curve_segments: snapshot.curve_segments.len(),
            m4_strips: snapshot.m4_strips.len(),
            clips: snapshot.clips.len(),
            crossfades: snapshot.crossfades.len(),
            markers: snapshot.markers.len(),
            ruler_ticks: snapshot.ruler_ticks.len(),
            rebuild_us,
            total_doc_keys: self.metrics.total_keys,
            max_track_keys: self.metrics.max_track_keys,
            can_undo: self.workspace.can_undo(),
            can_redo: self.workspace.can_redo(),
            is_playing: session.playback.state == PlayState::Playing,
            readout,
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

    pub fn cursor(&self) -> String {
        match self.cursor {
            CursorHint::Default => "default",
            CursorHint::Grab => "grab",
            CursorHint::Grabbing => "grabbing",
            CursorHint::ResizeEw => "ew-resize",
            CursorHint::ResizeNs => "ns-resize",
            CursorHint::Crosshair => "crosshair",
            CursorHint::Move => "move",
        }
        .into()
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;
}

impl WasmStudio {
    fn from_doc(doc: TimelineDoc, viewport: Viewport2D) -> Self {
        Self {
            metrics: DocumentMetrics::read(&doc),
            workspace: studio_workspace(doc, viewport),
            buffers: SnapshotBuffers::default(),
            dirty: UpdatedLayers::default(),
            initialization_error: None,
            active_button: None,
            cursor: CursorHint::Default,
            modifier_track: None,
            demo_loop: None,
        }
    }

    fn dispatch(&mut self, input: TimelineInput) -> Result<InputOutcome, JsValue> {
        let previous = self.workspace.session().viewport;
        let result = self
            .workspace
            .dispatch_input(input)
            .map_err(js_error)
            .and_then(|outcome| {
                let viewport = self.workspace.session().viewport;
                if viewport != previous {
                    viewport.time_max().map_err(js_error)?;
                }
                Ok(outcome)
            });
        match result {
            Ok(outcome) => {
                self.cursor = outcome.cursor;
                if !outcome.capture_active() {
                    self.active_button = None;
                }
                Ok(outcome)
            }
            Err(error) => {
                self.workspace.session_mut().viewport = previous;
                Err(error)
            }
        }
    }

    fn selected_curve(&self) -> Option<TrackId> {
        let selection = &self.workspace.session().selection;
        selection
            .tracks
            .iter()
            .copied()
            .chain(selection.keys.iter().map(|&(track, _)| track))
            .find(|&track| self.workspace.doc().curve_track(track).is_ok())
    }

    fn require_selected_curve(&self) -> Result<TrackId, JsValue> {
        self.selected_curve()
            .ok_or_else(|| js_error(CoreError::EditRejected("select a scalar curve track first")))
    }

    fn refresh_metrics(&mut self) {
        let doc = self.workspace.doc();
        if doc.history_head() != self.metrics.head {
            self.metrics = DocumentMetrics::read(doc);
        }
    }

    fn fit_document(&mut self) -> dopesheet::Result<()> {
        let viewport = fit_values(self.workspace.doc(), self.workspace.session().viewport)?;
        self.workspace.frame_all()?;
        let framed = &mut self.workspace.session_mut().viewport;
        framed.value_min = viewport.value_min;
        framed.value_max = viewport.value_max;
        framed.scroll_y_px = 0.;
        Ok(())
    }
}

fn studio_workspace(doc: TimelineDoc, viewport: Viewport2D) -> DopesheetWorkspace {
    let mut workspace = DopesheetWorkspace::from_doc(doc, viewport)
        .expect("validated studio viewport and fresh document");
    workspace.session_mut().ripple_options.preview = RipplePreviewMode::LiveReflow;
    workspace
}

#[derive(Debug)]
struct DocumentMetrics {
    head: HistoryHeadId,
    total_keys: usize,
    max_track_keys: usize,
    bounds: Option<(Tick, Tick)>,
}

impl DocumentMetrics {
    fn read(doc: &TimelineDoc) -> Self {
        let mut metrics = Self {
            head: doc.history_head(),
            total_keys: 0,
            max_track_keys: 0,
            bounds: None,
        };
        let mut include = |min: Tick, max: Tick| {
            metrics.bounds = Some(
                metrics
                    .bounds
                    .map_or((min, max), |(a, b)| (a.min(min), b.max(max))),
            );
        };
        for (_, track) in doc.tracks() {
            let times = match track.kind() {
                TrackKind::Curve(curve) => curve.times(),
                TrackKind::Quat(quat) => quat.times(),
                TrackKind::Discrete(discrete) => discrete.times(),
                TrackKind::Clip(clips) => {
                    for range in clips
                        .clips()
                        .iter()
                        .filter_map(|&id| doc.clip(id)?.range().ok())
                    {
                        include(range.start(), range.end());
                    }
                    continue;
                }
                TrackKind::Marker(markers) => {
                    for range in markers
                        .markers()
                        .iter()
                        .filter_map(|&id| doc.marker(id).map(|marker| marker.range))
                    {
                        include(range.start(), range.end());
                    }
                    continue;
                }
                TrackKind::Group => continue,
            };
            metrics.total_keys += times.len();
            metrics.max_track_keys = metrics.max_track_keys.max(times.len());
            if let Some((&first, &last)) = times.first().zip(times.last()) {
                include(first, last);
            }
        }
        metrics
    }
}

fn fit_values(doc: &TimelineDoc, mut viewport: Viewport2D) -> dopesheet::Result<Viewport2D> {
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

fn positive_dimension(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

fn split_mode(viewport: Viewport2D) -> ViewMode {
    let body_height = (viewport.canvas_px.1 - viewport.layout.ruler_height_px).max(1.0);
    ViewMode::Split {
        split_ratio: (viewport.layout.row_height_px * 7.5 / body_height).clamp(0.25, 0.68),
        y_mode: YAxisMode::Raw,
    }
}

fn decode_limited(bytes: &[u8], max_bytes: usize) -> dopesheet::Result<TimelineDoc> {
    if bytes.len() > max_bytes {
        return Err(CoreError::CapacityExceeded {
            required: bytes.len(),
            available: max_bytes,
        });
    }
    decode_doc_with_limits(
        bytes,
        DecodeLimits {
            max_input_bytes: max_bytes,
            ..DecodeLimits::default()
        },
    )
}

fn js_error(error: impl Display) -> JsValue {
    #[cfg(target_arch = "wasm32")]
    return js_sys::Error::new(&error.to_string()).into();
    #[cfg(not(target_arch = "wasm32"))]
    {
        // JavaScript values cannot be allocated by native Rust tests.
        let _ = error;
        JsValue::UNDEFINED
    }
}

fn point(x: f32, y: f32) -> Result<(f32, f32), JsValue> {
    if x.is_finite() && y.is_finite() {
        Ok((x, y))
    } else {
        Err(js_error(CoreError::NonFiniteOrOutOfDomain(
            "pointer coordinates or wheel delta",
        )))
    }
}

fn pointer_button(button: u8) -> Result<PointerButton, JsValue> {
    match button {
        0 => Ok(PointerButton::Primary),
        1 => Ok(PointerButton::Middle),
        2 => Ok(PointerButton::Secondary),
        _ => Err(js_error(CoreError::NonFiniteOrOutOfDomain(
            "pointer button",
        ))),
    }
}

fn modifiers(shift: bool, ctrl: bool, alt: bool) -> Modifiers {
    Modifiers {
        shift,
        ctrl,
        alt,
        command: false,
    }
}

// Each declaration ties one Rust buffer to its element count, stride, and copy API.
// Validate JS Numbers before the binding can coerce them to wasm32 integers.
fn buffer_index(value: f64) -> Option<u32> {
    if (0.0..=f64::from(u32::MAX)).contains(&value) && value.fract() == 0.0 {
        Some(value as u32)
    } else {
        None
    }
}

macro_rules! snapshot_buffers {
    ($($id:literal $layer:ident $field:ident: $element:ty, $array:ty, $stride:literal, $len:ident, $step:ident, $copy:ident;)*) => {
        #[derive(Debug, Default)]
        struct SnapshotBuffers {
            $($field: Vec<$element>,)*
        }

        impl SnapshotBuffers {
            fn clear(&mut self) { self.clear_layers(UpdatedLayers::ALL); }

            fn clear_layers(&mut self, layers: UpdatedLayers) {
                $(if layers.$layer { self.$field.clear(); })*
            }
        }

        #[wasm_bindgen]
        impl WasmStudio {
            /// Triples of buffer id, first element and replacement length.
            /// Zero length means the previous contents were removed.
            pub fn dirty_ranges(&self) -> Vec<u32> {
                let mut ranges = Vec::new();
                $(if self.dirty.$layer {
                    ranges.extend([$id, 0, self.buffers.$field.len() as u32]);
                })*
                ranges
            }

            pub fn buffer_name(&self, id: u32) -> Option<String> {
                match id {
                    $($id => Some(stringify!($field).to_owned()),)*
                    _ => None,
                }
            }

            /// Copy a checked element range to the prefix of a matching typed array.
            /// Invalid ranges, types and undersized destinations leave the array untouched.
            pub fn copy_range_into(&self, id: f64, start: f64, len: f64, dst: &JsValue) -> usize {
                let [Some(id), Some(start), Some(len)] = [id, start, len].map(buffer_index) else {
                    return 0;
                };
                let (start, len) = (start as usize, len as usize);
                let Some(end) = start.checked_add(len) else { return 0 };
                match id {
                    $($id => {
                        let Some(source) = self.buffers.$field.get(start..end) else { return 0 };
                        let Some(array) = dst.dyn_ref::<$array>() else { return 0 };
                        if len > array.length() as usize { return 0; }
                        array.subarray(0, len as u32).copy_from(source);
                        len
                    },)*
                    _ => 0,
                }
            }

            $(
                /// Number of elements in this buffer from the last rebuild.
                pub fn $len(&self) -> usize { self.buffers.$field.len() }

                /// Number of elements per record.
                #[allow(clippy::unused_self)]
                pub fn $step(&self) -> usize { $stride }

                /// Copies into the destination prefix and returns the number of elements copied.
                /// An undersized destination is left untouched and returns zero.
                pub fn $copy(&self, dst: &$array) -> usize {
                    let source = &self.buffers.$field;
                    let len = source.len();
                    let capacity = dst.length() as usize;
                    if len == 0 || len > capacity {
                        return 0;
                    }
                    if len == capacity {
                        dst.copy_from(source);
                    } else {
                        dst.subarray(0, len as u32).copy_from(source);
                    }
                    len
                }
            )*
        }
    };
}

snapshot_buffers! {
    0 rows rows: f32, Float32Array, 2, rows_len, rows_stride, copy_rows_into;
    1 rows row_data: u32, Uint32Array, 8, row_data_len, row_data_stride, copy_row_data_into;
    2 rows track_names: u8, Uint8Array, 1, track_names_len, track_names_stride, copy_track_names_into;
    3 geometry keys_xy: f32, Float32Array, 2, keys_xy_len, keys_xy_stride, copy_keys_xy_into;
    4 geometry key_ids: u32, Uint32Array, 8, key_ids_len, key_ids_stride, copy_key_ids_into;
    5 geometry summary_keys: f32, Float32Array, 2, summary_keys_len, summary_keys_stride, copy_summary_keys_into;
    6 geometry summary_data: u32, Uint32Array, 6, summary_data_len, summary_data_stride, copy_summary_data_into;
    7 geometry density_spans: f32, Float32Array, 4, density_spans_len, density_spans_stride, copy_density_spans_into;
    8 geometry density_data: u32, Uint32Array, 3, density_data_len, density_data_stride, copy_density_data_into;
    9 curves curve_lines: f32, Float32Array, 8, curve_lines_len, curve_lines_stride, copy_curve_lines_into;
    10 geometry curve_data: u32, Uint32Array, 6, curve_data_len, curve_data_stride, copy_curve_data_into;
    11 curves polyline_points: f32, Float32Array, 2, polyline_points_len, polyline_points_stride, copy_polyline_points_into;
    12 curves m4_strips: u32, Uint32Array, 4, m4_strips_len, m4_strips_stride, copy_m4_strips_into;
    13 curves m4_points: f32, Float32Array, 2, m4_points_len, m4_points_stride, copy_m4_points_into;
    14 geometry graph_keys: f32, Float32Array, 2, graph_keys_len, graph_keys_stride, copy_graph_keys_into;
    15 geometry graph_key_ids: u32, Uint32Array, 6, graph_key_ids_len, graph_key_ids_stride, copy_graph_key_ids_into;
    16 geometry tangent_handles: f32, Float32Array, 4, tangent_handles_len, tangent_handles_stride, copy_tangent_handles_into;
    17 geometry tangent_data: u32, Uint32Array, 6, tangent_data_len, tangent_data_stride, copy_tangent_data_into;
    18 geometry clips: f32, Float32Array, 4, clips_len, clips_stride, copy_clips_into;
    19 geometry clip_data: u32, Uint32Array, 12, clip_data_len, clip_data_stride, copy_clip_data_into;
    20 geometry clip_labels: u8, Uint8Array, 1, clip_labels_len, clip_labels_stride, copy_clip_labels_into;
    21 geometry media_segments: f32, Float32Array, 2, media_segments_len, media_segments_stride, copy_media_segments_into;
    22 geometry media_segment_data: u32, Uint32Array, 11, media_segment_data_len, media_segment_data_stride, copy_media_segment_data_into;
    23 geometry crossfades: f32, Float32Array, 4, crossfades_len, crossfades_stride, copy_crossfades_into;
    24 geometry crossfade_data: u32, Uint32Array, 5, crossfade_data_len, crossfade_data_stride, copy_crossfade_data_into;
    25 geometry markers: f32, Float32Array, 3, markers_len, markers_stride, copy_markers_into;
    26 geometry marker_data: u32, Uint32Array, 11, marker_data_len, marker_data_stride, copy_marker_data_into;
    27 geometry marker_labels: u8, Uint8Array, 1, marker_labels_len, marker_labels_stride, copy_marker_labels_into;
    28 ruler ruler_ticks: f32, Float32Array, 3, ruler_ticks_len, ruler_ticks_stride, copy_ruler_ticks_into;
    29 ruler ruler_data: u32, Uint32Array, 5, ruler_data_len, ruler_data_stride, copy_ruler_data_into;
    30 ruler ruler_labels: u8, Uint8Array, 1, ruler_labels_len, ruler_labels_stride, copy_ruler_labels_into;
    31 playhead playhead_x: f32, Float32Array, 1, playhead_x_len, playhead_x_stride, copy_playhead_x_into;
    32 overlay loop_range: f32, Float32Array, 2, loop_range_len, loop_range_stride, copy_loop_range_into;
    33 overlay snap_guides: f32, Float32Array, 1, snap_guides_len, snap_guides_stride, copy_snap_guides_into;
    34 overlay snap_guide_data: u32, Uint32Array, 3, snap_guide_data_len, snap_guide_data_stride, copy_snap_guide_data_into;
    35 overlay marquee_rect: f32, Float32Array, 4, marquee_rect_len, marquee_rect_stride, copy_marquee_rect_into;
    36 geometry crossfade_envelopes: u32, Uint32Array, 17, crossfade_envelopes_len, crossfade_envelopes_stride, copy_crossfade_envelopes_into;
}

impl SnapshotBuffers {
    fn pack_rows(&mut self, doc: &TimelineDoc, rows: &[VisibleTrackRow]) {
        for row in rows {
            let Some(track) = doc.track(row.track_id) else {
                continue;
            };
            let [offset, len] = push_label(&mut self.track_names, &track.properties().name);
            let [index, generation] = id_words(row.track_id.raw());
            let count = match track.kind() {
                TrackKind::Group => 0,
                TrackKind::Curve(curve) => curve.times().len(),
                TrackKind::Quat(quat) => quat.times().len(),
                TrackKind::Discrete(discrete) => discrete.times().len(),
                TrackKind::Clip(clip) => clip.clips().len(),
                TrackKind::Marker(marker) => marker.markers().len(),
            };
            let kind = match row.kind {
                VisibleTrackKind::Group => 0,
                VisibleTrackKind::Curve => 1,
                VisibleTrackKind::Quat => 2,
                VisibleTrackKind::Discrete => 3,
                VisibleTrackKind::Clip => 4,
                VisibleTrackKind::Marker => 5,
            };
            let flags = u32::from(row.selected)
                | (u32::from(row.collapsed) << 1)
                | (u32::from(row.muted) << 2)
                | (u32::from(row.solo) << 3)
                | (u32::from(row.locked) << 4)
                | (u32::from(row.effective_locked) << 5);
            self.rows.extend([row.row_y_px, row.height_px]);
            self.row_data.extend([
                index,
                generation,
                row.depth as u32,
                kind,
                flags,
                count as u32,
                offset,
                len,
            ]);
        }
    }

    fn pack(&mut self, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot, layers: UpdatedLayers) {
        if layers.geometry {
            self.pack_keys(snapshot);
            self.pack_media(doc, snapshot);
            self.pack_graph_styles(snapshot);
        }
        if layers.curves || layers.geometry {
            self.pack_graph(snapshot, layers);
        }
        if layers.ruler {
            self.pack_ruler(doc.timebase(), snapshot);
        }
        if layers.playhead {
            self.playhead_x.push(snapshot.playhead_x_px);
        }
        if layers.overlay {
            self.pack_overlay(snapshot);
        }
    }

    fn pack_keys(&mut self, snapshot: &TimelineViewSnapshot) {
        for key in &snapshot.dopesheet_keys {
            self.keys_xy.extend([key.x_px, key.row_y_px]);
            let [ti, tg] = id_words(key.track_id.raw());
            let [ki, kg] = id_words(key.key_id.raw());
            let [lo, hi] = tick_words(key.tick);
            let flags =
                selection_flags(key.selected, key.hovered) | (u32::from(key.has_dual_value) << 2);
            self.key_ids.extend([
                ti,
                tg,
                ki,
                kg,
                lo,
                hi,
                interpolation_code(key.interpolation),
                flags,
            ]);
        }
        for key in &snapshot.summary_keys {
            self.summary_keys.extend([key.x_px, key.row_y_px]);
            let [ti, tg] = id_words(key.group_track_id.raw());
            let [lo, hi] = tick_words(key.tick);
            let flags = u32::from(key.all_selected) | (u32::from(key.any_selected) << 1);
            self.summary_data
                .extend([ti, tg, lo, hi, key.key_count as u32, flags]);
        }
        for span in &snapshot.density_spans {
            self.density_spans.extend([
                span.min_x_px,
                span.max_x_px,
                span.row_y_px,
                span.normalized_density,
            ]);
            let [ti, tg] = id_words(span.track_id.raw());
            self.density_data.extend([ti, tg, span.key_count as u32]);
        }
    }

    fn pack_graph(&mut self, snapshot: &TimelineViewSnapshot, layers: UpdatedLayers) {
        for &segment in &snapshot.curve_segments {
            let (track, selected, kind, points, start, len) = match segment {
                VisibleCurveSegment::Line {
                    track_id,
                    selected,
                    p0,
                    p1,
                    ..
                } => (track_id, selected, 0, [p0, p1, [0.0; 2], [0.0; 2]], 0, 0),
                VisibleCurveSegment::Step {
                    track_id,
                    selected,
                    p0,
                    p1,
                    p2,
                    ..
                } => (track_id, selected, 1, [p0, p1, p2, [0.0; 2]], 0, 0),
                VisibleCurveSegment::CubicBezier {
                    track_id,
                    selected,
                    p0,
                    p1,
                    p2,
                    p3,
                    ..
                } => (track_id, selected, 2, [p0, p1, p2, p3], 0, 0),
                VisibleCurveSegment::Polyline {
                    track_id,
                    selected,
                    point_start,
                    point_len,
                    ..
                } => (track_id, selected, 3, [[0.0; 2]; 4], point_start, point_len),
            };
            let [ti, tg] = id_words(track.raw());
            if layers.curves {
                self.curve_lines.extend(points.into_iter().flatten());
            }
            if layers.geometry {
                self.curve_data.extend([
                    ti,
                    tg,
                    kind,
                    u32::from(selected),
                    start as u32,
                    len as u32,
                ]);
            }
        }
        if !layers.curves {
            return;
        }
        self.polyline_points
            .extend(snapshot.polyline_points.iter().flatten().copied());
        for strip in &snapshot.m4_strips {
            let [ti, tg] = id_words(strip.track_id.raw());
            self.m4_strips
                .extend([ti, tg, strip.point_start as u32, strip.point_len as u32]);
        }
        self.m4_points
            .extend(snapshot.m4_points.iter().flatten().copied());
    }

    fn pack_graph_styles(&mut self, snapshot: &TimelineViewSnapshot) {
        for key in &snapshot.graph_keys {
            let [ti, tg] = id_words(key.track_id.raw());
            let [ki, kg] = id_words(key.key_id.raw());
            self.graph_keys.extend(key.position_px);
            self.graph_key_ids.extend([
                ti,
                tg,
                ki,
                kg,
                interpolation_code(key.interpolation),
                selection_flags(key.selected, key.hovered),
            ]);
        }
        for handle in &snapshot.tangent_handles {
            self.tangent_handles.extend(handle.knot_px);
            self.tangent_handles.extend(handle.handle_px);
            let [ti, tg] = id_words(handle.track_id.raw());
            let [ki, kg] = id_words(handle.key_id.raw());
            let side = u32::from(handle.side == TangentSide::Outgoing);
            self.tangent_data.extend([
                ti,
                tg,
                ki,
                kg,
                side,
                selection_flags(handle.selected, handle.hovered),
            ]);
        }
    }

    fn pack_media(&mut self, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        for clip in &snapshot.clips {
            self.clips
                .extend([clip.x0, clip.x1, clip.row_y, clip.height]);
            let [ti, tg] = id_words(clip.track_id.raw());
            let [ci, cg] = id_words(clip.clip_id.raw());
            let loop_mode = match clip.loop_mode {
                ClipLoopMode::Clamp => 0,
                ClipLoopMode::Loop => 1,
                ClipLoopMode::PingPong => 2,
            };
            let mut fallback = StackLabel::<32>::new();
            let label = match clip.payload.0 {
                101 => "Establishing",
                102 => "Hero Action",
                103 => "Audio Bed",
                _ => {
                    let _ = write!(fallback, "Clip {}", clip.payload.0);
                    fallback.as_str()
                }
            };
            let [offset, len] = push_label(&mut self.clip_labels, label);
            let [lo, hi] = u64_words(clip.payload.0);
            let flags =
                selection_flags(clip.selected, clip.hovered) | (u32::from(clip.has_warp) << 2);
            self.clip_data.extend([
                ti,
                tg,
                ci,
                cg,
                loop_mode,
                flags,
                clip.media_segment_start as u32,
                clip.media_segment_len as u32,
                offset,
                len,
                lo,
                hi,
            ]);
        }
        for segment in &snapshot.clip_media_segments {
            self.media_segments.extend([segment.x0, segment.x1]);
            self.media_segment_data
                .extend(real_words(segment.source_start_tick));
            self.media_segment_data
                .extend(real_words(segment.source_end_tick));
            self.media_segment_data
                .extend(u64_words(segment.lap as u64));
            self.media_segment_data.push(u32::from(segment.reversed));
        }
        for fade in &snapshot.crossfades {
            self.crossfades
                .extend([fade.x0, fade.x1, fade.row_y, fade.height]);
            let [ti, tg] = id_words(fade.track_id.raw());
            let [fi, fg] = id_words(fade.transition_id.raw());
            self.crossfade_data.extend([
                ti,
                tg,
                fi,
                fg,
                u32::from(fade.curve == TransitionCurve::SmoothStep),
            ]);
            let phase = fade.envelope.phase;
            let (kind, params) = match phase.curve {
                dopesheet::FadeCurve::Linear => (0, [0.; 4]),
                dopesheet::FadeCurve::SmoothStep => (1, [0.; 4]),
                dopesheet::FadeCurve::CubicBezier { x1, y1, x2, y2 } => (2, [x1, y1, x2, y2]),
                dopesheet::FadeCurve::Exponential { exponent } => (3, [exponent, 0., 0., 0.]),
            };
            let words = &mut self.crossfade_envelopes;
            words.extend(id_words(fade.envelope.rising_clip.raw()));
            words.extend(tick_words(phase.start));
            words.extend(tick_words(phase.duration));
            words.extend(tick_words(fade.visible_offset));
            words.push(kind);
            for value in params {
                words.extend(u64_words(value.to_bits()));
            }
        }
        for marker in &snapshot.markers {
            let authored = doc.marker(marker.marker_id);
            let label = authored.map_or("Marker", |marker| marker.label.as_str());
            let range = authored.is_some_and(|marker| !marker.range.is_empty());
            let [offset, len] = push_label(&mut self.marker_labels, label);
            let [ti, tg] = id_words(marker.track_id.raw());
            let [mi, mg] = id_words(marker.marker_id.raw());
            let [lo, hi] = u64_words(marker.payload.0);
            self.markers.extend([marker.x0, marker.x1, marker.row_y]);
            self.marker_data.extend([
                ti,
                tg,
                mi,
                mg,
                marker.color_token,
                u32::from(marker.selected),
                u32::from(range),
                offset,
                len,
                lo,
                hi,
            ]);
        }
    }

    fn pack_ruler(&mut self, timebase: &Timebase, snapshot: &TimelineViewSnapshot) {
        let mut label = StackLabel::<64>::new();
        for tick in &snapshot.ruler_ticks {
            self.ruler_ticks
                .extend([tick.x_px, tick.line_strength, tick.label_alpha]);
            let [lo, hi] = tick_words(tick.tick);
            let tier = match tick.tier {
                TickTier::Small => 0,
                TickTier::Medium => 1,
                TickTier::Big => 2,
            };
            format_grid_label(timebase, tick.label, &mut label);
            let [offset, len] = push_label(&mut self.ruler_labels, label.as_str());
            self.ruler_data.extend([lo, hi, tier, offset, len]);
        }
    }

    fn pack_overlay(&mut self, snapshot: &TimelineViewSnapshot) {
        if let Some((x0, x1)) = snapshot.loop_range_x_px {
            self.loop_range.extend([x0, x1]);
        }
        for guide in &snapshot.snap_guides_px {
            let [lo, hi] = tick_words(guide.tick);
            let kind = match guide.kind {
                SnapTargetKind::Playhead => 0,
                SnapTargetKind::FrameGrid => 1,
                SnapTargetKind::MusicalGrid => 2,
                SnapTargetKind::Marker => 3,
                SnapTargetKind::ClipEdge => 4,
                SnapTargetKind::Key => 5,
                _ => u32::MAX,
            };
            self.snap_guides.push(guide.x_px);
            self.snap_guide_data.extend([lo, hi, kind]);
        }
        if let Some(rect) = snapshot.selection_rect {
            self.marquee_rect
                .extend([rect.min_x, rect.min_y, rect.max_x, rect.max_y]);
        }
    }
}

fn id_words(id: RawSlotId) -> [u32; 2] {
    [id.index, id.generation]
}

fn u64_words(bits: u64) -> [u32; 2] {
    [bits as u32, (bits >> 32) as u32]
}

fn tick_words(tick: Tick) -> [u32; 2] {
    u64_words(tick.as_i64() as u64)
}

fn real_words(tick: TickReal) -> [u32; 4] {
    let [frac_lo, frac_hi] = u64_words(tick.raw_q64_64() as u64);
    let [lo, hi] = tick_words(tick.floor_tick());
    [frac_lo, frac_hi, lo, hi]
}

fn push_label(bytes: &mut Vec<u8>, label: &str) -> [u32; 2] {
    let offset = bytes.len();
    bytes.extend_from_slice(label.as_bytes());
    [offset as u32, label.len() as u32]
}

fn selection_flags(selected: bool, hovered: bool) -> u32 {
    u32::from(selected) | (u32::from(hovered) << 1)
}

fn interpolation_code(interpolation: Interpolation) -> u32 {
    match interpolation {
        Interpolation::Constant => 0,
        Interpolation::Linear => 1,
        Interpolation::CubicBezier => 2,
        Interpolation::Easing(_) => 3,
    }
}

struct Demo {
    doc: TimelineDoc,
    position: TrackId,
    key: KeyId,
    loop_range: TickRange,
}

fn studio_demo() -> dopesheet::Result<Demo> {
    let mut doc = TimelineDoc::new(DocId(1));
    doc.set_timebase(Timebase {
        ticks_per_second: FLICKS_PER_SECOND,
        frame_rate: FrameRate::NTSC_29_97,
        tempo_map: TempoMap::try_new(
            FLICKS_PER_SECOND,
            vec![
                TempoPoint::try_new(0.0, 120.0, TempoCurve::LinearRamp)?,
                TempoPoint::try_new(8.0, 148.0, TempoCurve::Constant)?,
            ],
        )?,
        time_sig_map: TimeSigMap::try_new(vec![
            TimeSigChange {
                bar: 0,
                numerator: 4,
                denominator: 4,
                beat_grouping: None,
            },
            TimeSigChange {
                bar: 2,
                numerator: 7,
                denominator: 8,
                beat_grouping: Some(SmallGrouping::try_new(&[2, 2, 3])?),
            },
        ])?,
    })?;
    let hero = add_track(
        &mut doc,
        None,
        TrackKind::Group,
        "Hero Rig",
        UnitTag::Unitless,
    )?;
    let mut position = CurveTrack::default();
    for (time, value, in_dv, out_dv) in [
        (0.0, -0.18, 0.0, 0.54),
        (2.2, 0.83, -0.06, 0.12),
        (4.8, -0.32, 0.05, -0.06),
        (7.5, 0.72, -0.04, 0.11),
        (9.6, 0.25, 0.23, 0.0),
    ] {
        position.insert_key(CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                in_dt: -0.56 * FLICKS_PER_SECOND as f64,
                out_dt: 0.74 * FLICKS_PER_SECOND as f64,
                in_dv,
                out_dv,
            },
        ))?;
    }
    let key = position.dense_to_key()[1];
    let position = add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(position),
        "Pos.X",
        UnitTag::Meters,
    )?;

    let mut rotation = CurveTrack::default();
    for (time, value, pre_value, interpolation) in [
        (
            0.50,
            -0.88,
            None,
            Interpolation::Easing(EasingSpec {
                kind: EasingKind::Back,
                dir: EasingDir::Out,
            }),
        ),
        (3.00, -0.46, None, Interpolation::Constant),
        (
            5.40,
            -1.02,
            Some(-0.46),
            Interpolation::Easing(EasingSpec {
                kind: EasingKind::Elastic,
                dir: EasingDir::Out,
            }),
        ),
        (8.60, -0.65, None, Interpolation::Linear),
    ] {
        let mut key = CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation,
                ..KeyTangent::default()
            },
        );
        key.pre_value = pre_value;
        rotation.insert_key(key)?;
    }
    add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(rotation),
        "Rot.Z",
        UnitTag::Radians,
    )?;

    let mut fov = CurveTrack::default();
    for (time, degrees, in_dv, out_dv) in [
        (0.0, 48.0_f64, 0.0, 0.24),
        (2.8, 64.0, -0.04, 0.01),
        (6.0, 34.0, 0.05, -0.03),
        (9.5, 66.0, -0.06, 0.0),
    ] {
        fov.insert_key(CurveKey::new(
            seconds(time),
            degrees.to_radians(),
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                in_dt: -0.7 * FLICKS_PER_SECOND as f64,
                out_dt: 0.8 * FLICKS_PER_SECOND as f64,
                in_dv,
                out_dv,
            },
        ))?;
    }
    add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(fov),
        "Camera.FOV",
        UnitTag::Radians,
    )?;

    let mut mocap = CurveTrack::default();
    let step = (10 * FLICKS_PER_SECOND) / MOCAP_KEYS as i64;
    for index in 0..MOCAP_KEYS {
        let phase = index as f64 / MOCAP_KEYS as f64;
        let value = match index {
            31_400 => 1.35,
            31_401 => -1.15,
            68_200 => 1.20,
            _ => {
                (phase * 43.0).sin() * 0.30
                    + (phase * 180.0).cos() * 0.085
                    + (phase * 1700.0).sin() * 0.038
                    - 0.08
            }
        };
        mocap.insert_key(CurveKey::new(
            Tick(index as i64 * step),
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        ))?;
    }
    add_track(
        &mut doc,
        None,
        TrackKind::Curve(mocap),
        "Mocap.SpineY",
        UnitTag::Meters,
    )?;

    let shots = add_track(
        &mut doc,
        None,
        TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        "Shots & Audio",
        UnitTag::Unitless,
    )?;
    let left = doc.add_clip(
        shots,
        Clip::new(
            range(0.2, 3.65)?,
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(101),
        )?,
    )?;
    let right = doc.add_clip(
        shots,
        Clip::new(
            range(3.0, 3.6)?,
            seconds(0.5),
            FrameRate::FPS_24,
            PayloadId(102),
        )?,
    )?;
    let fade = doc
        .crossfade(shots, left, right)
        .ok_or(CoreError::InvalidHandle("demo crossfade"))?;
    doc.set_transition_curve(fade.id, TransitionCurve::SmoothStep)?;
    let mut ping_pong = Clip::new(
        range(7.0, 2.8)?,
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(103),
    )?;
    ping_pong.available_range = Some(range(0.0, 1.35)?);
    ping_pong.time_warp = ClipTimeWarp::Linear(1.5);
    ping_pong.loop_mode = ClipLoopMode::PingPong;
    ping_pong.set_legacy_fades(seconds(0.12), seconds(0.20))?;
    doc.add_clip(shots, ping_pong)?;

    let cues = add_track(
        &mut doc,
        None,
        TrackKind::Marker(MarkerTrack::default()),
        "Story Cues",
        UnitTag::Unitless,
    )?;
    for (start, duration, payload, label, color) in [
        (0.2, 1.4, 201, "Intro", 0x0072_D8B9),
        (2.8, 0.0, 202, "Tempo ramp", 0x00F0_B264),
        (4.8, 1.8, 203, "Impact", 0x00DA_9AD9),
        (8.6, 0.0, 204, "Outro", 0x008D_B1FF),
    ] {
        let mut marker = Marker::new(range(start, duration)?, PayloadId(payload), label.into());
        marker.color_token = color;
        doc.add_marker(cues, marker)?;
    }
    Ok(Demo {
        doc,
        position,
        key,
        loop_range: range(0.85, 7.9)?,
    })
}

fn add_track(
    doc: &mut TimelineDoc,
    parent: Option<TrackId>,
    kind: TrackKind,
    name: &str,
    unit: UnitTag,
) -> dopesheet::Result<TrackId> {
    let track = doc.add_track(parent, kind)?;
    doc.set_track_properties(
        track,
        TrackProperties {
            name: name.into(),
            unit,
            ..TrackProperties::default()
        },
    )?;
    Ok(track)
}

fn seconds(value: f64) -> Tick {
    Tick((value * FLICKS_PER_SECOND as f64).round() as i64)
}

fn range(start: f64, duration: f64) -> dopesheet::Result<TickRange> {
    TickRange::try_new(seconds(start), seconds(duration))
}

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
        requests: &[u32],
        weights: &[f64],
        slots: usize,
    ) -> Result<WasmCurvePlan, JsValue> {
        use dopesheet::eval::{BlendMode, CompiledCurvePlan, CurveEvalRequest, PlaybackScratch};
        let (records, tail) = requests.as_chunks::<4>();
        if !tail.is_empty() || records.len() != weights.len() {
            return Err(js_error("invalid curve request layout"));
        }
        let requests = records
            .iter()
            .zip(weights)
            .map(|(&[index, generation, slot, blend], &weight)| {
                Ok(CurveEvalRequest {
                    track: TrackId::from_raw(index, generation),
                    slot: slot as usize,
                    weight,
                    blend: match blend {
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

    pub fn edit_capabilities(&self) -> u16 {
        self.workspace.edit_capabilities().bits()
    }

    /// Bits 0..9 enable selection, transport, keys, tangents, clips, markers,
    /// hierarchy, track properties, history and clipboard respectively.
    pub fn set_edit_capabilities(&mut self, bits: u16) -> Result<(), JsValue> {
        let caps =
            EditCapabilities::from_bits(bits).ok_or_else(|| js_error("unknown capability"))?;
        self.workspace
            .set_edit_capabilities(caps)
            .map_err(js_error)?;
        if self.workspace.captured_button().is_none() {
            self.active_button = None;
        }
        Ok(())
    }

    pub fn toggle_collapsed(&mut self, index: u32, generation: u32) -> Result<bool, JsValue> {
        self.workspace
            .toggle_collapsed(TrackId::from_raw(index, generation))
            .map_err(js_error)
    }

    pub fn set_interaction_profile(
        &mut self,
        drag_threshold: f32,
        zoom_sensitivity: f32,
        pan_scale: f32,
        ruler_only: bool,
        shift_axis_lock: bool,
    ) -> Result<(), JsValue> {
        use dopesheet::interaction::PlayheadHitMode;
        if ![drag_threshold, zoom_sensitivity, pan_scale]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.)
        {
            return Err(js_error("invalid interaction profile"));
        }
        let profile = &mut self.workspace.session_mut().profile;
        profile.drag_threshold_px = drag_threshold;
        profile.wheel_zoom_sensitivity = zoom_sensitivity;
        profile.wheel_pan_px_per_line = pan_scale;
        profile.playhead_hit_mode = if ruler_only {
            PlayheadHitMode::RulerOnly
        } else {
            PlayheadHitMode::GlobalPriority
        };
        profile.shift_axis_lock = shift_axis_lock;
        Ok(())
    }

    /// Arrow modes are frame (0), fixed positive tick count (1), beat (2) and next key (3).
    pub fn set_arrow_step(&mut self, mode: u8, ticks: i64) -> Result<(), JsValue> {
        use dopesheet::interaction::ArrowStepMode;
        self.workspace.session_mut().profile.arrow_step_mode = match mode {
            0 => ArrowStepMode::Frame,
            1 if ticks > 0 => ArrowStepMode::Tick(Tick(ticks)),
            2 => ArrowStepMode::Beat,
            3 => ArrowStepMode::NextKey,
            _ => return Err(js_error("invalid arrow step")),
        };
        Ok(())
    }

    /// Tie breaks are earlier (0), later (1) and drag direction (2).
    pub fn set_snap_policy(
        &mut self,
        time: bool,
        value: bool,
        priority_first: bool,
        tie_break: u8,
        acquire_px: f32,
        release_px: f32,
    ) -> Result<(), JsValue> {
        use dopesheet::interaction::{HysteresisPolicy, SnapRanking, SnapTieBreak};
        if !acquire_px.is_finite()
            || !release_px.is_finite()
            || acquire_px < 0.
            || release_px < acquire_px
        {
            return Err(js_error("invalid snap radii"));
        }
        let session = self.workspace.session_mut();
        let policy = &mut session.profile.snap_policy;
        policy.tie_break = match tie_break {
            0 => SnapTieBreak::Earlier,
            1 => SnapTieBreak::Later,
            2 => SnapTieBreak::DragDirection,
            _ => return Err(js_error("invalid snap tie break")),
        };
        policy.ranking = if priority_first {
            SnapRanking::PriorityThenDistance
        } else {
            SnapRanking::DistanceThenPriority
        };
        policy.hysteresis = HysteresisPolicy {
            acquire_px,
            release_px,
        };
        session.snap_config.enabled_time = time;
        session.snap_config.enabled_value = value;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
