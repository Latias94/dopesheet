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
//! For end-to-end engine, GPU renderer, WebAssembly, and C99 integration patterns, see the
//! [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md).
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
//!
//! # Retained Projection & Skinless Range Bars (`edit` profile)
//!
//! Under `edit`, `TimelineViewSnapshot` isolates static geometry (`LayerRevisions::static_content`)
//! from interactive state (`InteractionSnapshot` / `LayerRevisions::interaction`), attaches
//! 16-bit `SegmentEndpoints` and 8-bit `SegmentOriginFlags` inside every 48 B `VisibleCurveSegment`,
//! supports GPU-ready 16 B `VisibleM4Span` output via `DenseCurveOutput::Envelope`, and provides
//! toolkit-free `TimeRangeBar` / `ValueRangeBar` geometry.
//!
//! ```
//! # #[cfg(feature = "edit")]
//! # fn example() -> dopesheet_core::Result<()> {
//! use dopesheet_core::curve::{Interpolation, KeyTangent};
//! use dopesheet_core::interaction::TimelineSession;
//! use dopesheet_core::model::{CurveKey, CurveTrack, TimelineDoc, TrackKind};
//! use dopesheet_core::view::{
//!     TimelineViewSnapshot, ViewMode, Viewport2D, YAxisMode, update_view_snapshot_detailed,
//! };
//! use dopesheet_core::{
//!     DenseCurveOutput, DocId, FLICKS_PER_SECOND, RangeBarConfig, SegmentEndpointFlags, SessionId,
//!     Tick, TickReal, TimeBounds, TimeRangeBar, VisibleCurveSegment,
//! };
//!
//! let mut doc = TimelineDoc::new(DocId(1));
//! let mut curve = CurveTrack::default();
//! curve.insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))?;
//! curve.insert_key(CurveKey::new(
//!     Tick(FLICKS_PER_SECOND),
//!     1.0,
//!     KeyTangent {
//!         interpolation: Interpolation::CubicBezier,
//!         ..KeyTangent::default()
//!     },
//! ))?;
//! doc.add_track(None, TrackKind::Curve(curve))?;
//!
//! let mut viewport = Viewport2D::default();
//! viewport.mode = ViewMode::GraphEditor {
//!     y_mode: YAxisMode::Raw,
//! };
//! viewport.dense_curve_output = DenseCurveOutput::Envelope;
//! let session = TimelineSession::new(SessionId(1), viewport);
//! let mut snapshot = TimelineViewSnapshot::default();
//!
//! let update = update_view_snapshot_detailed(&mut doc, &session, &mut snapshot)?;
//! assert!(update.layers.curves);
//! assert!(snapshot.layer_revisions.static_content > 0);
//! assert!(snapshot.curve_segments.iter().any(|seg| {
//!     seg.endpoints().start.is_authored_cap() && !seg.endpoints().start.continues()
//! }));
//!
//! // Compute a skinless horizontal range bar from O(tracks) content bounds.
//! let window = TimeBounds::new(viewport.time_min, viewport.time_max()?);
//! let domain = doc.content_bounds().map_or(window, |b| b.union(window));
//! let cfg = RangeBarConfig {
//!     track_px: 640.0,
//!     min_thumb_px: 20.0,
//!     handle_hit_px: 6.0,
//! };
//! let geom = TimeRangeBar::project(domain, window, cfg)?;
//! assert!(geom.thumb_end_px > geom.thumb_start_px);
//! # Ok(())
//! # }
//! # #[cfg(feature = "edit")]
//! # example().unwrap();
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

pub use curve::TangentFlags;
pub use error::{CoreError, CoreError as DopesheetError, Result};
pub use id::{
    BindingSlotId, ChannelGroupId, ChannelPathId, ChannelSelector, ClipId, DocId, DocumentStamp,
    HistoryHeadId, InstanceId, InstancePathId, InstanceSelector, KeyId, LeaseId, LinkGroupId,
    LogicalSubSequenceBinding, MarkerId, PayloadId, PlanId, PreviewStamp, PublicationStamp,
    ScalarCurveRef, SessionId, SlotArena, SubSequenceBinding, SubSequenceConfig, SubSequenceRef,
    SubSequenceResolver, TrackId, TransitionId,
};
pub use model::{
    ChannelRole, ClipFades, DiscreteKind, DocumentRevisions, FadeCurve, FadeEnvelope, KeyframeType,
    LayerOrderPolicy, LayerStackDirection, PayloadMeta, PayloadMetaKey, PayloadMetaTable, ReadView,
    TimeBounds, TopologyIndex, TopologyNode, TransitionEnvelope,
};
pub use time::{
    FLICKS_PER_SECOND, FrameRate, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal,
    TimeSigChange, TimeSigMap, Timebase,
};

