//! v0.8 curve, tangent, sculpt, Euler filter, ghost restore, `TimeWarp`, and multi-type track planners.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use core::f64::consts::{PI, TAU};

use crate::curve::{
    AngleUnit, EulerOrder, Interpolation, KeyTangent, QuatInterp, TangentFlags, TangentMode,
    euler_to_quat, normalize_quat, quat_dot,
};
use crate::error::{CoreError, Result};
use crate::eval::evaluate_quat_at;
use crate::id::{ClipId, KeyId, PayloadId, ScalarCurveRef, TrackId};
use crate::model::doc::edit::same_modifiers;
use crate::model::preview::{TangentRecalc, validate_curve_key};
use crate::model::{
    Clip, ClipTimeWarp, CurveKey, CurveTrack, DiscreteKind, KeyframeType, PayloadMeta,
    PayloadMetaKey, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
};
use crate::time::{Tick, TickReal};
use crate::transaction::{EditDelta, EditOp, same_key};
use crate::view::GhostCurveSnapshot;

use super::super::input::{AutoKeyMode, CurveSculptMode, TimeExtend, TimeExtendSide};
pub use super::super::property::plan_set_compound_values_masked;
use super::super::property::stage_curve_value_at_tick;
use super::{
    KeyTrack, coincident, curve_key, curve_keys, finite, key_track, plan_insert_bezier_key_on_span,
};

/// Options controlling [`plan_euler_filter`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EulerFilterOptions {
    pub unit: AngleUnit,
    pub try_coupled_branch_flip: bool,
    pub rotation_order: Option<EulerOrder>,
}

impl Default for EulerFilterOptions {
    fn default() -> Self {
        Self {
            unit: AngleUnit::Degrees,
            try_coupled_branch_flip: false,
            rotation_order: None,
        }
    }
}

/// Precision contract for [`plan_enable_clip_time_warp_curve`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimeWarpConvertPolicy {
    /// Rejects conversion unless the `f64` warp curve reproduces the `Linear` `TickReal` source
    /// mapping losslessly across the clip and crossfade boundaries.
    ExactOnly,
    /// Permits `f64` rounding while still enforcing clip source-bounds and crossfade handle validity.
    #[default]
    Approximate,
}

// ============================================================================
// Pillar 1.1 — KeyframeType & Tangent Authoring Ops
// ============================================================================

/// Sets semantic [`KeyframeType`] metadata on selected keys across `Curve`, `Quat`, and `Discrete`
/// tracks in a single atomic transaction.
pub fn plan_set_key_types(
    doc: &TimelineDoc,
    keys: &[(TrackId, KeyId)],
    kind: KeyframeType,
) -> Result<EditDelta> {
    let mut grouped = BTreeMap::<TrackId, Vec<KeyId>>::new();
    for &(track, id) in keys {
        grouped.entry(track).or_default().push(id);
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    for (track, mut ids) in grouped {
        let view = key_track(doc, track)?;
        doc.ensure_track_editable(track)?;
        ids.sort_unstable();
        ids.dedup();
        let mut entries = Vec::new();
        for id in ids {
            if view.index(id).is_none() {
                return Err(CoreError::InvalidHandle("selected key"));
            }
            let current = match view {
                KeyTrack::Curve(c) => c.key_type(id),
                KeyTrack::Quat(q) => q.key_type(id),
                KeyTrack::Discrete(d) => d.key_type(id),
            };
            if current != kind {
                entries.push((id, kind));
            }
        }
        if !entries.is_empty() {
            delta
                .forward_ops
                .push(EditOp::SetKeyTypes { track, entries });
            delta.dirty_tracks.push(track);
        }
    }
    Ok(delta)
}

/// Switches selected scalar curve keys to [`TangentMode::Free`], preserving current handle vectors
/// and [`TangentFlags::WEIGHTED`] while clearing [`TangentFlags::MIRRORED_WEIGHT`].
pub fn plan_break_tangents(doc: &TimelineDoc, keys: &[(TrackId, KeyId)]) -> Result<EditDelta> {
    plan_selected_curve_key_edits(doc, keys, |_curve, _idx, key| {
        key.tangent.tangent_mode = TangentMode::Free;
        key.tangent.flags.set(TangentFlags::MIRRORED_WEIGHT, false);
        Ok(())
    })
}

/// Switches selected scalar curve keys to [`TangentMode::Aligned`] and aligns incoming/outgoing
/// slopes smoothly via the length-weighted average slope while preserving non-zero horizontal
/// handle lengths and [`TangentFlags::WEIGHTED`].
pub fn plan_unify_tangents(doc: &TimelineDoc, keys: &[(TrackId, KeyId)]) -> Result<EditDelta> {
    plan_selected_curve_key_edits(doc, keys, |_curve, _idx, key| {
        key.tangent.tangent_mode = TangentMode::Aligned;
        if !key.tangent.flags.contains(TangentFlags::WEIGHTED) {
            key.tangent.flags.set(TangentFlags::MIRRORED_WEIGHT, false);
        }
        let len_in = -key.tangent.in_dt;
        let len_out = key.tangent.out_dt;
        match (len_in > 0.0, len_out > 0.0) {
            (true, true) => {
                // Length-weighted average of incoming and outgoing slopes:
                // (len_in * (in_dv / in_dt) + len_out * (out_dv / out_dt)) / (len_in + len_out)
                // == (out_dv - in_dv) / (out_dt - in_dt)
                let denom = len_in + len_out;
                let numer = key.tangent.out_dv - key.tangent.in_dv;
                let slope = if numer.is_finite() && denom.is_finite() && denom > 0.0 {
                    numer / denom
                } else {
                    let s_in = key.tangent.in_dv / key.tangent.in_dt;
                    let s_out = key.tangent.out_dv / key.tangent.out_dt;
                    let w_in = len_in / denom;
                    let w_out = len_out / denom;
                    w_in * s_in + w_out * s_out
                };
                if !slope.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("unified tangent slope"));
                }
                let next_in_dv = key.tangent.in_dt * slope;
                let next_out_dv = key.tangent.out_dt * slope;
                if !next_in_dv.is_finite() || !next_out_dv.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("unified tangent handle"));
                }
                key.tangent.in_dv = next_in_dv;
                key.tangent.out_dv = next_out_dv;
            }
            (true, false) => {
                // Incoming handle has finite slope; clear any stray vertical outgoing component.
                key.tangent.out_dv = 0.0;
            }
            (false, true) => {
                // Outgoing handle has finite slope; clear any stray vertical incoming component.
                key.tangent.in_dv = 0.0;
            }
            (false, false) => {
                // Both horizontal lengths are zero; flatten vertical handles cleanly.
                key.tangent.in_dv = 0.0;
                key.tangent.out_dv = 0.0;
            }
        }
        Ok(())
    })
}

/// Flattens selected scalar curve keys (`in_dv = 0.0`, `out_dv = 0.0`), promoting
/// `Auto`/`AutoClamped`/`Vector` keys to [`TangentMode::Aligned`] while preserving `Free`/`Aligned`
/// and [`TangentFlags::WEIGHTED`].
pub fn plan_flatten_tangents(doc: &TimelineDoc, keys: &[(TrackId, KeyId)]) -> Result<EditDelta> {
    plan_selected_curve_key_edits(doc, keys, |_curve, _idx, key| {
        key.tangent.in_dv = 0.0;
        key.tangent.out_dv = 0.0;
        if matches!(
            key.tangent.tangent_mode,
            TangentMode::Auto | TangentMode::AutoClamped | TangentMode::Vector
        ) {
            key.tangent.tangent_mode = TangentMode::Aligned;
        }
        if !key.tangent.flags.contains(TangentFlags::WEIGHTED)
            || key.tangent.tangent_mode != TangentMode::Aligned
        {
            key.tangent.flags.set(TangentFlags::MIRRORED_WEIGHT, false);
        }
        Ok(())
    })
}

/// Configures [`TangentFlags::WEIGHTED`] and [`TangentFlags::MIRRORED_WEIGHT`] on selected scalar
/// curve keys. Clearing `WEIGHTED` re-normalizes `Aligned`/`Free` handles to `±span/3` while
/// preserving their slopes.
pub fn plan_set_tangent_weighted(
    doc: &TimelineDoc,
    keys: &[(TrackId, KeyId)],
    weighted: bool,
    mirrored: bool,
) -> Result<EditDelta> {
    plan_selected_curve_key_edits(doc, keys, |curve, idx, key| {
        key.tangent.flags.set(TangentFlags::WEIGHTED, weighted);
        let allow_mirror = weighted && mirrored && key.tangent.tangent_mode == TangentMode::Aligned;
        key.tangent
            .flags
            .set(TangentFlags::MIRRORED_WEIGHT, allow_mirror);
        if !weighted
            && matches!(
                key.tangent.tangent_mode,
                TangentMode::Aligned | TangentMode::Free
            )
        {
            let times = curve.times();
            if idx > 0 {
                let left_span = times[idx].diff_i128(times[idx - 1]) as f64;
                renorm_handle_preserving_slope(
                    &mut key.tangent.in_dt,
                    &mut key.tangent.in_dv,
                    left_span,
                    -1.0,
                )?;
            }
            if idx + 1 < times.len() {
                let right_span = times[idx + 1].diff_i128(times[idx]) as f64;
                renorm_handle_preserving_slope(
                    &mut key.tangent.out_dt,
                    &mut key.tangent.out_dv,
                    right_span,
                    1.0,
                )?;
            }
        }
        Ok(())
    })
}

fn renorm_handle_preserving_slope(
    dt: &mut f64,
    dv: &mut f64,
    span_ticks: f64,
    sign: f64,
) -> Result<()> {
    if span_ticks <= 0.0 || *dt == 0.0 {
        return Ok(());
    }
    let next_dt = sign * (span_ticks / 3.0);
    if !next_dt.is_finite() || next_dt.to_bits() == (*dt).to_bits() {
        return Ok(());
    }
    let next_dv = {
        let ratio = next_dt / *dt;
        if ratio.is_finite() && ratio != 0.0 {
            let candidate = *dv * ratio;
            if candidate.is_finite() {
                candidate
            } else {
                (*dv / *dt) * next_dt
            }
        } else {
            let slope = *dv / *dt;
            if slope.is_finite() {
                slope * next_dt
            } else {
                let scale = if dt.abs() < 1.0 { 1e154 } else { 1e-154 };
                ((*dv * scale) / (*dt * scale)) * next_dt
            }
        }
    };
    if !next_dv.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain(
            "re-normalized tangent handle",
        ));
    }
    *dt = next_dt;
    *dv = next_dv;
    Ok(())
}

fn plan_selected_curve_key_edits(
    doc: &TimelineDoc,
    keys: &[(TrackId, KeyId)],
    mut edit: impl FnMut(&CurveTrack, usize, &mut CurveKey) -> Result<()>,
) -> Result<EditDelta> {
    let mut grouped = BTreeMap::<TrackId, Vec<KeyId>>::new();
    for &(track, id) in keys {
        grouped.entry(track).or_default().push(id);
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    for (track, mut ids) in grouped {
        doc.ensure_track_editable(track)?;
        let curve = doc.curve_track(track)?;
        ids.sort_unstable();
        ids.dedup();
        let mut dense = Vec::with_capacity(ids.len());
        for id in ids {
            let idx = curve
                .dense_index(id)
                .ok_or(CoreError::InvalidHandle("selected key"))?;
            dense.push((idx, id));
        }
        dense.sort_unstable_by_key(|&(idx, _)| idx);
        let mut changes = Vec::new();
        for (idx, id) in dense {
            let old = curve_key(curve, idx);
            let mut updated = old;
            edit(curve, idx, &mut updated)?;
            validate_curve_key(updated)?;
            if !same_key(old, updated) {
                changes.push((id, updated));
            }
        }
        if !changes.is_empty() {
            delta
                .forward_ops
                .push(EditOp::UpdateCurveKeys { track, changes });
            delta.dirty_tracks.push(track);
        }
    }
    Ok(delta)
}

// ============================================================================
// Pillar 1.2 — Curve Sculpt Planner
// ============================================================================

#[inline]
fn safe_lerp(a: f64, b: f64, t: f64) -> Result<f64> {
    let diff = b - a;
    let out = if diff.is_finite() {
        a + diff * t
    } else {
        a * (1.0 - t) + b * t
    };
    if !out.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("curve sculpt value"));
    }
    Ok(out)
}

fn sculpt_run_into(
    track: &CurveTrack,
    run_start: usize,
    run_end: usize,
    mode: CurveSculptMode,
    factor: f64,
    out: &mut Vec<(KeyId, CurveKey)>,
) -> Result<()> {
    let times = track.times();
    let values = track.values();
    let ids = track.dense_to_key();
    let left_idx = run_start.checked_sub(1);
    let right_idx = (run_end + 1 < times.len()).then_some(run_end + 1);

    let (chord_l_tick, chord_l_val) = match left_idx {
        Some(i) => (times[i], values[i]),
        None => (times[run_start], values[run_start]),
    };
    let (chord_r_tick, chord_r_val) = match right_idx {
        Some(i) => (times[i], values[i]),
        None => (times[run_end], values[run_end]),
    };
    let chord_span = chord_r_tick.diff_i128(chord_l_tick) as f64;

    for (offset, &id) in ids[run_start..=run_end].iter().enumerate() {
        let idx = run_start + offset;
        let mut key = curve_key(track, idx);
        let new_val = match mode {
            CurveSculptMode::BreakdownSelection => match (left_idx, right_idx) {
                (Some(l), Some(r)) => safe_lerp(values[l], values[r], factor)?,
                _ => key.value,
            },
            CurveSculptMode::BlendToNeighbor => {
                if factor == 0.0 {
                    key.value
                } else if factor < 0.0 {
                    match left_idx {
                        Some(l) => safe_lerp(key.value, values[l], -factor)?,
                        None => key.value,
                    }
                } else {
                    match right_idx {
                        Some(r) => safe_lerp(key.value, values[r], factor)?,
                        None => key.value,
                    }
                }
            }
            CurveSculptMode::PushPull => {
                if factor.to_bits() == 1.0_f64.to_bits() || chord_span <= 0.0 {
                    key.value
                } else {
                    let u = key.tick.diff_i128(chord_l_tick) as f64 / chord_span;
                    let chord = safe_lerp(chord_l_val, chord_r_val, u)?;
                    let dev = key.value - chord;
                    let candidate = chord + dev * factor;
                    if !candidate.is_finite() {
                        return Err(CoreError::NonFiniteOrOutOfDomain("curve sculpt value"));
                    }
                    candidate
                }
            }
            CurveSculptMode::BlendToDefault => {
                if factor == 0.0 {
                    key.value
                } else {
                    safe_lerp(key.value, track.default_value(), factor)?
                }
            }
        };

        if new_val.to_bits() != key.value.to_bits() {
            let delta_v = new_val - key.value;
            if !delta_v.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("curve sculpt delta"));
            }
            key.value = new_val;
            if let Some(pre) = key.pre_value.as_mut() {
                let shifted = *pre + delta_v;
                if !shifted.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("curve sculpt pre_value"));
                }
                *pre = shifted;
            }
            validate_curve_key(key)?;
        }
        out.push((id, key));
    }
    Ok(())
}

