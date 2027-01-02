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
pub use history::{
    CoalesceKey, HistoryEntrySummary, HistoryJumpStamp, HistoryLimits, HistoryStack,
    OversizedEntryPolicy, TimelineUndoRecord,
};

/// User-facing intent of a successful publication.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitKind {
    Undo,
    Redo,
    Edited,
    Deleted,
    Inserted,
    Moved,
    Trimmed,
    Rolled,
    Rippled,
    Retimed,
    TangentEdited,
    Breakdown,
    Reordered,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommitCounts {
    pub keys: usize,
    pub clips: usize,
    pub markers: usize,
    pub tracks: usize,
}

impl CommitCounts {
    pub const fn total(self) -> usize {
        self.keys + self.clips + self.markers + self.tracks
    }

    pub const fn is_empty(self) -> bool {
        self.total() == 0
    }
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitPrimary {
    Key { track: TrackId, key: KeyId },
    Clip { track: TrackId, clip: ClipId },
    Marker { track: TrackId, marker: MarkerId },
    Track(TrackId),
}

/// A publication's intent, subject and resulting identity. Labels are owned only at commit time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitSummary {
    pub kind: CommitKind,
    pub label: alloc::string::String,
    pub counts: CommitCounts,
    pub primary: Option<CommitPrimary>,
    pub stamp: PublicationStamp,
}

impl CommitSummary {
    /// Counts explicit forward targets, including individual entries of batched key edits.
    /// Inserts without an assigned handle fall back to their owning track.
    pub fn from_delta(
        kind: CommitKind,
        label: impl Into<alloc::string::String>,
        delta: &EditDelta,
        receipt: &ApplyReceipt,
    ) -> Self {
        use CommitPrimary as Primary;
        let mut counts = CommitCounts::default();
        let mut primary = None;
        for op in &delta.forward_ops {
            let target = match op {
                EditOp::UpdateCurveKey { track, id, .. }
                | EditOp::RemoveCurveKey { track, id }
                | EditOp::UpdateQuatKey { track, id, .. }
                | EditOp::UpdateQuatHermiteKey { track, id, .. }
                | EditOp::RemoveQuatKey { track, id }
                | EditOp::UpdateDiscreteKey { track, id, .. }
                | EditOp::RemoveDiscreteKey { track, id } => {
                    counts.keys += 1;
                    Some(Primary::Key {
                        track: *track,
                        key: *id,
                    })
                }
                EditOp::UpdateCurveKeys {
                    track,
                    changes: keys,
                }
                | EditOp::SetCurveTrackKeys { track, keys } => {
                    counts.keys += keys.len();
                    keys.first()
                        .map(|&(key, _)| Primary::Key { track: *track, key })
                }
                EditOp::ReplaceCurveRange { track, keys, .. } => {
                    counts.keys += keys.len();
                    keys.iter()
                        .find_map(|&(key, _)| key)
                        .map(|key| Primary::Key { track: *track, key })
                }
                EditOp::InsertCurveKey { track, .. }
                | EditOp::InsertQuatKey { track, .. }
                | EditOp::InsertQuatHermiteKey { track, .. }
                | EditOp::InsertDiscreteKey { track, .. } => {
                    counts.keys += 1;
                    Some(Primary::Track(*track))
                }
                EditOp::ReplaceClip { track, id, .. } | EditOp::RemoveClip { track, id } => {
                    counts.clips += 1;
                    Some(Primary::Clip {
                        track: *track,
                        clip: *id,
                    })
                }
                EditOp::AddClip { track, .. } => {
                    counts.clips += 1;
                    Some(Primary::Track(*track))
                }
                EditOp::SetClipFades { clip, .. } => {
                    counts.clips += 1;
                    receipt
                        .changes
                        .tracks
                        .first()
                        .filter(|_| receipt.changes.tracks.len() == 1)
                        .map(|c| Primary::Clip {
                            track: c.track,
                            clip: *clip,
                        })
                }
                EditOp::ReplaceMarker { track, id, .. } | EditOp::RemoveMarker { track, id } => {
                    counts.markers += 1;
                    Some(Primary::Marker {
                        track: *track,
                        marker: *id,
                    })
                }
                EditOp::AddMarker { track, .. } => {
                    counts.markers += 1;
                    Some(Primary::Track(*track))
                }
                EditOp::AddTrack { .. } => {
                    counts.tracks += 1;
                    receipt
                        .changes
                        .rows
                        .iter()
                        .find(|row| row.old_index.is_none())
                        .map(|row| Primary::Track(row.track))
                }
                EditOp::RemoveTrack { track }
                | EditOp::ReparentTrack { track, .. }
                | EditOp::MoveTrack { track, .. }
                | EditOp::SetTrackProperties { track, .. }
                | EditOp::SetCurveSettings { track, .. }
                | EditOp::SetCurveDefaultValue { track, .. }
                | EditOp::AddCurveModifier { track, .. }
                | EditOp::UpdateCurveModifier { track, .. }
                | EditOp::RemoveCurveModifier { track, .. }
                | EditOp::ReorderCurveModifiers { track, .. }
                | EditOp::SetCurveModifiers { track, .. }
                | EditOp::SetClipPolicy { track, .. }
                | EditOp::SetDiscreteKind { track, .. } => {
                    counts.tracks += 1;
                    Some(Primary::Track(*track))
                }
                EditOp::SetKeyTypes { track, entries } => {
                    counts.keys += entries.len();
                    entries
                        .first()
                        .map(|&(key, _)| Primary::Key { track: *track, key })
                }
                EditOp::UpsertPayloadMeta { key, .. } | EditOp::RemovePayloadMeta { key } => {
                    match *key {
                        crate::model::PayloadMetaKey::Track(track, _) => {
                            counts.tracks += 1;
                            Some(Primary::Track(track))
                        }
                        crate::model::PayloadMetaKey::Global(_) => None,
                    }
                }
                EditOp::SetTransitionEnvelope { .. }
                | EditOp::SetTransitionCurve { .. }
                | EditOp::SetCrossfadeCurve { .. }
                | EditOp::AddLinkGroup { .. }
                | EditOp::ReplaceLinkGroup { .. }
                | EditOp::RemoveLinkGroup { .. }
                | EditOp::AddChannelGroup { .. }
                | EditOp::RemoveChannelGroup { .. }
                | EditOp::SetTimebase { .. }
                | EditOp::Restore(_) => None,
            };
            primary = primary.or(target);
        }
        if counts.is_empty() {
            return Self::from_history(kind, label, receipt);
        }
        Self {
            kind,
            label: label.into(),
            counts,
            primary: primary.or_else(|| {
                receipt
                    .changes
                    .tracks
                    .first()
                    .map(|c| Primary::Track(c.track))
            }),
            stamp: receipt.after_stamp,
        }
    }

