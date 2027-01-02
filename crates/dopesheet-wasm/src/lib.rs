//! Browser bindings for a Dopesheet workspace and its renderer-independent Schema 4 snapshot.
//!
//! # Optional Cargo Features
//!
//! - `nle` *(default)*: Enables clip planning, drag gestures, and `LiveReflow`.
//! - `binary` *(default)*: Enables `.dsbin` v2/v1 import and export (`load_dsbin`, `export_dsbin`).
//! - `demo` *(default)*: Enables the built-in studio showcase scene (`WasmStudio::new_studio_demo`).
//!
//! Curve-only browser editors can disable all default features (`default-features = false`) and
//! construct an empty workspace via `new WasmStudio(width, height)`.
//!
//! # Schema 4 Retained Contract
//!
//! [`SCHEMA_VERSION`] is `4` (68 typed-array buffers `0..=67`):
//! - Static geometry buffers (`0..=39`, `40 = m4_spans`, `51 = curve_ranges`, `54..=58`) are
//!   decoupled from dynamic interaction (`16..=17`, `41..=50`, `53`, `64..=65`) and overlay
//!   (`32..=35`, `39`, `59..=63`, `66..=67`) buffers so hover, selection, and drag overlays never
//!   invalidate cached static layers.
//! - `dirty_ranges` (buffer `52`) emits 4-word sub-range patches
//!   `[buffer_id, first_elem, patch_len, new_total_len]` driven by `ProjectionDamage`, covering
//!   all 8 `RowPrimitiveRanges` slots (including `hold_spans` and `clip_fades`) plus per-curve
//!   `curve_key_lod_alpha`, while pure playback emits zero patches.
//! - `row_data` word 4 packs `inherited_muted`, `solo_dimmed`, `has_modifiers`, and `channel_role`.
//! - `summary_data` word 5 bit 0 packs `collapsed`; `tangent_data` word 5 bits 4..7 pack
//!   `TangentMode` (`0..=4`).
//! - `advance_view(dt_secs)` / `advance_frame(dt_secs)` and `repaint_hint_code()` /
//!   `repaint_after_ms()` drive on-demand `requestAnimationFrame` scheduling without idle 60 Hz
//!   spinning.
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
mod metrics;
mod outliner;
mod pack;
mod playback;
mod profile;
mod projection;
mod transport;
mod viewport;

use buffers::SnapshotBuffers;
use dopesheet::interaction::PointerButton;
use dopesheet::model::TimelineDoc;

use dopesheet::view::Viewport2D;
use dopesheet::{CaptureEffect, CoreError, DopesheetWorkspace, TickRange, TrackId, UpdatedLayers};
use metrics::DocumentMetrics;
pub use playback::WasmCurvePlan;
pub use projection::SnapshotStats;
pub use transport::{WasmFrameOutcome, WasmTimeBounds, WasmTransportRevisions};
pub use viewport::{WasmTimeRangeDrag, WasmValueRangeDrag};
use wasm_bindgen::prelude::*;

/// Version of the typed-array record layouts exported by this crate.
pub const SCHEMA_VERSION: u32 = 4;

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
    active_button: Option<PointerButton>,
    last_capture: CaptureEffect,
    modifier_track: Option<TrackId>,
    demo_loop: Option<TickRange>,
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
            last_capture: CaptureEffect::NoChange,
            modifier_track: None,
            demo_loop: None,
        }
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
        result
    }
}

fn studio_workspace(doc: TimelineDoc, viewport: Viewport2D) -> DopesheetWorkspace {
    let workspace = DopesheetWorkspace::from_doc(doc, viewport)
        .expect("validated studio viewport and fresh document");
    #[cfg(feature = "nle")]
    let workspace = {
        let mut workspace = workspace;
        workspace.session_mut().ripple_options.preview =
            dopesheet::nle::RipplePreviewMode::LiveReflow;
        workspace
    };
    workspace
}

#[cfg(test)]
mod tests;