/// Evaluates curve sculpting for `selected` keys on `track` into `out` (reusing its allocation).
///
/// When `selected` is already in strictly increasing dense-index order and `out` has sufficient
/// capacity, this function performs zero heap allocations so live preview leases remain `0 B`.
pub fn sculpt_curve_keys_into(
    track: &CurveTrack,
    selected: &[KeyId],
    mode: CurveSculptMode,
    factor: f64,
    out: &mut Vec<(KeyId, CurveKey)>,
) -> Result<()> {
    finite(factor, "curve sculpt factor")?;
    out.clear();
    if selected.is_empty() {
        return Ok(());
    }

    // Fast path: check if `selected` is already strictly sorted by dense index (0 B temp alloc).
    let mut strictly_sorted = true;
    let mut prev_idx: Option<usize> = None;
    for &id in selected {
        let idx = track
            .dense_index(id)
            .ok_or(CoreError::InvalidHandle("selected key"))?;
        if let Some(prev) = prev_idx
            && idx <= prev
        {
            strictly_sorted = false;
        }
        prev_idx = Some(idx);
    }

    if strictly_sorted {
        let mut run_start = track
            .dense_index(selected[0])
            .ok_or(CoreError::InvalidHandle("selected key"))?;
        let mut run_end = run_start;
        for &id in &selected[1..] {
            let idx = track
                .dense_index(id)
                .ok_or(CoreError::InvalidHandle("selected key"))?;
            if idx == run_end + 1 {
                run_end = idx;
            } else {
                sculpt_run_into(track, run_start, run_end, mode, factor, out)?;
                run_start = idx;
                run_end = idx;
            }
        }
        sculpt_run_into(track, run_start, run_end, mode, factor, out)?;
        return Ok(());
    }

    // Unsorted or duplicate selection: normalize dense indices once.
    let mut dense = Vec::with_capacity(selected.len());
    for &id in selected {
        let idx = track
            .dense_index(id)
            .ok_or(CoreError::InvalidHandle("selected key"))?;
        dense.push(idx);
    }
    dense.sort_unstable();
    dense.dedup();

    let mut run_start = dense[0];
    let mut run_end = dense[0];
    for &idx in &dense[1..] {
        if idx == run_end + 1 {
            run_end = idx;
        } else {
            sculpt_run_into(track, run_start, run_end, mode, factor, out)?;
            run_start = idx;
            run_end = idx;
        }
    }
    sculpt_run_into(track, run_start, run_end, mode, factor, out)?;
    Ok(())
}

