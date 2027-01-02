use super::{WasmStudio, abi::js_error, pack::u64_words, transport::encode_repaint_hint};
use dopesheet::UpdatedLayers;
use dopesheet::format::{StackLabel, format_playhead_readout};
use dopesheet::interaction::PlayState;
use dopesheet::model::preview::ReadView;
use wasm_bindgen::prelude::*;

/// Counts and timing for a completed snapshot rebuild.
#[derive(Debug)]
#[wasm_bindgen]
pub struct SnapshotStats {
    #[wasm_bindgen(readonly)]
    pub rows: usize,
    #[wasm_bindgen(readonly)]
    pub keys: usize,
    #[wasm_bindgen(readonly)]
    pub curve_segments: usize,
    #[wasm_bindgen(readonly)]
    pub m4_strips: usize,
    #[wasm_bindgen(readonly)]
    pub clips: usize,
    #[wasm_bindgen(readonly)]
    pub crossfades: usize,
    #[wasm_bindgen(readonly)]
    pub markers: usize,
    #[wasm_bindgen(readonly)]
    pub hold_spans: usize,
    #[wasm_bindgen(readonly)]
    pub ruler_ticks: usize,
    #[wasm_bindgen(readonly)]
    pub secondary_ruler_ticks: usize,
    #[wasm_bindgen(readonly)]
    pub pinned_rows_height_px: f32,
    #[wasm_bindgen(readonly)]
    pub rebuild_us: f64,
    #[wasm_bindgen(readonly)]
    pub total_doc_keys: usize,
    #[wasm_bindgen(readonly)]
    pub max_track_keys: usize,
    #[wasm_bindgen(readonly)]
    pub can_undo: bool,
    #[wasm_bindgen(readonly)]
    pub can_redo: bool,
    #[wasm_bindgen(readonly)]
    pub is_playing: bool,
    #[wasm_bindgen(readonly)]
    pub repaint_hint: u8,
    #[wasm_bindgen(readonly)]
    pub repaint_after_ms: u32,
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
    pub fn rebuild_snapshot(&mut self) -> Result<SnapshotStats, JsValue> {
        self.project(true)
    }

    /// Project changes since the last snapshot and repack only affected layers.
    /// Read `dirty_ranges` before the next update to synchronize retained arrays.
    pub fn update_snapshot(&mut self) -> Result<SnapshotStats, JsValue> {
        self.project(false)
    }

    /// Graph ticks as value, canvas Y, fraction from the minimum, and zero bit.
    pub fn value_axis_ticks(&self, target_spacing_px: f32) -> Vec<f64> {
        let Ok(axis) = self
            .workspace
            .snapshot()
            .value_axis(&self.workspace.session().viewport)
        else {
            return Vec::new();
        };
        axis.ticks_iter(target_spacing_px)
            .flat_map(|tick| {
                [
                    tick.value,
                    f64::from(tick.y_px),
                    tick.fraction,
                    f64::from(tick.is_zero),
                ]
            })
            .collect()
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

    /// Bits 0..8 cover ruler, rows, geometry, curves, playhead, overlay, selection, hover and controls.
    pub fn dirty_layers_mask(&self) -> u32 {
        let layers = self.dirty;
        u32::from(layers.ruler)
            | (u32::from(layers.rows) << 1)
            | (u32::from(layers.geometry) << 2)
            | (u32::from(layers.curves) << 3)
            | (u32::from(layers.playhead) << 4)
            | (u32::from(layers.overlay) << 5)
            | (u32::from(layers.selection) << 6)
            | (u32::from(layers.hover) << 7)
            | (u32::from(layers.controls) << 8)
    }
    pub fn static_content_revision(&self) -> u64 {
        self.workspace.layer_revisions().static_content
    }
    pub fn interaction_revision(&self) -> u64 {
        self.workspace.layer_revisions().interaction
    }
    pub fn selection_revision(&self) -> u64 {
        self.workspace.layer_revisions().selection
    }
    pub fn hover_revision(&self) -> u64 {
        self.workspace.layer_revisions().hover
    }
    pub fn controls_revision(&self) -> u64 {
        self.workspace.layer_revisions().controls
    }
    pub fn overlay_revision(&self) -> u64 {
        self.workspace.layer_revisions().overlay
    }
    pub fn control_storage_revision(&self) -> u64 {
        self.workspace.layer_revisions().control_storage
    }
    pub fn non_playhead_revision(&self) -> u64 {
        self.workspace.layer_revisions().non_playhead
    }
    pub fn playhead_revision(&self) -> u64 {
        self.workspace.layer_revisions().playhead
    }
    pub fn rows_revision(&self) -> u64 {
        self.workspace.layer_revisions().rows
    }
    pub fn storage_revision(&self) -> u64 {
        self.workspace.layer_revisions().storage
    }
    pub fn header_rows_revision(&self) -> u64 {
        self.workspace.header_rows_revision()
    }
    pub fn snapshot_instance_id(&self) -> u64 {
        self.workspace.layer_revisions().snapshot_id
    }
}

impl WasmStudio {
    pub(super) fn clear_projection(&mut self) {
        self.buffers.clear();
        self.dirty = UpdatedLayers::default();
    }
    fn project(&mut self, force: bool) -> Result<SnapshotStats, JsValue> {
        self.mutate(|studio| studio.try_project(force))
            .inspect_err(|_| self.clear_projection())
    }
    fn try_project(&mut self, force: bool) -> Result<SnapshotStats, JsValue> {
        if let Some(error) = &self.initialization_error {
            return Err(js_error(error));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        #[cfg(target_arch = "wasm32")]
        let started = performance_now();

        self.refresh_metrics();
        // A failure can precede invalidation of the workspace's own projection.
        // Always refill every array after the bridge has discarded its copy.
        let mut layers = if force || self.buffers.playhead_x.is_empty() {
            self.workspace.rebuild_snapshot().map_err(js_error)?;
            UpdatedLayers::ALL
        } else {
            self.workspace
                .update_snapshot_detailed()
                .map_err(js_error)?
                .layers
        };
        let drag_feedback = self.workspace.session().active_drag_feedback();
        let snapshot = self.workspace.snapshot();
        let doc = self.workspace.doc();
        let replacements = self.buffers.begin_projection(doc, snapshot, layers);
        if layers.rows {
            self.buffers.pack_rows(doc, self.workspace.header_rows());
        }
        self.buffers
            .pack(doc, snapshot, replacements, drag_feedback);
        self.buffers.record_replacements(replacements);
        if !replacements.overlay && self.buffers.sync_drag_feedback(drag_feedback) {
            layers.overlay = true;
        }
        self.dirty = layers;

        let session = self.workspace.session();
        let mut readout = StackLabel::new();
        format_playhead_readout(
            doc.timebase(),
            session.viewport.ruler_mode,
            session.playback().playhead(),
            &mut readout,
        );
        let (repaint_hint, repaint_after_ms) = encode_repaint_hint(self.effective_repaint_hint());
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
            hold_spans: snapshot.hold_spans.len(),
            ruler_ticks: snapshot.ruler_ticks.len(),
            secondary_ruler_ticks: snapshot.secondary_ruler_ticks.len(),
            pinned_rows_height_px: snapshot.pinned_rows_height_px,
            rebuild_us,
            total_doc_keys: self.metrics.total_keys,
            max_track_keys: self.metrics.max_track_keys,
            can_undo: self.workspace.can_undo(),
            can_redo: self.workspace.can_redo(),
            is_playing: session.playback().state() == PlayState::Playing,
            repaint_hint,
            repaint_after_ms,
            readout,
        })
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;
}
