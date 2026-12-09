//! Branch-bound transactions and undo history for committed timeline edits.

use alloc::{collections::BTreeSet, vec, vec::Vec};

use crate::curve::{CurveModifier, CurveSmoothMode, Extrapolation, QuatInterp};
use crate::error::{CoreError, Result};
use crate::id::{
    ChannelGroupId, ClipId, DocId, HistoryHeadId, KeyId, LinkGroupId, MarkerId, PayloadId, TrackId,
    TransitionId,
};
use crate::model::doc::edit;
use crate::model::preview::CommitProposal;
use crate::model::{
    ChannelGroup, Clip, ClipPlacementPolicy, CurveKey, Marker, TimelineDoc, TrackKind,
    TrackProperties, TransitionCurve,
};
use crate::time::{Tick, Timebase};

mod history;
pub use edit::RestoreEdit;
pub use history::{HistoryEntrySummary, HistoryStack};

/// Canonical mutations. Inserts allocate the same handles as the corresponding document APIs.
#[derive(Clone, Debug)]
pub enum EditOp {
    InsertCurveKey {
        track: TrackId,
        key: CurveKey,
    },
    UpdateCurveKey {
        track: TrackId,
        id: KeyId,
        key: CurveKey,
    },
    RemoveCurveKey {
        track: TrackId,
        id: KeyId,
    },
    /// Replaces the curve with a tick-ordered subset of its keys. Each key carries its incoming value.
    SetCurveTrackKeys {
        track: TrackId,
        keys: Vec<(KeyId, CurveKey)>,
    },
    /// Atomically replaces all keys within the inclusive tick range `[min_tick, max_tick]` with
    /// `keys`, preserving keys outside the range and preserving `KeyId`s for `Some(id)` entries.
    ReplaceCurveRange {
        track: TrackId,
        min_tick: Tick,
        max_tick: Tick,
        keys: Vec<(Option<KeyId>, CurveKey)>,
    },
    SetCurveSettings {
        track: TrackId,
        smooth_mode: CurveSmoothMode,
        pre_extrapolation: Extrapolation,
        post_extrapolation: Extrapolation,
        cyclic_handles: bool,
    },
    SetCurveDefaultValue {
        track: TrackId,
        value: f64,
    },
    AddCurveModifier {
        track: TrackId,
        modifier: CurveModifier,
    },
    UpdateCurveModifier {
        track: TrackId,
        index: usize,
        modifier: CurveModifier,
    },
    RemoveCurveModifier {
        track: TrackId,
        index: usize,
    },
    ReorderCurveModifiers {
        track: TrackId,
        order: Vec<usize>,
    },
    SetCurveModifiers {
        track: TrackId,
        modifiers: Vec<CurveModifier>,
    },
    InsertQuatKey {
        track: TrackId,
        tick: Tick,
        quat: [f64; 4],
        interp: QuatInterp,
    },
    UpdateQuatKey {
        track: TrackId,
        id: KeyId,
        tick: Tick,
        quat: [f64; 4],
        interp: QuatInterp,
    },
    InsertQuatHermiteKey {
        track: TrackId,
        tick: Tick,
        quat: [f64; 4],
        in_tangent: [f64; 4],
        out_tangent: [f64; 4],
    },
    UpdateQuatHermiteKey {
        track: TrackId,
        id: KeyId,
        tick: Tick,
        quat: [f64; 4],
        in_tangent: [f64; 4],
        out_tangent: [f64; 4],
    },
    RemoveQuatKey {
        track: TrackId,
        id: KeyId,
    },
    InsertDiscreteKey {
        track: TrackId,
        tick: Tick,
        payload: PayloadId,
    },
    UpdateDiscreteKey {
        track: TrackId,
        id: KeyId,
        tick: Tick,
        payload: PayloadId,
    },
    RemoveDiscreteKey {
        track: TrackId,
        id: KeyId,
    },
    AddMarker {
        track: TrackId,
        marker: Marker,
    },
    ReplaceMarker {
        track: TrackId,
        id: MarkerId,
        marker: Marker,
    },
    RemoveMarker {
        track: TrackId,
        id: MarkerId,
    },
    AddClip {
        track: TrackId,
        clip: Clip,
    },
    ReplaceClip {
        track: TrackId,
        id: ClipId,
        clip: Clip,
    },
    RemoveClip {
        track: TrackId,
        id: ClipId,
    },
    SetClipPolicy {
        track: TrackId,
        policy: ClipPlacementPolicy,
    },
    /// Updates an edge in the final clip layout.
    SetTransitionCurve {
        id: TransitionId,
        curve: TransitionCurve,
    },
    /// Updates an edge in the final clip layout identified by its track and clip endpoints.
    SetCrossfadeCurve {
        track: TrackId,
        left: ClipId,
        right: ClipId,
        curve: TransitionCurve,
    },
    AddLinkGroup {
        clips: Vec<ClipId>,
    },
    ReplaceLinkGroup {
        id: LinkGroupId,
        clips: Vec<ClipId>,
    },
    RemoveLinkGroup {
        id: LinkGroupId,
    },
    AddTrack {
        parent: Option<TrackId>,
        kind: TrackKind,
    },
    RemoveTrack {
        track: TrackId,
    },
    ReparentTrack {
        track: TrackId,
        parent: Option<TrackId>,
    },
    /// Moves a track among the roots or a group's children at a sibling anchor.
    MoveTrack {
        track: TrackId,
        parent: Option<TrackId>,
        insert_before: Option<TrackId>,
    },
    SetTrackProperties {
        track: TrackId,
        properties: TrackProperties,
    },
    SetTimebase {
        timebase: Timebase,
    },
    AddChannelGroup {
        group: ChannelGroup,
    },
    RemoveChannelGroup {
        id: ChannelGroupId,
    },
    /// An exact inverse issued by [`apply_delta`]. It is replayed as a standalone operation.
    Restore(RestoreEdit),
}

