//! `Viewport2D`, zero-alloc reusable `TimelineViewSnapshot`, finite-`f64` pixel-space Bezier clipping,
//! octave-locked M4 envelope strips, and `DopeSheet` summaries (ADR-0004).

pub mod viewport;

pub use viewport::{
    PaneYRanges, RetimeCageBounds, RippleGhostClip, RowLayoutConfig, SelectionRectPx, SnapGuide,
    SnapTargetKind, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode,
};
