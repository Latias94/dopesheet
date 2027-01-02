//! Latched discrete keys with stable handles and strictly increasing times.

use alloc::vec::Vec;

use crate::error::Result;
use crate::id::{KeyId, PayloadId};
use crate::time::Tick;

use super::{
    DiscreteKind, KeyframeType, arena::KeyIndex, insertion_index, read_key_type, update_index,
    write_key_type,
};

#[derive(Clone, Debug, Default)]
pub struct DiscreteTrack {
    pub(super) times: Vec<Tick>,
    pub(super) payloads: Vec<PayloadId>,
    pub(super) keys: KeyIndex,
    pub(super) kind: DiscreteKind,
    pub(super) key_types: Vec<(KeyId, KeyframeType)>,
}

impl DiscreteTrack {
    pub fn times(&self) -> &[Tick] {
        &self.times
    }

    pub fn payloads(&self) -> &[PayloadId] {
        &self.payloads
    }

    pub const fn kind(&self) -> DiscreteKind {
        self.kind
    }

    pub fn set_kind(&mut self, kind: DiscreteKind) {
        self.kind = kind;
    }

    pub fn dense_to_key(&self) -> &[KeyId] {
        &self.keys.dense_to_key
    }

    #[cfg(feature = "edit")]
    pub(crate) fn peek_next_key_at(&self, nth: usize) -> Option<KeyId> {
        self.keys.key_slots.peek_next_key_at(nth)
    }

    pub fn dense_index(&self, id: KeyId) -> Option<usize> {
        self.keys.dense_index(id)
    }

    /// Sparse sorted table of non-default keyframe semantic types.
    pub fn key_types(&self) -> &[(KeyId, KeyframeType)] {
        &self.key_types
    }

    /// Returns the semantic [`KeyframeType`] of `key` (defaults to [`KeyframeType::Keyframe`]).
    pub fn key_type(&self, key: KeyId) -> KeyframeType {
        read_key_type(&self.key_types, key)
    }

    /// Sets the semantic [`KeyframeType`] of an existing live key.
    pub fn set_key_type(&mut self, key: KeyId, kind: KeyframeType) -> Result<()> {
        self.keys.require(key)?;
        write_key_type(&mut self.key_types, key, kind);
        Ok(())
    }

    pub fn insert_key(&mut self, tick: Tick, payload: PayloadId) -> Result<KeyId> {
        let index = insertion_index(&self.times, tick)?;
        let key = self.keys.insert(index)?;
        self.times.insert(index, tick);
        self.payloads.insert(index, payload);
        Ok(key)
    }

    pub fn update_key(&mut self, key: KeyId, tick: Tick, payload: PayloadId) -> Result<()> {
        let from = self.keys.require(key)?;
        let to = update_index(&self.times, from, tick)?;
        if from == to {
            self.times[to] = tick;
            self.payloads[to] = payload;
        } else {
            self.times.remove(from);
            self.payloads.remove(from);
            self.times.insert(to, tick);
            self.payloads.insert(to, payload);
            self.keys.move_key(key, from, to);
        }
        Ok(())
    }

    pub fn remove_key(&mut self, key: KeyId) -> Result<(Tick, PayloadId)> {
        let index = self.keys.require(key)?;
        self.keys.remove(key, index);
        write_key_type(&mut self.key_types, key, KeyframeType::Keyframe);
        Ok((self.times.remove(index), self.payloads.remove(index)))
    }
}
