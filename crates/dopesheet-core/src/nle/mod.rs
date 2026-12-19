//! Pure planning for nonlinear clip edits. Apply a plan through the transaction layer.
//!
//! Feasibility functions report the drag range connected to zero. Planning functions also
//! accept exact snap placements past a disconnected barrier, provided the final layout is legal.
//! New timeline placements start at or after zero. Existing pre-roll starts can stay in place
//! or move later. A crossfade reserves the actual overlap length in both adjoining media handles.

use alloc::vec::Vec;
use core::fmt;

use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocumentStamp, LinkGroupId, TrackId};
use crate::model::TimelineDoc;
use crate::time::Tick;
use crate::transaction::{AppliedDelta, EditDelta, EditOutcome, apply_delta};

pub use crate::transaction::PlanOutcome;
mod draft;
mod geometry;
mod operations;
mod structural;

pub use operations::{
    TrimEdge, move_feasibility, plan_move, plan_roll, plan_slide, plan_slip, plan_trim,
    roll_feasibility, slide_feasibility, slip_feasibility, trim_feasibility,
};
pub use structural::{
    check_insert, check_overwrite, check_ripple_delete, check_split, plan_insert, plan_overwrite,
    plan_ripple, plan_ripple_delete, plan_slice, plan_split, ripple_feasibility,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SpanningClipPolicy {
    #[default]
    Block,
    ShiftDownstreamOnly,
    AutoSplit,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MarkerRipplePolicy {
    #[default]
    Fixed,
    /// Move markers on marker tracks explicitly included in the sync track list.
    RippleWithTrack,
    RippleAll,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RipplePreviewMode {
    #[default]
    GhostOverlay,
    LiveReflow,
}

/// Ripple policies. The preview mode selects presentation of the same plan in the host.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RippleOptions {
    pub spanning: SpanningClipPolicy,
    pub markers: MarkerRipplePolicy,
    pub preview: RipplePreviewMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConstraintBlocker {
    RollNotAdjacent,
    RollNoSharedEditPoint,
    SlideMissingNeighbors,
    SlideUnorderedBoundaries,
    TimelineFloor,
    MinClipDuration,
    MediaHandleExhausted(ClipId),
    OverlapExceeded(TrackId),
    LockedTrack(TrackId),
    SpanningClipBlocked(ClipId),
    SplitInsideTransition(ClipId),
    WarpBoundsExceeded(ClipId),
}

impl fmt::Display for ConstraintBlocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RollNotAdjacent => f.write_str("roll clips must be consecutive on one track"),
            Self::RollNoSharedEditPoint => {
                f.write_str("roll requires a shared edit point or a crossfade")
            }
            Self::SlideMissingNeighbors => f.write_str("slide needs two neighboring clips"),
            Self::SlideUnorderedBoundaries => {
                f.write_str("slide requires ordered outer clip boundaries")
            }
            Self::TimelineFloor => f.write_str("placement exceeds timeline bounds"),
            Self::MinClipDuration => f.write_str("edit point exceeds the clip boundaries"),
            Self::MediaHandleExhausted(id) => {
                write!(f, "source window exceeds available media for {id:?}")
            }
            Self::OverlapExceeded(track) => {
                write!(f, "overlap exceeds the placement policy on {track:?}")
            }
            Self::LockedTrack(track) => write!(f, "track is locked: {track:?}"),
            Self::SpanningClipBlocked(id) => write!(f, "clip spans the ripple pivot: {id:?}"),
            Self::SplitInsideTransition(id) => write!(f, "split is inside a crossfade for {id:?}"),
            Self::WarpBoundsExceeded(id) => {
                write!(f, "source warp exceeds its representable bounds for {id:?}")
            }
        }
    }
}

impl core::error::Error for ConstraintBlocker {}

/// A malformed request or the constraint that prevents an otherwise valid edit.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanError {
    Core(CoreError),
    Blocked(ConstraintBlocker),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => error.fmt(f),
            Self::Blocked(blocker) => blocker.fmt(f),
        }
    }
}

impl core::error::Error for PlanError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Core(error) => Some(error),
            Self::Blocked(blocker) => Some(blocker),
        }
    }
}

impl From<CoreError> for PlanError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::LockedTrack(id) => Self::Blocked(ConstraintBlocker::LockedTrack(id)),
            other => Self::Core(other),
        }
    }
}

impl From<ConstraintBlocker> for PlanError {
    fn from(blocker: ConstraintBlocker) -> Self {
        Self::Blocked(blocker)
    }
}

pub type PlanResult<T> = core::result::Result<T, PlanError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SplitRecord {
    pub original: ClipId,
    pub left: ClipId,
    pub right: ClipId,
    pub cut_tick: Tick,
    pub old_link_group: Option<LinkGroupId>,
    pub right_link_group: Option<LinkGroupId>,
}

/// The inclusive connected legal interval for a continuous drag starting at zero.
/// A blocked request that cannot start reports `(0, 0)` with both blockers set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditFeasibility {
    pub contiguous_delta_range: (i64, i64),
    pub min_blocker: Option<ConstraintBlocker>,
    pub max_blocker: Option<ConstraintBlocker>,
}

impl EditFeasibility {
    pub fn clamp_delta(self, delta: i64) -> i64 {
        delta.clamp(self.contiguous_delta_range.0, self.contiguous_delta_range.1)
    }
}

/// A deterministic structural edit tied to the committed state it was planned against.
#[derive(Clone, Debug)]
pub struct EditPlan {
    pub stamp: DocumentStamp,
    pub delta: EditDelta,
    pub splits: Vec<SplitRecord>,
    pub affected_tracks: Vec<TrackId>,
}

/// Publishes a preplanned edit once. Both the plan stamp and embedded delta stamp are checked.
pub fn apply_plan(doc: &mut TimelineDoc, plan: &EditPlan) -> Result<EditOutcome<AppliedDelta>> {
    doc.validate_stamp(plan.stamp)?;
    apply_delta(doc, &plan.delta)
}

#[cfg(test)]
mod tests;
