//! Co-keyed quaternion rotations with stable key handles.

use alloc::vec::Vec;

use crate::curve::{QuatInterp, normalize_quat};
use crate::error::{CoreError, Result};
use crate::id::KeyId;
use crate::time::Tick;

use super::{
    KeyframeType, arena::KeyIndex, insertion_index, read_key_type, update_index, write_key_type,
};

/// A quaternion track, with segment interpolation owned by the left key.
#[derive(Clone, Debug, Default)]
pub struct QuatTrack {
    pub(super) times: Vec<Tick>,
    pub(super) quats: Vec<[f64; 4]>,
    pub(super) interps: Vec<QuatInterp>,
    pub(super) in_tangents: Vec<[f64; 4]>,
    pub(super) out_tangents: Vec<[f64; 4]>,
    pub(super) keys: KeyIndex,
    pub(super) key_types: Vec<(KeyId, KeyframeType)>,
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

    /// Per-tick incoming derivatives, including mixed-interpolation endpoints.
    pub fn in_tangents(&self) -> &[[f64; 4]] {
        &self.in_tangents
    }

    /// Per-tick outgoing derivatives, including mixed-interpolation endpoints.
    pub fn out_tangents(&self) -> &[[f64; 4]] {
        &self.out_tangents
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

    pub fn insert_key(&mut self, tick: Tick, quat: [f64; 4], interp: QuatInterp) -> Result<KeyId> {
        let index = insertion_index(&self.times, tick)?;
        let quat = normalize(quat)?;
        let key = self.keys.insert(index)?;
        if interp == QuatInterp::CubicHermite {
            self.materialize_tangents();
        }
        if !self.in_tangents.is_empty() || interp == QuatInterp::CubicHermite {
            self.in_tangents.insert(index, [0.0; 4]);
            self.out_tangents.insert(index, [0.0; 4]);
        }
        self.times.insert(index, tick);
        self.quats.insert(index, quat);
        self.interps.insert(index, interp);
        Ok(key)
    }

    pub fn insert_hermite_key(
        &mut self,
        tick: Tick,
        quat: [f64; 4],
        in_tangent: [f64; 4],
        out_tangent: [f64; 4],
    ) -> Result<KeyId> {
        validate_tangents(in_tangent, out_tangent)?;
        let key = self.insert_key(tick, quat, QuatInterp::CubicHermite)?;
        let index = self.keys.require(key)?;
        self.in_tangents[index] = in_tangent;
        self.out_tangents[index] = out_tangent;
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
        let quat = self.normalized_update(from, quat)?;
        let old_interp = self.interps[from];
        if interp == QuatInterp::CubicHermite {
            self.materialize_tangents();
        }
        if from == to {
            self.times[to] = tick;
            self.quats[to] = quat;
            self.interps[to] = interp;
        } else {
            if !self.in_tangents.is_empty() {
                let incoming = self.in_tangents.remove(from);
                let outgoing = self.out_tangents.remove(from);
                self.in_tangents.insert(to, incoming);
                self.out_tangents.insert(to, outgoing);
            }
            self.times.remove(from);
            self.quats.remove(from);
            self.interps.remove(from);
            self.times.insert(to, tick);
            self.quats.insert(to, quat);
            self.interps.insert(to, interp);
            self.keys.move_key(key, from, to);
        }
        if old_interp == QuatInterp::CubicHermite && interp != old_interp {
            self.release_unused_tangents();
        }
        Ok(())
    }

    pub fn update_hermite_key(
        &mut self,
        key: KeyId,
        tick: Tick,
        quat: [f64; 4],
        in_tangent: [f64; 4],
        out_tangent: [f64; 4],
    ) -> Result<()> {
        validate_tangents(in_tangent, out_tangent)?;
        self.update_key(key, tick, quat, QuatInterp::CubicHermite)?;
        let index = self.keys.require(key)?;
        self.in_tangents[index] = in_tangent;
        self.out_tangents[index] = out_tangent;
        Ok(())
    }

    pub fn remove_key(&mut self, key: KeyId) -> Result<(Tick, [f64; 4], QuatInterp)> {
        let index = self.keys.require(key)?;
        self.keys.remove(key, index);
        write_key_type(&mut self.key_types, key, KeyframeType::Keyframe);
        let had_derivatives = if self.in_tangents.is_empty() {
            false
        } else {
            let incoming = self.in_tangents.remove(index);
            let outgoing = self.out_tangents.remove(index);
            incoming.iter().chain(&outgoing).any(|v| v.to_bits() != 0)
        };
        let removed = (
            self.times.remove(index),
            self.quats.remove(index),
            self.interps.remove(index),
        );
        if had_derivatives || removed.2 == QuatInterp::CubicHermite {
            self.release_unused_tangents();
        }
        Ok(removed)
    }

    /// Write both derivatives even when the outgoing span uses a different interpolation.
    #[cfg(feature = "edit")]
    pub(crate) fn write_authored_key(
        &mut self,
        id: Option<KeyId>,
        tick: Tick,
        quat: [f64; 4],
        interp: QuatInterp,
        incoming: [f64; 4],
        outgoing: [f64; 4],
    ) -> Result<KeyId> {
        validate_tangents(incoming, outgoing)?;
        let derivatives = interp == QuatInterp::CubicHermite
            || incoming.iter().chain(&outgoing).any(|v| v.to_bits() != 0);
        // Keep the tangent arrays alive during permutations, including temporary parking moves.
        let storage = if derivatives || !self.in_tangents.is_empty() {
            QuatInterp::CubicHermite
        } else {
            interp
        };
        let id = if let Some(id) = id {
            self.update_key(id, tick, quat, storage)?;
            id
        } else {
            self.insert_key(tick, quat, storage)?
        };
        let index = self.keys.require(id)?;
        self.interps[index] = interp;
        if !self.in_tangents.is_empty() {
            self.in_tangents[index] = incoming;
            self.out_tangents[index] = outgoing;
        }
        Ok(id)
    }

    pub(crate) fn normalized_update(&self, index: usize, quat: [f64; 4]) -> Result<[f64; 4]> {
        if self.quats[index].map(f64::to_bits) == quat.map(f64::to_bits) {
            Ok(quat)
        } else {
            normalize(quat)
        }
    }

    fn materialize_tangents(&mut self) {
        if self.in_tangents.is_empty() {
            self.in_tangents.resize(self.times.len(), [0.0; 4]);
            self.out_tangents.resize(self.times.len(), [0.0; 4]);
        }
    }

    fn release_unused_tangents(&mut self) {
        if !self.interps.contains(&QuatInterp::CubicHermite)
            && self
                .in_tangents
                .iter()
                .chain(&self.out_tangents)
                .flatten()
                .all(|v| v.to_bits() == 0)
        {
            self.in_tangents = Vec::new();
            self.out_tangents = Vec::new();
        }
    }
}

fn validate_tangents(in_tangent: [f64; 4], out_tangent: [f64; 4]) -> Result<()> {
    if in_tangent
        .into_iter()
        .chain(out_tangent)
        .all(f64::is_finite)
    {
        Ok(())
    } else {
        Err(CoreError::NonFiniteOrOutOfDomain(
            "quaternion Hermite derivative",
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
