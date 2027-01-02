//! Browser bindings for a Dopesheet studio workspace and its renderer-independent Schema 6 snapshot.
//!
//! # Optional Cargo Features
//!
//! - `nle` *(default)*: Enables clip planning, drag gestures, `LiveReflow`, and `GhostOverlay`.
//! - `binary` *(default)*: Enables `.dsbin` v2/v1 import and export (`load_dsbin`, `export_dsbin`).
//! - `demo` *(default)*: Enables the built-in v0.8 flagship showcase scene (`WasmStudio::new_studio_demo`).
//!
//! Curve-only browser editors can disable all default features (`default-features = false`) and
//! construct an empty workspace via `new WasmStudio(width, height)` with zero `serde` dependency.
//!
//! # Schema 6 Retained Contract
//!
//! [`SCHEMA_VERSION`] is `6` and [`BUFFER_COUNT`] is `91` (typed-array buffers `0..=90`):
//! - Static geometry (`0..=39`, `40 = m4_spans`, `51 = curve_ranges`, `54..=58`, `74..=84`,
//!   `86..=90`) is decoupled from dynamic interaction (`16..=17`, `41..=50`, `53`, `64..=65`,
//!   `72..=73`) and overlay (`32..=35`, `39`, `59..=63`, `66..=71`, `85`) buffers so hover,
//!   selection, and drag overlays never invalidate cached static layers.
//! - `dirty_ranges` (buffer `52`) emits 4-word sub-range patches
//!   `[buffer_id, first_elem, patch_len, new_total_len]` driven by `ProjectionDamage`, covering
//!   all 12 `RowPrimitiveRanges` slots, multi-series `QuatTrack` curves, and lightweight
//!   `ProjectionDamage::Styles` updates to `curve_flags` (buffer `84`) without curve
//!   re-tessellation. Pure playback emits zero patches.
//! - `row_data` (buffer `1`) uses stride `10` (`name_match_start: u32`, `name_match_end: u32`,
//!   plus `curve_pinned` bit 9, `ruler_pinned` bit 10, and `row_pinned` bit 11 in row flags),
//!   paired with `SnapshotStats::pinned_rows_height_px` and `WasmStudio::pinned_rows_height_px()`.
//! - Dual-ruler ticks pack into `secondary_ruler_ticks` (`88`, `f32`, stride `3`),
//!   `secondary_ruler_data` (`89`, `u32`, stride `5`), and `secondary_ruler_labels` (`90`, `u8`,
//!   stride `1`) on the `ruler` layer.
//! - `key_ids` word 7 and `graph_key_ids` / `dense_graph_key_ids` word 5 pack `KeyframeType`
//!   in bits `8..=10`; `tangent_data` word 5 bit 2 packs `weighted`; `curve_data` word 3 byte 3
//!   packs `GraphSeriesKind`; `hover_target` adds kinds `10 = MarkerEdge`, `11 = RazorCut`,
//!   `12 = ClipWarpKey`, `13 = WorkRangeEdge`, and `14 = WorkRangeBody`; `drag_feedback_data`
//!   uses stride `11` preserving all ticks as full `i64` dual words `(lo, hi)` with kinds
//!   `1..=15` (`14 = WorkRange`, `15 = TimeExtend`).
//! - Low-frequency Studio panel bridges (`toolbar_state_json`, `breadcrumb_json`, `outliner_json`,
//!   `inspector_json`, `context_menu_json`, `history_json`, `time_bar_geometry_json`,
//!   `value_bar_geometry_json`) delegate directly to `dopesheet::studio` with zero `serde`
//!   dependency and validate `DocumentStamp` / `HistoryJumpStamp` tokens on every panel mutation.
//!
//! Snapshot extractors copy into caller-owned typed arrays (lengths and strides are in elements).
//! See the crate `README.md` for full buffer layouts and the
//! [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md)
//! for browser integration recipes.

#![forbid(unsafe_code)]

mod abi;
#[cfg(feature = "binary")]
mod archive;
mod authoring;
mod buffers;
#[cfg(feature = "demo")]
mod demo;
mod input;
mod json;
mod metrics;
mod outliner;
mod pack;
mod playback;
mod profile;
mod projection;
mod studio_bridge;
mod transport;
mod viewport;
mod workspace_bridge;

use buffers::SnapshotBuffers;
use dopesheet::interaction::PointerButton;
use dopesheet::model::TimelineDoc;
use dopesheet::studio::{
    ContextMenuModel, InlineRenameState, OutlinerController, StudioContextAction, StudioFocusRing,
};
use dopesheet::view::Viewport2D;
use dopesheet::{
    CaptureEffect, CoreError, DocId, SequenceWorkspace, TickRange, TrackId, UpdatedLayers,
};
use metrics::DocumentMetrics;
pub use playback::WasmCurvePlan;
pub use projection::SnapshotStats;
pub use transport::{WasmFrameOutcome, WasmTimeBounds, WasmTransportRevisions};
use viewport::StudioViewportBars;
pub use viewport::{WasmTimeRangeDrag, WasmValueRangeDrag};
use wasm_bindgen::prelude::*;
use workspace_bridge::ActiveWorkspace;