    /// Restore receipts expose per-track damage. Count each affected category once per track.
    pub fn from_history(
        kind: CommitKind,
        label: impl Into<alloc::string::String>,
        receipt: &ApplyReceipt,
    ) -> Self {
        use TrackChangeMask as Mask;
        let mut counts = CommitCounts::default();
        for change in &receipt.changes.tracks {
            let mask = change.mask;
            if mask == Mask::ALL {
                counts.tracks += 1;
                continue;
            }
            let keys = mask
                .intersects(Mask::KEY_TIME | Mask::KEY_VALUE | Mask::TANGENT | Mask::INTERPOLATION);
            let clips = mask.intersects(
                Mask::CLIP_PLACEMENT
                    | Mask::MEDIA_MAPPING
                    | Mask::TRANSITION
                    | Mask::LINK_MEMBERSHIP,
            );
            let markers = mask.intersects(Mask::MARKER);
            counts.keys += usize::from(keys);
            counts.clips += usize::from(clips);
            counts.markers += usize::from(markers);
            counts.tracks += usize::from(
                !(keys || clips || markers)
                    || mask.intersects(
                        Mask::NAME
                            | Mask::FLAGS
                            | Mask::UNIT
                            | Mask::HIERARCHY
                            | Mask::MODIFIERS
                            | Mask::CHANNEL_GROUP
                            | Mask::BINDING,
                    ),
            );
        }
        Self {
            kind,
            label: label.into(),
            counts,
            primary: receipt
                .changes
                .tracks
                .first()
                .map(|c| CommitPrimary::Track(c.track)),
            stamp: receipt.after_stamp,
        }
    }
}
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
    /// Updates semantic [`crate::model::KeyframeType`] metadata on live keys of a Curve, Quat, or Discrete track.
    SetKeyTypes {
        track: TrackId,
        entries: Vec<(KeyId, crate::model::KeyframeType)>,
    },
    /// Sets the semantic [`crate::model::DiscreteKind`] hint on a Discrete track.
    SetDiscreteKind {
        track: TrackId,
        kind: crate::model::DiscreteKind,
    },
    /// Inserts or updates a document-level or track-scoped discrete payload metadata entry.
    UpsertPayloadMeta {
        key: crate::model::PayloadMetaKey,
        meta: crate::model::PayloadMeta,
    },
    /// Removes a discrete payload metadata entry if present.
    RemovePayloadMeta {
        key: crate::model::PayloadMetaKey,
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
    /// Atomic key selection replacement for the initiating view on fresh duplicate commits.
    pub replace_initiating_keys: Vec<(TrackId, KeyId)>,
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
    doc.apply_owned(EditDelta {
        stamp: delta.stamp,
        forward_ops: delta.forward_ops.clone(),
        inverse_ops: Vec::new(),
        dirty_tracks: delta.dirty_tracks.clone(),
        selection: delta.selection.clone(),
    })
}

