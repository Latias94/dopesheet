//! Ergonomic facade over [`dopesheet_core`], bundling authoring workspaces, formatting
//! utilities, interchange codecs, and Rayon-backed parallel batch evaluation.
//!
//! # Features
//!
//! - `eval`: Re-exports the slim `no_std + alloc` runtime kernel from [`dopesheet_core`].
//! - `edit` *(default)*: Enables `DopesheetWorkspace`, `MultiViewHost`, `TimelinePaneView`,
//!   and stack-allocated label formatting in `format`.
//! - `binary`: Enables the zero-dependency `.dsbin` v2 binary codec with v1 decoding.
//! - `std` *(default)*: Standard-library support.
//! - `serde`: Validated JSON / serde persistence DTOs.
//! - `gltf`: Zero-new-dependency glTF 2.0 `CUBICSPLINE` animation import/export (`gltf`).
//! - `otio`: `OpenTimelineIO` JSON interchange including nested `Stack.1` bundles (`otio`).
//! - `parallel`: Multi-threaded Rayon sharded batch evaluators (`parallel`).
//!
//! # Quick Start
//!
//! ```
//! # #[cfg(feature = "edit")]
//! # {
//! use dopesheet::view::Viewport2D;
//! use dopesheet::{DocId, DopesheetWorkspace};
//!
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! let snapshot = workspace.rebuild_snapshot().unwrap();
//! assert!(snapshot.visible_rows.is_empty());
//! # }
//! ```

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

// Keep the core root's feature-gated projection, property, input and history exports.
#[cfg(feature = "eval")]
pub use dopesheet_core::eval::{
    evaluate_quat_at_view, sample_clips_view, sample_events_interval_view,
};
#[cfg(feature = "edit")]
pub use dopesheet_core::interaction::{MarkerEdge, OwnedSnapPolicy};
pub use dopesheet_core::*;

#[cfg(all(feature = "std", feature = "eval"))]
use std::sync::Arc;

/// A checked, immutable document and curve plan publication. Clone the bundle
/// for each window and give each player its own prepared playback scratch.
#[cfg(all(feature = "std", feature = "eval"))]
#[derive(Clone, Debug)]
pub struct PublishedPlayback {
    document: Arc<model::TimelineDoc>,
    plan: Arc<eval::CompiledCurvePlan>,
}

#[cfg(all(feature = "std", feature = "eval"))]
impl PublishedPlayback {
    pub fn new(
        document: Arc<model::TimelineDoc>,
        plan: Arc<eval::CompiledCurvePlan>,
    ) -> Result<Self> {
        plan.validate(&document)?;
        Ok(Self { document, plan })
    }

    pub fn document(&self) -> &model::TimelineDoc {
        &self.document
    }

    pub fn plan(&self) -> &eval::CompiledCurvePlan {
        &self.plan
    }

    pub fn prepare_player(&self) -> Result<eval::PlaybackScratch> {
        let mut scratch = eval::PlaybackScratch::new();
        scratch.prepare(&self.plan.requirements())?;
        Ok(scratch)
    }

    pub fn evaluate(
        &self,
        params: eval::PlaybackParams<'_>,
        scratch: &mut eval::PlaybackScratch,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        self.plan
            .evaluate(&self.document, params, scratch, base, out)
    }
}

#[cfg(any(feature = "edit", feature = "gltf"))]
extern crate alloc;

#[cfg(feature = "gltf")]
pub mod gltf;

#[cfg(feature = "otio")]
pub mod otio;

#[cfg(feature = "parallel")]
pub mod parallel;

#[cfg(feature = "edit")]
pub mod format;

#[cfg(feature = "edit")]
pub mod workspace;

#[cfg(feature = "edit")]
#[path = "workspace/publication.rs"]
mod publication;
#[cfg(feature = "edit")]
pub use publication::{PaneLinkPolicy, PendingPaneChanges, PublicationChanges, PublicationLog};

#[cfg(feature = "edit")]
pub use workspace::{
    DopesheetWorkspace, MultiViewHost, OutlinerCommand, PlaybackIntervals, TimelineEditor,
    TimelinePaneView,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facade_reexports_flicks_and_tick() {
        assert_eq!(FLICKS_PER_SECOND, 705_600_000);
        assert_eq!(Tick::ZERO.as_i64(), 0);
    }
}
