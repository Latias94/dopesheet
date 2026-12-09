//! Runtime evaluation with caller-owned cursors and reusable output buffers.

pub mod clip_eval;
pub mod cursor;
pub mod curve_eval;
pub mod events;
pub mod group_eval;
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
pub use group_eval::{CompiledGroupBatch, GroupEvalRequest, GroupOutputLayout};
pub use layer_eval::{LayerBatchPlan, evaluate_layers_batch, evaluate_layers_batch_with_plan};
pub use rotation_eval::{
    CompiledQuatBatch, QuatBlendMode, QuatEvalRequest, evaluate_euler_group_to_quat,
    evaluate_quat_at,
};
pub use subsequence::{
    SubSequenceBinding, SubSequenceClipSample, SubSequenceConfig, SubSequenceEventHit,
    SubSequenceRef, SubSequenceResolver, evaluate_subsequence_curves, sample_subsequence_clips,
    sample_subsequence_events,
};

use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::id::{DocId, HistoryHeadId, InstanceId, TrackId};
use crate::model::TimelineDoc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BatchBinding {
    instance_id: InstanceId,
    doc_id: DocId,
    history_head: HistoryHeadId,
    publish_rev: u64,
}

impl BatchBinding {
    fn new(doc: &TimelineDoc) -> Self {
        Self {
            instance_id: doc.instance_id(),
            doc_id: doc.doc_id(),
            history_head: doc.history_head(),
            publish_rev: doc.publish_rev(),
        }
    }

    fn validate(binding: Option<Self>, doc: &TimelineDoc) -> Result<()> {
        let bound = binding.ok_or(CoreError::InvariantViolation("batch is uncompiled"))?;
        if bound.doc_id != doc.doc_id() {
            return Err(CoreError::DocumentMismatch {
                expected: bound.doc_id,
                actual: doc.doc_id(),
            });
        }
        if bound.instance_id != doc.instance_id() {
            return Err(CoreError::InstanceMismatch {
                expected: bound.instance_id,
                actual: doc.instance_id(),
            });
        }
        if bound.history_head != doc.history_head() || bound.publish_rev != doc.publish_rev() {
            return Err(CoreError::HistoryHeadMismatch {
                expected: bound.history_head,
                actual: doc.history_head(),
            });
        }
        Ok(())
    }
}

/// First-use ordering with a reusable index sized to the referenced tracks.
#[derive(Clone, Debug, Default)]
struct BatchTracks {
    tracks: Vec<TrackId>,
    buckets: Vec<usize>,
}

impl BatchTracks {
    const VACANT: usize = usize::MAX;

    const fn new() -> Self {
        Self {
            tracks: Vec::new(),
            buckets: Vec::new(),
        }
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
        if index == self.buckets.len() / 2 {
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

    fn bucket_for(&self, track: TrackId) -> usize {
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
