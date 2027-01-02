//! Latched discrete keys with stable handles and strictly increasing times.

use alloc::vec::Vec;

use crate::error::Result;
use crate::id::{KeyId, PayloadId};
use crate::time::Tick;

use super::{arena::KeyIndex, insertion_index, update_index};

#[derive(Clone, Debug, Default)]
pub struct DiscreteTrack {
    pub(super) times: Vec<Tick>,
    pub(super) payloads: Vec<PayloadId>,
    pub(super) keys: KeyIndex,
}

impl DiscreteTrack {
    pub fn times(&self) -> &[Tick] {
        &self.times
    }

    pub fn payloads(&self) -> &[PayloadId] {
        &self.payloads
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
        Ok((self.times.remove(index), self.payloads.remove(index)))
    }
}