/// Plans atomic curve sculpting across selected scalar keys, recalculating affected automatic
/// tangents and respecting track locks.
pub fn plan_curve_sculpt(
    doc: &TimelineDoc,
    keys: &[(TrackId, KeyId)],
    mode: CurveSculptMode,
    factor: f64,
) -> Result<EditDelta> {
    finite(factor, "curve sculpt factor")?;
    let mut grouped = BTreeMap::<TrackId, Vec<KeyId>>::new();
    for &(track, id) in keys {
        grouped.entry(track).or_default().push(id);
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    let mut scratch = TangentRecalc::default();
    let mut sculpted = Vec::new();
    for (track, track_keys) in grouped {
        doc.ensure_track_editable(track)?;
        let curve = doc.curve_track(track)?;
        sculpt_curve_keys_into(curve, &track_keys, mode, factor, &mut sculpted)?;
        let mut touched_indices = Vec::new();
        for &(id, new_key) in &sculpted {
            let idx = curve
                .dense_index(id)
                .ok_or(CoreError::InvalidHandle("selected key"))?;
            if !same_key(curve_key(curve, idx), new_key) {
                touched_indices.push(idx);
            }
        }
        if touched_indices.is_empty() {
            continue;
        }
        let mut all_keys = curve_keys(curve);
        for &(id, new_key) in &sculpted {
            let idx = curve.dense_index(id).expect("validated key");
            all_keys[idx] = new_key;
        }
        scratch.run(
            &mut all_keys,
            touched_indices,
            curve.smooth_mode,
            curve.cyclic_handles,
        )?;
        let ids = curve.dense_to_key();
        let mut changes = Vec::new();
        for (idx, &updated) in all_keys.iter().enumerate() {
            if !same_key(curve_key(curve, idx), updated) {
                validate_curve_key(updated)?;
                changes.push((ids[idx], updated));
            }
        }
        if !changes.is_empty() {
            delta
                .forward_ops
                .push(EditOp::UpdateCurveKeys { track, changes });
            delta.dirty_tracks.push(track);
        }
    }
    Ok(delta)
}

// ============================================================================
// Pillar 1.3 — Mathematically Exact Euler Discontinuity Filter
// ============================================================================

#[inline]
fn unwrap_angle_near(raw: f64, target: f64, turn: f64) -> f64 {
    let diff = raw - target;
    if !diff.is_finite() || diff.abs() <= 0.5 * turn {
        return raw;
    }
    let mut k = libm::trunc(diff / turn);
    let rem = diff - k * turn;
    if rem.abs() > 0.5 * turn {
        k += rem.signum();
    }
    let shifted = raw - k * turn;
    if shifted.is_finite() { shifted } else { raw }
}

fn unwrap_axis_keys(keys: &mut [CurveKey], turn: f64) {
    if keys.is_empty() {
        return;
    }
    let mut prev = keys[0].value;
    for key in &mut keys[1..] {
        if let Some(pre) = key.pre_value.as_mut() {
            *pre = unwrap_angle_near(*pre, prev, turn);
            key.value = unwrap_angle_near(key.value, *pre, turn);
        } else {
            key.value = unwrap_angle_near(key.value, prev, turn);
        }
        prev = key.value;
    }
}

#[inline]
fn euler_order_axes(order: EulerOrder) -> [usize; 3] {
    match order {
        EulerOrder::Xyz => [0, 1, 2],
        EulerOrder::Xzy => [0, 2, 1],
        EulerOrder::Yxz => [1, 0, 2],
        EulerOrder::Yzx => [1, 2, 0],
        EulerOrder::Zxy => [2, 0, 1],
        EulerOrder::Zyx => [2, 1, 0],
    }
}

#[inline]
fn sq_dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Removes Euler wrap discontinuities across an `[X, Y, Z]` curve triple.
///
/// Always performs lossless per-axis `±360°` / `±2π` unwrapping (including staggered keys and
/// dual-valued `pre_value` knots). When `options.try_coupled_branch_flip` is enabled with an
/// explicit `rotation_order`, additionally evaluates the exact Tait-Bryan alternate branch at
/// aligned timestamps without `pre_value` discontinuities and accepts it only when quaternion
/// equivalence (`|dot(q_orig, q_alt)| >= 1 - 1e-6`) holds and squared angular jump strictly drops.
pub fn plan_euler_filter(
    doc: &TimelineDoc,
    tracks: [TrackId; 3],
    options: EulerFilterOptions,
) -> Result<EditDelta> {
    if tracks[0] == tracks[1] || tracks[0] == tracks[2] || tracks[1] == tracks[2] {
        return Err(CoreError::EditRejected(
            "euler filter requires three distinct curve tracks",
        ));
    }
    let mut curves = [None, None, None];
    for (slot, &track) in curves.iter_mut().zip(tracks.iter()) {
        doc.ensure_track_editable(track)?;
        *slot = Some(doc.curve_track(track)?);
    }
    let curves = [
        curves[0].expect("validated track 0"),
        curves[1].expect("validated track 1"),
        curves[2].expect("validated track 2"),
    ];
    let turn = match options.unit {
        AngleUnit::Degrees => 360.0,
        AngleUnit::Radians => TAU,
    };
    let half_turn = 0.5 * turn;
    let to_rad = match options.unit {
        AngleUnit::Degrees => PI / 180.0,
        AngleUnit::Radians => 1.0,
    };

    let mut staged = [
        curve_keys(curves[0]),
        curve_keys(curves[1]),
        curve_keys(curves[2]),
    ];

    // Pass 1: lossless per-axis ±turn unwrapping (handles staggered & dual-valued keys).
    for axis in &mut staged {
        unwrap_axis_keys(axis, turn);
    }

    // Pass 2: optional coupled Tait-Bryan alternate branch flip on aligned timestamps.
    if options.try_coupled_branch_flip
        && let Some(order) = options.rotation_order
    {
        let [first, middle, last] = euler_order_axes(order);
        let t0 = curves[0].times();
        let t1 = curves[1].times();
        let t2 = curves[2].times();

        let mut i0 = 0usize;
        let mut i1 = 0usize;
        let mut i2 = 0usize;
        let mut prev_aligned: Option<[f64; 3]> = None;
        let mut flipped_any = false;

        while i0 < t0.len() && i1 < t1.len() && i2 < t2.len() {
            let max_t = t0[i0].max(t1[i1]).max(t2[i2]);
            while i0 < t0.len() && t0[i0] < max_t {
                i0 += 1;
            }
            while i1 < t1.len() && t1[i1] < max_t {
                i1 += 1;
            }
            while i2 < t2.len() && t2[i2] < max_t {
                i2 += 1;
            }
            if !(i0 < t0.len() && i1 < t1.len() && i2 < t2.len()) {
                break;
            }
            if t0[i0] != max_t || t1[i1] != max_t || t2[i2] != max_t {
                continue;
            }

            let idxs = [i0, i1, i2];
            let has_jump = (0..3).any(|a| {
                let k = staged[a][idxs[a]];
                k.pre_value
                    .is_some_and(|pv| pv.to_bits() != k.value.to_bits())
            });
            let cur = [
                staged[0][i0].value,
                staged[1][i1].value,
                staged[2][i2].value,
            ];

            if has_jump {
                prev_aligned = Some(cur);
                i0 += 1;
                i1 += 1;
                i2 += 1;
                continue;
            }

            let Some(prev_al) = prev_aligned else {
                prev_aligned = Some(cur);
                i0 += 1;
                i1 += 1;
                i2 += 1;
                continue;
            };
            // Reference each axis's actual predecessor so staggered intermediate keys
            // (e.g. [0, 120, 240, 360]) are never pulled back to an earlier aligned knot.
            let prev = [
                if i0 > 0 {
                    staged[0][i0 - 1].value
                } else {
                    prev_al[0]
                },
                if i1 > 0 {
                    staged[1][i1 - 1].value
                } else {
                    prev_al[1]
                },
                if i2 > 0 {
                    staged[2][i2 - 1].value
                } else {
                    prev_al[2]
                },
            ];

            let cand_keep = [
                unwrap_angle_near(cur[0], prev[0], turn),
                unwrap_angle_near(cur[1], prev[1], turn),
                unwrap_angle_near(cur[2], prev[2], turn),
            ];
            let mut chosen = cur;
            let mut did_flip = false;

            if libm::cos(cur[middle] * to_rad).abs() > 1e-8 {
                let mut alt_raw = cur;
                alt_raw[first] = cur[first] + half_turn;
                alt_raw[middle] = half_turn - cur[middle];
                alt_raw[last] = cur[last] + half_turn;
                let cand_flip = [
                    unwrap_angle_near(alt_raw[0], prev[0], turn),
                    unwrap_angle_near(alt_raw[1], prev[1], turn),
                    unwrap_angle_near(alt_raw[2], prev[2], turn),
                ];
                if cand_flip.iter().all(|v| v.is_finite()) {
                    let q_orig = euler_to_quat(cur, order, options.unit);
                    let q_alt = euler_to_quat(cand_flip, order, options.unit);
                    let equiv = quat_dot(q_orig, q_alt).abs() >= 1.0 - 1e-6;
                    if equiv && sq_dist3(cand_flip, prev) + 1e-12 < sq_dist3(cand_keep, prev) {
                        chosen = cand_flip;
                        did_flip = true;
                    }
                }
            }

            if did_flip {
                for a in 0..3 {
                    let key = &mut staged[a][idxs[a]];
                    key.value = chosen[a];
                    if key.pre_value.is_some() {
                        key.pre_value = Some(chosen[a]);
                    }
                    if a == middle {
                        key.tangent.in_dv = -key.tangent.in_dv;
                        key.tangent.out_dv = -key.tangent.out_dv;
                    }
                }
                flipped_any = true;
            }
            prev_aligned = Some(chosen);
            i0 += 1;
            i1 += 1;
            i2 += 1;
        }

        if flipped_any {
            // Re-run lossless ±turn unwrap so any staggered keys adjacent to a branch flip settle
            // onto the nearest 2π-equivalent branch without disturbing the chosen aligned poses.
            for axis in &mut staged {
                unwrap_axis_keys(axis, turn);
            }
        }
    }

    let mut delta = EditDelta::new(doc, Vec::new());
    let mut tangent_recalc = TangentRecalc::default();
    for axis in 0..3 {
        let track = tracks[axis];
        let curve = curves[axis];
        let touched: Vec<usize> = (0..staged[axis].len())
            .filter(|&idx| !same_key(curve_key(curve, idx), staged[axis][idx]))
            .collect();
        if touched.is_empty() {
            continue;
        }
        tangent_recalc.run(
            &mut staged[axis],
            touched,
            curve.smooth_mode,
            curve.cyclic_handles,
        )?;
        let ids = curve.dense_to_key();
        let mut changes = Vec::new();
        for (idx, &updated) in staged[axis].iter().enumerate() {
            validate_curve_key(updated)?;
            if !same_key(curve_key(curve, idx), updated) {
                changes.push((ids[idx], updated));
            }
        }
        if !changes.is_empty() {
            delta
                .forward_ops
                .push(EditOp::UpdateCurveKeys { track, changes });
            delta.dirty_tracks.push(track);
        }
    }
    Ok(delta)
}

// ============================================================================
// Pillar 1.4 — Ghost Curve Restore
// ============================================================================

/// Plans an atomic, Undo-able restoration of a scalar curve from an ephemeral [`GhostCurveSnapshot`],
/// preserving surviving [`KeyId`] handles alongside `default_value`, extrapolations, and modifiers.
pub fn plan_restore_ghost_curve(
    doc: &TimelineDoc,
    ghost: &GhostCurveSnapshot,
) -> Result<EditDelta> {
    ghost.validate()?;
    if doc.doc_id() != ghost.source_doc_id {
        return Err(CoreError::DocumentMismatch {
            expected: doc.doc_id(),
            actual: ghost.source_doc_id,
        });
    }
    if doc.instance_id() != ghost.source_instance {
        return Err(CoreError::EditRejected(
            "ghost curve snapshot belongs to a different document instance",
        ));
    }
    doc.ensure_track_editable(ghost.track_id)?;
    let curve = doc.curve_track(ghost.track_id)?;
    for modifier in &ghost.modifiers {
        modifier.validate()?;
    }

    let mut pre_cursor = 0usize;
    let mut seen_ids = BTreeSet::new();
    let mut target_keys = Vec::with_capacity(ghost.times.len());
    for i in 0..ghost.times.len() {
        let pre_value =
            if pre_cursor < ghost.pre_values.len() && ghost.pre_values[pre_cursor].0 == i {
                let pv = ghost.pre_values[pre_cursor].1;
                pre_cursor += 1;
                Some(pv)
            } else {
                None
            };
        let key = CurveKey {
            tick: ghost.times[i],
            value: ghost.values[i],
            tangent: ghost.tangents[i],
            pre_value,
        };
        validate_curve_key(key)?;
        let id = ghost.key_ids[i];
        let surviving = (curve.dense_index(id).is_some() && seen_ids.insert(id)).then_some(id);
        target_keys.push((surviving, key));
    }

    let keys_identical = target_keys.len() == curve.times().len()
        && target_keys
            .iter()
            .zip(curve.dense_to_key())
            .enumerate()
            .all(|(i, (&(id_opt, key), &live_id))| {
                id_opt == Some(live_id) && same_key(curve_key(curve, i), key)
            });

    let mut delta = EditDelta::new(doc, Vec::new());
    if !keys_identical {
        delta.forward_ops.push(EditOp::ReplaceCurveRange {
            track: ghost.track_id,
            min_tick: Tick::MIN,
            max_tick: Tick::MAX,
            keys: target_keys,
        });
    }
    if curve.default_value().to_bits() != ghost.default_value.to_bits() {
        delta.forward_ops.push(EditOp::SetCurveDefaultValue {
            track: ghost.track_id,
            value: ghost.default_value,
        });
    }
    if curve.pre_extrapolation != ghost.pre_extrapolation
        || curve.post_extrapolation != ghost.post_extrapolation
    {
        delta.forward_ops.push(EditOp::SetCurveSettings {
            track: ghost.track_id,
            smooth_mode: curve.smooth_mode,
            pre_extrapolation: ghost.pre_extrapolation,
            post_extrapolation: ghost.post_extrapolation,
            cyclic_handles: curve.cyclic_handles,
        });
    }
    if !same_modifiers(curve.modifiers(), &ghost.modifiers) {
        delta.forward_ops.push(EditOp::SetCurveModifiers {
            track: ghost.track_id,
            modifiers: ghost.modifiers.clone(),
        });
    }
    if !delta.forward_ops.is_empty() {
        delta.dirty_tracks.push(ghost.track_id);
    }
    Ok(delta)
}

// ============================================================================
// Pillar 2.2 — ClipTimeWarp::Curve Authoring & Validation Planners
// ============================================================================

fn extended_clip_local_window(
    doc: &TimelineDoc,
    track: TrackId,
    clip: &Clip,
) -> Result<(Tick, Tick)> {
    let mut min_local = Tick::ZERO;
    let mut max_local = clip.duration;

    if let Some(incoming) = clip.fades.incoming {
        min_local = min_local.min(incoming.start);
    }
    if let Some(outgoing) = clip.fades.outgoing {
        let fade_end = outgoing
            .start
            .checked_add(outgoing.duration)
            .ok_or(CoreError::ArithmeticOverflow)?;
        max_local = max_local.max(fade_end);
    }

    let clip_range = clip.range()?;
    let clip_track = doc.clip_track(track)?;
    for &other_id in clip_track.clips() {
        if other_id == clip.id {
            continue;
        }
        if doc.crossfade(track, other_id, clip.id).is_some()
            && let Some(left) = doc.clip(other_id)
            && let Some(overlap) = left.range()?.intersection(clip_range)
        {
            let head = overlap
                .duration()
                .0
                .checked_neg()
                .map(Tick)
                .ok_or(CoreError::ArithmeticOverflow)?;
            min_local = min_local.min(head);
        }
        if doc.crossfade(track, clip.id, other_id).is_some()
            && let Some(right) = doc.clip(other_id)
            && let Some(overlap) = clip_range.intersection(right.range()?)
        {
            let tail = clip
                .duration
                .checked_add(overlap.duration())
                .ok_or(CoreError::ArithmeticOverflow)?;
            max_local = max_local.max(tail);
        }
    }
    Ok((min_local, max_local))
}

fn validate_warp_track_candidate(
    doc: &TimelineDoc,
    warp_track: TrackId,
    candidate: &CurveTrack,
) -> Result<()> {
    for dependent in doc.warp_dependents(warp_track) {
        let clip = doc
            .clip(dependent)
            .ok_or(CoreError::InvalidHandle("clip"))?;
        clip.validate_clip_source_bounds(Some(candidate))?;
    }
    for (track_id, entry) in doc.tracks() {
        let TrackKind::Clip(clip_track) = entry.kind() else {
            continue;
        };
        let ids = clip_track.clips();
        for pair in ids.windows(2) {
            let [left_id, right_id] = [pair[0], pair[1]];
            if doc.crossfade(track_id, left_id, right_id).is_none() {
                continue;
            }
            let left = doc.clip(left_id).ok_or(CoreError::InvalidHandle("clip"))?;
            let right = doc.clip(right_id).ok_or(CoreError::InvalidHandle("clip"))?;
            let touches = matches!(left.time_warp, ClipTimeWarp::Curve(ScalarCurveRef(id)) if id == warp_track)
                || matches!(right.time_warp, ClipTimeWarp::Curve(ScalarCurveRef(id)) if id == warp_track);
            if touches {
                doc.validate_crossfade_pair(left, right, Some((warp_track, candidate)))?;
            }
        }
    }
    Ok(())
}

fn linear_warp_is_provably_f64_exact(
    window: (Tick, Tick),
    speed: f64,
    origin: TickReal,
    linear_ends: (TickReal, TickReal),
    curve_ends: (f64, f64),
) -> bool {
    const MAX_EXACT_TICK: u64 = 1u64 << 52;
    let (t_start, t_end) = window;
    let (linear_start, linear_end) = linear_ends;
    let (v_start, v_end) = curve_ends;
    if t_start.0.unsigned_abs() > MAX_EXACT_TICK || t_end.0.unsigned_abs() > MAX_EXACT_TICK {
        return false;
    }
    let Some(t_start_plus_one) = t_start.checked_add(Tick(1)) else {
        return false;
    };
    if (t_start.0 as f64) as i64 != t_start.0
        || (t_end.0 as f64) as i64 != t_end.0
        || (t_start_plus_one.0 as f64) as i64 != t_start_plus_one.0
    {
        return false;
    }
    let v_start_exact = TickReal::try_from_f64(v_start)
        .ok()
        .and_then(|off| origin.checked_add(off))
        == Some(linear_start);
    let v_end_exact = TickReal::try_from_f64(v_end)
        .ok()
        .and_then(|off| origin.checked_add(off))
        == Some(linear_end);
    if !v_start_exact || !v_end_exact {
        return false;
    }
    if speed == 0.0 {
        return v_start == 0.0 && v_end == 0.0;
    }
    if !speed.is_finite() || speed.is_subnormal() {
        return false;
    }
    let bits = speed.to_bits();
    let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let tz = mantissa.trailing_zeros();
    let sig = u128::from(mantissa >> tz);
    let exp = (((bits >> 52) & 0x7ff) as i32) - 1075 + tz as i32;
    // Must remain exact in Q64.64 per tick and fit inside f64's 53-bit significand across all
    // integer ticks and half-ticks in [t_start, t_end] (conservatively rejects e.g. 0.1 or 1/3).
    if exp < -64 {
        return false;
    }
    let max_abs_t = u128::from(t_start.0.unsigned_abs().max(t_end.0.unsigned_abs()).max(2));
    let span = t_end.diff_i128(t_start) as u128;
    if max_abs_t.checked_mul(sig).is_none_or(|p| p > (1u128 << 52))
        || span.checked_mul(sig).is_none_or(|p| p > (1u128 << 53))
    {
        return false;
    }
    // Check that v_end - v_start itself is exact in f64 without rounding.
    let dv = v_end - v_start;
    dv.is_finite() && (v_start + dv).to_bits() == v_end.to_bits()
}

/// Converts a clip's [`ClipTimeWarp::Linear`] warp into a linked hidden [`CurveTrack`] covering
/// the clip's full extended crossfade/fade window, honoring [`TimeWarpConvertPolicy`].
pub fn plan_enable_clip_time_warp_curve(
    doc: &TimelineDoc,
    clip_id: ClipId,
    policy: TimeWarpConvertPolicy,
) -> Result<EditDelta> {
    let track = doc
        .clip_owner(clip_id)
        .ok_or(CoreError::InvalidHandle("clip"))?;
    doc.ensure_track_editable(track)?;
    let clip = doc.clip(clip_id).ok_or(CoreError::InvalidHandle("clip"))?;
    let ClipTimeWarp::Linear(speed) = clip.time_warp else {
        return Err(CoreError::EditRejected(
            "clip already uses a curve time warp",
        ));
    };
    finite(speed, "clip linear speed")?;

    let (min_local, max_local) = extended_clip_local_window(doc, track, clip)?;
    let t_start = clip
        .warp_phase_offset
        .checked_add(min_local)
        .ok_or(CoreError::ArithmeticOverflow)?;
    let t_end = clip
        .warp_phase_offset
        .checked_add(max_local)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if t_start >= t_end {
        return Err(CoreError::EditRejected("invalid clip time warp window"));
    }

    let origin = TickReal::from_tick(clip.source_in);
    let linear_start = clip.source_tick_at(min_local.into(), None)?;
    let linear_end = clip.source_tick_at(max_local.into(), None)?;
    let mut v_start = linear_start.diff_f64(origin);
    let mut v_end = linear_end.diff_f64(origin);
    finite(v_start, "warp curve start value")?;
    finite(v_end, "warp curve end value")?;

    // Under Approximate mode, clamp 1-ULP boundary overshoot back inside tight Clamp media bounds.
    if policy == TimeWarpConvertPolicy::Approximate
        && clip.loop_mode == crate::model::ClipLoopMode::Clamp
        && let Some(available) = clip.available_range
    {
        let lo_bound = TickReal::from_tick(available.start()).diff_f64(origin);
        let hi_bound = TickReal::from_tick(available.end()).diff_f64(origin);
        v_start = v_start.clamp(lo_bound, hi_bound);
        v_end = v_end.clamp(lo_bound, hi_bound);
    }

    let linear_tangent = KeyTangent {
        interpolation: Interpolation::Linear,
        tangent_mode: TangentMode::Free,
        ..KeyTangent::default()
    };
    let mut curve = CurveTrack::default();
    curve.insert_key(CurveKey::new(t_start, v_start, linear_tangent))?;
    curve.insert_key(CurveKey::new(t_end, v_end, linear_tangent))?;

    // Predict the exact TrackId allocated by `EditOp::AddTrack` via an isolated probe clone,
    // and validate the resulting document against source-bounds & crossfade invariants.
    let mut probe = doc.clone();
    let curve_track_id = probe.add_track(None, TrackKind::Curve(curve.clone()))?;

    let mut updated_clip = clip.clone();
    updated_clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(curve_track_id));

    if policy == TimeWarpConvertPolicy::ExactOnly {
        if !linear_warp_is_provably_f64_exact(
            (t_start, t_end),
            speed,
            origin,
            (linear_start, linear_end),
            (v_start, v_end),
        ) {
            return Err(CoreError::EditRejected(
                "linear time warp cannot be represented losslessly as an f64 curve",
            ));
        }
        let mid_local = Tick(
            i64::try_from(i128::from(min_local.0) + max_local.diff_i128(min_local) / 2)
                .map_err(|_| CoreError::ArithmeticOverflow)?,
        );
        let min_plus_one = min_local
            .checked_add(Tick(1))
            .filter(|&t| t <= max_local)
            .unwrap_or(max_local);
        let max_minus_one = max_local
            .checked_sub(Tick(1))
            .filter(|&t| t >= min_local)
            .unwrap_or(min_local);
        for sample_local in [
            min_local,
            min_plus_one,
            Tick::ZERO,
            mid_local,
            clip.duration,
            max_minus_one,
            max_local,
        ] {
            let expected = clip.source_tick_at(sample_local.into(), None)?;
            let actual = updated_clip.source_tick_at(sample_local.into(), Some(&curve))?;
            if actual != expected {
                return Err(CoreError::EditRejected(
                    "linear time warp cannot be represented losslessly as an f64 curve",
                ));
            }
        }
    }

    let mut props = TrackProperties::default();
    props.flags.set(TrackFlags::HIDDEN, true);
    props.name = format!("Clip {} TimeWarp", clip_id.index());

    probe.set_track_properties(curve_track_id, props.clone())?;
    probe.replace_clip(track, clip_id, updated_clip.clone())?;
    probe.validate_clip_source_bounds(&updated_clip)?;

    // Also explicitly verify every crossfade pair on `track` involving `clip_id`.
    let clip_ids: Vec<ClipId> = probe.clip_track(track)?.clips().to_vec();
    for pair in clip_ids.windows(2) {
        let [left_id, right_id] = [pair[0], pair[1]];
        if (left_id == clip_id || right_id == clip_id)
            && probe.crossfade(track, left_id, right_id).is_some()
        {
            let left = probe
                .clip(left_id)
                .ok_or(CoreError::InvalidHandle("clip"))?;
            let right = probe
                .clip(right_id)
                .ok_or(CoreError::InvalidHandle("clip"))?;
            probe.validate_crossfade_pair(left, right, None)?;
        }
    }

    let mut delta = EditDelta::new(
        doc,
        vec![
            EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Curve(curve),
            },
            EditOp::SetTrackProperties {
                track: curve_track_id,
                properties: props,
            },
            EditOp::ReplaceClip {
                track,
                id: clip_id,
                clip: updated_clip,
            },
        ],
    );
    delta.dirty_tracks.push(curve_track_id);
    delta.dirty_tracks.push(track);
    Ok(delta)
}