/// An opaque single-use transaction validated against a specific publication.
#[derive(Debug)]
pub struct PreparedEdit {
    before: PublicationStamp,
    preview: Option<crate::id::PreviewStamp>,
    delta: EditDelta,
    staged: edit::StagedEdit,
}

impl PreparedEdit {
    pub const fn publication_stamp(&self) -> PublicationStamp {
        self.before
    }
    pub const fn preview_stamp(&self) -> Option<crate::PreviewStamp> {
        self.preview
    }
    pub const fn delta(&self) -> &EditDelta {
        &self.delta
    }
}

pub(crate) fn prepare(
    doc: &TimelineDoc,
    mut delta: EditDelta,
    preview: Option<crate::id::PreviewStamp>,
) -> Result<EditOutcome<PreparedEdit>> {
    prepare_borrowed(doc, &mut delta, preview)
}

impl PreparedEdit {
    /// Transfer the delta only after staging succeeds. A rejected proposal remains intact.
    pub fn prepare_pending(doc: &TimelineDoc, delta: &mut EditDelta) -> Result<EditOutcome<Self>> {
        prepare_borrowed(doc, delta, None)
    }
}

fn prepare_borrowed(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    preview: Option<crate::id::PreviewStamp>,
) -> Result<EditOutcome<PreparedEdit>> {
    doc.validate_stamp(delta.stamp)?;
    let Some(staged) = edit::prepare(doc, &delta.forward_ops, &delta.dirty_tracks)? else {
        return Ok(EditOutcome::NoChange);
    };
    let mut delta = core::mem::replace(delta, EditDelta::new(doc, Vec::new()));
    delta.inverse_ops = Vec::new();
    Ok(EditOutcome::Changed(PreparedEdit {
        before: doc.publication_stamp(),
        preview,
        delta,
        staged,
    }))
}

pub(crate) fn publish(
    doc: &mut TimelineDoc,
    edit: PreparedEdit,
) -> Result<EditOutcome<AppliedDelta>> {
    let PreparedEdit {
        before,
        preview,
        mut delta,
        staged,
    } = edit;
    before.validate(doc.publication_stamp())?;
    if let Some(stamp) = preview
        && doc.active_preview_stamp() != Some((stamp.lease, stamp.preview_seq))
    {
        return Err(CoreError::EditRejected("StalePreparedEdit"));
    }
    let (inverse, mut changes) = staged.publish(doc, preview.is_some())?;
    delta.dirty_tracks = changes.tracks.iter().map(|c| c.track).collect();
    delta.inverse_ops = vec![EditOp::Restore(inverse)];
    changes.selection.clone_from(&delta.selection);
    let receipt = receipt(doc, before, changes);
    Ok(EditOutcome::Changed(AppliedDelta { receipt, delta }))
}