pub use eval::{
    MappedChildTime, MotionPathSample, ParentTimeMap, compute_child_active_range,
    compute_child_active_range_for_child, map_child_to_parent, map_child_to_parent_detailed,
    map_child_to_parent_with_doc, map_parent_to_child, map_parent_to_child_detailed,
    map_parent_to_child_with_doc, sample_motion_path_2d,
};
#[cfg(feature = "edit")]
pub use interaction::{
    ActiveDragFeedback, AutoKeyChange, AutoKeyMode, AutoKeyValue, BoundsScope, BreadcrumbItem,
    CaptureEffect, ClipEditKind, ClipFieldEdit, ClipboardCommand, CurveSculptMode,
    DragFeedbackKind, EdgeAutoPanConfig, EditCapabilities, EditToolMode, EulerFilterOptions,
    GraphSpatialIndex, HistoryCommand, InteractionProfile, KeyBinding, KeyFieldEdit, KeyMap,
    LoopEdge, MarkerFieldEdit, ModifierMask, Modifiers, PaneQuery, PendingAction,
    PlaybackController, PlayheadFollowMode, RepaintHint, RetimePivotMode, SeekCause,
    SessionPreferences, SnapPolicy, SnapScope, SubSequenceFrame, SubSequenceNavStack, TimeExtend,
    TimeExtendSide, TimeWarpConvertPolicy, TimelineCommand, TimelineKey, TrackVisibilityScope,
    TransportRevisions, WheelGranularity, plan_align_quat_hemispheres, plan_auto_key,
    plan_break_tangents, plan_clip_field_edit, plan_curve_sculpt, plan_enable_clip_time_warp_curve,
    plan_euler_filter, plan_flatten_tangents, plan_insert_keys_at_tick,
    plan_insert_speed_ramp_point, plan_key_field_edit, plan_marker_field_edit,
    plan_remove_payload_meta, plan_rename_track, plan_restore_ghost_curve,
    plan_set_compound_values, plan_set_compound_values_masked, plan_set_discrete_key_payload,
    plan_set_discrete_kind, plan_set_key_types, plan_set_tangent_weighted,
    plan_set_track_ruler_pinned, plan_time_extend, plan_unify_tangents, plan_upsert_payload_meta,
    sculpt_curve_keys_into,
};
#[cfg(feature = "edit")]
pub use model::preview::PreviewLimits;
#[cfg(feature = "edit")]
pub use nle::{
    ConstraintBlocker, CrossfadeEditPolicy, EditFeasibility, EditPlan, FadePlacement, FadeSide,
    FadeSplitPolicy, LinkEditPolicy, LinkPolicy, MarkerRipplePolicy, NleEditOptions, PlanError,
    PlanOutcome, PlanResult, RippleOptions, RipplePreviewMode, SpanningClipPolicy, SplitMap,
    SplitRecord,
};
#[cfg(feature = "nle")]
pub use nle::{
    check_insert_gap, check_ripple_delete_clips, check_ripple_delete_range, plan_insert_gap,
    plan_ripple_delete_clips, plan_ripple_delete_range, plan_slide, plan_slide_with_options,
    plan_slip, plan_slip_with_options, slide_feasibility, slide_feasibility_with_options,
    slip_feasibility, slip_feasibility_with_options,
};
#[cfg(feature = "edit")]
pub use transaction::{
    ChangeScope, ChangeSet, CoalesceKey, CommitCounts, CommitKind, CommitPrimary, CommitSummary,
    HistoryJumpStamp, HistoryLimits, HistoryStack, OversizedEntryPolicy, PreparedEdit,
    TimelineUndoRecord,
};
#[cfg(feature = "edit")]
pub use view::{
    ClipMediaBounds, CurveIsolationMode, CurvePrimitiveRanges, CurveVisualFlags, DenseCurveOutput,
    ExpandedRowIndex, ExtrapolationVisibility, FilterWorkspace, GhostCurveSnapshot, GhostKeySource,
    GraphSeriesKind, HoverTarget, HoverTimeCursor, HoveredIndices, InteractionSnapshot,
    KeyMarkerFlags, LayerRevisions, PinnedRowSlot, ProjectionDamage, QuatDiscontinuityKind,
    QuatGraphMode, RangeBarConfig, RangeBarGeometry, RangeBarHit, RazorPreview, RowAxis,
    RowHeightPolicy, RowPrimitiveRanges, ScrollAlignment, SegmentEndpointFlags, SegmentEndpoints,
    SegmentOriginFlags, SnapshotTextPool, StickyRowLayout, SummarySelection, TangentHandleFlags,
    TangentSide, TimeAxis, TimeRangeBar, TimeRangeDrag, TrackKindFilter, TrackKindHeights,
    TrackValueAxis, UpdatedLayers, ValueAxis, ValueRangeBar, ValueRangeDrag, ValueSnapGuide,
    ValueSnapKind, ValueTick, ValueTickIter, ValueTickSolver, ViewUpdate, VisibleClipFade,
    VisibleClipWarpPoint, VisibleColorRampStrip, VisibleColorStop, VisibleCurveSegment,
    VisibleDiscreteSpan, VisibleGhostKey, VisibleHoldSpan, VisibleM4Span, VisibleQuatDiscontinuity,
    VisibleRazorGuide, VisibleRulerMarker, VisibleValueSnapGuide,
};