/// Inserts a speed-ramp control key on a clip's [`ClipTimeWarp::Curve`] at `timeline_tick`,
/// preserving the current unfolded source time and speed slope while validating clip source bounds
/// and crossfade handles.
pub fn plan_insert_speed_ramp_point(
    doc: &TimelineDoc,
    clip_id: ClipId,
    timeline_tick: Tick,
    smooth: bool,
) -> Result<EditDelta> {
    let clip_track_id = doc
        .clip_owner(clip_id)
        .ok_or(CoreError::InvalidHandle("clip"))?;
    doc.ensure_track_editable(clip_track_id)?;
    let clip = doc.clip(clip_id).ok_or(CoreError::InvalidHandle("clip"))?;
    let ClipTimeWarp::Curve(ScalarCurveRef(warp_track_id)) = clip.time_warp else {
        return Err(CoreError::EditRejected(
            "clip does not have a curve time warp",
        ));
    };
    doc.ensure_track_editable(warp_track_id)?;

    let clip_end = clip
        .start
        .checked_add(clip.duration)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if timeline_tick < clip.start || timeline_tick > clip_end {
        return Err(CoreError::EditRejected(
            "speed ramp tick lies outside clip range",
        ));
    }

    let local_tick = timeline_tick
        .checked_sub(clip.start)
        .ok_or(CoreError::ArithmeticOverflow)?;
    let curve_tick = clip
        .warp_phase_offset
        .checked_add(local_tick)
        .ok_or(CoreError::ArithmeticOverflow)?;

    let curve = doc.curve_track(warp_track_id)?;
    let Err(insert_idx) = curve.times().binary_search(&curve_tick) else {
        return Err(coincident());
    };

    // Inspect enclosing span interpolation before inserting.
    let mut enclosing_constant = false;
    if insert_idx > 0 && insert_idx < curve.times().len() {
        let left_idx = insert_idx - 1;
        let right_idx = insert_idx;
        let left_key = curve_key(curve, left_idx);
        match left_key.tangent.interpolation {
            Interpolation::CubicBezier => {
                let left_id = curve.dense_to_key()[left_idx];
                let right_id = curve.dense_to_key()[right_idx];
                let outcome = plan_insert_bezier_key_on_span(
                    doc,
                    warp_track_id,
                    left_id,
                    right_id,
                    curve_tick,
                )?;
                let delta = outcome
                    .into_delta()
                    .ok_or(CoreError::InvariantViolation("expected bezier split delta"))?;
                let mut candidate = curve.clone();
                for op in &delta.forward_ops {
                    match op {
                        EditOp::UpdateCurveKeys { changes, .. } => {
                            for &(id, key) in changes {
                                candidate.update_key(id, key)?;
                            }
                        }
                        EditOp::InsertCurveKey { key, .. } => {
                            candidate.insert_key(*key)?;
                        }
                        _ => {}
                    }
                }
                validate_warp_track_candidate(doc, warp_track_id, &candidate)?;
                return Ok(delta);
            }
            Interpolation::Easing(_) => {
                return Err(CoreError::EditRejected(
                    "cannot split easing time warp span without altering shape",
                ));
            }
            Interpolation::Constant => {
                enclosing_constant = true;
            }
            Interpolation::Linear => {}
        }
    }

    let value = curve
        .samples()
        .held_value_at(curve_tick.into(), curve.default_value());
    finite(value, "speed ramp value")?;

    let slope = if insert_idx > 0 && insert_idx < curve.times().len() {
        let left_idx = insert_idx - 1;
        let right_idx = insert_idx;
        let left = curve_key(curve, left_idx);
        let right = curve_key(curve, right_idx);
        let span = right.tick.diff_i128(left.tick) as f64;
        if span > 0.0 && left.tangent.interpolation == Interpolation::Linear {
            let right_in = right.pre_value.unwrap_or(right.value);
            (right_in - left.value) / span
        } else {
            0.0
        }
    } else {
        0.0
    };

    let tangent = if enclosing_constant {
        KeyTangent {
            interpolation: Interpolation::Constant,
            tangent_mode: TangentMode::Free,
            ..KeyTangent::default()
        }
    } else if smooth {
        let in_dt = if insert_idx > 0 {
            -(curve_tick.diff_i128(curve.times()[insert_idx - 1]) as f64) / 3.0
        } else {
            0.0
        };
        let out_dt = if insert_idx < curve.times().len() {
            (curve.times()[insert_idx].diff_i128(curve_tick) as f64) / 3.0
        } else {
            0.0
        };
        KeyTangent {
            in_dt,
            in_dv: in_dt * slope,
            out_dt,
            out_dv: out_dt * slope,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::Aligned,
            flags: TangentFlags::empty(),
        }
    } else {
        KeyTangent {
            interpolation: Interpolation::Linear,
            tangent_mode: TangentMode::Free,
            ..KeyTangent::default()
        }
    };

    let inserted = CurveKey::new(curve_tick, value, tangent);
    validate_curve_key(inserted)?;

    let mut candidate = curve.clone();
    candidate.insert_key(inserted)?;
    validate_warp_track_candidate(doc, warp_track_id, &candidate)?;

    let mut delta = EditDelta::new(
        doc,
        vec![EditOp::InsertCurveKey {
            track: warp_track_id,
            key: inserted,
        }],
    );
    delta.dirty_tracks.push(warp_track_id);
    Ok(delta)
}

// ============================================================================
// Pillar 3.1, 3.3, 3.5 — Multi-Type Track Ops
// ============================================================================

/// Updates the payload of an existing key on a [`TrackKind::Discrete`] track.
pub fn plan_set_discrete_key_payload(
    doc: &TimelineDoc,
    track: TrackId,
    key: KeyId,
    payload: PayloadId,
) -> Result<EditDelta> {
    doc.ensure_track_editable(track)?;
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Discrete(discrete) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    let idx = discrete
        .dense_index(key)
        .ok_or(CoreError::InvalidHandle("discrete key"))?;
    if discrete.payloads()[idx] == payload {
        return Ok(EditDelta::new(doc, Vec::new()));
    }
    let mut delta = EditDelta::new(
        doc,
        vec![EditOp::UpdateDiscreteKey {
            track,
            id: key,
            tick: discrete.times()[idx],
            payload,
        }],
    );
    delta.dirty_tracks.push(track);
    Ok(delta)
}

/// Sets the semantic [`DiscreteKind`] on a [`TrackKind::Discrete`] track.
pub fn plan_set_discrete_kind(
    doc: &TimelineDoc,
    track: TrackId,
    kind: DiscreteKind,
) -> Result<EditDelta> {
    doc.ensure_track_editable(track)?;
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Discrete(discrete) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    if discrete.kind() == kind {
        return Ok(EditDelta::new(doc, Vec::new()));
    }
    let mut delta = EditDelta::new(doc, vec![EditOp::SetDiscreteKind { track, kind }]);
    delta.dirty_tracks.push(track);
    Ok(delta)
}

fn payload_meta_dirty_tracks(doc: &TimelineDoc, key: PayloadMetaKey) -> Vec<TrackId> {
    match key {
        PayloadMetaKey::Track(track, _) => vec![track],
        PayloadMetaKey::Global(_) => doc
            .tracks()
            .filter_map(|(id, entry)| matches!(entry.kind(), TrackKind::Discrete(_)).then_some(id))
            .collect(),
    }
}

/// Inserts or updates a discrete payload metadata entry in the document's [`crate::PayloadMetaTable`].
pub fn plan_upsert_payload_meta(
    doc: &TimelineDoc,
    key: PayloadMetaKey,
    meta: PayloadMeta,
) -> Result<EditDelta> {
    if let PayloadMetaKey::Track(track, _) = key {
        doc.ensure_track_editable(track)?;
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        if !matches!(entry.kind(), TrackKind::Discrete(_)) {
            return Err(CoreError::TrackKindMismatch { track });
        }
    }
    if doc.payload_meta().get(key) == Some(&meta) {
        return Ok(EditDelta::new(doc, Vec::new()));
    }
    let mut delta = EditDelta::new(doc, vec![EditOp::UpsertPayloadMeta { key, meta }]);
    delta.dirty_tracks = payload_meta_dirty_tracks(doc, key);
    Ok(delta)
}

/// Removes a discrete payload metadata entry if present in the document's [`crate::PayloadMetaTable`].
pub fn plan_remove_payload_meta(doc: &TimelineDoc, key: PayloadMetaKey) -> Result<EditDelta> {
    if let PayloadMetaKey::Track(track, _) = key {
        doc.ensure_track_editable(track)?;
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        if !matches!(entry.kind(), TrackKind::Discrete(_)) {
            return Err(CoreError::TrackKindMismatch { track });
        }
    }
    if doc.payload_meta().get(key).is_none() {
        return Ok(EditDelta::new(doc, Vec::new()));
    }
    let mut delta = EditDelta::new(doc, vec![EditOp::RemovePayloadMeta { key }]);
    delta.dirty_tracks = payload_meta_dirty_tracks(doc, key);
    Ok(delta)
}

/// Aligns consecutive quaternion keys on `track` into a consistent hemisphere (`dot(q[i-1], q[i]) >= 0`),
/// negating `q` (and Hermite derivatives when present) whenever adjacent keys lie in opposite
/// hemispheres.
pub fn plan_align_quat_hemispheres(doc: &TimelineDoc, track: TrackId) -> Result<EditDelta> {
    doc.ensure_track_editable(track)?;
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Quat(quats) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    let n = quats.times().len();
    let mut delta = EditDelta::new(doc, Vec::new());
    if n <= 1 {
        return Ok(delta);
    }
    let has_tangents = !quats.in_tangents().is_empty();
    let times = quats.times();
    let qs = quats.quats();
    let interps = quats.interps();
    let ids = quats.dense_to_key();

    let mut prev = qs[0];
    for i in 1..n {
        let q = qs[i];
        if quat_dot(prev, q) < 0.0 {
            let aligned = [-q[0], -q[1], -q[2], -q[3]];
            if has_tangents {
                let in_t = quats.in_tangents()[i].map(|v| -v);
                let out_t = quats.out_tangents()[i].map(|v| -v);
                delta.forward_ops.push(EditOp::UpdateQuatHermiteKey {
                    track,
                    id: ids[i],
                    tick: times[i],
                    quat: aligned,
                    interp: interps[i],
                    in_tangent: in_t,
                    out_tangent: out_t,
                });
            } else {
                delta.forward_ops.push(EditOp::UpdateQuatKey {
                    track,
                    id: ids[i],
                    tick: times[i],
                    quat: aligned,
                    interp: interps[i],
                });
            }
            prev = aligned;
        } else {
            prev = q;
        }
    }
    if !delta.forward_ops.is_empty() {
        delta.dirty_tracks.push(track);
    }
    Ok(delta)
}

/// Renames a track, rejecting empty or whitespace-only names and locked tracks.
pub fn plan_rename_track(doc: &TimelineDoc, track: TrackId, name: String) -> Result<EditDelta> {
    doc.ensure_track_editable(track)?;
    if name.trim().is_empty() {
        return Err(CoreError::EditRejected("track name cannot be empty"));
    }
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    if entry.properties().name == name {
        return Ok(EditDelta::new(doc, Vec::new()));
    }
    let mut properties = entry.properties().clone();
    properties.name = name;
    let mut delta = EditDelta::new(doc, vec![EditOp::SetTrackProperties { track, properties }]);
    delta.dirty_tracks.push(track);
    Ok(delta)
}

/// Pins or unpins a [`TrackKind::Marker`] track onto the ruler header ribbon via
/// [`TrackFlags::RULER_PINNED`].
pub fn plan_set_track_ruler_pinned(
    doc: &TimelineDoc,
    track: TrackId,
    pinned: bool,
) -> Result<EditDelta> {
    doc.ensure_track_editable(track)?;
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    if !matches!(entry.kind(), TrackKind::Marker(_)) {
        return Err(CoreError::TrackKindMismatch { track });
    }
    let mut properties = entry.properties().clone();
    properties.flags.set(TrackFlags::RULER_PINNED, pinned);
    if properties.flags == entry.properties().flags {
        return Ok(EditDelta::new(doc, Vec::new()));
    }
    let mut delta = EditDelta::new(doc, vec![EditOp::SetTrackProperties { track, properties }]);
    delta.dirty_tracks.push(track);
    Ok(delta)
}

// ============================================================================
// v0.8.0 Core Authoring Planners — Multi-Track Insert, Auto-Key & Time Extend
// ============================================================================

