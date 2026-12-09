//! Scalar structure-of-arrays tracks and discontinuous knots.

use alloc::vec::Vec;

use crate::curve::{CurveSmoothMode, Extrapolation, KeyTangent};
use crate::error::{CoreError, Result};
use crate::id::KeyId;
use crate::time::Tick;

#[cfg(feature = "edit")]
use super::envelope::CurveEnvelopeTree;
use super::{CurveSamples, PreValues, arena::KeyIndex, insertion_index, update_index};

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
    pub(super) default_value: f64,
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

    pub fn pre_values(&self) -> PreValues<'_> {
        PreValues::new(self.dense_to_key(), &self.pre_values)
    }

    pub fn samples(&self) -> CurveSamples<'_> {
        CurveSamples::new(&self.times, &self.values, self.pre_values(), &self.tangents)
    }

    pub const fn default_value(&self) -> f64 {
        self.default_value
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

    pub(super) fn rebuild_key_slots(&mut self) {
        self.keys.remap_from(0);
    }

    #[cfg(feature = "edit")]
    pub(crate) fn query_range_bounds_cached(
        &self,
        min: crate::time::TickReal,
        max: crate::time::TickReal,
    ) -> Option<crate::curve::SpanValueBounds> {
        self.envelope
            .query_range_bounds_cached(self.samples(), min, max)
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
