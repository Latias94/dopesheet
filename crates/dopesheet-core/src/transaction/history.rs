use alloc::{collections::VecDeque, string::String, vec::Vec};

use crate::error::{CoreError, Result};
use crate::id::{DocumentStamp, HistoryHeadId};
use crate::model::TimelineDoc;

use super::{AppliedDelta, ApplyReceipt, CommitKind, EditOp, RestoreEdit, SelectionRemap, receipt};
use crate::{KeyId, TrackId};

/// Host-defined identity of a continuous edit, such as one inspector drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CoalesceKey(pub u64);

impl CoalesceKey {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn from_parts(domain: u32, target: u32) -> Self {
        Self(((domain as u64) << 32) | target as u64)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OversizedEntryPolicy {
    /// Retain a single oversized edit so the most recent action is reversible.
    #[default]
    KeepNewest,
    /// Forget the chain when even the most recent action cannot fit.
    DropAndReset,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
    pub oversized_entry: OversizedEntryPolicy,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            max_entries: 100,
            max_bytes: 64 * 1024 * 1024,
            oversized_entry: OversizedEntryPolicy::KeepNewest,
        }
    }
}

impl HistoryLimits {
    /// Monotonically combines two history budgets. `DropAndReset` is strictly tighter than
    /// `KeepNewest`.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        const fn min_usize(a: usize, b: usize) -> usize {
            if a < b { a } else { b }
        }
        let Self {
            max_entries: a_entries,
            max_bytes: a_bytes,
            oversized_entry: a_policy,
        } = self;
        let Self {
            max_entries: b_entries,
            max_bytes: b_bytes,
            oversized_entry: b_policy,
        } = other;
        let oversized_entry = match (a_policy, b_policy) {
            (OversizedEntryPolicy::DropAndReset, _) | (_, OversizedEntryPolicy::DropAndReset) => {
                OversizedEntryPolicy::DropAndReset
            }
            (OversizedEntryPolicy::KeepNewest, OversizedEntryPolicy::KeepNewest) => {
                OversizedEntryPolicy::KeepNewest
            }
        };
        Self {
            max_entries: min_usize(a_entries, b_entries),
            max_bytes: min_usize(a_bytes, b_bytes),
            oversized_entry,
        }
    }

    /// Monotonically tightens this budget against `other`. Alias of [`Self::intersect`].
    #[must_use]
    pub const fn tighten(self, other: Self) -> Self {
        self.intersect(other)
    }
}

/// Move-only sparse inverse for a host-managed history chain.
#[derive(Debug)]
pub struct TimelineUndoRecord {
    kind: CommitKind,
    is_redo: bool,
    coalesce_start: Option<crate::PublicationStamp>,
    coalesce: Option<CoalesceKey>,
    after_stamp: crate::PublicationStamp,
    restore: RestoreEdit,
    replaced_keys: Vec<(TrackId, KeyId, KeyId)>,
    label: String,
}

impl AppliedDelta {
    /// Split the publication receipt from its single-use sparse inverse.
    pub fn into_undo_record(
        self,
        kind: CommitKind,
        label: impl Into<String>,
    ) -> (ApplyReceipt, TimelineUndoRecord) {
        let Self { receipt, mut delta } = self;
        let Some(EditOp::Restore(restore)) = delta.inverse_ops.pop() else {
            unreachable!("publication always captures a restore")
        };
        let record = TimelineUndoRecord {
            coalesce_start: Some(receipt.before_stamp),
            after_stamp: receipt.after_stamp,
            kind,
            is_redo: false,
            coalesce: None,
            restore,
            label: label.into(),
            replaced_keys: delta.selection.replaced_keys,
        };
        (receipt, record)
    }
}

