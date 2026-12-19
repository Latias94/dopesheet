use alloc::{collections::VecDeque, string::String, vec::Vec};

use crate::error::{CoreError, Result};
use crate::id::{DocumentStamp, HistoryHeadId};
use crate::model::TimelineDoc;

use super::{AppliedDelta, ApplyReceipt, EditDelta, apply_delta};

#[derive(Debug)]
struct Entry {
    delta: EditDelta,
    label: String,
}

/// A recorded edit in chronological order. Position zero is the state before the first entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryEntrySummary<'a> {
    pub position: usize,
    pub label: &'a str,
    pub applied: bool,
}

/// Bounded history for one document chain. Recording an edit after undo drops the redo branch.
#[derive(Debug)]
pub struct HistoryStack {
    max_depth: usize,
    head: Option<DocumentStamp>,
    undo: VecDeque<Entry>,
    redo: Vec<Entry>,
}

impl Default for HistoryStack {
    fn default() -> Self {
        Self::new(100)
    }
}

impl HistoryStack {
    pub const fn new(max_depth: usize) -> Self {
        Self {
            max_depth,
            head: None,
            undo: VecDeque::new(),
            redo: Vec::new(),
        }
    }

    /// Drop undo and redo entries and unbind this stack.
    pub fn clear(&mut self) {
        self.head = None;
        self.undo.clear();
        self.redo.clear();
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
        let AppliedDelta { receipt, delta } = applied;
        if let Some(head) = self.head {
            head.validate(delta.stamp)?;
        }
        let published = DocumentStamp {
            history_head: HistoryHeadId(delta.stamp.history_head.0 + 1),
            ..delta.stamp
        };
        published.validate(receipt.stamp)?;
        self.head = Some(published);
        self.redo.clear();
        if self.max_depth != 0 {
            if self.undo.len() == self.max_depth {
                self.undo.pop_front();
            }
            self.undo.push_back(Entry {
                delta,
                label: label.into(),
            });
        }
        Ok(())
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().map(|entry| entry.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|entry| entry.label.as_str())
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

    /// Lists the retained edits oldest first, followed by the redo entries in replay order.
    pub fn entries(&self) -> Vec<HistoryEntrySummary<'_>> {
        self.undo
            .iter()
            .chain(self.redo.iter().rev())
            .enumerate()
            .map(|(index, entry)| HistoryEntrySummary {
                position: index + 1,
                label: &entry.label,
                applied: index < self.undo_len(),
            })
            .collect()
    }

    /// Replays the steps to a retained position and returns receipts in publication order.
    /// The caller must supply the full document stamp observed when choosing the position.
    pub fn jump_to(
        &mut self,
        doc: &mut TimelineDoc,
        expected_stamp: DocumentStamp,
        target_position: usize,
    ) -> Result<Vec<ApplyReceipt>> {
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
        let step = if target_position < current {
            Self::undo
        } else {
            Self::redo
        };
        let mut receipts = Vec::with_capacity(steps);
        for _ in 0..steps {
            receipts.push(step(self, doc)?.expect("validated history position"));
        }
        Ok(receipts)
    }

    pub fn undo(&mut self, doc: &mut TimelineDoc) -> Result<Option<ApplyReceipt>> {
        self.validate(doc)?;
        let Some(entry) = self.undo.back() else {
            return Ok(None);
        };
        let applied = Self::replay(doc, entry, true)?;
        self.head = Some(doc.stamp());
        let mut entry = self.undo.pop_back().expect("replayed undo entry");
        let AppliedDelta { receipt, delta } = applied;
        entry.delta.forward_ops = delta.inverse_ops;
        self.redo.push(entry);
        Ok(Some(receipt))
    }

    pub fn redo(&mut self, doc: &mut TimelineDoc) -> Result<Option<ApplyReceipt>> {
        self.validate(doc)?;
        let Some(entry) = self.redo.last() else {
            return Ok(None);
        };
        let applied = Self::replay(doc, entry, false)?;
        self.head = Some(doc.stamp());
        let mut entry = self.redo.pop().expect("replayed redo entry");
        entry.delta = applied.delta;
        self.undo.push_back(entry);
        Ok(Some(applied.receipt))
    }

    fn replay(doc: &mut TimelineDoc, entry: &Entry, undo: bool) -> Result<AppliedDelta> {
        let ops = if undo {
            &entry.delta.inverse_ops
        } else {
            &entry.delta.forward_ops
        };
        let mut delta = EditDelta::new(doc, ops.clone());
        delta.dirty_tracks.clone_from(&entry.delta.dirty_tracks);
        if !undo {
            delta
                .selection
                .replaced_keys
                .clone_from(&entry.delta.selection.replaced_keys);
        }
        apply_delta(doc, &delta)?
            .into_inner()
            .ok_or(CoreError::InvariantViolation("empty history restore"))
    }
}
