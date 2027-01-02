//! Ergonomic facade over [`dopesheet_core`], bundling authoring workspaces, multi-host
//! sub-sequence navigation ([`SequenceWorkspace`]), toolkit-agnostic headless studio controllers
//! ([`studio`]), formatting utilities ([`mod@format`]), interchange codecs, and Rayon-backed parallel
//! batch evaluation.
//!
//! # Features
//!
//! - `eval`: Re-exports the slim `no_std + alloc` runtime kernel from [`dopesheet_core`].
//! - `edit` *(default)*: Enables [`DopesheetWorkspace`], [`MultiViewHost`],
//!   [`SequenceWorkspace`], [`TimelinePaneView`], headless `no_std + alloc` [`studio`]
//!   controllers, and stack-allocated label formatting in [`mod@format`].
//! - `nle` *(default)*: 7-tool clip planning (`Select`/`Trim`/`Roll`/`Ripple`/`Razor`/`Slip`/
//!   `Slide`), live `TimeWarp` validation, gestures, and `LiveReflow`.
//! - `binary`: Enables the zero-dependency `.dsbin` v2 binary codec (Tags `1..=7`, including
//!   `KEY_TYPES`, `TANGENT_FLAGS`, and `DISCRETE_META`) with lossless v1/legacy decoding.
//! - `std` *(default)*: Standard-library support.
//! - `serde`: Validated JSON / serde persistence DTOs.
//! - `gltf`: Zero-new-dependency glTF 2.0 `CUBICSPLINE` animation import/export (`gltf`).
//! - `otio`: `OpenTimelineIO` JSON interchange including nested `Stack.1` bundles (`otio`).
//! - `parallel`: Multi-threaded Rayon sharded batch evaluators (`parallel`).
//!
//! See the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md)
//! for complete game-engine Undo, multi-host [`SequenceWorkspace`] drill-in,
//! [`studio::CompoundEditSession`], headless [`studio`] controllers, retained GPU rendering,
//! playback clocks, WASM Schema 5 (`0..=87`), and C99 integration playbooks.
//!
//! # Host approval and undo
//!
//! On a host, workspace or pane editor, `handle_input` never publishes. Use
//! `apply_input_outcome` to route a controlled outcome through the current policy.
//! `dispatch_input` combines those steps. A synchronous gate (`dispatch_input_with_gate`)
//! can also decide at the call site, independently of the default policy.
//!
//! With external approval, receipt-only helpers return `None` (or `false`) while
//! a transaction awaits a decision. Inspect `pending_transaction` and accept or
//! reject it before proposing the next edit. Rejecting a live edit releases its
//! preview and returns the capture change. Undo ownership is independent. An
//! external history owner takes the inverse from a direct publication or drains
//! `drain_undo_records` (or `take_undo_record`) in FIFO order after immediate receipt-only
//! publications, then replays records incrementally through `replay_undo` or non-destructively
//! via `try_replay_undo`.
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
//! let undone = host.try_replay_undo(added.undo.unwrap()).map_err(|(e, _)| e)?;
//! let redone = host.replay_undo(undone.undo.unwrap())?;
//! assert_eq!(redone.receipt.stamp, host.stamp());
//! # Ok(())
//! # }
//! # #[cfg(feature = "edit")]
//! # example().unwrap();
//! ```
//!
//! # Retained GPU projection, seek revisions & multi-clock stepping
//!
//! ```
//! # #[cfg(feature = "edit")]
//! # fn example() -> dopesheet::Result<()> {
//! use dopesheet::view::{ViewMode, Viewport2D, YAxisMode};
//! use dopesheet::{
//!     ClockBinding, ClockGroupId, DenseCurveOutput, DocId, DopesheetWorkspace, MultiViewHost,
//!     PanePlaybackInterval, RangeBarConfig, Tick, TickReal, TimeBounds,
//! };
//!
//! // Single-view retained projection + explicit seek tracking + skinless range bar.
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! workspace.set_view_mode(ViewMode::GraphEditor {
//!     y_mode: YAxisMode::Raw,
//! })?;
//! workspace.set_dense_curve_output(DenseCurveOutput::Envelope)?;
//!
//! workspace.play();
//! let rev_before_play = workspace.playhead_seek_revision();
//! let _step = workspace.step_playback(1.0 / 60.0)?;
//! assert_eq!(workspace.playhead_seek_revision(), rev_before_play);
//!
//! workspace.seek(TickReal::from_tick(Tick(120)));
//! assert_eq!(workspace.playhead_seek_revision(), rev_before_play + 1);
//!
//! let update = workspace.update_snapshot_detailed()?;
//! assert!(update.snapshot.layer_revisions.static_content > 0);
//! assert!(update.snapshot.interaction.hovered.is_none());
//!
//! let domain = TimeBounds::new(TickReal::ZERO, TickReal::from_tick(Tick(10_000_000_000)));
//! let cfg = RangeBarConfig {
//!     track_px: 400.0,
//!     min_thumb_px: 20.0,
//!     handle_hit_px: 6.0,
//! };
//! let geom = workspace.time_range_bar(domain, cfg)?;
//! if let Some(drag) =
//!     workspace.begin_time_range_drag(domain, cfg, (geom.body_hit.0 + geom.body_hit.1) * 0.5)?
//! {
//!     workspace.apply_time_range_drag(&drag, geom.body_hit.0 + 40.0, TickReal::from_tick(Tick(1)))?;
//! }
//! workspace.jump_time_range_bar(domain, cfg, 0.0)?;
//!
//! // Multi-pane host with decoupled ClockBinding and reusable zero-alloc interval buffer.
//! let mut host = MultiViewHost::new(DocId(2));
//! let p1 = host.create_pane(Viewport2D::default())?;
//! let p2 = host.create_pane(Viewport2D::default())?;
//! host.set_clock_binding(p2, ClockBinding::Group(ClockGroupId(7)))?;
//! host.play(p2)?;
//! let mut stepped = Vec::<PanePlaybackInterval>::new();
//! host.step_playback_into(1.0 / 60.0, &mut stepped)?;
//! assert_eq!(stepped.len(), 2);
//! assert_eq!(stepped[0].session_id, p1);
//! # Ok(())
//! # }
//! # #[cfg(feature = "edit")]
//! # example().unwrap();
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
pub mod studio;

#[cfg(feature = "edit")]
pub mod workspace;

#[cfg(feature = "edit")]
#[path = "workspace/publication.rs"]
mod publication;
#[cfg(feature = "edit")]
pub use publication::{PaneLinkPolicy, PendingPaneChanges, PublicationChanges, PublicationLog};

#[cfg(feature = "edit")]
pub use workspace::{
    ClockBinding, ClockGroupId, CommitDecision, CommitPolicy, DopesheetWorkspace, FrameOutcome,
    HistoryPolicy, MultiViewHost, OutlinerCommand, PanePlaybackInterval, PendingTransaction,
    PlaybackIntervals, PublishedTransaction, SequenceInputOutcome, SequenceWorkspace,
    SnapshotUpdate, TimelineEditor, TimelinePaneView,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facade_reexports_flicks_and_tick() {
        assert_eq!(FLICKS_PER_SECOND, 705_600_000);
        assert_eq!(Tick::ZERO.as_i64(), 0);
    }

    #[cfg(feature = "edit")]
    #[test]
    fn facade_reexports_v08_symbols() {
        let mode = AutoKeyMode::default();
        let val = AutoKeyValue::Scalar(1.0);
        let change = AutoKeyChange {
            track: TrackId::from_raw(0, 0),
            value: val,
        };
        let idx = GraphSpatialIndex::default();
        let sticky = StickyRowLayout::default();
        let slot: Option<PinnedRowSlot> = None;
        let ext = TimeExtend::new(Tick::ZERO, TimeExtendSide::Right, Tick(10));
        assert_eq!(mode, AutoKeyMode::Off);
        assert_eq!(change.value, AutoKeyValue::Scalar(1.0));
        assert!(slot.is_none());
        assert_eq!(ext.delta, Tick(10));
        let _ = (
            idx,
            sticky,
            plan_auto_key as fn(&_, _, _, _) -> _,
            plan_insert_keys_at_tick as fn(&_, _, _) -> _,
            plan_set_compound_values_masked as fn(&_, _, _, _, _) -> _,
            plan_time_extend as fn(&_, _, _) -> _,
        );
    }
}
