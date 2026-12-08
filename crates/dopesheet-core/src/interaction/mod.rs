//! Multi-view `TimelineSession`, `PreviewWorkspace` leases, hit-testing, snapping, retiming, and playback (Wave 3A).

mod clip_gesture;
mod curve_gesture;
mod geometry;

pub mod hit;
pub mod input;
pub mod playback;
pub mod selection;
pub mod session;
pub mod snap;

pub use hit::{CageHandle, ClipEdge, HandleSide, HitRadii, HitTarget, HitTest, KeyHit};
pub use input::{
    CursorHint, InputOutcome, LeaseEvent, Modifiers, PointerButton, TimelineInput, TimelineKey,
};
pub use playback::{LoopMode, PlayState, PlaybackController};
pub use selection::SelectionSet;
pub use session::TimelineSession;
pub use snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions, SnapResult};

#[cfg(test)]
mod tests;