/// Version of the typed-array record layouts exported by this crate.
pub const SCHEMA_VERSION: u32 = 6;

/// Total number of typed-array snapshot buffers exported under [`SCHEMA_VERSION`] (`0..=90`).
pub const BUFFER_COUNT: u32 = 91;

/// Rust alias for the studio exported to JavaScript as `WasmStudio`.
pub use WasmStudio as DopesheetStudio;

/// Multi-sequence timeline editor and reusable Schema 6 snapshot bridge for JavaScript.
#[derive(Debug)]
#[wasm_bindgen]
pub struct WasmStudio {
    workspace: ActiveWorkspace,
    buffers: SnapshotBuffers,
    dirty: UpdatedLayers,
    metrics: DocumentMetrics,
    initialization_error: Option<CoreError>,
    active_button: Option<PointerButton>,
    last_capture: CaptureEffect,
    modifier_track: Option<TrackId>,
    demo_loop: Option<(DocId, TickRange)>,
    outliner: OutlinerController,
    inline_rename: InlineRenameState,
    context_menu: ContextMenuModel,
    context_menu_actions: Vec<StudioContextAction>,
    viewport_bars: StudioViewportBars,
    focus_ring: StudioFocusRing,
}

#[wasm_bindgen]
impl WasmStudio {
    /// Create an empty studio, including in curve-only builds.
    #[wasm_bindgen(constructor)]
    pub fn new(width_px: f32, height_px: f32) -> Result<Self, JsValue> {
        let mut studio =
            Self::from_doc(TimelineDoc::new(dopesheet::DocId(1)), Viewport2D::default());
        studio.resize(width_px, height_px)?;
        Ok(studio)
    }

    pub fn schema_version(&self) -> u32 {
        SCHEMA_VERSION
    }

    pub fn buffer_count(&self) -> u32 {
        BUFFER_COUNT
    }
}

impl WasmStudio {
    fn from_doc(doc: TimelineDoc, viewport: Viewport2D) -> Self {
        let sequences = studio_sequence_workspace(doc, "Main", viewport);
        Self::from_sequence_workspace(sequences)
    }

    fn from_sequence_workspace(sequences: SequenceWorkspace) -> Self {
        let workspace = ActiveWorkspace::from_sequence_workspace(sequences);
        let metrics = DocumentMetrics::read(workspace.doc());
        let has_breadcrumb = workspace.sequences().depth() > 0;
        Self {
            metrics,
            workspace,
            buffers: SnapshotBuffers::default(),
            dirty: UpdatedLayers::default(),
            initialization_error: None,
            active_button: None,
            last_capture: CaptureEffect::NoChange,
            modifier_track: None,
            demo_loop: None,
            outliner: OutlinerController::new(),
            inline_rename: InlineRenameState::new(),
            context_menu: ContextMenuModel::new(),
            context_menu_actions: Vec::new(),
            viewport_bars: StudioViewportBars::new(),
            focus_ring: StudioFocusRing::new(has_breadcrumb),
        }
    }

    pub(crate) fn reset_transient_panels(&mut self) {
        self.inline_rename.cancel();
        self.context_menu.clear();
        self.context_menu_actions.clear();
        let _ = self.outliner.cancel_flag_paint();
        let _ = self.outliner.cancel_reparent_drag();
        let _ = self.workspace.cancel_compound_edit();
        let _ = self.workspace.cancel_curve_sculpt();
        let _ = self.workspace.cancel_time_extend();
        let _ = self.viewport_bars.pointer_up_time_bar();
        let _ = self.viewport_bars.pointer_up_value_bar();
        self.focus_ring
            .set_has_breadcrumb(self.workspace.sequences().depth() > 0);
    }

    // Each exported mutation reports the net transition, even on early returns,
    // errors, or nested commands such as cancelling a drag before undo.
    fn mutate<T>(&mut self, action: impl FnOnce(&mut Self) -> T) -> T {
        let before = self.active_button;
        let result = action(self);
        // Safe viewport and profile mutations can interrupt a gesture without
        // returning an InputOutcome. Drain the notification exactly once.
        if let CaptureEffect::Release(_) = self.workspace.take_pending_capture_release() {
            self.workspace.session_mut().clear_hover();
        }
        self.active_button = self.workspace.captured_button();
        self.last_capture = CaptureEffect::from_transition(before, self.active_button);
        self.focus_ring
            .set_has_breadcrumb(self.workspace.sequences().depth() > 0);
        result
    }
}

fn studio_sequence_workspace(
    doc: TimelineDoc,
    name: &str,
    viewport: Viewport2D,
) -> SequenceWorkspace {
    let sequences = SequenceWorkspace::with_name(doc, name, viewport)
        .expect("validated studio viewport and fresh document");
    #[cfg(feature = "nle")]
    let sequences = {
        let mut sequences = sequences;
        if let Some(pane) = sequences.active_primary_pane()
            && let Some(p) = sequences.active_host_mut().pane_mut(pane)
        {
            p.session_mut().ripple_options.preview = dopesheet::nle::RipplePreviewMode::LiveReflow;
        }
        sequences
    };
    sequences
}

#[cfg(test)]
mod tests;
