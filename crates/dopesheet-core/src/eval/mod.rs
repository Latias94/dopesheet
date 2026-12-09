//! Runtime evaluation with caller-owned cursors and reusable output buffers.

pub mod clip_eval;
pub mod cursor;
pub mod curve_eval;
pub mod events;
pub mod layer_eval;
pub mod rotation_eval;
pub mod subsequence;

pub use clip_eval::{ActiveClipSample, sample_clips};
pub use cursor::{CursorState, EvalCursor};
pub use curve_eval::{
    BlendMode, CompiledCurveBatch, CurveBatchPlan, CurveEvalRequest, LayerCurveRequest,
    evaluate_curve_at, evaluate_curves_batch, evaluate_curves_batch_with_plan,
};
#[cfg(feature = "edit")]
pub use curve_eval::{
    evaluate_curve_at_view, evaluate_curves_batch_view, evaluate_curves_batch_view_with_plan,
};
pub use events::{
    EvalInterval, EventHit, EventHitKind, JumpEventPolicy, TraversalMode, sample_events_interval,
    sample_warped_clip_events, visit_events_interval, visit_warped_clip_events,
};
pub use layer_eval::{LayerBatchPlan, evaluate_layers_batch, evaluate_layers_batch_with_plan};
pub use rotation_eval::{evaluate_euler_group_to_quat, evaluate_quat_at};
pub use subsequence::{
    SubSequenceBinding, SubSequenceClipSample, SubSequenceConfig, SubSequenceEventHit,
    SubSequenceRef, SubSequenceResolver, evaluate_subsequence_curves, sample_subsequence_clips,
    sample_subsequence_events,
};

#[cfg(test)]
mod tests;
