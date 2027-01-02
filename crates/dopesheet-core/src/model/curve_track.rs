//! Scalar structure-of-arrays tracks and discontinuous knots.

use alloc::vec::Vec;

use crate::curve::{CurveModifier, CurveSmoothMode, Extrapolation, KeyTangent};
use crate::error::{CoreError, Result};
use crate::id::KeyId;
use crate::time::Tick;

#[cfg(feature = "edit")]
use super::envelope::CurveEnvelopeTree;
use super::{
    CurveSamples, KeyframeType, PreValues, arena::KeyIndex, insertion_index, read_key_type,
    update_index, write_key_type,
};

/// The authored data at one scalar key. The exact value is also its outgoing value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveKey {
    pub tick: Tick,
    pub value: f64,
    pub tangent: KeyTangent,
    pub pre_value: Option<f64>,
}

impl CurveKey {
    pub const fn new(tick: Tick, value: f64, tangent: KeyTangent) -> Self {
        Self {
            tick,
            value,
            tangent,
            pre_value: None,
        }
    }

    pub(super) fn validate(self) -> Result<()> {
        self.tangent.validate()?;
        let incoming = self.pre_value.unwrap_or(self.value);
        if !self.value.is_finite()
            || !incoming.is_finite()
            || !(self.value + self.tangent.out_dv).is_finite()
            || !(incoming + self.tangent.in_dv).is_finite()
        {
            return Err(CoreError::NonFiniteOrOutOfDomain(
                "curve key or handle value",
            ));
        }
        Ok(())
    }
}

/// Canonical scalar keys sorted by tick, with generational IDs independent of dense order.
#[derive(Clone, Debug, Default)]
pub struct CurveTrack {
    pub(super) times: Vec<Tick>,
    pub(super) values: Vec<f64>,
    pub(super) tangents: Vec<KeyTangent>,
    pub(super) keys: KeyIndex,
    pub(super) pre_values: Vec<(KeyId, f64)>,
    pub(super) key_types: Vec<(KeyId, KeyframeType)>,
    pub(super) default_value: f64,
    pub(super) modifiers: Vec<CurveModifier>,
    pub smooth_mode: CurveSmoothMode,
    pub cyclic_handles: bool,
    pub pre_extrapolation: Extrapolation,
    pub post_extrapolation: Extrapolation,
    #[cfg(feature = "edit")]
    pub(super) envelope: CurveEnvelopeTree,
}

impl CurveTrack {
    pub fn times(&self) -> &[Tick] {
        &self.times
    }

    pub fn values(&self) -> &[f64] {
        &self.values
    }

    pub fn tangents(&self) -> &[KeyTangent] {
        &self.tangents
    }

    pub fn dense_to_key(&self) -> &[KeyId] {
        &self.keys.dense_to_key
    }

    #[cfg(feature = "edit")]
    pub(crate) fn peek_next_key_at(&self, nth: usize) -> Option<KeyId> {
        self.keys.key_slots.peek_next_key_at(nth)
    }

    pub fn pre_values(&self) -> PreValues<'_> {
        PreValues::new(self.dense_to_key(), &self.pre_values)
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