/// Outcome of an authoring or curve-processing planner.
///
/// [`EditOutcome::NoChange`] signals that the canonical document state would be identical after
/// applying the requested operation, allowing hosts to skip publishing a new head and preserve
/// the active Redo branch and peer view leases.
#[derive(Clone, Debug)]
pub enum EditOutcome {
    NoChange,
    Changed(EditDelta),
}

impl EditOutcome {
    #[inline]
    pub const fn is_changed(&self) -> bool {
        matches!(self, Self::Changed(_))
    }

    #[inline]
    pub fn into_delta(self) -> Option<EditDelta> {
        match self {
            Self::NoChange => None,
            Self::Changed(delta) => Some(delta),
        }
    }

    #[inline]
    pub const fn as_delta(&self) -> Option<&EditDelta> {
        match self {
            Self::NoChange => None,
            Self::Changed(delta) => Some(delta),
        }
    }
}

/// A transaction stamped against a particular document state.
#[derive(Clone, Debug)]
pub struct EditDelta {
    pub doc_id: DocId,
    pub expected_head: HistoryHeadId,
    pub forward_ops: Vec<EditOp>,
    /// Exact inverse captured on apply. Caller-provided hints are replaced with the captured inverse.
    pub inverse_ops: Vec<EditOp>,
    pub dirty_tracks: Vec<TrackId>,
    pub survivor_map: Vec<(KeyId, KeyId)>,
    /// Track-qualified key collision survivor map `(track, source_key, survivor_key)`.
    pub track_survivor_map: Vec<(TrackId, KeyId, KeyId)>,
}