fn stage_quat_value_at_tick(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    track: TrackId,
    tick: Tick,
    quat: [f64; 4],
    allow_insert: bool,
) -> Result<()> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Quat(quats) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    if let Ok(idx) = quats.times().binary_search(&tick) {
        let normalized = quats.normalized_update(idx, quat)?;
        doc.ensure_track_editable(track)?;
        if quats.quats()[idx].map(f64::to_bits) == normalized.map(f64::to_bits) {
            return Ok(());
        }
        let id = quats.dense_to_key()[idx];
        let interp = quats.interps()[idx];
        if quats.in_tangents().is_empty() {
            delta.forward_ops.push(EditOp::UpdateQuatKey {
                track,
                id,
                tick,
                quat: normalized,
                interp,
            });
        } else {
            delta.forward_ops.push(EditOp::UpdateQuatHermiteKey {
                track,
                id,
                tick,
                quat: normalized,
                interp,
                in_tangent: quats.in_tangents()[idx],
                out_tangent: quats.out_tangents()[idx],
            });
        }
        delta.dirty_tracks.push(track);
    } else {
        let normalized = normalize_quat(quat)?;
        if allow_insert {
            doc.ensure_track_editable(track)?;
            delta.forward_ops.push(EditOp::InsertQuatKey {
                track,
                tick,
                quat: normalized,
                interp: QuatInterp::Slerp,
            });
            delta.dirty_tracks.push(track);
        }
    }
    Ok(())
}

fn stage_discrete_value_at_tick(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    track: TrackId,
    tick: Tick,
    payload: PayloadId,
    allow_insert: bool,
) -> Result<()> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Discrete(discrete) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track });
    };
    if let Ok(idx) = discrete.times().binary_search(&tick) {
        doc.ensure_track_editable(track)?;
        if discrete.payloads()[idx] == payload {
            return Ok(());
        }
        delta.forward_ops.push(EditOp::UpdateDiscreteKey {
            track,
            id: discrete.dense_to_key()[idx],
            tick,
            payload,
        });
        delta.dirty_tracks.push(track);
    } else if allow_insert {
        doc.ensure_track_editable(track)?;
        delta.forward_ops.push(EditOp::InsertDiscreteKey {
            track,
            tick,
            payload,
        });
        delta.dirty_tracks.push(track);
    }
    Ok(())
}

/// Inserts (or updates if a key already exists at `tick`) keys across `tracks` (`Curve`, `Quat`,
/// and `Discrete`) by sampling each track's current authored/evaluated value at `tick`.
///
/// - `Curve`: samples the authored base curve (excluding active modifiers so modifiers are never
///   double-baked into authored keys) and recalculates automatic tangents.
/// - `Quat`: evaluates [`evaluate_quat_at`].
/// - `Discrete`: captures the active/previous payload at or before `tick`, or `PayloadId(0)`.
pub fn plan_insert_keys_at_tick(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    tick: Tick,
) -> Result<EditDelta> {
    let mut seen = BTreeSet::new();
    let mut unique_tracks = Vec::with_capacity(tracks.len());
    for &track in tracks {
        if seen.insert(track) {
            key_track(doc, track)?;
            doc.ensure_track_editable(track)?;
            unique_tracks.push(track);
        }
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    let mut tangent_recalc = TangentRecalc::default();
    for track in unique_tracks {
        match key_track(doc, track)? {
            KeyTrack::Curve(_) => {
                let value =
                    crate::eval::curve_eval::evaluate_authored_curve_at(doc, track, tick.into())?;
                stage_curve_value_at_tick(
                    doc,
                    &mut delta,
                    track,
                    tick,
                    value,
                    true,
                    &mut tangent_recalc,
                )?;
            }
            KeyTrack::Quat(_) => {
                let quat = evaluate_quat_at(doc, track, tick.into(), None)?;
                stage_quat_value_at_tick(doc, &mut delta, track, tick, quat, true)?;
            }
            KeyTrack::Discrete(discrete) => {
                let times = discrete.times();
                let pos = times.partition_point(|&t| t <= tick);
                let payload = if pos > 0 {
                    discrete.payloads()[pos - 1]
                } else {
                    PayloadId(0)
                };
                stage_discrete_value_at_tick(doc, &mut delta, track, tick, payload, true)?;
            }
        }
    }
    Ok(delta)
}

/// Typed property value recorded by [`plan_auto_key`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AutoKeyValue {
    Scalar(f64),
    Quat([f64; 4]),
    Discrete(PayloadId),
}

/// One track value change supplied to [`plan_auto_key`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoKeyChange {
    pub track: TrackId,
    pub value: AutoKeyValue,
}

/// Plans an atomic Auto-Key update or insertion at `tick` according to `mode`.
///
/// - [`AutoKeyMode::Off`] returns `Ok(None)`.
/// - [`AutoKeyMode::ReplaceOnly`] updates only tracks that already have a key at `tick`.
/// - [`AutoKeyMode::InsertOrReplace`] updates existing keys at `tick` or inserts new keys.
pub fn plan_auto_key(
    doc: &TimelineDoc,
    mode: AutoKeyMode,
    tick: Tick,
    changes: &[AutoKeyChange],
) -> Result<Option<EditDelta>> {
    let allow_insert = match mode {
        AutoKeyMode::Off => return Ok(None),
        AutoKeyMode::ReplaceOnly => false,
        AutoKeyMode::InsertOrReplace => true,
    };

    // Validate all inputs up front and coalesce duplicate tracks (last-write-wins).
    let mut coalesced = BTreeMap::<TrackId, (usize, AutoKeyValue)>::new();
    for (order, &change) in changes.iter().enumerate() {
        let entry = doc
            .track(change.track)
            .ok_or(CoreError::InvalidHandle("track"))?;
        match (entry.kind(), change.value) {
            (TrackKind::Curve(_), AutoKeyValue::Scalar(v)) => {
                finite(v, "auto-key scalar value")?;
            }
            (TrackKind::Quat(_), AutoKeyValue::Quat(q)) => {
                normalize_quat(q)?;
            }
            (TrackKind::Discrete(_), AutoKeyValue::Discrete(_)) => {}
            _ => {
                return Err(CoreError::TrackKindMismatch {
                    track: change.track,
                });
            }
        }
        if allow_insert {
            doc.ensure_track_editable(change.track)?;
        }
        coalesced.insert(change.track, (order, change.value));
    }

    let mut ordered: Vec<(usize, TrackId, AutoKeyValue)> = coalesced
        .into_iter()
        .map(|(track, (order, value))| (order, track, value))
        .collect();
    ordered.sort_unstable_by_key(|&(order, _, _)| order);

    let mut delta = EditDelta::new(doc, Vec::new());
    let mut tangent_recalc = TangentRecalc::default();
    for (_, track, value) in ordered {
        match value {
            AutoKeyValue::Scalar(v) => {
                stage_curve_value_at_tick(
                    doc,
                    &mut delta,
                    track,
                    tick,
                    v,
                    allow_insert,
                    &mut tangent_recalc,
                )?;
            }
            AutoKeyValue::Quat(q) => {
                stage_quat_value_at_tick(doc, &mut delta, track, tick, q, allow_insert)?;
            }
            AutoKeyValue::Discrete(payload) => {
                stage_discrete_value_at_tick(doc, &mut delta, track, tick, payload, allow_insert)?;
            }
        }
    }

    if delta.forward_ops.is_empty() {
        Ok(None)
    } else {
        Ok(Some(delta))
    }
}

