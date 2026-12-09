use alloc::{collections::VecDeque, string::String, vec::Vec};

use crate::error::Result;
use crate::id::{DocId, HistoryHeadId};
use crate::model::TimelineDoc;

use super::{AppliedDelta, ApplyReceipt, EditDelta, apply_delta, check_stamp};

#[derive(Debug)]
struct Entry {
    delta: EditDelta,
    label: String,
}

/// Bounded history for one document chain. Recording an edit after undo drops the redo branch.
#[derive(Debug)]
pub struct HistoryStack {
    max_depth: usize,
    head: Option<(DocId, HistoryHeadId)>,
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

    /// Records an already published edit. A discontinuity starts a new history chain.
    pub fn record(&mut self, applied: AppliedDelta, label: impl Into<String>) {
        let delta = applied.into_delta();
        if self.head != Some((delta.doc_id, delta.expected_head)) {
            self.undo.clear();
        }
        self.redo.clear();
        self.head = Some((delta.doc_id, HistoryHeadId(delta.expected_head.0 + 1)));
        if self.max_depth != 0 {
            if self.undo.len() == self.max_depth {
                self.undo.pop_front();
            }
            self.undo.push_back(Entry {
                delta,
                label: label.into(),
            });
        }
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().map(|entry| entry.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|entry| entry.label.as_str())
    }

    pub fn undo(&mut self, doc: &mut TimelineDoc) -> Result<Option<ApplyReceipt>> {
        let Some(entry) = self.undo.back() else {
            return Ok(None);
        };
        let applied = self.replay(doc, entry, true)?;
        self.head = Some((doc.doc_id(), applied.receipt.new_head));
        let mut entry = self.undo.pop_back().expect("replayed undo entry");
        let AppliedDelta { receipt, delta } = applied;
        entry.delta.forward_ops = delta.inverse_ops;
        self.redo.push(entry);
        Ok(Some(receipt))
    }

    pub fn redo(&mut self, doc: &mut TimelineDoc) -> Result<Option<ApplyReceipt>> {
        let Some(entry) = self.redo.last() else {
            return Ok(None);
        };
        let applied = self.replay(doc, entry, false)?;
        self.head = Some((doc.doc_id(), applied.receipt.new_head));
        let mut entry = self.redo.pop().expect("replayed redo entry");
        entry.delta = applied.delta;
        self.undo.push_back(entry);
        Ok(Some(applied.receipt))
    }

    fn replay(&self, doc: &mut TimelineDoc, entry: &Entry, undo: bool) -> Result<AppliedDelta> {
        let (id, head) = self.head.expect("recorded history chain");
        check_stamp(doc, id, head)?;
        let ops = if undo {
            &entry.delta.inverse_ops
        } else {
            &entry.delta.forward_ops
        };
        let mut delta = EditDelta::new(doc, ops.clone());
        delta.dirty_tracks.clone_from(&entry.delta.dirty_tracks);
        if !undo {
            delta.survivor_map.clone_from(&entry.delta.survivor_map);
            delta
                .track_survivor_map
                .clone_from(&entry.delta.track_survivor_map);
        }
        apply_delta(doc, &delta)
    }
}
