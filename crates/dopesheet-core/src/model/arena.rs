use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::id::{KeyId, SlotArena, SlotKey};

/// Keep the generation and reuse order of vacant slots, which the arena's live iterator omits.
#[derive(Clone, Debug)]
pub(super) struct Vacancies<K>(pub(super) Vec<K>);

impl<K> Default for Vacancies<K> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: SlotKey> Vacancies<K> {
    #[allow(clippy::unused_self)]
    pub(super) fn next<T>(&self, arena: &SlotArena<K, T>) -> Result<K> {
        arena.peek_next_key().ok_or(CoreError::ArithmeticOverflow)
    }

    pub(super) fn insert<T>(&mut self, arena: &mut SlotArena<K, T>, value: T) -> K {
        self.0.pop();
        arena.insert(value)
    }

    pub(super) fn remove<T>(&mut self, arena: &mut SlotArena<K, T>, id: K) -> Option<T> {
        let value = arena.remove(id)?;
        self.0.push(id);
        Some(value)
    }
}

/// Shared stable key index for the three keyed `SoA` track kinds.
#[derive(Clone, Debug, Default)]
pub(super) struct KeyIndex {
    pub(super) dense_to_key: Vec<KeyId>,
    pub(super) key_slots: SlotArena<KeyId, usize>,
    pub(super) vacancies: Vacancies<KeyId>,
}

impl KeyIndex {
    #[cfg(feature = "edit")]
    pub(super) fn reserve_preview_collisions(&mut self) {
        self.key_slots.reserve_preview_removals();
        self.vacancies.0.reserve(self.dense_to_key.len());
    }

    #[cfg(feature = "edit")]
    pub(super) fn restore_preview_collisions(&mut self, replaced: &[(KeyId, KeyId)]) {
        for &(id, _) in replaced.iter().rev() {
            let removed = self.vacancies.0.pop();
            debug_assert_eq!(removed, Some(id));
            self.key_slots.restore_preview_key(id);
        }
    }

    #[cfg(feature = "edit")]
    pub(super) fn project_survivors(&mut self, replaced: &[(KeyId, KeyId)]) {
        for &(id, _) in replaced {
            self.vacancies.remove(&mut self.key_slots, id);
        }
        self.remap_from(0);
    }

    pub(super) fn dense_index(&self, id: KeyId) -> Option<usize> {
        self.key_slots.get(id).copied()
    }

    pub(super) fn require(&self, id: KeyId) -> Result<usize> {
        self.dense_index(id).ok_or(CoreError::InvalidHandle("key"))
    }

    pub(super) fn insert(&mut self, index: usize) -> Result<KeyId> {
        self.vacancies.next(&self.key_slots)?;
        let key = self.vacancies.insert(&mut self.key_slots, index);
        self.dense_to_key.insert(index, key);
        self.remap_from(index + 1);
        Ok(key)
    }

    pub(super) fn remove(&mut self, id: KeyId, index: usize) {
        self.vacancies.remove(&mut self.key_slots, id);
        self.dense_to_key.remove(index);
        self.remap_from(index);
    }

    pub(super) fn move_key(&mut self, id: KeyId, from: usize, to: usize) {
        if from != to {
            self.dense_to_key.remove(from);
            self.dense_to_key.insert(to, id);
            self.remap(from.min(to)..=from.max(to));
        }
    }

    pub(super) fn remap_from(&mut self, first: usize) {
        self.remap(first..self.dense_to_key.len());
    }

    fn remap(&mut self, indices: impl Iterator<Item = usize>) {
        for index in indices {
            let id = self.dense_to_key[index];
            *self.key_slots.get_mut(id).expect("live dense key") = index;
        }
    }
}
