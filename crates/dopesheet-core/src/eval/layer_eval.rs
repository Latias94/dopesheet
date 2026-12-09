//! Reference scalar layer mixing with animated control weights.

use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::id::TrackId;
use crate::model::{TimelineDoc, TrackFlags, TrackKind};
use crate::time::TickReal;

pub use super::curve_eval::LayerCurveRequest;
use super::curve_eval::{BlendMode, evaluate_curve_at};

#[derive(Clone, Copy, Debug)]
struct LayerWeight {
    weight: f64,
    solo: bool,
}

/// Reusable scratch for the layer evaluator. Capacity grows with the request count.
#[derive(Clone, Debug, Default)]
pub struct LayerBatchPlan {
    weights: Vec<LayerWeight>,
}

impl LayerBatchPlan {
    pub const fn new() -> Self {
        Self {
            weights: Vec::new(),
        }
    }
}

/// Applies scalar layers in request order, starting from `base_values` on every call.
///
/// An unmuted, nonzero solo layer suppresses other requests across all output slots.
/// Muted layers and descendants of muted or locked groups are inactive. Control tracks
/// are sampled with modifiers independently of mixer flags and need no layer request.
pub fn evaluate_layers_batch(
    doc: &TimelineDoc,
    requests: &[LayerCurveRequest],
    time: TickReal,
    base_values: &[f64],
    out_values: &mut [f64],
) -> Result<()> {
    evaluate_layers_batch_with_plan(
        doc,
        requests,
        &mut LayerBatchPlan::new(),
        time,
        base_values,
        out_values,
    )
}

/// Evaluates layers using reusable scratch with zero allocations once warmed for the
/// request count. Requests and document properties can change between calls.
#[allow(clippy::float_cmp)] // A unit override copies the sample exactly, as in the scalar mixer.
pub fn evaluate_layers_batch_with_plan(
    doc: &TimelineDoc,
    requests: &[LayerCurveRequest],
    plan: &mut LayerBatchPlan,
    time: TickReal,
    base_values: &[f64],
    out_values: &mut [f64],
) -> Result<()> {
    if base_values.len() != out_values.len() {
        return Err(CoreError::InvariantViolation(
            "layer base and output lengths differ",
        ));
    }
    out_values.copy_from_slice(base_values);
    plan.weights.clear();
    plan.weights.reserve(requests.len());
    let mut solo = false;
    for request in requests {
        if request.slot >= out_values.len() {
            return Err(CoreError::InvalidHandle("curve output slot"));
        }
        if !request.weight.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve blend weight"));
        }
        let entry = doc
            .track(request.track)
            .ok_or(CoreError::InvalidHandle("track"))?;
        if !matches!(entry.kind(), TrackKind::Curve(_)) {
            return Err(CoreError::TrackKindMismatch {
                track: request.track,
            });
        }
        let mut weight = request.weight;
        if let Some(track) = request.weight_track {
            let control = evaluate_curve_at(doc, track, time, None)?;
            if !control.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("animated layer weight"));
            }
            weight *= control;
            if !weight.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("effective layer weight"));
            }
        }
        let flags = entry.properties().flags;
        if flags.contains(TrackFlags::MUTE) || layer_ancestor_blocked(doc, request.track) {
            weight = 0.0;
        }
        let layer_solo = doc.has_solo_track() && flags.contains(TrackFlags::SOLO);
        solo |= layer_solo && weight != 0.0;
        plan.weights.push(LayerWeight {
            weight,
            solo: layer_solo,
        });
    }
    for (request, &layer) in requests.iter().zip(&plan.weights) {
        if layer.weight == 0.0 || (solo && !layer.solo) {
            continue;
        }
        let value = evaluate_curve_at(doc, request.track, time, None)?;
        let current = &mut out_values[request.slot];
        match request.blend {
            BlendMode::Override if layer.weight == 1.0 => *current = value,
            BlendMode::Override => *current += (value - *current) * layer.weight,
            BlendMode::Additive => *current += value * layer.weight,
        }
    }
    Ok(())
}

fn layer_ancestor_blocked(doc: &TimelineDoc, track: TrackId) -> bool {
    doc.ancestors_of(track).any(|ancestor| {
        doc.track(ancestor).is_some_and(|entry| {
            let flags = entry.properties().flags;
            flags.contains(TrackFlags::MUTE) || flags.contains(TrackFlags::LOCKED)
        })
    })
}