impl EditDelta {
    pub fn new(doc: &TimelineDoc, forward_ops: Vec<EditOp>) -> Self {
        Self {
            doc_id: doc.doc_id(),
            expected_head: doc.history_head(),
            forward_ops,
            inverse_ops: Vec::new(),
            dirty_tracks: Vec::new(),
            survivor_map: Vec::new(),
            track_survivor_map: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplyReceipt {
    pub old_head: HistoryHeadId,
    pub new_head: HistoryHeadId,
    pub publish_rev: u64,
    pub dirty_tracks: Vec<TrackId>,
    pub survivor_map: Vec<(KeyId, KeyId)>,
    pub track_survivor_map: Vec<(TrackId, KeyId, KeyId)>,
}

#[derive(Clone, Debug)]
pub struct AppliedDelta {
    pub receipt: ApplyReceipt,
    /// The applied delta with its captured inverse and complete dirty-track set.
    delta: EditDelta,
}

impl AppliedDelta {
    pub const fn delta(&self) -> &EditDelta {
        &self.delta
    }

    pub fn into_delta(self) -> EditDelta {
        self.delta
    }
}

/// Validates in isolation, then invalidates the preview lease before publishing the new state.
/// Clip placement and warp dependencies are checked against the final layout of the transaction.
pub fn apply_delta(doc: &mut TimelineDoc, delta: &EditDelta) -> Result<AppliedDelta> {
    check_stamp(doc, delta.doc_id, delta.expected_head)?;
    let (inverse, dirty_tracks) = edit::apply(doc, &delta.forward_ops, &delta.dirty_tracks)?;
    let receipt = ApplyReceipt {
        old_head: delta.expected_head,
        new_head: doc.history_head(),
        publish_rev: doc.publish_rev(),
        dirty_tracks: dirty_tracks.clone(),
        survivor_map: delta.survivor_map.clone(),
        track_survivor_map: delta.track_survivor_map.clone(),
    };
    let delta = EditDelta {
        doc_id: delta.doc_id,
        expected_head: delta.expected_head,
        forward_ops: delta.forward_ops.clone(),
        inverse_ops: vec![EditOp::Restore(inverse)],
        dirty_tracks,
        survivor_map: delta.survivor_map.clone(),
        track_survivor_map: delta.track_survivor_map.clone(),
    };
    Ok(AppliedDelta { receipt, delta })
}

/// Converts a controlled gesture into one transaction with the projected keys and selection map.
pub fn delta_from_commit_proposal(
    doc: &TimelineDoc,
    proposal: &CommitProposal,
) -> Result<EditDelta> {
    check_stamp(doc, proposal.doc_id, proposal.expected_head)?;
    let mut delta = EditDelta::new(doc, Vec::with_capacity(proposal.curves.len()));
    let mut tracks = BTreeSet::new();
    for edit in &proposal.curves {
        let track = doc.curve_track(edit.track)?;
        if !tracks.insert(edit.track) {
            return Err(CoreError::EditRejected("duplicate proposal track"));
        }
        let survivors: BTreeSet<_> = edit.keys.iter().map(|&(id, _)| id).collect();
        let mut sources = BTreeSet::new();
        let mut retained = BTreeSet::new();
        for &(source, survivor) in &edit.survivor_map {
            if track.dense_index(source).is_none()
                || !sources.insert(source)
                || !survivors.contains(&survivor)
                || (survivors.contains(&source) && source != survivor)
            {
                return Err(CoreError::EditRejected("invalid proposal survivor map"));
            }
            if source == survivor {
                retained.insert(source);
            }
        }
        if sources.len() != track.times().len() || retained.len() != edit.keys.len() {
            return Err(CoreError::EditRejected("incomplete proposal survivor map"));
        }
        let mut existing_ticks = BTreeSet::new();
        for &(_, key) in &edit.keys {
            existing_ticks.insert(key.tick);
        }
        let mut inserted_ticks = BTreeSet::new();
        for &key in &edit.inserted_keys {
            if existing_ticks.contains(&key.tick) || !inserted_ticks.insert(key.tick) {
                return Err(CoreError::EditRejected(
                    "inserted proposal key collides with existing or duplicate tick",
                ));
            }
        }
        delta.forward_ops.push(EditOp::SetCurveTrackKeys {
            track: edit.track,
            keys: edit.keys.clone(),
        });
        for &key in &edit.inserted_keys {
            delta.forward_ops.push(EditOp::InsertCurveKey {
                track: edit.track,
                key,
            });
        }
        delta.survivor_map.extend_from_slice(&edit.survivor_map);
        delta.track_survivor_map.extend(
            edit.survivor_map
                .iter()
                .map(|&(src, dst)| (edit.track, src, dst)),
        );
    }
    delta.dirty_tracks = tracks.into_iter().collect();
    Ok(delta)
}

pub(crate) fn check_stamp(doc: &TimelineDoc, doc_id: DocId, head: HistoryHeadId) -> Result<()> {
    if doc_id != doc.doc_id() {
        return Err(CoreError::DocumentMismatch {
            expected: doc.doc_id(),
            actual: doc_id,
        });
    }
    if head != doc.history_head() {
        return Err(CoreError::HistoryHeadMismatch {
            expected: doc.history_head(),
            actual: head,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