impl TimelineUndoRecord {
    pub fn label(&self) -> &str {
        &self.label
    }
    pub const fn kind(&self) -> CommitKind {
        self.kind
    }
    pub const fn is_redo(&self) -> bool {
        self.is_redo
    }
    /// Publication at which this inverse was issued.
    pub const fn expected_stamp(&self) -> DocumentStamp {
        self.after_stamp.document
    }

    /// Exchange the patch for its inverse. The restore checks document identity and
    /// the logical head, including states reached by undoing subsequent records.
    pub fn replay(self, doc: &mut TimelineDoc) -> Result<(ApplyReceipt, Self)> {
        self.try_replay(doc).map_err(|(error, _)| error)
    }

    /// Validate identity, logical head and capacity without consuming the record.
    pub fn check_replay(&self, doc: &TimelineDoc) -> Result<()> {
        self.restore.check(doc)
    }

    /// Return the untouched record if validation fails.
    #[allow(clippy::result_large_err)]
    pub fn try_replay(
        self,
        doc: &mut TimelineDoc,
    ) -> core::result::Result<(ApplyReceipt, Self), (CoreError, Self)> {
        if let Err(error) = self.check_replay(doc) {
            return Err((error, self));
        }
        Ok(self.replay_checked(doc))
    }

    fn replay_checked(mut self, doc: &mut TimelineDoc) -> (ApplyReceipt, Self) {
        let before = doc.publication_stamp();
        let (inverse, mut changes) = self.restore.replay(doc);
        self.restore = inverse;
        if self.is_redo {
            changes.selection = SelectionRemap {
                replaced_keys: self.replaced_keys.clone(),
                ..SelectionRemap::default()
            };
        }

        self.is_redo = !self.is_redo;
        self.after_stamp = doc.publication_stamp();
        self.coalesce = None;
        self.coalesce_start = None;
        (receipt(doc, before, changes), self)
    }

    /// Hosts choose gesture boundaries. Only contiguous undo records may be combined.
    pub fn can_coalesce_with(&self, newer: &Self) -> bool {
        self.coalesce_start.is_some()
            && newer.coalesce_start == Some(self.after_stamp)
            && self.restore.compatible_rows(&newer.restore)
    }

    pub fn coalesce(&mut self, newer: Self) -> Result<()> {
        if !self.can_coalesce_with(&newer) {
            return Err(CoreError::EditRejected("incompatible undo records"));
        }
        self.merge(newer);
        Ok(())
    }

    fn merge(&mut self, newer: Self) {
        self.restore.coalesce(newer.restore);
        self.after_stamp = newer.after_stamp;
        if !newer.label.is_empty() {
            self.label = newer.label;
        }
        let next = newer.replaced_keys;
        if !next.is_empty() {
            for (track, _, dest) in &mut self.replaced_keys {
                if let Some((_, _, target)) =
                    next.iter().find(|(t, id, _)| t == track && id == dest)
                {
                    *dest = *target;
                }
            }
            self.replaced_keys.extend(next);
        }
    }

    pub fn estimated_bytes(&self) -> usize {
        size_of::<Self>()
            + self.label.capacity()
            + self.restore.heap_bytes()
            + self.replaced_keys.capacity() * size_of::<(TrackId, KeyId, KeyId)>()
    }
}

/// A recorded edit in chronological order. Position zero is the state before the first entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryEntrySummary<'a> {
    pub position: usize,
    pub label: &'a str,
    pub applied: bool,
}

/// Identity of the publication and retained positions shown by a history view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryJumpStamp {
    pub doc: DocumentStamp,
    pub epoch: u64,
}

/// Bounded history for one document chain. Recording an edit after undo drops the redo branch.
#[derive(Debug)]
pub struct HistoryStack {
    epoch: u64,
    limits: HistoryLimits,
    undo_bytes: usize,
    redo_bytes: usize,
    head: Option<DocumentStamp>,
    undo: VecDeque<TimelineUndoRecord>,
    redo: VecDeque<TimelineUndoRecord>,
}

