//! Branch-bound transactions and undo history for committed timeline edits.

use alloc::{collections::BTreeSet, vec, vec::Vec};

use crate::curve::{CurveModifier, CurveSmoothMode, Extrapolation, QuatInterp};
use crate::error::{CoreError, Result};
use crate::id::{
    ChannelGroupId, ClipId, HistoryHeadId, KeyId, LinkGroupId, MarkerId, PayloadId, TrackId,
    TransitionId,
};
use crate::model::doc::edit;
use crate::model::preview::CommitProposal;
use crate::model::{
    ChannelGroup, Clip, ClipPlacementPolicy, CurveKey, Marker, TimelineDoc, TrackKind,
    TrackProperties, TransitionCurve,
};
use crate::time::{Tick, Timebase};

pub mod change;
mod history;

use crate::{ClipFades, PublicationStamp, TransitionEnvelope};
pub use change::{ChangeScope, ChangeSet, RowDelta, TimeDamage, TrackChange, TrackChangeMask};

pub use crate::DocumentStamp;
/// A structural edit or an explicitly unchanged NLE request.
pub type PlanOutcome = EditOutcome<crate::nle::EditPlan>;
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
    /// Applies a subset of keys simultaneously, preserving every key handle.
    UpdateCurveKeys {
        track: TrackId,
        changes: Vec<(KeyId, CurveKey)>,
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
    /// Inserts both derivatives. The preceding Hermite span uses the incoming derivative
    /// independently of this key's outgoing interpolation.
    InsertQuatHermiteKey {
        track: TrackId,
        tick: Tick,
        quat: [f64; 4],
        interp: QuatInterp,
        in_tangent: [f64; 4],
        out_tangent: [f64; 4],
    },
    /// Replaces both derivatives, including explicit zeros on a non-Hermite endpoint.
    UpdateQuatHermiteKey {
        track: TrackId,
        id: KeyId,
        tick: Tick,
        quat: [f64; 4],
        interp: QuatInterp,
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
    SetClipFades {
        clip: ClipId,
        fades: ClipFades,
    },
    SetTransitionEnvelope {
        transition: TransitionId,
        envelope: TransitionEnvelope,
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
pub enum EditOutcome<T = EditDelta> {
    NoChange,
    Changed(T),
}
impl<T> EditOutcome<T> {
    pub const fn is_changed(&self) -> bool {
        matches!(self, Self::Changed(_))
    }

    pub const fn is_no_change(&self) -> bool {
        !self.is_changed()
    }

    pub fn into_inner(self) -> Option<T> {
        match self {
            Self::NoChange => None,
            Self::Changed(v) => Some(v),
        }
    }

    pub const fn as_ref(&self) -> EditOutcome<&T> {
        match self {
            Self::NoChange => EditOutcome::NoChange,
            Self::Changed(v) => EditOutcome::Changed(v),
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> EditOutcome<U> {
        match self {
            Self::NoChange => EditOutcome::NoChange,
            Self::Changed(v) => EditOutcome::Changed(f(v)),
        }
    }
}

impl EditOutcome {
    pub fn into_delta(self) -> Option<EditDelta> {
        self.into_inner()
    }

    pub const fn as_delta(&self) -> Option<&EditDelta> {
        match self {
            Self::NoChange => None,
            Self::Changed(v) => Some(v),
        }
    }
}

/// Track-qualified selection changes, each (track, source, destination).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SelectionRemap {
    /// Broadcast to every view before pruning stale keys, including on redo.
    pub replaced_keys: Vec<(TrackId, KeyId, KeyId)>,
    /// A live source copied onto a destination. Only the initiating view follows it.
    pub initiating_view: Vec<(TrackId, KeyId, KeyId)>,
}

#[derive(Clone, Debug)]
pub struct EditDelta {
    pub stamp: DocumentStamp,
    pub forward_ops: Vec<EditOp>,
    /// Exact inverse captured on apply. Caller-provided hints are replaced.
    pub inverse_ops: Vec<EditOp>,
    pub dirty_tracks: Vec<TrackId>,
    pub selection: SelectionRemap,
}

impl EditDelta {
    pub fn new(doc: &TimelineDoc, forward_ops: Vec<EditOp>) -> Self {
        Self {
            stamp: doc.stamp(),
            forward_ops,
            inverse_ops: Vec::new(),
            dirty_tracks: Vec::new(),
            selection: SelectionRemap::default(),
        }
    }

    /// Explicitly target a new publication. The caller must verify handle correspondence.
    /// Opaque restore operations retain their own instance check.
    pub fn rebind_to_doc(&mut self, doc: &TimelineDoc) {
        self.stamp = doc.stamp();
        self.inverse_ops.clear();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplyReceipt {
    pub before_stamp: PublicationStamp,
    pub after_stamp: PublicationStamp,
    pub changes: ChangeSet,
    /// Publication after the edit.
    pub stamp: DocumentStamp,
    pub old_head: HistoryHeadId,
    pub new_head: HistoryHeadId,
    pub publish_rev: u64,
    pub dirty_tracks: Vec<TrackId>,
    pub selection: SelectionRemap,
}

impl ApplyReceipt {
    pub const fn change_scope(&self) -> ChangeScope<'_> {
        ChangeScope {
            before: self.before_stamp,
            after: self.after_stamp,
            changes: &self.changes,
        }
    }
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
pub fn apply_delta(doc: &mut TimelineDoc, delta: &EditDelta) -> Result<EditOutcome<AppliedDelta>> {
    doc.validate_stamp(delta.stamp)?;
    if delta.forward_ops.is_empty() {
        return Ok(EditOutcome::NoChange);
    }
    let before_stamp = doc.publication_stamp();
    let Some((inverse, dirty_tracks, mut changes)) =
        edit::apply(doc, &delta.forward_ops, &delta.dirty_tracks)?
    else {
        return Ok(EditOutcome::NoChange);
    };
    changes.selection.clone_from(&delta.selection);
    let receipt = ApplyReceipt {
        before_stamp,
        after_stamp: doc.publication_stamp(),
        changes,
        stamp: doc.stamp(),
        old_head: delta.stamp.history_head,
        new_head: doc.history_head(),
        publish_rev: doc.publish_rev(),
        dirty_tracks: dirty_tracks.clone(),
        selection: delta.selection.clone(),
    };
    let delta = EditDelta {
        stamp: delta.stamp,
        forward_ops: delta.forward_ops.clone(),
        inverse_ops: vec![EditOp::Restore(inverse)],
        dirty_tracks,
        selection: delta.selection.clone(),
    };
    Ok(EditOutcome::Changed(AppliedDelta { receipt, delta }))
}

/// Converts a controlled gesture into one transaction with the projected keys and selection map.
pub fn delta_from_commit_proposal(
    doc: &TimelineDoc,
    proposal: &CommitProposal,
) -> Result<EditDelta> {
    doc.validate_stamp(proposal.stamp)?;
    let mut delta = EditDelta::new(doc, Vec::with_capacity(proposal.curves.len()));
    let mut tracks = BTreeSet::new();
    for edit in &proposal.curves {
        doc.ensure_track_editable(edit.track)?;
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
            crate::model::preview::validate_curve_key(key)?;
            if existing_ticks.last().is_some_and(|&tick| tick >= key.tick) {
                return Err(CoreError::EditRejected(
                    "proposal keys must be strictly ordered",
                ));
            }
            existing_ticks.insert(key.tick);
        }
        let mut inserted_ticks = BTreeSet::new();
        for &key in &edit.inserted_keys {
            crate::model::preview::validate_curve_key(key)?;
            if existing_ticks.contains(&key.tick) || !inserted_ticks.insert(key.tick) {
                return Err(CoreError::EditRejected(
                    "inserted proposal key collides with existing or duplicate tick",
                ));
            }
        }
        if edit.keys.len() == track.times().len()
            && edit
                .keys
                .iter()
                .zip(track.dense_to_key())
                .all(|(&(id, key), &original)| id == original && track.key(id) == Some(key))
        {
            if edit.inserted_keys.is_empty() {
                continue;
            }
        } else {
            delta.forward_ops.push(EditOp::SetCurveTrackKeys {
                track: edit.track,
                keys: edit.keys.clone(),
            });
        }
        delta.dirty_tracks.push(edit.track);
        for &key in &edit.inserted_keys {
            delta.forward_ops.push(EditOp::InsertCurveKey {
                track: edit.track,
                key,
            });
        }
        delta.selection.replaced_keys.extend(
            edit.survivor_map
                .iter()
                .filter(|(a, b)| a != b)
                .map(|&(a, b)| (edit.track, a, b)),
        );
    }
    Ok(delta)
}

#[cfg(test)]
mod tests;
