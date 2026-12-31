//! Ergonomic facade over [`dopesheet_core`], bundling authoring workspaces, formatting
//! utilities, interchange codecs, and Rayon-backed parallel batch evaluation.
//!
//! # Features
//!
//! - `eval`: Re-exports the slim `no_std + alloc` runtime kernel from [`dopesheet_core`].
//! - `edit` *(default)*: Enables `DopesheetWorkspace`, `MultiViewHost`, `TimelinePaneView`,
//!   and stack-allocated label formatting in `format`.
//! - `nle` *(default)*: Clip planning, gestures and live reflow.
//! - `binary`: Enables the zero-dependency `.dsbin` v2 binary codec with v1 decoding.
//! - `std` *(default)*: Standard-library support.
//! - `serde`: Validated JSON / serde persistence DTOs.
//! - `gltf`: Zero-new-dependency glTF 2.0 `CUBICSPLINE` animation import/export (`gltf`).
//! - `otio`: `OpenTimelineIO` JSON interchange including nested `Stack.1` bundles (`otio`).
//! - `parallel`: Multi-threaded Rayon sharded batch evaluators (`parallel`).
//!
//! # Host approval and undo
//!
//! On a host, workspace or pane editor, `handle_input` never publishes. Use
//! `apply_input_outcome` to route a controlled outcome through the current policy.
//! `dispatch_input` combines those steps. A synchronous gate can also decide at
//! the call site, independently of the default policy.
//!
//! With external approval, receipt-only helpers return `None` (or `false`) while
//! a transaction awaits a decision. Inspect `pending_transaction` and accept or
//! reject it before proposing the next edit. Rejecting a live edit releases its
//! preview and returns the capture change. Undo ownership is independent. An
//! external history owner takes the inverse from a direct publication or drains
//! `take_last_undo_record` after each immediate receipt-only publication.
//!
//! ```
//! # #[cfg(feature = "edit")]
//! # fn example() -> dopesheet::Result<()> {
//! use dopesheet::{CommitPolicy, DocId, EditDelta, HistoryPolicy, MultiViewHost};
//! use dopesheet::{model::TrackKind, transaction::EditOp};
//!
//! let mut host = MultiViewHost::new(DocId(1));
//! host.set_commit_policy(CommitPolicy::External);
//! host.set_history_policy(HistoryPolicy::External);
//! let edit = EditDelta::new(host.doc(), vec![EditOp::AddTrack {
//!     parent: None, kind: TrackKind::Group,
//! }]);
//! assert!(host.apply_edit(&edit, "Add group")?.is_none());
//! assert_eq!(host.pending_transaction().unwrap().label(), "Add group");
//! let added = host.accept_pending()?.unwrap();
//! let undone = host.replay_undo(added.undo.unwrap())?;
//! let redone = host.replay_undo(undone.undo.unwrap())?;
//! assert_eq!(redone.receipt.stamp, host.stamp());
//! # Ok(())
//! # }
//! # #[cfg(feature = "edit")]
//! # example().unwrap();
//! ```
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
pub use dopesheet_core::eval::{EvalInterval, EvalPolicy};
#[cfg(feature = "eval")]
pub use dopesheet_core::eval::{
    evaluate_quat_at_view, sample_clips_view, sample_events_interval_view,
};
#[cfg(feature = "edit")]
pub use dopesheet_core::interaction::{
    GestureCancellation, InputOutcome, MarkerEdge, OwnedSnapPolicy, TimelineInput,
};
pub use dopesheet_core::*;
#[cfg(feature = "edit")]
pub use dopesheet_core::{
    curve::CurveProcessingWorkspace,
    transaction::{ApplyReceipt, EditDelta, EditOutcome},
    view::SnapshotIdentity,
};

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
    ClockBinding, ClockGroupId, CommitDecision, CommitPolicy, DopesheetWorkspace, HistoryPolicy,
    MultiViewHost, OutlinerCommand, PanePlaybackInterval, PendingTransaction, PlaybackIntervals,
    PublishedTransaction, SnapshotUpdate, TimelineEditor, TimelinePaneView,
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
