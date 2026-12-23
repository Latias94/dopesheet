//! Browser bindings for a Dopesheet workspace and its renderer-independent snapshot.
//!
//! Snapshot extractors copy into caller-owned typed arrays. Lengths and strides
//! are measured in elements. See the crate README for the record layouts.

#![forbid(unsafe_code)]

mod abi;
mod archive;
mod authoring;
mod buffers;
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
use dopesheet::interaction::{CursorHint, PointerButton};
use dopesheet::model::TimelineDoc;
use dopesheet::nle::RipplePreviewMode;
use dopesheet::view::Viewport2D;
use dopesheet::{CaptureEffect, CoreError, DopesheetWorkspace, TickRange, TrackId, UpdatedLayers};
use metrics::DocumentMetrics;
pub use playback::WasmCurvePlan;
pub use projection::SnapshotStats;
use wasm_bindgen::prelude::*;

/// Version of the typed-array record layouts exported by this crate.
pub const SCHEMA_VERSION: u32 = 2;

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
    cursor: CursorHint,
    modifier_track: Option<TrackId>,
    demo_loop: Option<TickRange>,
}

#[wasm_bindgen]
impl WasmStudio {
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
            cursor: CursorHint::Default,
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
            self.cursor = CursorHint::Default;
        }
        self.active_button = self.workspace.captured_button();
        self.last_capture = CaptureEffect::from_transition(before, self.active_button);
        result
    }
}

fn studio_workspace(doc: TimelineDoc, viewport: Viewport2D) -> DopesheetWorkspace {
    let mut workspace = DopesheetWorkspace::from_doc(doc, viewport)
        .expect("validated studio viewport and fresh document");
    workspace.session_mut().ripple_options.preview = RipplePreviewMode::LiveReflow;
    workspace
}

#[cfg(test)]
mod tests;
