//! Runtime evaluation with caller-owned cursors and reusable output buffers.

pub mod playback;
pub mod policy;

pub use crate::ReadView;
pub use crate::id::{PlanId, PreviewStamp, PublicationStamp};
pub use playback::{EvalReadView, PlaybackParams, PlaybackRequirements, PlaybackScratch};
pub use policy::{
    EvalPolicy, LockEvalBehavior, MuteBehavior, SoloActivation, SoloInheritance, SoloScope,
    ZeroWeightEventPolicy,
};

pub mod clip_eval;
pub mod cursor;
pub mod curve_eval;
pub mod events;
pub mod group_eval;
pub mod layer_eval;
pub mod motion_path;
pub mod rotation_eval;
pub mod subsequence;

pub use clip_eval::{ActiveClipSample, sample_clips, sample_clips_view};
pub use cursor::{CursorState, EvalCursor};
pub use curve_eval::{
    BlendMode, CompiledCurveBatch, CompiledCurvePlan, CurveBatchPlan, CurveEvalRequest, CurveFrame,
    LayerCurveRequest, evaluate_curve_at, evaluate_curves_batch, evaluate_curves_batch_with_plan,
};
#[cfg(feature = "edit")]
pub use curve_eval::{
    evaluate_curve_at_view, evaluate_curves_batch_view, evaluate_curves_batch_view_with_plan,
};
pub use events::{
    EvalInterval, EventCursor, EventHit, EventHitKind, JumpEventPolicy, TraversalMode,
    sample_events_interval, sample_events_interval_view, sample_warped_clip_events,
    visit_events_interval, visit_warped_clip_events,
};
pub use group_eval::{CompiledGroupBatch, CompiledGroupPlan, GroupEvalRequest, GroupOutputLayout};
pub use layer_eval::{LayerBatchPlan, evaluate_layers_batch, evaluate_layers_batch_with_plan};
pub use motion_path::{MotionPathSample, sample_motion_path_2d};
pub use rotation_eval::{
    CompiledQuatBatch, CompiledQuatPlan, QuatBlendMode, QuatEvalRequest,
    evaluate_euler_group_to_quat, evaluate_quat_at, evaluate_quat_at_view,
};
pub use subsequence::{
    ChannelSelector, CompiledSubSequencePlan, InstancePathId, InstanceSelector,
    LogicalSubSequenceBinding, MappedChildTime, ParentTimeMap, SubSequenceBinding,
    SubSequenceBudgets, SubSequenceClipSample, SubSequenceConfig, SubSequenceEventHit,
    SubSequenceRef, SubSequenceResolver, SubSequenceWorkspace, compute_child_active_range,
    compute_child_active_range_for_child, evaluate_logical_subsequence_curves,
    evaluate_subsequence_curves, map_child_to_parent, map_child_to_parent_detailed,
    map_child_to_parent_with_doc, map_parent_to_child, map_parent_to_child_detailed,
    map_parent_to_child_with_doc, sample_subsequence_clips, sample_subsequence_events,
};

use alloc::vec::Vec;

use crate::id::TrackId;

/// First-use ordering with a reusable index sized to the referenced tracks.
#[derive(Clone, Debug, Default)]
struct BatchTracks {
    tracks: Vec<TrackId>,
    buckets: Vec<usize>,
    dense: bool,
}

impl BatchTracks {
    const VACANT: usize = usize::MAX;

    const fn new() -> Self {
        Self {
            tracks: Vec::new(),
            buckets: Vec::new(),
            dense: false,
        }
    }

    // Reuse reserved buckets as a direct index if the entire arena fits.
    fn begin(&mut self, doc: &crate::model::TimelineDoc) {
        let slots = doc.track_slot_count();
        self.dense = slots <= self.buckets.capacity();
        if self.dense {
            self.buckets.resize(slots, Self::VACANT);
        } else if self.buckets.len() < 8 || !self.buckets.len().is_power_of_two() {
            self.buckets.clear();
        }
        self.clear();
    }

    fn clear(&mut self) {
        self.tracks.clear();
        self.buckets.fill(Self::VACANT);
    }

    fn intern(&mut self, track: TrackId) -> usize {
        if self.buckets.is_empty() {
            self.buckets.resize(8, Self::VACANT);
        }
        let mut bucket = self.bucket_for(track);
        let existing = self.buckets[bucket];
        if existing != Self::VACANT {
            return existing;
        }
        let index = self.tracks.len();
        if !self.dense && index == self.buckets.len() / 2 {
            let capacity = self.buckets.len() * 2;
            self.buckets.clear();
            self.buckets.resize(capacity, Self::VACANT);
            for (index, &track) in self.tracks.iter().enumerate() {
                let bucket = self.bucket_for(track);
                self.buckets[bucket] = index;
            }
            bucket = self.bucket_for(track);
        }
        self.tracks.push(track);
        self.buckets[bucket] = index;
        index
    }

    fn contains(&self, track: TrackId) -> bool {
        !self.buckets.is_empty() && self.buckets[self.bucket_for(track)] != Self::VACANT
    }

    fn bucket_for(&self, track: TrackId) -> usize {
        if self.dense {
            return track.index() as usize;
        }
        // Use the high bits of the product to spread even or sparse arena slots.
        let hash = u64::from(track.index()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut bucket = (hash >> (64 - self.buckets.len().ilog2())) as usize;
        let mask = self.buckets.len() - 1;
        loop {
            let index = self.buckets[bucket];
            if index == Self::VACANT || self.tracks[index] == track {
                return bucket;
            }
            bucket = (bucket + 1) & mask;
        }
    }
}

#[cfg(test)]
mod tests;
