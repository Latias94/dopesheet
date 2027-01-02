//! Headless Undo/Redo history panel model shared by `egui`, `imgui`, and `web-playground`.

use alloc::{string::String, vec::Vec};

use crate::transaction::{HistoryJumpStamp, HistoryStack};

/// One display row in the Undo/Redo history list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntryView {
    /// Jump position (`0` = retained base state, `1..=N` = recorded edits).
    pub index: usize,
    pub label: String,
    pub is_current: bool,
    pub is_redo: bool,
}

/// Snapshot of a [`HistoryStack`] windowed to `max_entries` around the current position.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryPanelModel {
    pub entries: Vec<HistoryEntryView>,
    pub current_position: usize,
    pub total_entries: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub jump_stamp: Option<HistoryJumpStamp>,
}

impl HistoryPanelModel {
    /// Projects `history` into a bounded display list (`max_entries == 0` includes every row).
    /// Always keeps position `current_position` inside the returned slice when windowed.
    pub fn from_history(history: &HistoryStack, max_entries: usize) -> Self {
        let current = history.current_position();
        let mut all = Vec::with_capacity(1 + history.undo_len() + history.redo_len());
        all.push(HistoryEntryView {
            index: 0,
            label: String::from("Start of history"),
            is_current: current == 0,
            is_redo: false,
        });
        for item in history.entries_iter() {
            all.push(HistoryEntryView {
                index: item.position,
                label: String::from(item.label),
                is_current: item.position == current,
                is_redo: !item.applied,
            });
        }
        let total_entries = all.len();
        let entries = if max_entries == 0 || total_entries <= max_entries {
            all
        } else {
            let cur_idx = all.iter().position(|e| e.is_current).unwrap_or(0);
            let half = max_entries / 2;
            let max_start = total_entries - max_entries;
            let start = cur_idx.saturating_sub(half).min(max_start);
            all[start..start + max_entries].to_vec()
        };

        Self {
            entries,
            current_position: current,
            total_entries,
            can_undo: history.undo_len() > 0,
            can_redo: history.redo_len() > 0,
            undo_label: history.undo_label().map(String::from),
            redo_label: history.redo_label().map(String::from),
            jump_stamp: history.jump_stamp(),
        }
    }

    #[inline]
    pub const fn can_undo(&self) -> bool {
        self.can_undo
    }

    #[inline]
    pub const fn can_redo(&self) -> bool {
        self.can_redo
    }

    #[inline]
    pub fn undo_label(&self) -> Option<&str> {
        self.undo_label.as_deref()
    }

    #[inline]
    pub fn redo_label(&self) -> Option<&str> {
        self.redo_label.as_deref()
    }
}
