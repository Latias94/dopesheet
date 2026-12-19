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

pub use crate::view::ViewRevisions;
pub use hit::{CageHandle, ClipEdge, HandleSide, HitRadii, HitTarget, HitTest, KeyHit};
pub use input::{
    CursorHint, EditPolicy, FrameKeyBehavior, GestureCancellation, GestureKind, InputChanges,
    InputOutcome, LeaseEvent, Modifiers, PointerButton, ShiftClickBehavior, TimelineInput,
    TimelineKey,
};
pub use ops::*;
pub use playback::{LoopMode, PlayState, PlaybackController};
pub use selection::{SelectionIntent, SelectionScope, SelectionSet};
pub use session::{TimelineSession, TrackFilter};
pub use snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions, SnapResult};
pub use soft_select::{FalloffCurve, SoftSelectionConfig, SoftSelectionScope};

#[cfg(test)]
mod tests;
