//! `Viewport2D`, zero-alloc reusable `TimelineViewSnapshot`, finite-`f64` pixel-space Bezier clipping,
//! octave-locked M4 envelope strips, and `DopeSheet` summaries (ADR-0004).

pub mod viewport;

mod bezier_clip;
mod graph;
mod m4;
pub mod range_bar;
pub use range_bar::{
    RangeBarConfig, RangeBarGeometry, RangeBarHit, TimeRangeBar, TimeRangeDrag, ValueRangeBar,
    ValueRangeDrag,
};
mod rows;
mod snapshot;
mod sticky;
pub(crate) mod summary;
mod text_pool;
mod value_axis;
pub use sticky::{PinnedRowSlot, StickyRowLayout};
pub use text_pool::SnapshotTextPool;
pub use value_axis::{TrackValueAxis, ValueAxis, ValueTick, ValueTickIter, ValueTickSolver};

pub(crate) use graph::curve_normalization_bounds;
pub use m4::DENSE_SPANS_PER_PX;

pub use rows::{
    ExpandedRowIndex, FilterWorkspace, RowAxis, ScrollAlignment, TrackFilter, TrackKindFilter,
};
pub use snapshot::{
    CurvePrimitiveRanges, CurveVisualFlags, DensitySpan, GraphSeriesKind, HoverTarget,
    HoverTimeCursor, HoveredIndices, InteractionSnapshot, KeyMarkerFlags, LayerRevisions,
    ProjectionDamage, QuatDiscontinuityKind, RowPrimitiveRanges, SegmentEndpointFlags,
    SegmentEndpoints, SegmentOriginFlags, SnapshotIdentity, SummaryKeyMarker, SummarySelection,
    TangentHandleFlags, TangentSide, TimelineViewSnapshot, TrackNormalizationRange, UpdatedLayers,
    ViewRevisions, ViewStamp, ViewUpdate, VisibleClip, VisibleClipFade, VisibleClipMediaSegment,
    VisibleClipWarpPoint, VisibleColorRampStrip, VisibleColorStop, VisibleCrossfade,
    VisibleCurveSegment, VisibleDiscreteSpan, VisibleGhostKey, VisibleGraphKey, VisibleHoldSpan,
    VisibleKeyMarker, VisibleM4Span, VisibleM4Strip, VisibleMarker, VisibleQuatDiscontinuity,
    VisibleRazorGuide, VisibleRetimeCage, VisibleRippleGhost, VisibleRulerMarker, VisibleSnapGuide,
    VisibleTangentHandle, VisibleTrackKind, VisibleTrackRow, VisibleValueSnapGuide, YAxisInfo,
    build_view_snapshot, update_view_snapshot, update_view_snapshot_detailed,
    update_view_snapshot_with_changes,
};

pub use summary::{RowMetrics, project_track_rows};
pub use viewport::{
    ClipMediaBounds, CurveIsolationMode, DenseCurveOutput, ExtrapolationVisibility,
    GhostCurveSnapshot, GhostKeySource, PaneYRanges, QuatGraphMode, RazorPreview, RetimeCageBounds,
    RippleGhostClip, RowHeightPolicy, RowLayoutConfig, SelectionRectPx, SnapGuide, SnapTargetKind,
    TimeAxis, TrackKindHeights, ValueSnapGuide, ValueSnapKind, ViewMode, ViewOverlayInput,
    Viewport2D, YAxisMode,
};
pub(crate) use viewport::{PaneRows, TrackVisibility};

#[cfg(test)]
mod tests;
