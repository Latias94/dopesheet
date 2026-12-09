//! Multi-view `TimelineSession`, `PreviewWorkspace` leases, hit-testing, snapping, retiming, and playback (Wave 3A).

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

pub use hit::{CageHandle, ClipEdge, HandleSide, HitRadii, HitTarget, HitTest, KeyHit};
pub use input::{
    CursorHint, InputOutcome, LeaseEvent, Modifiers, PointerButton, TimelineInput, TimelineKey,
};
pub use ops::{
    ClipboardTrack, DiscreteKey, KeyClipboard, MirrorAxis, PasteOptions, PasteTimeMode,
    PasteValueMode, QuantizeGrid, QuatKey, TrackMapping, plan_breakdown_tween, plan_copy_keys,
    plan_duplicate_keys, plan_mirror_keys, plan_paste_keys, plan_quantize_keys,
    plan_set_key_tangents,
};
pub use playback::{LoopMode, PlayState, PlaybackController};
pub use selection::SelectionSet;
pub use session::{TimelineSession, TrackFilter};
pub use snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions, SnapResult};
pub use soft_select::{FalloffCurve, SoftSelectionConfig, SoftSelectionScope};

#[cfg(test)]
mod tests;
