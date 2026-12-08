//! Co-keyed quaternion rotations with stable key handles.

use alloc::vec::Vec;

use crate::curve::{QuatInterp, normalize_quat};
use crate::error::Result;
use crate::id::KeyId;
use crate::time::Tick;

use super::{arena::KeyIndex, insertion_index, update_index};

/// A quaternion track, with segment interpolation owned by the left key.
#[derive(Clone, Debug, Default)]
pub struct QuatTrack {
    pub(super) times: Vec<Tick>,
    pub(super) quats: Vec<[f64; 4]>,
    pub(super) interps: Vec<QuatInterp>,
    pub(super) keys: KeyIndex,
}

impl QuatTrack {
    pub fn times(&self) -> &[Tick] {
        &self.times
    }

    pub fn quats(&self) -> &[[f64; 4]] {
        &self.quats
    }

    pub fn interps(&self) -> &[QuatInterp] {
        &self.interps
    }

    pub fn dense_to_key(&self) -> &[KeyId] {
        &self.keys.dense_to_key
    }

    pub fn dense_index(&self, id: KeyId) -> Option<usize> {
        self.keys.dense_index(id)
    }

    pub fn insert_key(&mut self, tick: Tick, quat: [f64; 4], interp: QuatInterp) -> Result<KeyId> {
        let index = insertion_index(&self.times, tick)?;
        let quat = normalize(quat)?;
        let key = self.keys.insert(index)?;
        self.times.insert(index, tick);
        self.quats.insert(index, quat);
        self.interps.insert(index, interp);
        Ok(key)
    }

    pub fn update_key(
        &mut self,
        key: KeyId,
        tick: Tick,
        quat: [f64; 4],
        interp: QuatInterp,
    ) -> Result<()> {
        let from = self.keys.require(key)?;
        let to = update_index(&self.times, from, tick)?;
        let quat = normalize(quat)?;
        if from == to {
            self.times[to] = tick;
            self.quats[to] = quat;
            self.interps[to] = interp;
        } else {
            self.times.remove(from);
            self.quats.remove(from);
            self.interps.remove(from);
            self.times.insert(to, tick);
            self.quats.insert(to, quat);
            self.interps.insert(to, interp);
            self.keys.move_key(key, from, to);
        }
        Ok(())
    }

    pub fn remove_key(&mut self, key: KeyId) -> Result<(Tick, [f64; 4], QuatInterp)> {
        let index = self.keys.require(key)?;
        self.keys.remove(key, index);
        Ok((
            self.times.remove(index),
            self.quats.remove(index),
            self.interps.remove(index),
        ))
    }
}

fn normalize(quat: [f64; 4]) -> Result<[f64; 4]> {
    // Rescale first so the norm can be computed for finite nonzero inputs at any magnitude.
    let max = quat
        .iter()
        .map(|component| component.abs())
        .fold(0.0, f64::max);
    if max == 0.0 {
        return normalize_quat(quat);
    }
    normalize_quat(quat.map(|component| component / max))
}