    pub fn samples(&self) -> CurveSamples<'_> {
        CurveSamples::new(&self.times, &self.values, self.pre_values(), &self.tangents)
    }

    pub const fn default_value(&self) -> f64 {
        self.default_value
    }

    #[cfg(feature = "edit")]
    pub const fn envelope(&self) -> &CurveEnvelopeTree {
        &self.envelope
    }

    pub fn modifiers(&self) -> &[CurveModifier] {
        &self.modifiers
    }

    /// Appends a validated modifier and returns its stack index.
    pub fn add_modifier(&mut self, modifier: CurveModifier) -> Result<usize> {
        modifier.validate()?;
        let index = self.modifiers.len();
        self.modifiers.push(modifier);
        Ok(index)
    }

    pub fn update_modifier(&mut self, index: usize, modifier: CurveModifier) -> Result<()> {
        modifier.validate()?;
        *self
            .modifiers
            .get_mut(index)
            .ok_or(CoreError::InvalidHandle("modifier index"))? = modifier;
        Ok(())
    }

    pub fn remove_modifier(&mut self, index: usize) -> Result<CurveModifier> {
        if index >= self.modifiers.len() {
            return Err(CoreError::InvalidHandle("modifier index"));
        }
        let removed = self.modifiers.remove(index);
        Ok(removed)
    }

    /// Reorders the entire stack by a permutation of its current indices.
    pub fn reorder_modifiers(&mut self, order: &[usize]) -> Result<()> {
        if order.len() != self.modifiers.len() {
            return Err(CoreError::EditRejected(
                "modifier order must be a permutation",
            ));
        }
        let mut seen = alloc::vec![false; order.len()];
        let reordered = order
            .iter()
            .map(|&index| {
                let used = seen
                    .get_mut(index)
                    .ok_or(CoreError::InvalidHandle("modifier index"))?;
                if core::mem::replace(used, true) {
                    return Err(CoreError::EditRejected("duplicate modifier index"));
                }
                Ok(self.modifiers[index])
            })
            .collect::<Result<_>>()?;
        self.set_modifiers(reordered)
    }

    pub fn set_modifiers(&mut self, modifiers: Vec<CurveModifier>) -> Result<()> {
        for modifier in &modifiers {
            modifier.validate()?;
        }
        self.modifiers = modifiers;
        Ok(())
    }

    pub fn set_default_value(&mut self, value: f64) -> Result<()> {
        if !value.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve default value"));
        }
        self.default_value = value;
        Ok(())
    }

    pub fn dense_index(&self, key: KeyId) -> Option<usize> {
        self.keys.dense_index(key)
    }

    pub fn left_out_value(&self, dense_idx: usize) -> Option<f64> {
        self.samples().left_out_value(dense_idx)
    }

    pub fn right_in_value(&self, dense_idx: usize) -> Option<f64> {
        self.samples().right_in_value(dense_idx)
    }

    pub fn exact_value(&self, dense_idx: usize) -> Option<f64> {
        self.left_out_value(dense_idx)
    }

    pub fn pre_value_by_key(&self, key: KeyId) -> Option<f64> {
        self.pre_values().by_key(key)
    }

    pub fn key(&self, key: KeyId) -> Option<CurveKey> {
        let index = self.dense_index(key)?;
        Some(self.key_at(index))
    }

    pub(super) fn key_at(&self, index: usize) -> CurveKey {
        CurveKey {
            tick: self.times[index],
            value: self.values[index],
            tangent: self.tangents[index],
            pre_value: self.pre_value_by_key(self.keys.dense_to_key[index]),
        }
    }

    pub fn insert_key(&mut self, sample: CurveKey) -> Result<KeyId> {
        sample.validate()?;
        let index = insertion_index(&self.times, sample.tick)?;
        let key = self.keys.insert(index)?;
        self.times.insert(index, sample.tick);
        self.values.insert(index, sample.value);
        self.tangents.insert(index, sample.tangent);
        self.write_pre_value(key, sample.pre_value);
        #[cfg(feature = "edit")]
        self.envelope.invalidate_from(index.saturating_sub(1));
        Ok(key)
    }

    pub fn update_key(&mut self, key: KeyId, sample: CurveKey) -> Result<()> {
        sample.validate()?;
        let from = self.keys.require(key)?;
        let to = update_index(&self.times, from, sample.tick)?;
        if from == to {
            self.times[to] = sample.tick;
            self.values[to] = sample.value;
            self.tangents[to] = sample.tangent;
        } else {
            self.times.remove(from);
            self.values.remove(from);
            self.tangents.remove(from);
            self.times.insert(to, sample.tick);
            self.values.insert(to, sample.value);
            self.tangents.insert(to, sample.tangent);
            self.keys.move_key(key, from, to);
        }
        self.write_pre_value(key, sample.pre_value);
        #[cfg(feature = "edit")]
        self.envelope
            .invalidate_spans(from.min(to).saturating_sub(1), from.max(to));
        Ok(())
    }

    pub fn remove_key(&mut self, key: KeyId) -> Result<CurveKey> {
        let index = self.keys.require(key)?;
        let sample = self.key_at(index);
        self.keys.remove(key, index);
        self.times.remove(index);
        self.values.remove(index);
        self.tangents.remove(index);
        self.write_pre_value(key, None);
        write_key_type(&mut self.key_types, key, KeyframeType::Keyframe);
        #[cfg(feature = "edit")]
        self.envelope.invalidate_from(index.saturating_sub(1));
        Ok(sample)
    }

    /// Replaces all samples in ascending tick order, keeping the same set of key IDs.
    ///
    /// Batch retimes can reverse the order with one linear remap of the dense arrays and slots.
    pub fn replace_keys_in_order(&mut self, ordered: &[(KeyId, CurveKey)]) -> Result<()> {
        if ordered.len() != self.times.len()
            || ordered
                .windows(2)
                .any(|pair| pair[0].1.tick >= pair[1].1.tick)
        {
            return Err(CoreError::EditRejected(
                "batch keys must match length and be sorted",
            ));
        }
        let mut seen = alloc::vec![false; ordered.len()];
        for &(id, sample) in ordered {
            sample.validate()?;
            let index = self.keys.require(id)?;
            if core::mem::replace(&mut seen[index], true) {
                return Err(CoreError::EditRejected("duplicate key in batch"));
            }
        }
        self.pre_values.clear();
        for (index, &(id, sample)) in ordered.iter().enumerate() {
            self.keys.dense_to_key[index] = id;
            self.times[index] = sample.tick;
            self.values[index] = sample.value;
            self.tangents[index] = sample.tangent;
            if let Some(value) = sample.pre_value {
                self.pre_values.push((id, value));
            }
        }
        self.pre_values.sort_unstable_by_key(|&(key, _)| key);
        self.rebuild_key_slots();
        #[cfg(feature = "edit")]
        self.envelope.invalidate_from(0);
        Ok(())
    }

    /// Atomically replaces every key in the inclusive tick interval `[min_tick, max_tick]` with
    /// `replacement` (in strictly increasing tick order), preserving all keys outside
    /// `[min_tick, max_tick]` and preserving `KeyId`s for entries carrying `Some(id)` (which must
    /// currently reside inside `[min_tick, max_tick]` and appear at most once). Entries carrying
    /// `None` allocate fresh `KeyId`s.
    pub fn replace_range(
        &mut self,
        min_tick: Tick,
        max_tick: Tick,
        replacement: &[(Option<KeyId>, CurveKey)],
    ) -> Result<Vec<KeyId>> {
        if min_tick > max_tick {
            return Err(CoreError::EditRejected(
                "replace range min_tick must be <= max_tick",
            ));
        }
        for (i, &(_, sample)) in replacement.iter().enumerate() {
            sample.validate()?;
            if sample.tick < min_tick || sample.tick > max_tick {
                return Err(CoreError::EditRejected(
                    "replacement key lies outside [min_tick, max_tick]",
                ));
            }
            if i > 0 && replacement[i - 1].1.tick >= sample.tick {
                return Err(CoreError::EditRejected(
                    "replacement keys must be strictly sorted by tick",
                ));
            }
        }
        let lo = self.times.partition_point(|&t| t < min_tick);
        let hi = self.times.partition_point(|&t| t <= max_tick);
        let range_len = hi - lo;
        let mut preserved = alloc::vec![false; range_len];
        let mut new_count = 0_usize;
        for &(id_opt, _) in replacement {
            if let Some(id) = id_opt {
                let idx = self.keys.require(id)?;
                if idx < lo || idx >= hi {
                    return Err(CoreError::EditRejected(
                        "preserved key lies outside replaced range",
                    ));
                }
                if core::mem::replace(&mut preserved[idx - lo], true) {
                    return Err(CoreError::EditRejected(
                        "duplicate preserved key in replace_range",
                    ));
                }
            } else {
                new_count += 1;
            }
        }
        let removed_count = preserved
            .iter()
            .zip(&self.keys.dense_to_key[lo..hi])
            .filter(|&(&keep, &id)| !keep && self.keys.key_slots.can_reuse_slot(id))
            .count();
        let free_after_removals = self.keys.key_slots.free_count() + removed_count;
        if new_count > free_after_removals {
            let extra_needed = new_count - free_after_removals;
            let last_new_index = self
                .keys
                .key_slots
                .slot_count()
                .checked_add(extra_needed - 1)
                .ok_or(CoreError::ArithmeticOverflow)?;
            u32::try_from(last_new_index).map_err(|_| CoreError::ArithmeticOverflow)?;
        }

        // Remove unpreserved keys in ascending dense order so slot recycling is deterministic.
        let mut any_removed = false;
        for offset in 0..range_len {
            if !preserved[offset] {
                let id = self.keys.dense_to_key[lo + offset];
                self.keys.vacancies.remove(&mut self.keys.key_slots, id);
                self.write_pre_value(id, None);
                any_removed = true;
            }
        }
        if any_removed && !self.key_types.is_empty() {
            self.key_types
                .retain(|&(id, _)| self.keys.key_slots.get(id).is_some());
        }

        let mut new_ids = Vec::with_capacity(replacement.len());
        let mut new_times = Vec::with_capacity(replacement.len());
        let mut new_values = Vec::with_capacity(replacement.len());
        let mut new_tangents = Vec::with_capacity(replacement.len());
        for &(id_opt, sample) in replacement {
            let id = match id_opt {
                Some(id) => id,
                None => self.keys.vacancies.insert(&mut self.keys.key_slots, 0),
            };
            new_ids.push(id);
            new_times.push(sample.tick);
            new_values.push(sample.value);
            new_tangents.push(sample.tangent);
            self.write_pre_value(id, sample.pre_value);
        }

        self.keys
            .dense_to_key
            .splice(lo..hi, new_ids.iter().copied());
        self.times.splice(lo..hi, new_times);
        self.values.splice(lo..hi, new_values);
        self.tangents.splice(lo..hi, new_tangents);
        self.keys.remap_from(lo);
        #[cfg(feature = "edit")]
        self.envelope.invalidate_from(lo.saturating_sub(1));
        Ok(new_ids)
    }

    pub(super) fn rebuild_key_slots(&mut self) {
        self.keys.remap_from(0);
    }

    #[cfg(feature = "edit")]
    pub fn query_range_bounds_cached(
        &self,
        min: crate::time::TickReal,
        max: crate::time::TickReal,
    ) -> Option<crate::curve::SpanValueBounds> {
        let samples = self.samples();
        if self.modifiers.is_empty() {
            return self.envelope.query_range_bounds_cached(samples, min, max);
        }
        crate::curve::range_bounds_with_modifiers(
            samples,
            self.default_value,
            &self.modifiers,
            min,
            max,
            |lo, hi| {
                super::envelope::base_bounds_with_extrapolation(
                    samples,
                    self.default_value,
                    [self.pre_extrapolation, self.post_extrapolation],
                    lo,
                    hi,
                    |a, b| self.envelope.query_range_bounds_cached(samples, a, b),
                )
            },
        )
    }

    fn write_pre_value(&mut self, key: KeyId, value: Option<f64>) {
        match (
            self.pre_values.binary_search_by_key(&key, |&(id, _)| id),
            value,
        ) {
            (Ok(index), Some(value)) => self.pre_values[index].1 = value,
            (Ok(index), None) => {
                self.pre_values.remove(index);
            }
            (Err(index), Some(value)) => self.pre_values.insert(index, (key, value)),
            (Err(_), None) => {}
        }
    }
}
