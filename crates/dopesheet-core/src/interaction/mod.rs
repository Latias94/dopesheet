//! Multi-view `TimelineSession`, `PreviewWorkspace` leases, hit-testing, snapping, retiming, and playback.

#[cfg(feature = "nle")]
mod clip_gesture;
mod curve_gesture;
pub(crate) mod geometry;
mod motion;

pub mod hit;
pub mod input;
pub mod keymap;
pub mod ops;
pub mod playback;
pub mod property;
pub mod selection;
pub mod session;
pub mod snap;
pub mod soft_select;
pub mod spatial;
pub mod subsequence;
pub mod visibility;

pub use crate::view::ViewRevisions;
pub use hit::{
    CageHandle, ClipEdge, HandleSide, HitRadii, HitTarget, HitTest, KeyHit, LoopEdge, MarkerEdge,
};
pub use input::{
    ActiveDragFeedback, ArrowStepMode, AutoKeyMode, CaptureEffect, ClipEditKind, ClipboardCommand,
    CursorHint, CurveSculptMode, DragFeedbackKind, DragModifier, EdgeAutoPanConfig,
    EditCapabilities, EditPolicy, EditToolMode, FrameKeyBehavior, GestureCancellation, GestureKind,
    HistoryCommand, InputChanges, InputOutcome, InteractionProfile, LeaseEvent, MarqueeTargetMask,
    Modifiers, PendingAction, PlayheadFollowMode, PlayheadHitMode, PointerButton, RepaintHint,
    RetimePivotMode, ShiftClickBehavior, SnapTrackScope, TimeExtend, TimeExtendSide,
    TimelineCommand, TimelineInput, TimelineKey, WheelGranularity,
};
pub use keymap::{KeyBinding, KeyMap, ModifierMask};
pub use ops::*;
pub use playback::{LoopMode, PlayState, PlaybackController, SeekCause, TransportRevisions};
pub use property::{
    ClipFieldEdit, KeyFieldEdit, MarkerFieldEdit, plan_clip_field_edit, plan_key_field_edit,
    plan_marker_field_edit,
};
pub use selection::{SelectionIntent, SelectionScope, SelectionSet};
pub use session::{BoundsScope, PaneQuery, SessionPreferences, TimelineSession, TrackFilter};
pub use snap::{
    ClipSnapAnchor, HysteresisPolicy, OwnedSnapPolicy, SnapCandidate, SnapConfig, SnapContext,
    SnapEdgeKind, SnapEngine, SnapExclusions, SnapObjectId, SnapPolicy, SnapRanking, SnapResult,
    SnapScope, SnapTargetId, SnapTieBreak,
};
pub use soft_select::{FalloffCurve, SoftSelectionConfig, SoftSelectionScope};
pub use spatial::GraphSpatialIndex;
pub use subsequence::{
    BreadcrumbItem, DEFAULT_MAX_NAV_DEPTH, SubSequenceFrame, SubSequenceNavStack,
};
pub use visibility::{TrackVisibilityScope, VisibilityQuery};

#[cfg(test)]
mod tests;

pub use crate::view::HoverTarget;