/// Translates all keys strictly on `spec.side` of `spec.pivot` across `tracks` (`Curve`, `Quat`,
/// and `Discrete`) by `spec.delta`, rejecting track locks, tick overflow, and key-order
/// collisions/inversions.
pub fn plan_time_extend(
    doc: &TimelineDoc,
    spec: TimeExtend,
    tracks: &[TrackId],
) -> Result<EditDelta> {
    let mut seen = BTreeSet::new();
    let mut unique_tracks = Vec::with_capacity(tracks.len());
    for &track in tracks {
        if seen.insert(track) {
            key_track(doc, track)?;
            doc.ensure_track_editable(track)?;
            unique_tracks.push(track);
        }
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    if spec.delta == Tick::ZERO {
        return Ok(delta);
    }

    let matches_side = |tick: Tick| match spec.side {
        TimeExtendSide::Left => tick < spec.pivot,
        TimeExtendSide::Right => tick > spec.pivot,
    };

    let mut tangent_recalc = TangentRecalc::default();
    for track in unique_tracks {
        let view = key_track(doc, track)?;
        let (times, ids) = view.layout();
        let n = times.len();
        if n == 0 {
            continue;
        }
        let mut new_times = Vec::with_capacity(n);
        let mut shifted_indices = Vec::new();
        for (i, &t) in times.iter().enumerate() {
            if matches_side(t) {
                let shifted = t
                    .checked_add(spec.delta)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                new_times.push(shifted);
                shifted_indices.push(i);
            } else {
                new_times.push(t);
            }
        }
        if shifted_indices.is_empty() {
            continue;
        }
        for pair in new_times.windows(2) {
            if pair[1] <= pair[0] {
                return Err(coincident());
            }
        }

        match view {
            KeyTrack::Curve(curve) => {
                let mut keys = curve_keys(curve);
                for &i in &shifted_indices {
                    keys[i].tick = new_times[i];
                }
                let mut touched = BTreeSet::new();
                let first = shifted_indices[0];
                let last = shifted_indices[shifted_indices.len() - 1];
                touched.insert(first);
                touched.insert(last);
                if let Some(prev) = first.checked_sub(1) {
                    touched.insert(prev);
                }
                if last + 1 < n {
                    touched.insert(last + 1);
                }
                if curve.cyclic_handles {
                    touched.insert(0);
                    touched.insert(n - 1);
                }
                tangent_recalc.run(&mut keys, touched, curve.smooth_mode, curve.cyclic_handles)?;
                for &key in &keys {
                    validate_curve_key(key)?;
                }
                let min_tick = times[0].min(new_times[0]);
                let max_tick = times[n - 1].max(new_times[n - 1]);
                let replacement = keys
                    .into_iter()
                    .enumerate()
                    .map(|(i, key)| (Some(ids[i]), key))
                    .collect();
                delta.forward_ops.push(EditOp::ReplaceCurveRange {
                    track,
                    min_tick,
                    max_tick,
                    keys: replacement,
                });
                delta.dirty_tracks.push(track);
            }
            KeyTrack::Quat(quats) => {
                let has_tangents = !quats.in_tangents().is_empty();
                let emit = |i: usize, ops: &mut Vec<EditOp>| {
                    let id = ids[i];
                    let tick = new_times[i];
                    let quat = quats.quats()[i];
                    let interp = quats.interps()[i];
                    if has_tangents {
                        ops.push(EditOp::UpdateQuatHermiteKey {
                            track,
                            id,
                            tick,
                            quat,
                            interp,
                            in_tangent: quats.in_tangents()[i],
                            out_tangent: quats.out_tangents()[i],
                        });
                    } else {
                        ops.push(EditOp::UpdateQuatKey {
                            track,
                            id,
                            tick,
                            quat,
                            interp,
                        });
                    }
                };
                if spec.delta < Tick::ZERO {
                    for &i in &shifted_indices {
                        emit(i, &mut delta.forward_ops);
                    }
                } else {
                    for &i in shifted_indices.iter().rev() {
                        emit(i, &mut delta.forward_ops);
                    }
                }
                delta.dirty_tracks.push(track);
            }
            KeyTrack::Discrete(discrete) => {
                let emit = |i: usize, ops: &mut Vec<EditOp>| {
                    ops.push(EditOp::UpdateDiscreteKey {
                        track,
                        id: ids[i],
                        tick: new_times[i],
                        payload: discrete.payloads()[i],
                    });
                };
                if spec.delta < Tick::ZERO {
                    for &i in &shifted_indices {
                        emit(i, &mut delta.forward_ops);
                    }
                } else {
                    for &i in shifted_indices.iter().rev() {
                        emit(i, &mut delta.forward_ops);
                    }
                }
                delta.dirty_tracks.push(track);
            }
        }
    }
    Ok(delta)
}

#[cfg(test)]
mod tests {
    use alloc::{string::String, vec, vec::Vec};

    use crate::curve::{
        AngleUnit, CurveModifier, EulerOrder, Extrapolation, Interpolation, KeyTangent, QuatInterp,
        TangentFlags, TangentMode, euler_to_quat, quat_dot,
    };
    use crate::id::{DocId, KeyId, PayloadId, ScalarCurveRef, TrackId};
    use crate::model::{
        Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, DiscreteKind,
        DiscreteTrack, KeyframeType, MarkerTrack, PayloadMeta, PayloadMetaKey, QuatTrack,
        TimelineDoc, TrackFlags, TrackKind,
    };
    use crate::time::{FLICKS_PER_SECOND, FrameRate, Tick, TickRange, TickReal};
    use crate::transaction::{HistoryStack, apply_delta};
    use crate::view::GhostCurveSnapshot;

    use super::*;

    fn apply_and_record(doc: &mut TimelineDoc, history: &mut HistoryStack, delta: &EditDelta) {
        let applied = apply_delta(doc, delta).unwrap().into_inner().unwrap();
        history.record(applied, "test").unwrap();
    }

    fn key_with(tick: i64, value: f64, tangent: KeyTangent) -> CurveKey {
        CurveKey::new(Tick(tick), value, tangent)
    }

    fn linear(tick: i64, value: f64) -> CurveKey {
        key_with(
            tick,
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            },
        )
    }

    fn add_curve(doc: &mut TimelineDoc, keys: &[CurveKey]) -> (TrackId, Vec<KeyId>) {
        let mut curve = CurveTrack::default();
        let ids = keys.iter().map(|&k| curve.insert_key(k).unwrap()).collect();
        (doc.add_track(None, TrackKind::Curve(curve)).unwrap(), ids)
    }

    #[test]
    fn pillar1_set_key_types_multi_track_dedup_lock_and_undo() {
        let mut doc = TimelineDoc::new(DocId(801));
        let (ct, cids) = add_curve(&mut doc, &[linear(0, 0.0), linear(10, 1.0)]);
        let mut qt = QuatTrack::default();
        let qk = qt
            .insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
        let qtrack = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
        let mut dt = DiscreteTrack::default();
        let dk = dt.insert_key(Tick(0), PayloadId(7)).unwrap();
        let dtrack = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();

        let delta = plan_set_key_types(
            &doc,
            &[(ct, cids[0]), (ct, cids[0]), (qtrack, qk), (dtrack, dk)],
            KeyframeType::Breakdown,
        )
        .unwrap();
        let mut history = HistoryStack::default();
        apply_and_record(&mut doc, &mut history, &delta);
        assert_eq!(doc.key_type(ct, cids[0]), KeyframeType::Breakdown);
        assert_eq!(doc.key_type(ct, cids[1]), KeyframeType::Keyframe);
        assert_eq!(doc.key_type(qtrack, qk), KeyframeType::Breakdown);
        assert_eq!(doc.key_type(dtrack, dk), KeyframeType::Breakdown);

        // No-op when already set.
        let noop = plan_set_key_types(&doc, &[(ct, cids[0])], KeyframeType::Breakdown).unwrap();
        assert!(noop.forward_ops.is_empty());

        // Undo restores default Keyframe.
        history.undo(&mut doc).unwrap().unwrap();
        assert_eq!(doc.key_type(ct, cids[0]), KeyframeType::Keyframe);
        assert_eq!(doc.key_type(qtrack, qk), KeyframeType::Keyframe);
        assert_eq!(doc.key_type(dtrack, dk), KeyframeType::Keyframe);

        // Locked track is rejected.
        let mut props = doc.track(ct).unwrap().properties().clone();
        props.flags.set(TrackFlags::LOCKED, true);
        doc.set_track_properties(ct, props).unwrap();
        assert!(matches!(
            plan_set_key_types(&doc, &[(ct, cids[0])], KeyframeType::Extreme),
            Err(CoreError::LockedTrack(t)) if t == ct
        ));
    }

    #[test]
    fn pillar1_break_unify_flatten_and_weighted_tangents() {
        let mut doc = TimelineDoc::new(DocId(802));
        let k0 = key_with(
            0,
            0.0,
            KeyTangent {
                out_dt: 3.0,
                out_dv: 3.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT,
                ..KeyTangent::default()
            },
        );
        let k1 = key_with(
            30,
            10.0,
            KeyTangent {
                in_dt: -6.0,
                in_dv: -3.0, // slope = 0.5
                out_dt: 12.0,
                out_dv: 24.0, // slope = 2.0
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT,
            },
        );
        let k2 = key_with(
            90,
            20.0,
            KeyTangent {
                in_dt: -10.0,
                in_dv: -5.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Auto,
                ..KeyTangent::default()
            },
        );
        let (track, ids) = add_curve(&mut doc, &[k0, k1, k2]);

        // Break: switches to Free, clears MIRRORED_WEIGHT, preserves WEIGHTED and handles.
        let brk = plan_break_tangents(&doc, &[(track, ids[1])]).unwrap();
        apply_delta(&mut doc, &brk).unwrap().into_inner().unwrap();
        let after_brk = doc.curve_track(track).unwrap().key(ids[1]).unwrap().tangent;
        assert_eq!(after_brk.tangent_mode, TangentMode::Free);
        assert!(after_brk.is_weighted());
        assert!(!after_brk.is_mirrored_weight());
        assert_eq!(
            (
                after_brk.in_dt,
                after_brk.in_dv,
                after_brk.out_dt,
                after_brk.out_dv
            ),
            (-6.0, -3.0, 12.0, 24.0)
        );

        // Unify: weighted average slope = (6*0.5 + 12*2.0) / (6 + 12) = 27 / 18 = 1.5
        let uni = plan_unify_tangents(&doc, &[(track, ids[1])]).unwrap();
        apply_delta(&mut doc, &uni).unwrap().into_inner().unwrap();
        let after_uni = doc.curve_track(track).unwrap().key(ids[1]).unwrap().tangent;
        assert_eq!(after_uni.tangent_mode, TangentMode::Aligned);
        assert!(after_uni.is_weighted());
        assert!((after_uni.in_dt - (-6.0)).abs() < 1e-12);
        assert!((after_uni.in_dv - (-9.0)).abs() < 1e-12);
        assert!((after_uni.out_dt - 12.0).abs() < 1e-12);
        assert!((after_uni.out_dv - 18.0).abs() < 1e-12);

        // Set non-weighted: re-normalizes to ±span/3 = (-10.0, +20.0) preserving slope 1.5!
        let nw = plan_set_tangent_weighted(&doc, &[(track, ids[1])], false, true).unwrap();
        apply_delta(&mut doc, &nw).unwrap().into_inner().unwrap();
        let after_nw = doc.curve_track(track).unwrap().key(ids[1]).unwrap().tangent;
        assert!(!after_nw.is_weighted());
        assert!(!after_nw.is_mirrored_weight());
        assert!((after_nw.in_dt - (-10.0)).abs() < 1e-12);
        assert!((after_nw.in_dv - (-15.0)).abs() < 1e-12);
        assert!((after_nw.out_dt - 20.0).abs() < 1e-12);
        assert!((after_nw.out_dv - 30.0).abs() < 1e-12);

        // Flatten: sets in_dv = out_dv = 0.0, promotes Auto -> Aligned while preserving Free.
        let flat = plan_flatten_tangents(&doc, &[(track, ids[1]), (track, ids[2])]).unwrap();
        apply_delta(&mut doc, &flat).unwrap().into_inner().unwrap();
        let t1 = doc.curve_track(track).unwrap().key(ids[1]).unwrap().tangent;
        let t2 = doc.curve_track(track).unwrap().key(ids[2]).unwrap().tangent;
        assert_eq!(
            (t1.in_dv, t1.out_dv, t1.tangent_mode),
            (0.0, 0.0, TangentMode::Aligned)
        );
        assert_eq!(
            (t2.in_dv, t2.out_dv, t2.tangent_mode),
            (0.0, 0.0, TangentMode::Aligned)
        );
    }

    #[test]
    fn pillar1_curve_sculpt_all_modes_pre_value_identity_and_zero_realloc() {
        let mut curve = CurveTrack::default();
        curve.set_default_value(2.0).unwrap();
        let k0 = curve.insert_key(linear(0, 0.0)).unwrap();
        let mut mid = linear(10, 10.0);
        mid.pre_value = Some(6.0); // step of +4
        let k1 = curve.insert_key(mid).unwrap();
        let k2 = curve.insert_key(linear(20, 20.0)).unwrap();
        let k3 = curve.insert_key(linear(30, 30.0)).unwrap();

        let mut out = Vec::with_capacity(4);
        let ptr = out.as_ptr();
        let cap = out.capacity();

        // PushPull factor == 1.0 is exact identity.
        sculpt_curve_keys_into(&curve, &[k1, k2], CurveSculptMode::PushPull, 1.0, &mut out)
            .unwrap();
        assert_eq!(out.as_ptr(), ptr);
        assert_eq!(out.capacity(), cap);
        assert_eq!(out[0].1.value, 10.0);
        assert_eq!(out[0].1.pre_value, Some(6.0));
        assert_eq!(out[1].1.value, 20.0);

        // BreakdownSelection at 0.25 between left=0 and right=30 -> 7.5 (pre_value shifts by -2.5 -> 3.5).
        sculpt_curve_keys_into(
            &curve,
            &[k1, k2],
            CurveSculptMode::BreakdownSelection,
            0.25,
            &mut out,
        )
        .unwrap();
        assert!((out[0].1.value - 7.5).abs() < 1e-12);
        assert!((out[0].1.pre_value.unwrap() - 3.5).abs() < 1e-12);
        assert!((out[1].1.value - 7.5).abs() < 1e-12);

        // BlendToNeighbor negative (-0.5) toward left=0 -> k1: 5.0, k2: 10.0.
        sculpt_curve_keys_into(
            &curve,
            &[k1, k2],
            CurveSculptMode::BlendToNeighbor,
            -0.5,
            &mut out,
        )
        .unwrap();
        assert!((out[0].1.value - 5.0).abs() < 1e-12);
        assert!((out[1].1.value - 10.0).abs() < 1e-12);

        // BlendToNeighbor positive (+0.5) toward right=30 -> k1: 20.0, k2: 25.0.
        sculpt_curve_keys_into(
            &curve,
            &[k1, k2],
            CurveSculptMode::BlendToNeighbor,
            0.5,
            &mut out,
        )
        .unwrap();
        assert!((out[0].1.value - 20.0).abs() < 1e-12);
        assert!((out[1].1.value - 25.0).abs() < 1e-12);

        // BlendToDefault at 0.5 toward default=2.0 -> k0: 1.0, k3: 16.0 (works at boundaries!).
        sculpt_curve_keys_into(
            &curve,
            &[k0, k3],
            CurveSculptMode::BlendToDefault,
            0.5,
            &mut out,
        )
        .unwrap();
        assert!((out[0].1.value - 1.0).abs() < 1e-12);
        assert!((out[1].1.value - 16.0).abs() < 1e-12);

        // Boundary run touching start without left neighbor skips BreakdownSelection cleanly.
        sculpt_curve_keys_into(
            &curve,
            &[k0],
            CurveSculptMode::BreakdownSelection,
            0.5,
            &mut out,
        )
        .unwrap();
        assert_eq!(out[0].1.value, 0.0);

        // Non-finite factor rejected.
        assert!(matches!(
            sculpt_curve_keys_into(&curve, &[k1], CurveSculptMode::PushPull, f64::NAN, &mut out),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));

        // Atomic plan_curve_sculpt + PushPull exaggeration.
        let mut doc = TimelineDoc::new(DocId(803));
        let (track, ids) = add_curve(
            &mut doc,
            &[linear(0, 0.0), linear(10, 15.0), linear(20, 10.0)],
        );
        // Chord at t=10 is 5.0, deviation is +10.0; factor=2.0 -> 25.0.
        let delta =
            plan_curve_sculpt(&doc, &[(track, ids[1])], CurveSculptMode::PushPull, 2.0).unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        assert!((doc.curve_track(track).unwrap().values()[1] - 25.0).abs() < 1e-12);
    }

    #[test]
    fn pillar1_euler_filter_per_axis_staggered_and_coupled_branch_flip() {
        // Test 1: Staggered per-axis ±360° unwrap + pre_value preservation.
        let mut doc = TimelineDoc::new(DocId(804));
        let mut jump_key = linear(20, -170.0);
        jump_key.pre_value = Some(-175.0);
        let (tx, _) = add_curve(&mut doc, &[linear(0, 170.0), jump_key]);
        let (ty, _) = add_curve(&mut doc, &[linear(5, 10.0), linear(25, 375.0)]);
        let (tz, _) = add_curve(&mut doc, &[linear(0, -170.0), linear(30, 175.0)]);

        let delta = plan_euler_filter(&doc, [tx, ty, tz], EulerFilterOptions::default()).unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let cx = doc.curve_track(tx).unwrap();
        let cy = doc.curve_track(ty).unwrap();
        let cz = doc.curve_track(tz).unwrap();
        assert!((cx.values()[1] - 190.0).abs() < 1e-12);
        assert!((cx.pre_value_by_key(cx.dense_to_key()[1]).unwrap() - 185.0).abs() < 1e-12);
        assert!((cy.values()[1] - 15.0).abs() < 1e-12);
        assert!((cz.values()[1] - (-185.0)).abs() < 1e-12);

        // Test 2: Coupled alternate branch flip across all 6 EulerOrders.
        for order in [
            EulerOrder::Xyz,
            EulerOrder::Xzy,
            EulerOrder::Yxz,
            EulerOrder::Yzx,
            EulerOrder::Zxy,
            EulerOrder::Zyx,
        ] {
            let mut doc = TimelineDoc::new(DocId(805));
            let base = [20.0, 30.0, 40.0];
            let next_smooth = [25.0, 35.0, 45.0];
            // Construct the exact alternate branch of `next_smooth` for `order`.
            let [first, middle, last] = euler_order_axes(order);
            let mut flipped = next_smooth;
            flipped[first] += 180.0;
            flipped[middle] = 180.0 - flipped[middle];
            flipped[last] += 180.0;
            let q_expected = euler_to_quat(flipped, order, AngleUnit::Degrees);

            let (tx, _) = add_curve(&mut doc, &[linear(0, base[0]), linear(10, flipped[0])]);
            let (ty, _) = add_curve(&mut doc, &[linear(0, base[1]), linear(10, flipped[1])]);
            let (tz, _) = add_curve(&mut doc, &[linear(0, base[2]), linear(10, flipped[2])]);

            let opts = EulerFilterOptions {
                unit: AngleUnit::Degrees,
                try_coupled_branch_flip: true,
                rotation_order: Some(order),
            };
            let delta = plan_euler_filter(&doc, [tx, ty, tz], opts).unwrap();
            apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();

            let result = [
                doc.curve_track(tx).unwrap().values()[1],
                doc.curve_track(ty).unwrap().values()[1],
                doc.curve_track(tz).unwrap().values()[1],
            ];
            let q_after = euler_to_quat(result, order, AngleUnit::Degrees);
            assert!(
                quat_dot(q_expected, q_after).abs() >= 1.0 - 1e-12,
                "order {order:?} changed orientation"
            );
            for a in 0..3 {
                assert!(
                    (result[a] - next_smooth[a]).abs() < 1e-9,
                    "order {order:?} axis {a}: got {}, expected {}",
                    result[a],
                    next_smooth[a]
                );
            }
        }
    }

    #[test]
    fn pillar1_ghost_restore_preserves_surviving_key_ids_and_metadata() {
        let mut doc = TimelineDoc::new(DocId(806));
        let mut curve = CurveTrack::default();
        curve.set_default_value(1.5).unwrap();
        curve.pre_extrapolation = Extrapolation::Linear;
        curve.post_extrapolation = Extrapolation::Cycle;
        curve
            .add_modifier(CurveModifier::Stepped {
                step_ticks: Tick(5),
                offset_ticks: Tick(0),
                range: None,
            })
            .unwrap();
        let mut k1 = linear(10, 4.0);
        k1.pre_value = Some(2.0);
        let id0 = curve.insert_key(linear(0, 1.0)).unwrap();
        let id1 = curve.insert_key(k1).unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let snap = {
            let c = doc.curve_track(track).unwrap();
            GhostCurveSnapshot {
                track_id: track,
                source_doc_id: doc.doc_id(),
                source_instance: doc.instance_id(),
                key_ids: c.dense_to_key().to_vec(),
                times: c.times().to_vec(),
                values: c.values().to_vec(),
                tangents: c.tangents().to_vec(),
                pre_values: vec![(1, 2.0)],
                default_value: c.default_value(),
                pre_extrapolation: c.pre_extrapolation,
                post_extrapolation: c.post_extrapolation,
                modifiers: c.modifiers().to_vec(),
            }
        };

        // Mutate keys, delete id1, change default/extrapolation/modifiers.
        doc.edit_curve_track(track, |c| {
            c.update_key(id0, linear(5, 99.0))?;
            c.remove_key(id1)?;
            c.set_default_value(0.0)?;
            c.pre_extrapolation = Extrapolation::Hold;
            c.post_extrapolation = Extrapolation::Hold;
            c.set_modifiers(Vec::new())?;
            Ok(())
        })
        .unwrap();

        let delta = plan_restore_ghost_curve(&doc, &snap).unwrap();
        let mut history = HistoryStack::default();
        apply_and_record(&mut doc, &mut history, &delta);

        let restored = doc.curve_track(track).unwrap();
        assert_eq!(restored.times(), &[Tick(0), Tick(10)]);
        assert_eq!(restored.values(), &[1.0, 4.0]);
        assert_eq!(restored.dense_to_key()[0], id0); // surviving handle preserved!
        assert_eq!(
            restored.pre_value_by_key(restored.dense_to_key()[1]),
            Some(2.0)
        );
        assert_eq!(restored.default_value(), 1.5);
        assert_eq!(restored.pre_extrapolation, Extrapolation::Linear);
        assert_eq!(restored.post_extrapolation, Extrapolation::Cycle);
        assert_eq!(restored.modifiers().len(), 1);

        // Wrong doc rejected.
        let other_doc = TimelineDoc::new(DocId(999));
        assert!(matches!(
            plan_restore_ghost_curve(&other_doc, &snap),
            Err(CoreError::DocumentMismatch { .. })
        ));
    }

    #[test]
    fn pillar2_time_warp_curve_conversion_and_speed_ramp_insertion() {
        let mut doc = TimelineDoc::new(DocId(807));
        let ct = ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap);
        let track = doc.add_track(None, TrackKind::Clip(ct)).unwrap();

        let mut left = Clip::new(
            TickRange::try_new(Tick(0), Tick(1000)).unwrap(),
            Tick(200),
            FrameRate::FPS_24,
            PayloadId(1),
        )
        .unwrap();
        left.available_range = Some(TickRange::try_new(Tick(0), Tick(2000)).unwrap());
        let left_id = doc.add_clip(track, left).unwrap();

        let mut right = Clip::new(
            TickRange::try_new(Tick(800), Tick(1000)).unwrap(),
            Tick(500),
            FrameRate::FPS_24,
            PayloadId(2),
        )
        .unwrap();
        right.available_range = Some(TickRange::try_new(Tick(0), Tick(2000)).unwrap());
        let right_id = doc.add_clip(track, right).unwrap();

        // ExactOnly succeeds for speed = 1.0 and covers full crossfade window [0, 1000 + 200].
        let mut history = HistoryStack::default();
        let enable =
            plan_enable_clip_time_warp_curve(&doc, left_id, TimeWarpConvertPolicy::ExactOnly)
                .unwrap();
        apply_and_record(&mut doc, &mut history, &enable);

        let ClipTimeWarp::Curve(ScalarCurveRef(warp_track)) = doc.clip(left_id).unwrap().time_warp
        else {
            panic!("expected Curve warp");
        };
        assert!(
            doc.track(warp_track)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::HIDDEN)
        );
        let curve = doc.curve_track(warp_track).unwrap();
        assert_eq!(curve.times(), &[Tick(0), Tick(1200)]);
        assert_eq!(curve.values(), &[0.0, 1200.0]);

        // Already curve-warped clip rejects re-enable.
        assert!(matches!(
            plan_enable_clip_time_warp_curve(&doc, left_id, TimeWarpConvertPolicy::Approximate),
            Err(CoreError::EditRejected(_))
        ));

        // Insert smooth speed ramp point at timeline tick 400 (preserves unfolded source time = 600).
        let before_source = doc
            .clip_source_tick_at(left_id, TickReal::from_tick(Tick(400)))
            .unwrap();
        let ramp = plan_insert_speed_ramp_point(&doc, left_id, Tick(400), true).unwrap();
        apply_and_record(&mut doc, &mut history, &ramp);
        let after_source = doc
            .clip_source_tick_at(left_id, TickReal::from_tick(Tick(400)))
            .unwrap();
        assert_eq!(before_source, after_source);
        assert_eq!(doc.curve_track(warp_track).unwrap().times().len(), 3);

        // Now subdivide the new CubicBezier span [400, 1200] at tick 800 via De Casteljau.
        let mid_before = doc
            .clip_source_tick_at(left_id, TickReal::from_tick(Tick(600)))
            .unwrap();
        let split = plan_insert_speed_ramp_point(&doc, left_id, Tick(800), true).unwrap();
        apply_and_record(&mut doc, &mut history, &split);
        let mid_after = doc
            .clip_source_tick_at(left_id, TickReal::from_tick(Tick(600)))
            .unwrap();
        assert!((mid_before.diff_f64(mid_after)).abs() < 1e-9);

        // Right clip with non-dyadic speed 0.1 over odd duration -> ExactOnly rejects, Approximate accepts!
        let mut odd = doc.clip(right_id).unwrap().clone();
        odd.time_warp = ClipTimeWarp::Linear(0.1);
        odd.duration = Tick(FLICKS_PER_SECOND + 3);
        odd.available_range = None;
        doc.replace_clip(track, right_id, odd).unwrap();
        assert!(matches!(
            plan_enable_clip_time_warp_curve(&doc, right_id, TimeWarpConvertPolicy::ExactOnly),
            Err(CoreError::EditRejected(_))
        ));
        let approx =
            plan_enable_clip_time_warp_curve(&doc, right_id, TimeWarpConvertPolicy::Approximate)
                .unwrap();
        apply_delta(&mut doc, &approx)
            .unwrap()
            .into_inner()
            .unwrap();
        assert!(matches!(
            doc.clip(right_id).unwrap().time_warp,
            ClipTimeWarp::Curve(_)
        ));
    }

    #[test]
    fn pillar3_discrete_payload_meta_quat_hemispheres_rename_and_ruler_pin() {
        let mut doc = TimelineDoc::new(DocId(808));

        // Create all test tracks upfront before recording history.
        let mut dt = DiscreteTrack::default();
        let dk = dt.insert_key(Tick(10), PayloadId(0)).unwrap();
        let dtrack = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();

        let mut qt = QuatTrack::default();
        qt.insert_hermite_key(
            Tick(0),
            [0.0, 0.0, 0.0, 1.0],
            [0.0; 4],
            [0.1, 0.0, 0.0, 0.0],
        )
        .unwrap();
        qt.insert_hermite_key(
            Tick(10),
            [0.0, 0.0, 0.0, -1.0],
            [-0.2, 0.0, 0.0, 0.0],
            [-0.3, 0.0, 0.0, 0.0],
        )
        .unwrap();
        let qtrack = doc.add_track(None, TrackKind::Quat(qt)).unwrap();

        let mtrack = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();

        let mut history = HistoryStack::default();

        // Discrete payload + kind + PayloadMetaTable.
        let d1 = plan_set_discrete_key_payload(&doc, dtrack, dk, PayloadId(1)).unwrap();
        apply_and_record(&mut doc, &mut history, &d1);
        let d2 = plan_set_discrete_kind(&doc, dtrack, DiscreteKind::Bool).unwrap();
        apply_and_record(&mut doc, &mut history, &d2);
        let meta = PayloadMeta {
            label: String::from("Enabled"),
            color_token: 3,
        };
        let meta_key = PayloadMetaKey::Track(dtrack, PayloadId(1));
        let d3 = plan_upsert_payload_meta(&doc, meta_key, meta.clone()).unwrap();
        apply_and_record(&mut doc, &mut history, &d3);
        assert_eq!(
            doc.payload_meta().resolve(dtrack, PayloadId(1)),
            Some(&meta)
        );
        let d4 = plan_remove_payload_meta(&doc, meta_key).unwrap();
        apply_and_record(&mut doc, &mut history, &d4);
        assert_eq!(doc.payload_meta().resolve(dtrack, PayloadId(1)), None);

        // Quaternion hemisphere alignment (including Hermite tangent negation).
        let align = plan_align_quat_hemispheres(&doc, qtrack).unwrap();
        apply_and_record(&mut doc, &mut history, &align);
        let TrackKind::Quat(q) = doc.track(qtrack).unwrap().kind() else {
            panic!()
        };
        assert!(quat_dot(q.quats()[0], q.quats()[1]) > 0.99);
        assert!((q.in_tangents()[1][0] - 0.2).abs() < 1e-12);
        assert!((q.out_tangents()[1][0] - 0.3).abs() < 1e-12);
        assert!(
            plan_align_quat_hemispheres(&doc, qtrack)
                .unwrap()
                .forward_ops
                .is_empty()
        );

        // Rename track (rejects empty/whitespace).
        assert!(matches!(
            plan_rename_track(&doc, dtrack, String::from("   ")),
            Err(CoreError::EditRejected(_))
        ));
        let ren = plan_rename_track(&doc, dtrack, String::from("Visibility")).unwrap();
        apply_and_record(&mut doc, &mut history, &ren);
        assert_eq!(doc.track(dtrack).unwrap().properties().name, "Visibility");

        // Marker ruler pinning (rejects non-marker tracks).
        assert!(matches!(
            plan_set_track_ruler_pinned(&doc, dtrack, true),
            Err(CoreError::TrackKindMismatch { track }) if track == dtrack
        ));
        let pin = plan_set_track_ruler_pinned(&doc, mtrack, true).unwrap();
        apply_and_record(&mut doc, &mut history, &pin);
        assert!(
            doc.track(mtrack)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::RULER_PINNED)
        );
        let unpin = plan_set_track_ruler_pinned(&doc, mtrack, false).unwrap();
        apply_and_record(&mut doc, &mut history, &unpin);
        assert!(
            !doc.track(mtrack)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::RULER_PINNED)
        );
    }

    #[test]
    fn euler_filter_pass2_preserves_staggered_unwrap_and_recalculates_auto_tangents() {
        // Staggered X keys [0, 120, 240, 360] with Y/Z aligned only at t=0 and t=30.
        let mut doc = TimelineDoc::new(DocId(809));
        let auto_key = |t: i64, v: f64| {
            key_with(
                t,
                v,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Auto,
                    ..KeyTangent::default()
                },
            )
        };
        let (tx, _) = add_curve(
            &mut doc,
            &[
                auto_key(0, 0.0),
                auto_key(10, 120.0),
                auto_key(20, 240.0),
                auto_key(30, 0.0), // wraps by -360 -> Pass 1 unwraps to 360
            ],
        );
        let (ty, _) = add_curve(&mut doc, &[auto_key(0, 0.0), auto_key(30, 0.0)]);
        let (tz, _) = add_curve(&mut doc, &[auto_key(0, 0.0), auto_key(30, 0.0)]);

        let opts = EulerFilterOptions {
            unit: AngleUnit::Degrees,
            try_coupled_branch_flip: true,
            rotation_order: Some(EulerOrder::Xyz),
        };
        let delta = plan_euler_filter(&doc, [tx, ty, tz], opts).unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();

        let cx = doc.curve_track(tx).unwrap();
        // Pass 2 must preserve Pass 1's lossless unwrap [0, 120, 240, 360].
        assert!((cx.values()[0] - 0.0).abs() < 1e-12);
        assert!((cx.values()[1] - 120.0).abs() < 1e-12);
        assert!((cx.values()[2] - 240.0).abs() < 1e-12);
        assert!((cx.values()[3] - 360.0).abs() < 1e-12);
        // Auto tangents on X must have been recalculated to match the positive +12 deg/tick ramp.
        assert!(cx.tangents()[2].out_dv > 10.0);
        assert!(cx.tangents()[3].in_dv < -10.0);

        // Also verify staggered [0, 170, 340, 350] stays untouched by Pass 2.
        let mut doc2 = TimelineDoc::new(DocId(810));
        let (sx, _) = add_curve(
            &mut doc2,
            &[
                linear(0, 0.0),
                linear(10, 170.0),
                linear(20, 340.0),
                linear(30, 350.0),
            ],
        );
        let (sy, _) = add_curve(&mut doc2, &[linear(0, 0.0), linear(30, 0.0)]);
        let (sz, _) = add_curve(&mut doc2, &[linear(0, 0.0), linear(30, 0.0)]);
        let noop = plan_euler_filter(&doc2, [sx, sy, sz], opts).unwrap();
        assert!(noop.forward_ops.is_empty());
    }

    #[test]
    fn time_warp_exact_only_rejects_large_phase_and_non_dyadic_speed_and_ramp_preserves_constant() {
        use crate::curve::{EasingDir, EasingKind, EasingSpec};

        let mut doc = TimelineDoc::new(DocId(811));
        let track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();

        // warp_phase_offset = 2^53, duration = 4 -> 2^53 + 1 loses precision in f64; ExactOnly rejects!
        let mut high_phase = Clip::new(
            TickRange::try_new(Tick(0), Tick(4)).unwrap(),
            Tick(0),
            FrameRate::FPS_24,
            PayloadId(1),
        )
        .unwrap();
        high_phase.warp_phase_offset = Tick(1i64 << 53);
        let high_id = doc.add_clip(track, high_phase).unwrap();
        assert!(matches!(
            plan_enable_clip_time_warp_curve(&doc, high_id, TimeWarpConvertPolicy::ExactOnly),
            Err(CoreError::EditRejected(_))
        ));

        // Linear(0.1) even over duration = 4 -> ExactOnly conservatively rejects!
        let mut non_dyadic = Clip::new(
            TickRange::try_new(Tick(100), Tick(4)).unwrap(),
            Tick(0),
            FrameRate::FPS_24,
            PayloadId(2),
        )
        .unwrap();
        non_dyadic.time_warp = ClipTimeWarp::Linear(0.1);
        let nd_id = doc.add_clip(track, non_dyadic).unwrap();
        assert!(matches!(
            plan_enable_clip_time_warp_curve(&doc, nd_id, TimeWarpConvertPolicy::ExactOnly),
            Err(CoreError::EditRejected(_))
        ));

        // Speed ramp insertion on Constant span preserves Constant (does not turn hold into ramp).
        let mut const_curve = CurveTrack::default();
        const_curve
            .insert_key(key_with(
                0,
                10.0,
                KeyTangent {
                    interpolation: Interpolation::Constant,
                    tangent_mode: TangentMode::Free,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        const_curve
            .insert_key(key_with(
                100,
                90.0,
                KeyTangent {
                    interpolation: Interpolation::Easing(EasingSpec {
                        kind: EasingKind::Quad,
                        dir: EasingDir::InOut,
                    }),
                    tangent_mode: TangentMode::Free,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        const_curve.insert_key(linear(200, 200.0)).unwrap();
        let warp_id = doc.add_track(None, TrackKind::Curve(const_curve)).unwrap();
        let mut c = Clip::new(
            TickRange::try_new(Tick(0), Tick(200)).unwrap(),
            Tick(0),
            FrameRate::FPS_24,
            PayloadId(3),
        )
        .unwrap();
        c.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_id));
        let track2 = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let cid = doc.add_clip(track2, c).unwrap();

        let delta = plan_insert_speed_ramp_point(&doc, cid, Tick(50), true).unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let curve = doc.curve_track(warp_id).unwrap();
        assert_eq!(curve.times(), &[Tick(0), Tick(50), Tick(100), Tick(200)]);
        assert_eq!(curve.tangents()[1].interpolation, Interpolation::Constant);
        // At t = 75 (after inserted key), curve must still hold 10.0 rather than ramping to 90.0!
        assert_eq!(
            doc.clip_source_tick_at(cid, TickReal::from_tick(Tick(75)))
                .unwrap(),
            TickReal::from_tick(Tick(10))
        );

        // Speed ramp insertion inside an Easing span is rejected cleanly.
        assert!(matches!(
            plan_insert_speed_ramp_point(&doc, cid, Tick(150), false),
            Err(CoreError::EditRejected(_))
        ));
    }

    fn quat_track_ref(doc: &TimelineDoc, id: TrackId) -> &QuatTrack {
        let TrackKind::Quat(q) = doc.track(id).unwrap().kind() else {
            panic!("expected quat track");
        };
        q
    }

    fn discrete_track_ref(doc: &TimelineDoc, id: TrackId) -> &DiscreteTrack {
        let TrackKind::Discrete(d) = doc.track(id).unwrap().kind() else {
            panic!("expected discrete track");
        };
        d
    }

    #[test]
    fn v08_insert_keys_at_tick_samples_curve_quat_and_discrete_tracks() {
        let mut doc = TimelineDoc::new(DocId(850));
        let (ct, _) = add_curve(&mut doc, &[linear(0, 0.0), linear(100, 100.0)]);
        let mut qt = QuatTrack::default();
        qt.insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
        qt.insert_key(Tick(100), [0.0, 1.0, 0.0, 0.0], QuatInterp::Slerp)
            .unwrap();
        let qtrack = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
        let empty_qtrack = doc
            .add_track(None, TrackKind::Quat(QuatTrack::default()))
            .unwrap();
        let mut dt = DiscreteTrack::default();
        dt.insert_key(Tick(10), PayloadId(42)).unwrap();
        let dtrack = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();
        let empty_dtrack = doc
            .add_track(None, TrackKind::Discrete(DiscreteTrack::default()))
            .unwrap();

        let delta = plan_insert_keys_at_tick(
            &doc,
            &[ct, ct, qtrack, empty_qtrack, dtrack, empty_dtrack],
            Tick(50),
        )
        .unwrap();
        let mut history = HistoryStack::default();
        apply_and_record(&mut doc, &mut history, &delta);

        assert_eq!(
            doc.curve_track(ct).unwrap().times(),
            &[Tick(0), Tick(50), Tick(100)]
        );
        assert!((doc.curve_track(ct).unwrap().values()[1] - 50.0).abs() < 1e-12);

        let q = quat_track_ref(&doc, qtrack);
        assert_eq!(q.times(), &[Tick(0), Tick(50), Tick(100)]);
        // Halfway slerp between identity and 180° around Y is ~90° around Y: [0, sin(45°), 0, cos(45°)].
        let s = core::f64::consts::FRAC_1_SQRT_2;
        assert!((q.quats()[1][1] - s).abs() < 1e-9);
        assert!((q.quats()[1][3] - s).abs() < 1e-9);

        let eq = quat_track_ref(&doc, empty_qtrack);
        assert_eq!(eq.times(), &[Tick(50)]);
        assert_eq!(eq.quats()[0], [0.0, 0.0, 0.0, 1.0]);

        let d = discrete_track_ref(&doc, dtrack);
        assert_eq!(d.times(), &[Tick(10), Tick(50)]);
        assert_eq!(d.payloads(), &[PayloadId(42), PayloadId(42)]);

        let ed = discrete_track_ref(&doc, empty_dtrack);
        assert_eq!(ed.times(), &[Tick(50)]);
        assert_eq!(ed.payloads(), &[PayloadId(0)]);

        // Re-inserting at the same tick produces a clean no-op.
        let noop = plan_insert_keys_at_tick(&doc, &[ct, qtrack, dtrack], Tick(50)).unwrap();
        assert!(noop.forward_ops.is_empty());

        // Locked track rejects cleanly.
        let mut props = doc.track(dtrack).unwrap().properties().clone();
        props.flags.set(TrackFlags::LOCKED, true);
        doc.set_track_properties(dtrack, props).unwrap();
        assert!(matches!(
            plan_insert_keys_at_tick(&doc, &[ct, dtrack], Tick(75)),
            Err(CoreError::LockedTrack(t)) if t == dtrack
        ));
    }

    #[test]
    fn v08_plan_auto_key_supports_off_replace_only_and_insert_or_replace() {
        let mut doc = TimelineDoc::new(DocId(851));
        let (ct, _) = add_curve(&mut doc, &[linear(10, 5.0)]);
        let mut qt = QuatTrack::default();
        qt.insert_key(Tick(10), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
        let qtrack = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
        let dtrack = doc
            .add_track(None, TrackKind::Discrete(DiscreteTrack::default()))
            .unwrap();

        let changes = [
            AutoKeyChange {
                track: ct,
                value: AutoKeyValue::Scalar(12.0),
            },
            AutoKeyChange {
                track: qtrack,
                value: AutoKeyValue::Quat([0.0, 2.0, 0.0, 0.0]), // unnormalized -> normalized
            },
            AutoKeyChange {
                track: dtrack,
                value: AutoKeyValue::Discrete(PayloadId(9)),
            },
        ];

        // 1. Off -> Ok(None).
        assert!(
            plan_auto_key(&doc, AutoKeyMode::Off, Tick(10), &changes)
                .unwrap()
                .is_none()
        );

        // 2. ReplaceOnly at Tick(20) where no track has a key -> Ok(None).
        assert!(
            plan_auto_key(&doc, AutoKeyMode::ReplaceOnly, Tick(20), &changes)
                .unwrap()
                .is_none()
        );

        // 3. ReplaceOnly at Tick(10) updates ct & qtrack, leaves empty dtrack untouched.
        let delta = plan_auto_key(&doc, AutoKeyMode::ReplaceOnly, Tick(10), &changes)
            .unwrap()
            .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        assert_eq!(doc.curve_track(ct).unwrap().values(), &[12.0]);
        assert_eq!(
            quat_track_ref(&doc, qtrack).quats()[0],
            [0.0, 1.0, 0.0, 0.0]
        );
        assert_eq!(discrete_track_ref(&doc, dtrack).times(), []);

        // 4. InsertOrReplace at Tick(20) inserts across all three tracks atomically.
        let delta2 = plan_auto_key(&doc, AutoKeyMode::InsertOrReplace, Tick(20), &changes)
            .unwrap()
            .unwrap();
        apply_delta(&mut doc, &delta2)
            .unwrap()
            .into_inner()
            .unwrap();
        assert_eq!(doc.curve_track(ct).unwrap().times(), &[Tick(10), Tick(20)]);
        assert_eq!(quat_track_ref(&doc, qtrack).times(), &[Tick(10), Tick(20)]);
        assert_eq!(discrete_track_ref(&doc, dtrack).times(), &[Tick(20)]);
        assert_eq!(discrete_track_ref(&doc, dtrack).payloads(), &[PayloadId(9)]);

        // 5. Rejects non-finite scalar, zero quat, and mismatched track kind.
        assert!(matches!(
            plan_auto_key(
                &doc,
                AutoKeyMode::InsertOrReplace,
                Tick(30),
                &[AutoKeyChange {
                    track: ct,
                    value: AutoKeyValue::Scalar(f64::NAN),
                }]
            ),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        assert!(matches!(
            plan_auto_key(
                &doc,
                AutoKeyMode::InsertOrReplace,
                Tick(30),
                &[AutoKeyChange {
                    track: qtrack,
                    value: AutoKeyValue::Quat([0.0; 4]),
                }]
            ),
            Err(CoreError::InvalidQuaternion)
        ));
        assert!(matches!(
            plan_auto_key(
                &doc,
                AutoKeyMode::InsertOrReplace,
                Tick(30),
                &[AutoKeyChange {
                    track: dtrack,
                    value: AutoKeyValue::Scalar(1.0),
                }]
            ),
            Err(CoreError::TrackKindMismatch { track }) if track == dtrack
        ));
    }

    #[test]
    fn v08_plan_time_extend_shifts_strict_sides_validates_locks_overflow_and_collisions() {
        let mut doc = TimelineDoc::new(DocId(852));
        let (ct, _) = add_curve(
            &mut doc,
            &[
                linear(0, 0.0),
                linear(10, 10.0),
                linear(20, 20.0),
                linear(30, 30.0),
            ],
        );
        let mut qt = QuatTrack::default();
        qt.insert_hermite_key(
            Tick(0),
            [0.0, 0.0, 0.0, 1.0],
            [0.0; 4],
            [0.1, 0.0, 0.0, 0.0],
        )
        .unwrap();
        qt.insert_hermite_key(Tick(10), [0.0, 0.0, 0.0, 1.0], [0.0; 4], [0.0; 4])
            .unwrap();
        qt.insert_hermite_key(Tick(20), [0.0, 1.0, 0.0, 0.0], [0.0; 4], [0.0; 4])
            .unwrap();
        let qtrack = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
        let mut dt = DiscreteTrack::default();
        dt.insert_key(Tick(0), PayloadId(1)).unwrap();
        dt.insert_key(Tick(10), PayloadId(2)).unwrap();
        dt.insert_key(Tick(20), PayloadId(3)).unwrap();
        let dtrack = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();

        let tracks = [ct, qtrack, dtrack];
        let mut history = HistoryStack::default();

        // 1. Right side expand (+15): keys strictly > 10 move, key AT pivot 10 stays stationary!
        let expand = plan_time_extend(
            &doc,
            TimeExtend::new(Tick(10), TimeExtendSide::Right, Tick(15)),
            &tracks,
        )
        .unwrap();
        apply_and_record(&mut doc, &mut history, &expand);
        assert_eq!(
            doc.curve_track(ct).unwrap().times(),
            &[Tick(0), Tick(10), Tick(35), Tick(45)]
        );
        assert_eq!(
            quat_track_ref(&doc, qtrack).times(),
            &[Tick(0), Tick(10), Tick(35)]
        );
        assert_eq!(
            discrete_track_ref(&doc, dtrack).times(),
            &[Tick(0), Tick(10), Tick(35)]
        );

        // 2. Right side contract (-10): safe without hitting pivot 10 -> [0, 10, 25, 35].
        let contract = plan_time_extend(
            &doc,
            TimeExtend::new(Tick(10), TimeExtendSide::Right, Tick(-10)),
            &tracks,
        )
        .unwrap();
        apply_and_record(&mut doc, &mut history, &contract);
        assert_eq!(
            doc.curve_track(ct).unwrap().times(),
            &[Tick(0), Tick(10), Tick(25), Tick(35)]
        );
        assert_eq!(
            discrete_track_ref(&doc, dtrack).times(),
            &[Tick(0), Tick(10), Tick(25)]
        );

        // 3. Collision with stationary pivot key (25 - 15 = 10) rejected cleanly.
        assert!(matches!(
            plan_time_extend(
                &doc,
                TimeExtend::new(Tick(10), TimeExtendSide::Right, Tick(-15)),
                &tracks,
            ),
            Err(CoreError::EditRejected(_))
        ));

        // 4. Left side shift (-5): key strictly < 10 moves to -5, pivot 10 stays at 10.
        let left = plan_time_extend(
            &doc,
            TimeExtend::new(Tick(10), TimeExtendSide::Left, Tick(-5)),
            &tracks,
        )
        .unwrap();
        apply_and_record(&mut doc, &mut history, &left);
        assert_eq!(
            doc.curve_track(ct).unwrap().times(),
            &[Tick(-5), Tick(10), Tick(25), Tick(35)]
        );

        // 5. Overflow rejected cleanly.
        assert_eq!(
            plan_time_extend(
                &doc,
                TimeExtend::new(Tick(10), TimeExtendSide::Right, Tick::MAX),
                &tracks,
            )
            .unwrap_err(),
            CoreError::ArithmeticOverflow
        );

        // 6. delta == 0 still validates locks before returning empty delta!
        let noop = plan_time_extend(
            &doc,
            TimeExtend::new(Tick(10), TimeExtendSide::Right, Tick::ZERO),
            &tracks,
        )
        .unwrap();
        assert!(noop.forward_ops.is_empty());

        let mut props = doc.track(qtrack).unwrap().properties().clone();
        props.flags.set(TrackFlags::LOCKED, true);
        doc.set_track_properties(qtrack, props).unwrap();
        assert_eq!(
            plan_time_extend(
                &doc,
                TimeExtend::new(Tick(10), TimeExtendSide::Right, Tick::ZERO),
                &tracks,
            )
            .unwrap_err(),
            CoreError::LockedTrack(qtrack)
        );
    }
}
