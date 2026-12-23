//! Multi-view `TimelineSession`, `PreviewWorkspace` leases, hit-testing, snapping, retiming, and playback.

mod clip_gesture;
mod curve_gesture;
mod geometry;

pub mod hit;
pub mod input;
pub mod ops;
pub mod playback;
pub mod selection;
pub mod session;
pub mod snap;
pub mod soft_select;
pub mod visibility;

pub use crate::view::ViewRevisions;
pub use hit::{CageHandle, ClipEdge, HandleSide, HitRadii, HitTarget, HitTest, KeyHit, MarkerEdge};
pub use input::{
    ArrowStepMode, CaptureEffect, CursorHint, DragModifier, EditCapabilities, EditPolicy,
    FrameKeyBehavior, GestureCancellation, GestureKind, HistoryCommand, InputChanges, InputOutcome,
    InteractionProfile, LeaseEvent, MarqueeTargetMask, Modifiers, PendingAction, PlayheadHitMode,
    PointerButton, ShiftClickBehavior, SnapTrackScope, TimelineCommand, TimelineInput, TimelineKey,
};
pub use ops::*;
pub use playback::{LoopMode, PlayState, PlaybackController};
pub use selection::{SelectionIntent, SelectionScope, SelectionSet};
pub use session::{PaneQuery, SessionPreferences, TimelineSession, TrackFilter};
pub use snap::{
    ClipSnapAnchor, HysteresisPolicy, SnapCandidate, SnapConfig, SnapContext, SnapEdgeKind,
    SnapEngine, SnapExclusions, SnapObjectId, SnapPolicy, SnapRanking, SnapResult, SnapScope,
    SnapTargetId, SnapTieBreak,
};
pub use soft_select::{FalloffCurve, SoftSelectionConfig, SoftSelectionScope};
pub use visibility::{TrackVisibilityScope, VisibilityQuery};

#[cfg(test)]
mod tests;
