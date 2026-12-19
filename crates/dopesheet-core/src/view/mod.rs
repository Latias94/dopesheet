//! `Viewport2D`, zero-alloc reusable `TimelineViewSnapshot`, finite-`f64` pixel-space Bezier clipping,
//! octave-locked M4 envelope strips, and `DopeSheet` summaries (ADR-0004).

pub mod viewport;

mod bezier_clip;
mod graph;
mod m4;
mod rows;
mod snapshot;
mod summary;

pub(crate) use graph::curve_normalization_bounds;
pub use m4::DENSE_SPANS_PER_PX;
pub use rows::{ExpandedRowIndex, FilterWorkspace, TrackFilter};
pub(crate) use rows::{TrackVisibility, row_bounds};
pub use snapshot::{
    DensitySpan, SnapshotIdentity, SummaryKeyMarker, TangentSide, TimelineViewSnapshot,
    TrackNormalizationRange, UpdatedLayers, ViewRevisions, ViewStamp, VisibleClip,
    VisibleClipMediaSegment, VisibleCrossfade, VisibleCurveSegment, VisibleGraphKey,
    VisibleKeyMarker, VisibleM4Strip, VisibleMarker, VisibleRetimeCage, VisibleRippleGhost,
    VisibleSnapGuide, VisibleTangentHandle, VisibleTrackKind, VisibleTrackRow, YAxisInfo,
    build_view_snapshot, update_view_snapshot,
};
pub(crate) use summary::metrics as row_metrics;
pub use summary::{RowMetrics, project_track_rows};
pub use viewport::{
    PaneYRanges, RetimeCageBounds, RippleGhostClip, RowLayoutConfig, SelectionRectPx, SnapGuide,
    SnapTargetKind, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode,
};

#[cfg(test)]
mod tests;
