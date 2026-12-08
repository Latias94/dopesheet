//! Runtime evaluation with caller-owned cursors and reusable output buffers.

pub mod clip_eval;
pub mod cursor;
pub mod curve_eval;
pub mod events;
pub mod rotation_eval;

pub use clip_eval::{ActiveClipSample, sample_clips};
pub use cursor::{CursorState, EvalCursor};
pub use curve_eval::{BlendMode, CurveEvalRequest, evaluate_curve_at, evaluate_curves_batch};
#[cfg(feature = "edit")]
pub use curve_eval::{evaluate_curve_at_view, evaluate_curves_batch_view};
pub use events::{
    EvalInterval, EventHit, EventHitKind, JumpEventPolicy, TraversalMode, sample_events_interval,
    sample_warped_clip_events, visit_events_interval,
};
pub use rotation_eval::{evaluate_euler_group_to_quat, evaluate_quat_at};

#[cfg(test)]
mod tests;