fn receipt(doc: &TimelineDoc, before_stamp: PublicationStamp, changes: ChangeSet) -> ApplyReceipt {
    ApplyReceipt {
        before_stamp,
        after_stamp: doc.publication_stamp(),
        stamp: doc.stamp(),
        old_head: before_stamp.document.history_head,
        new_head: doc.history_head(),
        publish_rev: doc.publish_rev(),
        dirty_tracks: changes.tracks.iter().map(|c| c.track).collect(),
        selection: changes.selection.clone(),
        changes,
    }
}

pub(crate) fn same_key(a: CurveKey, b: CurveKey) -> bool {
    a.tick == b.tick
        && a.value.to_bits() == b.value.to_bits()
        && a.pre_value.map(f64::to_bits) == b.pre_value.map(f64::to_bits)
        && same_tangent(a, b)
}

pub(crate) fn same_tangent(a: CurveKey, b: CurveKey) -> bool {
    a.tangent.interpolation == b.tangent.interpolation
        && a.tangent.tangent_mode == b.tangent.tangent_mode
        && a.tangent.flags == b.tangent.flags
        && tangent_bits(a) == tangent_bits(b)
}

fn tangent_bits(key: CurveKey) -> [u64; 4] {
    let t = key.tangent;
    [t.in_dt, t.in_dv, t.out_dt, t.out_dv].map(f64::to_bits)
}

// A sorted identity map of N distinct live handles covers N keys even when
// slot order differs from dense order. Other maps take the general validator.
fn stable_changes(
    curve: &crate::model::CurveTrack,
    edit: &crate::model::preview::ProposedCurveEdit,
) -> Result<Option<Vec<(KeyId, CurveKey)>>> {
    let ids = curve.dense_to_key();
    if !edit.inserted_keys.is_empty()
        || edit.keys.len() != ids.len()
        || edit.survivor_map.len() != ids.len()
    {
        return Ok(None);
    }
    let mut changes = Vec::new();
    let mut previous = None;
    let mut last_tick = None;
    for ((&(id, key), &expected), &(source, survivor)) in
        edit.keys.iter().zip(ids).zip(&edit.survivor_map)
    {
        if id != expected
            || source != survivor
            || previous.is_some_and(|p| source <= p)
            || curve.dense_index(source).is_none()
        {
            return Ok(None);
        }
        if last_tick.is_some_and(|t| t >= key.tick) {
            return Err(CoreError::EditRejected(
                "proposal keys must be strictly ordered",
            ));
        }
        previous = Some(source);
        last_tick = Some(key.tick);
        if !same_key(curve.key(id).expect("live key"), key) {
            crate::model::preview::validate_curve_key(key)?;
            changes.push((id, key));
        }
    }
    Ok(Some(changes))
}

/// Converts a controlled gesture into one transaction with the projected keys and selection map.
pub fn delta_from_commit_proposal(
    doc: &TimelineDoc,
    proposal: &CommitProposal,
) -> Result<EditDelta> {
    doc.validate_stamp(proposal.stamp)?;
    let mut delta = if let Some(extra) = &proposal.additional {
        doc.validate_stamp(extra.stamp)?;
        (**extra).clone()
    } else {
        EditDelta::new(doc, Vec::with_capacity(proposal.curves.len()))
    };
    let mut tracks = BTreeSet::new();
    for edit in &proposal.curves {
        doc.ensure_track_editable(edit.track)?;
        let track = doc.curve_track(edit.track)?;
        if !tracks.insert(edit.track) {
            return Err(CoreError::EditRejected("duplicate proposal track"));
        }
        if let Some(changes) = stable_changes(track, edit)? {
            let track = edit.track;
            let op = match changes.as_slice() {
                [] => continue,
                &[(id, key)] => EditOp::UpdateCurveKey { track, id, key },
                _ => EditOp::UpdateCurveKeys { track, changes },
            };
            delta.forward_ops.push(op);
            delta.dirty_tracks.push(track);
            continue;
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
                .all(|(&(id, key), &original)| {
                    id == original && track.key(id).is_some_and(|old| same_key(old, key))
                })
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
