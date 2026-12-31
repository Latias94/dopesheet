//! Pure-Rust (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`) headless nonlinear timeline
//! sequencer, dope sheet, and F-Curve evaluation and authoring kernel.
//!
//! # Feature Profiles
//!
//! - `eval`: Slim shipping runtime (`time`, `id`, `model`, `curve`, `eval`) with compiled
//!   scalar/quaternion/group batches, non-destructive [`curve::CurveModifier`] stacks, clip
//!   loops/warps, and [`SubSequenceResolver`] composition.
//! - `binary`: Zero-dependency `.dsbin` v2 codec with v1 decoding, CRC-32 framing,
//!   and bounded `binary::DecodeLimits`.
//! - `edit` *(default)*: Authoring kernel adding `time::ruler`, `curve::process`,
//!   `model::envelope` (4-ary M4 pyramid), `transaction`, `interaction`, and `view`.
//! - `nle` *(default)*: Adds clip planning, drag gestures, and live reflow to `edit`.
//!   Clip storage, sampling, projection, and archive fidelity are independent of this switch.
//! - `std` *(default)*: Enables `std::error::Error` and standard-library conveniences.
//! - `serde`: Validated `Serialize` / `Deserialize` DTO adapters preserving sparse generation
//!   high-water marks.
//!
//! # Quick Start (`eval` profile)
//!
//! ```
//! use dopesheet_core::curve::{Interpolation, KeyTangent};
//! use dopesheet_core::eval::{BlendMode, CompiledCurveBatch, CurveEvalRequest};
//! use dopesheet_core::model::{CurveKey, CurveTrack, TimelineDoc, TrackKind};
//! use dopesheet_core::{DocId, FLICKS_PER_SECOND, Tick, TickReal};
//!
//! let mut doc = TimelineDoc::new(DocId(1));
//! let mut curve = CurveTrack::default();
//! let linear = KeyTangent {
//!     interpolation: Interpolation::Linear,
//!     ..KeyTangent::default()
//! };
//! curve.insert_key(CurveKey::new(Tick(0), 0.0, linear)).unwrap();
//! curve
//!     .insert_key(CurveKey::new(Tick(FLICKS_PER_SECOND), 10.0, linear))
//!     .unwrap();
//! let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
//!
//! let requests = [CurveEvalRequest {
//!     track,
//!     slot: 0,
//!     weight: 1.0,
//!     blend: BlendMode::Override,
//! }];
//! let mut batch = CompiledCurveBatch::new();
//! batch.compile(&doc, &requests, 1).unwrap();
//!
//! let mut out = [0.0];
//! batch
//!     .evaluate(
//!         &doc,
//!         TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2)),
//!         &[0.0],
//!         &mut out,
//!     )
//!     .unwrap();
//! assert!((out[0] - 5.0).abs() < 1e-12);
//! ```

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

#[cfg(feature = "binary")]
pub mod binary;
pub mod curve;
pub mod error;
pub mod eval;
pub mod id;
pub mod model;
pub mod time;

#[cfg(feature = "edit")]
pub mod interaction;
#[cfg(feature = "edit")]
pub mod nle;
#[cfg(feature = "edit")]
pub mod transaction;
#[cfg(feature = "edit")]
pub mod view;

pub use error::{CoreError, CoreError as DopesheetError, Result};
pub use id::{
    BindingSlotId, ChannelGroupId, ChannelPathId, ChannelSelector, ClipId, DocId, DocumentStamp,
    HistoryHeadId, InstanceId, InstancePathId, InstanceSelector, KeyId, LeaseId, LinkGroupId,
    LogicalSubSequenceBinding, MarkerId, PayloadId, PlanId, PreviewStamp, PublicationStamp,
    ScalarCurveRef, SessionId, SlotArena, SubSequenceBinding, SubSequenceConfig, SubSequenceRef,
    SubSequenceResolver, TrackId, TransitionId,
};
pub use model::{
    ClipFades, DocumentRevisions, FadeCurve, FadeEnvelope, LayerOrderPolicy, LayerStackDirection,
    ReadView, TimeBounds, TopologyIndex, TopologyNode, TransitionEnvelope,
};
pub use time::{
    FLICKS_PER_SECOND, FrameRate, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal,
    TimeSigChange, TimeSigMap, Timebase,
};

#[cfg(feature = "edit")]
pub use interaction::{
    BoundsScope, CaptureEffect, ClipFieldEdit, ClipboardCommand, EditCapabilities, HistoryCommand,
    InteractionProfile, KeyBinding, KeyFieldEdit, KeyMap, MarkerFieldEdit, ModifierMask, Modifiers,
    PaneQuery, PendingAction, PlaybackController, SeekCause, SessionPreferences, SnapPolicy,
    SnapScope, TimelineCommand, TimelineKey, TrackVisibilityScope, TransportRevisions,
    plan_clip_field_edit, plan_key_field_edit, plan_marker_field_edit,
};
#[cfg(feature = "edit")]
pub use model::preview::PreviewLimits;
#[cfg(feature = "edit")]
pub use nle::{
    ConstraintBlocker, CrossfadeEditPolicy, EditFeasibility, EditPlan, FadePlacement, FadeSide,
    FadeSplitPolicy, MarkerRipplePolicy, NleEditOptions, PlanError, PlanOutcome, PlanResult,
    RippleOptions, RipplePreviewMode, SpanningClipPolicy, SplitMap, SplitRecord,
};
#[cfg(feature = "edit")]
pub use transaction::{
    ChangeScope, ChangeSet, CoalesceKey, CommitCounts, CommitKind, CommitPrimary, CommitSummary,
    HistoryJumpStamp, HistoryLimits, HistoryStack, OversizedEntryPolicy, PreparedEdit,
    TimelineUndoRecord,
};
#[cfg(feature = "edit")]
pub use view::{
    CurvePrimitiveRanges, DenseCurveOutput, ExpandedRowIndex, FilterWorkspace, HoverTarget,
    InteractionSnapshot, LayerRevisions, ProjectionDamage, RangeBarConfig, RangeBarGeometry,
    RangeBarHit, RowAxis, RowHeightPolicy, RowPrimitiveRanges, ScrollAlignment,
    SegmentEndpointFlags, SegmentEndpoints, SegmentOriginFlags, SnapshotTextPool, SummarySelection,
    TangentSide, TimeAxis, TimeRangeBar, TimeRangeDrag, TrackKindHeights, TrackValueAxis,
    UpdatedLayers, ValueAxis, ValueRangeBar, ValueRangeDrag, ValueTick, ValueTickIter,
    ValueTickSolver, ViewUpdate, VisibleCurveSegment, VisibleM4Span,
};