impl Default for HistoryStack {
    fn default() -> Self {
        Self::with_limits(HistoryLimits::default())
    }
}

impl HistoryStack {
    pub const fn new(max_depth: usize) -> Self {
        Self::with_limits(HistoryLimits {
            max_entries: max_depth,
            max_bytes: 64 * 1024 * 1024,
            oversized_entry: OversizedEntryPolicy::KeepNewest,
        })
    }

    pub const fn with_limits(limits: HistoryLimits) -> Self {
        Self {
            epoch: 0,
            limits,
            undo_bytes: 0,
            redo_bytes: 0,
            head: None,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    /// Drop undo and redo entries and unbind this stack.
    pub fn clear(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
        self.undo_bytes = 0;
        self.redo_bytes = 0;
        self.head = None;
        self.undo.clear();
        self.redo.clear();
    }

    /// Unbind and release both queue buffers as well as their entries.
    pub fn clear_and_release(&mut self) {
        self.clear();
        self.undo = VecDeque::new();
        self.redo = VecDeque::new();
    }

    pub const fn limits(&self) -> HistoryLimits {
        self.limits
    }

    pub fn set_limits(&mut self, limits: HistoryLimits) {
        self.limits = limits;
        self.evict(false);
    }

    /// Estimated retained entry storage, excluding unused queue slots and allocator metadata.
    pub const fn estimated_bytes(&self) -> usize {
        self.undo_bytes.saturating_add(self.redo_bytes)
    }
    pub const fn total_bytes(&self) -> usize {
        self.estimated_bytes()
    }
    pub const fn undo_bytes(&self) -> usize {
        self.undo_bytes
    }
    pub const fn redo_bytes(&self) -> usize {
        self.redo_bytes
    }
    pub const fn over_budget(&self) -> bool {
        self.estimated_bytes() > self.limits.max_bytes
    }

    // Evict only at the ends of the chain. Keep the most recently replayed
    // inverse adjacent to the cursor even if it grew during the exchange.
    fn evict(&mut self, prefer_redo: bool) {
        while self.undo.len() + self.redo.len() > self.limits.max_entries || self.over_budget() {
            if self.undo.len() + self.redo.len() == 1
                && self.limits.max_entries != 0
                && self.limits.oversized_entry == OversizedEntryPolicy::KeepNewest
            {
                break;
            }
            self.epoch = self.epoch.saturating_add(1);
            if self.undo.len() > self.redo.len()
                || (prefer_redo && self.undo.len() == self.redo.len())
            {
                self.undo_bytes -= self
                    .undo
                    .pop_front()
                    .expect("oldest undo")
                    .estimated_bytes();
            } else {
                self.redo_bytes -= self
                    .redo
                    .pop_front()
                    .expect("furthest redo")
                    .estimated_bytes();
            }
        }
    }

    /// Start a new chain at the current publication.
    pub fn reset_to_document(&mut self, doc: &TimelineDoc) {
        self.clear();
        self.head = Some(doc.stamp());
    }

    /// An unbound stack has no current publication and returns false.
    pub fn is_current(&self, doc: &TimelineDoc) -> bool {
        self.head == Some(doc.stamp())
    }

    pub(crate) fn validate(&self, doc: &TimelineDoc) -> Result<()> {
        if let Some(stamp) = self.head {
            doc.validate_stamp(stamp)?;
        }
        Ok(())
    }

    /// Records a publication extending this chain. Explicitly reset after external edits.
    pub fn record(&mut self, applied: AppliedDelta, label: impl Into<String>) -> Result<()> {
        self.record_entry(applied, alloc::borrow::Cow::Owned(label.into()), None)
    }

    /// End a continuous edit even if the host reuses its key on the next event.
    pub fn break_coalescing(&mut self) {
        if let Some(last) = self.undo.back_mut() {
            last.coalesce = None;
        }
    }

    /// Combine only consecutive publications at the tip of the same undo branch.
    pub fn record_coalesced(
        &mut self,
        applied: AppliedDelta,
        label: &str,
        coalesce: Option<CoalesceKey>,
    ) -> Result<()> {
        self.record_entry(applied, alloc::borrow::Cow::Borrowed(label), coalesce)
    }

    fn record_entry(
        &mut self,
        applied: AppliedDelta,
        label: alloc::borrow::Cow<'_, str>,
        coalesce: Option<CoalesceKey>,
    ) -> Result<()> {
        let stamp = applied.delta.stamp;
        if let Some(head) = self.head {
            head.validate(stamp)?;
        }
        let published = DocumentStamp {
            history_head: HistoryHeadId(stamp.history_head.0 + 1),
            ..stamp
        };
        published.validate(applied.receipt.stamp)?;
        // Defer owning the label until we know whether we can reuse the old one.
        let (_, mut entry) = applied.into_undo_record(CommitKind::Edited, String::new());
        self.head = Some(published);
        if coalesce.is_some()
            && self.redo.is_empty()
            && let Some(last) = self.undo.back_mut()
            && last.coalesce == coalesce
            && last.can_coalesce_with(&entry)
        {
            self.undo_bytes -= last.estimated_bytes();
            if label != last.label {
                entry.label = label.into_owned();
            }
            last.merge(entry);
            self.undo_bytes += last.estimated_bytes();
            self.evict(false);
            return Ok(());
        }
        if !self.redo.is_empty() {
            self.epoch = self.epoch.saturating_add(1);
        }
        self.redo.clear();
        self.redo_bytes = 0;
        if self.limits.max_entries != 0 {
            entry.coalesce = coalesce;
            entry.label = label.into_owned();
            self.undo_bytes += entry.estimated_bytes();
            self.undo.push_back(entry);
            self.evict(false);
        }
        Ok(())
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().map(|entry| entry.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.back().map(|entry| entry.label.as_str())
    }

    /// Returns the document and publication stamp of the history chain, if bound.
    pub const fn current_head(&self) -> Option<DocumentStamp> {
        self.head
    }

    pub fn current_position(&self) -> usize {
        self.undo_len()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Borrows the entry at a one-based chronological position. Zero denotes the initial state.
    pub fn entry_at(&self, position: usize) -> Option<HistoryEntrySummary<'_>> {
        let index = position.checked_sub(1)?;
        let applied = index < self.undo.len();
        let entry = if applied {
            self.undo.get(index)?
        } else {
            self.redo
                .get(self.redo.len().checked_sub(position - self.undo.len())?)?
        };
        Some(HistoryEntrySummary {
            position,
            label: &entry.label,
            applied,
        })
    }

    /// Borrows edits oldest first, followed by redo entries in replay order, without allocating.
    pub fn entries_iter(
        &self,
    ) -> impl ExactSizeIterator<Item = HistoryEntrySummary<'_>> + DoubleEndedIterator + '_ {
        (0..self.undo.len() + self.redo.len()).map(|index| {
            self.entry_at(index + 1)
                .expect("position within retained history")
        })
    }

    /// Lists the retained edits oldest first, followed by the redo entries in replay order.
    pub fn entries(&self) -> Vec<HistoryEntrySummary<'_>> {
        self.entries_iter().collect()
    }

    /// Capture alongside entries when a position will be used later.
    pub fn jump_stamp(&self) -> Option<HistoryJumpStamp> {
        self.head.map(|doc| HistoryJumpStamp {
            doc,
            epoch: self.epoch,
        })
    }

    /// Reject a delayed jump if the document or the retained positions changed.
    pub fn jump_to_stamped(
        &mut self,
        doc: &mut TimelineDoc,
        stamp: HistoryJumpStamp,
        target_position: usize,
    ) -> Result<Vec<ApplyReceipt>> {
        let mut out = Vec::new();
        self.jump_to_stamped_into(doc, stamp, target_position, &mut out)?;
        Ok(out)
    }

    /// Clear the buffer before checking the retained positions and replaying the jump.
    pub fn jump_to_stamped_into(
        &mut self,
        doc: &mut TimelineDoc,
        stamp: HistoryJumpStamp,
        target_position: usize,
        out: &mut Vec<ApplyReceipt>,
    ) -> Result<()> {
        out.clear();
        if stamp.epoch != self.epoch || self.epoch == u64::MAX {
            return Err(CoreError::EditRejected("stale history positions"));
        }
        self.jump_to_into(doc, stamp.doc, target_position, out)
    }

    /// Replays the steps to a retained position and returns receipts in publication order.
    /// The caller must supply the full document stamp observed when choosing the position.
    /// Use [`Self::jump_to_stamped`] if limits can change between selection and replay.
    pub fn jump_to(
        &mut self,
        doc: &mut TimelineDoc,
        expected_stamp: DocumentStamp,
        target_position: usize,
    ) -> Result<Vec<ApplyReceipt>> {
        let mut out = Vec::new();
        self.jump_to_into(doc, expected_stamp, target_position, &mut out)?;
        Ok(out)
    }

    /// Replace the buffer with receipts in publication order. Clears it even on rejection.
    pub fn jump_to_into(
        &mut self,
        doc: &mut TimelineDoc,
        expected_stamp: DocumentStamp,
        target_position: usize,
        out: &mut Vec<ApplyReceipt>,
    ) -> Result<()> {
        out.clear();
        doc.validate_stamp(expected_stamp)?;
        self.validate(doc)?;
        if target_position > self.undo_len() + self.redo_len() {
            return Err(CoreError::EditRejected("history position out of bounds"));
        }
        let current = self.current_position();
        let steps = current.abs_diff(target_position);
        let increments = u64::try_from(steps).map_err(|_| CoreError::ArithmeticOverflow)?;
        // Every replay publishes a head and invalidates the preview. Check the full jump first.
        if [
            expected_stamp.history_head.0,
            doc.publish_rev(),
            doc.preview_seq(),
        ]
        .into_iter()
        .any(|counter| counter.checked_add(increments).is_none())
        {
            return Err(CoreError::ArithmeticOverflow);
        }
        let undo = target_position < current;
        out.reserve(steps);
        for _ in 0..steps {
            out.push(self.step(doc, undo)?.expect("validated history position"));
        }
        self.evict(undo);
        Ok(())
    }

    pub fn undo(&mut self, doc: &mut TimelineDoc) -> Result<Option<ApplyReceipt>> {
        self.validate(doc)?;
        let result = self.step(doc, true)?;
        self.evict(true);
        Ok(result)
    }

    pub fn redo(&mut self, doc: &mut TimelineDoc) -> Result<Option<ApplyReceipt>> {
        self.validate(doc)?;
        let result = self.step(doc, false)?;
        self.evict(false);
        Ok(result)
    }

    fn step(&mut self, doc: &mut TimelineDoc, undo: bool) -> Result<Option<ApplyReceipt>> {
        let (source, source_bytes, dest, dest_bytes) = if undo {
            (
                &mut self.undo,
                &mut self.undo_bytes,
                &mut self.redo,
                &mut self.redo_bytes,
            )
        } else {
            (
                &mut self.redo,
                &mut self.redo_bytes,
                &mut self.undo,
                &mut self.undo_bytes,
            )
        };
        let Some(entry) = source.back() else {
            return Ok(None);
        };
        entry.restore.check(doc)?;
        let entry = source.pop_back().expect("checked history entry");
        *source_bytes -= entry.estimated_bytes();
        let (receipt, entry) = entry.replay_checked(doc);
        self.head = Some(doc.stamp());
        *dest_bytes += entry.estimated_bytes();
        dest.push_back(entry);
        Ok(Some(receipt))
    }
}
