//! Transaction planners for authoring keys on scalar, quaternion, and discrete tracks.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::curve::{Interpolation, QuatInterp, TangentMode};
use crate::error::{CoreError, Result};
use crate::eval::evaluate_curve_at;
use crate::id::{DocId, KeyId, PayloadId, TrackId};
use crate::model::preview::{
    BreakdownKnot, KeyCollisionPolicy, TangentRecalc, merge_curve_knot, reverse_curve_key,
    validate_breakdown_factor, validate_curve_key,
};
use crate::model::{CurveKey, CurveTrack, DiscreteTrack, QuatTrack, TimelineDoc, TrackKind};
use crate::time::{FrameRate, Tick, Timebase};
use crate::transaction::{EditDelta, EditOp, EditOutcome};

use super::selection::SelectionSet;
mod fields;
#[path = "ops_v08.rs"]
mod ops_v08;
pub use super::property::plan_set_compound_values;
pub use fields::*;
pub use ops_v08::*;

/// A quaternion key's authored data, separate from its track-local handle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuatKey {
    pub tick: Tick,
    pub quat: [f64; 4],
    pub interp: QuatInterp,
    pub in_tangent: [f64; 4],
    pub out_tangent: [f64; 4],
}

impl QuatKey {
    pub(crate) fn reflect(&mut self, previous: Self) {
        self.interp = previous.interp;
        (self.in_tangent, self.out_tangent) =
            (self.out_tangent.map(|v| -v), self.in_tangent.map(|v| -v));
    }
}

/// A discrete key's authored data, separate from its track-local handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiscreteKey {
    pub tick: Tick,
    pub payload: PayloadId,
}

/// Copied keys and their source handles, grouped by track kind.
#[derive(Clone, Debug, PartialEq)]
pub enum ClipboardTrack {
    Curve {
        track: TrackId,
        anchor_value: f64,
        keys: Vec<(KeyId, CurveKey)>,
    },
    Quat {
        track: TrackId,
        keys: Vec<(KeyId, QuatKey)>,
    },
    Discrete {
        track: TrackId,
        keys: Vec<(KeyId, DiscreteKey)>,
    },
}

/// A clipboard independent of its source document's lifetime and current history head.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyClipboard {
    pub source_doc_id: DocId,
    pub source_instance: crate::InstanceId,
    pub anchor_tick: Tick,
    pub tracks: Vec<ClipboardTrack>,
}

/// Where to place the clipboard in canonical ticks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PasteTimeMode {
    #[default]
    Absolute,
    AtPlayhead(Tick),
    Offset(Tick),
}

/// How to shift scalar values. Quaternion and discrete samples retain their payloads.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PasteValueMode {
    #[default]
    Absolute,
    /// Aligns each copied curve's anchor value with the committed curve at the pasted anchor.
    RelativeToTrackAtTarget,
    Additive(f64),
}

/// How clipboard source tracks resolve to destination tracks of the same kind.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TrackMapping<'a> {
    /// Uses source handles within the same runtime document instance.
    #[default]
    SameTracks,
    /// Source and destination pairs. Every copied track must appear exactly once as a source.
    ExplicitMap(&'a [(TrackId, TrackId)]),
    SingleTargetTrack(TrackId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PasteOptions<'a> {
    pub time_mode: PasteTimeMode,
    pub value_mode: PasteValueMode,
    pub track_mapping: TrackMapping<'a>,
    pub collision_policy: KeyCollisionPolicy,
    pub reverse_time: bool,
    pub mirror_value: bool,
    pub mirror_pivot: Option<f64>,
    pub target_tracks: Option<Vec<TrackId>>,
    pub value_offset: f64,
    pub value_scale: f64,
}

impl Default for PasteOptions<'_> {
    fn default() -> Self {
        Self {
            time_mode: PasteTimeMode::default(),
            value_mode: PasteValueMode::default(),
            track_mapping: TrackMapping::default(),
            collision_policy: KeyCollisionPolicy::default(),
            reverse_time: false,
            mirror_value: false,
            mirror_pivot: None,
            target_tracks: None,
            value_offset: 0.0,
            value_scale: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MirrorAxis {
    Time(Tick),
    Value(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QuantizeGrid {
    FrameRate(FrameRate),
    MusicalSubdivision { beats_per_step: f64 },
    TickStep(Tick),
}

/// Copies selected keys in track and tick order. The earliest copied tick is the common anchor,
/// and each curve is sampled at that tick for the relative paste baseline.
pub fn plan_copy_keys(doc: &TimelineDoc, selection: &SelectionSet) -> Result<KeyClipboard> {
    let selection = selected_indices(doc, selection)?;
    let mut anchor = None;
    for (&track, indices) in &selection {
        let tick = key_track(doc, track)?.layout().0[indices[0]];
        anchor = Some(anchor.map_or(tick, |current: Tick| current.min(tick)));
    }
    let anchor_tick = anchor.unwrap_or(Tick::ZERO);
    let mut tracks = Vec::with_capacity(selection.len());
    for (track, indices) in selection {
        let source = key_track(doc, track)?;
        let (_, ids) = source.layout();
        tracks.push(match source {
            KeyTrack::Curve(curve) => ClipboardTrack::Curve {
                track,
                anchor_value: evaluate_curve_at(doc, track, anchor_tick.into(), None)?,
                keys: indices
                    .into_iter()
                    .map(|i| (ids[i], curve_key(curve, i)))
                    .collect(),
            },
            KeyTrack::Quat(quats) => ClipboardTrack::Quat {
                track,
                keys: indices
                    .into_iter()
                    .map(|i| (ids[i], quat_key(quats, i)))
                    .collect(),
            },
            KeyTrack::Discrete(discrete) => ClipboardTrack::Discrete {
                track,
                keys: indices
                    .into_iter()
                    .map(|i| (ids[i], discrete_key(discrete, i)))
                    .collect(),
            },
        });
    }
    Ok(KeyClipboard {
        source_doc_id: doc.doc_id(),
        source_instance: doc.instance_id(),
        anchor_tick,
        tracks,
    })
}

/// Plans a paste against committed keys, retaining destination handles at occupied ticks.
/// Only a live source on the same runtime track can redirect the initiating selection.
/// Input order breaks ties between pasted keys.
#[allow(
    clippy::needless_pass_by_value,
    reason = "public signature takes PasteOptions by value for API compatibility"
)]
pub fn plan_paste_keys(
    doc: &TimelineDoc,
    clipboard: &KeyClipboard,
    options: PasteOptions<'_>,
) -> Result<EditOutcome> {
    let uses_same_tracks =
        options.target_tracks.is_none() && options.track_mapping == TrackMapping::SameTracks;
    if uses_same_tracks && clipboard.source_doc_id != doc.doc_id() {
        return Err(CoreError::DocumentMismatch {
            expected: doc.doc_id(),
            actual: clipboard.source_doc_id,
        });
    }
    if uses_same_tracks && clipboard.source_instance != doc.instance_id() {
        return Err(CoreError::EditRejected(
            "same-track paste requires the source document instance",
        ));
    }
    if let Some(ref targets) = options.target_tracks
        && targets.len() != clipboard.tracks.len()
    {
        return Err(CoreError::EditRejected(
            "target_tracks length must match clipboard track count",
        ));
    }
    if let PasteValueMode::Additive(value) = options.value_mode {
        finite(value, "paste value offset")?;
    }
    finite(options.value_offset, "paste value offset")?;
    finite(options.value_scale, "paste value scale")?;
    if let Some(pivot) = options.mirror_pivot {
        finite(pivot, "paste mirror pivot")?;
    }
    let offset = match options.time_mode {
        PasteTimeMode::Absolute => 0,
        PasteTimeMode::AtPlayhead(tick) => tick.diff_i128(clipboard.anchor_tick),
        PasteTimeMode::Offset(tick) => i128::from(tick.0),
    };
    let reverse_bounds = if options.reverse_time {
        let mut min_tick: Option<Tick> = None;
        let mut max_tick: Option<Tick> = None;
        for source in &clipboard.tracks {
            let (first, last) = match source {
                ClipboardTrack::Curve { keys, .. } => (
                    keys.first().map(|(_, k)| k.tick),
                    keys.last().map(|(_, k)| k.tick),
                ),
                ClipboardTrack::Quat { keys, .. } => (
                    keys.first().map(|(_, k)| k.tick),
                    keys.last().map(|(_, k)| k.tick),
                ),
                ClipboardTrack::Discrete { keys, .. } => (
                    keys.first().map(|(_, k)| k.tick),
                    keys.last().map(|(_, k)| k.tick),
                ),
            };
            if let Some(t) = first {
                min_tick = Some(min_tick.map_or(t, |cur| cur.min(t)));
            }
            if let Some(t) = last {
                max_tick = Some(max_tick.map_or(t, |cur| cur.max(t)));
            }
        }
        min_tick.zip(max_tick)
    } else {
        None
    };

    let mut incoming = BTreeMap::<TrackId, Vec<PastedKey>>::new();
    for (track_idx, source) in clipboard.tracks.iter().enumerate() {
        let source_id = match source {
            ClipboardTrack::Curve { track, .. }
            | ClipboardTrack::Quat { track, .. }
            | ClipboardTrack::Discrete { track, .. } => *track,
        };
        let target = if let Some(ref targets) = options.target_tracks {
            targets[track_idx]
        } else {
            resolve_mapping(options.track_mapping, source_id)?
        };
        let view = key_track(doc, target)?;
        if options.target_tracks.is_some() {
            doc.ensure_track_editable(target)?;
        }
        validate_collision_policy(view, options.collision_policy)?;
        let output = incoming.entry(target).or_default();
        let same_track = clipboard.source_instance == doc.instance_id()
            && clipboard.source_doc_id == doc.doc_id()
            && source_id == target;
        let pasted = |source, sample| PastedKey {
            source,
            same_track,
            sample,
        };
        match (source, view) {
            (
                ClipboardTrack::Curve {
                    keys, anchor_value, ..
                },
                KeyTrack::Curve(_),
            ) => {
                let mut effective_anchor = if options.reverse_time
                    && let Some(&(_, last_orig)) = keys.last()
                {
                    let prev_orig = keys.len().checked_sub(2).map(|i| keys[i].1);
                    reverse_curve_key(last_orig, prev_orig).value
                } else {
                    *anchor_value
                };
                let mirror_pivot = if options.mirror_value {
                    Some(if let Some(p) = options.mirror_pivot {
                        p
                    } else {
                        let mut lo = f64::INFINITY;
                        let mut hi = f64::NEG_INFINITY;
                        for &(_, k) in keys {
                            lo = lo.min(k.value);
                            hi = hi.max(k.value);
                            if let Some(pv) = k.pre_value {
                                lo = lo.min(pv);
                                hi = hi.max(pv);
                            }
                        }
                        if lo.is_finite() && hi.is_finite() {
                            lo + 0.5 * (hi - lo)
                        } else {
                            0.0
                        }
                    })
                } else {
                    None
                };
                if let Some(pivot) = mirror_pivot {
                    effective_anchor = libm::fma(2.0, pivot, -effective_anchor);
                }
                let scale_active = options.value_scale.to_bits() != 1.0_f64.to_bits();
                if scale_active {
                    effective_anchor *= options.value_scale;
                }
                let mode_shift = match options.value_mode {
                    PasteValueMode::Absolute => 0.0,
                    PasteValueMode::Additive(value) => value,
                    PasteValueMode::RelativeToTrackAtTarget => {
                        let anchor = offset_tick(clipboard.anchor_tick, offset)?;
                        evaluate_curve_at(doc, target, anchor.into(), None)? - effective_anchor
                    }
                };
                let shift = mode_shift + options.value_offset;
                finite(shift, "paste value offset")?;

                let mut previous_orig: Option<CurveKey> = None;
                for &(id, orig_key) in keys {
                    let mut key = if options.reverse_time {
                        let mut reversed = reverse_curve_key(orig_key, previous_orig);
                        if orig_key.pre_value.is_none()
                            && reversed.pre_value == Some(reversed.value)
                        {
                            reversed.pre_value = None;
                        }
                        reversed
                    } else {
                        orig_key
                    };
                    previous_orig = Some(orig_key);

                    if let Some(pivot) = mirror_pivot {
                        key.value = libm::fma(2.0, pivot, -key.value);
                        key.pre_value = key.pre_value.map(|v| libm::fma(2.0, pivot, -v));
                        key.tangent.in_dv = -key.tangent.in_dv;
                        key.tangent.out_dv = -key.tangent.out_dv;
                    }
                    if scale_active {
                        key.value *= options.value_scale;
                        key.pre_value = key.pre_value.map(|v| v * options.value_scale);
                        key.tangent.in_dv *= options.value_scale;
                        key.tangent.out_dv *= options.value_scale;
                    }
                    if shift != 0.0 {
                        key.value += shift;
                        key.pre_value = key.pre_value.map(|value| value + shift);
                    }
                    validate_curve_key(key)?;
                    output.push(pasted(id, KeySample::Curve(key)));
                }
            }
            (ClipboardTrack::Quat { keys, .. }, KeyTrack::Quat(_)) => {
                let mut previous = keys.last().map(|&(_, k)| k);
                for &(id, mut key) in keys {
                    let orig = key;
                    if options.reverse_time
                        && let Some(prev) = previous
                    {
                        key.reflect(prev);
                    }
                    previous = Some(orig);
                    output.push(pasted(id, KeySample::Quat(key)));
                }
            }
            (ClipboardTrack::Discrete { keys, .. }, KeyTrack::Discrete(_)) => {
                output.extend(
                    keys.iter()
                        .map(|&(id, key)| pasted(id, KeySample::Discrete(key))),
                );
            }
            _ => return Err(CoreError::TrackKindMismatch { track: target }),
        }
    }

    let mut delta = EditDelta::new(doc, Vec::new());
    for (track, mut keys) in incoming {
        for key in &mut keys {
            let new_tick = if let Some((min_t, max_t)) = reverse_bounds {
                let rev_delta = max_t.diff_i128(key.sample.tick()) + offset;
                offset_tick(min_t, rev_delta)?
            } else {
                offset_tick(key.sample.tick(), offset)?
            };
            key.sample = key.sample.at_tick(new_tick);
        }
        keys.sort_by_key(|key| key.sample.tick());
        paste_track(&mut delta, doc, track, &keys, options.collision_policy)?;
    }
    delta
        .selection
        .initiating_view
        .sort_by_key(|&(track, source, _)| (track, source));
    delta
        .selection
        .initiating_view
        .dedup_by_key(|(track, source, _)| (*track, *source));
    Ok(edit_outcome(delta))
}

/// Duplicates the selected keys in their original tracks at a signed tick offset.
pub fn plan_duplicate_keys(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    offset: Tick,
    collision_policy: KeyCollisionPolicy,
) -> Result<EditOutcome> {
    plan_paste_keys(
        doc,
        &plan_copy_keys(doc, selection)?,
        PasteOptions {
            time_mode: PasteTimeMode::Offset(offset),
            collision_policy,
            ..PasteOptions::default()
        },
    )
}

/// Duplicates the selected keys at a signed `(delta_ticks, delta_value)` offset while
/// protecting every original source key from being overwritten by a colliding copy.
pub fn plan_duplicate_keys_offset(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    delta_ticks: i128,
    delta_value: f64,
    collision_policy: KeyCollisionPolicy,
) -> Result<EditOutcome> {
    if !delta_value.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("duplicate delta_value"));
    }
    plan_duplicate_keys_with_track_offsets(
        doc,
        selection,
        delta_ticks,
        |_| delta_value,
        collision_policy,
    )
}

/// Duplicates the selected keys at a signed `delta_ticks` offset with a per-track raw
/// scalar value offset, protecting all original source keys and using O(k) sparse key ID
/// prediction without cloning full tracks.
pub(crate) fn plan_duplicate_keys_with_track_offsets(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    delta_ticks: i128,
    mut value_offset_for: impl FnMut(TrackId) -> f64,
    collision_policy: KeyCollisionPolicy,
) -> Result<EditOutcome> {
    if delta_ticks == 0 {
        return Ok(EditOutcome::NoChange);
    }
    let copied = plan_copy_keys(doc, selection)?;
    if copied.tracks.is_empty() {
        return Ok(EditOutcome::NoChange);
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    for group in &copied.tracks {
        let track = match group {
            ClipboardTrack::Curve { track, .. }
            | ClipboardTrack::Quat { track, .. }
            | ClipboardTrack::Discrete { track, .. } => *track,
        };
        doc.ensure_track_editable(track)?;
        let view = key_track(doc, track)?;
        validate_collision_policy(view, collision_policy)?;
        let existing_times = view.layout().0;
        let mut source_ticks = Vec::new();
        let mut incoming = Vec::new();
        match group {
            ClipboardTrack::Curve { keys, .. } => {
                let delta_value = value_offset_for(track);
                if !delta_value.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("duplicate delta_value"));
                }
                source_ticks.extend(keys.iter().map(|(_, k)| k.tick));
                source_ticks.sort_unstable();
                incoming.reserve(keys.len());
                for &(id, mut key) in keys {
                    let new_tick = offset_tick(key.tick, delta_ticks)?;
                    if source_ticks.binary_search(&new_tick).is_ok() {
                        if collision_policy == KeyCollisionPolicy::Reject {
                            return Err(coincident());
                        }
                        continue;
                    }
                    if collision_policy == KeyCollisionPolicy::KeepExisting
                        && existing_times.binary_search(&new_tick).is_ok()
                    {
                        continue;
                    }
                    key.tick = new_tick;
                    if delta_value != 0.0 {
                        key.value += delta_value;
                        if let Some(pre) = key.pre_value.as_mut() {
                            *pre += delta_value;
                        }
                    }
                    validate_curve_key(key)?;
                    incoming.push(PastedKey {
                        source: id,
                        same_track: true,
                        sample: KeySample::Curve(key),
                    });
                }
            }
            ClipboardTrack::Quat { keys, .. } => {
                source_ticks.extend(keys.iter().map(|(_, k)| k.tick));
                source_ticks.sort_unstable();
                incoming.reserve(keys.len());
                for &(id, mut key) in keys {
                    let new_tick = offset_tick(key.tick, delta_ticks)?;
                    if source_ticks.binary_search(&new_tick).is_ok() {
                        if collision_policy == KeyCollisionPolicy::Reject {
                            return Err(coincident());
                        }
                        continue;
                    }
                    if collision_policy == KeyCollisionPolicy::KeepExisting
                        && existing_times.binary_search(&new_tick).is_ok()
                    {
                        continue;
                    }
                    key.tick = new_tick;
                    incoming.push(PastedKey {
                        source: id,
                        same_track: true,
                        sample: KeySample::Quat(key),
                    });
                }
            }
            ClipboardTrack::Discrete { keys, .. } => {
                source_ticks.extend(keys.iter().map(|(_, k)| k.tick));
                source_ticks.sort_unstable();
                incoming.reserve(keys.len());
                for &(id, mut key) in keys {
                    let new_tick = offset_tick(key.tick, delta_ticks)?;
                    if source_ticks.binary_search(&new_tick).is_ok() {
                        if collision_policy == KeyCollisionPolicy::Reject {
                            return Err(coincident());
                        }
                        continue;
                    }
                    if collision_policy == KeyCollisionPolicy::KeepExisting
                        && existing_times.binary_search(&new_tick).is_ok()
                    {
                        continue;
                    }
                    key.tick = new_tick;
                    incoming.push(PastedKey {
                        source: id,
                        same_track: true,
                        sample: KeySample::Discrete(key),
                    });
                }
            }
        }
        if incoming.is_empty() {
            continue;
        }
        incoming.sort_by_key(|key| key.sample.tick());
        duplicate_track_sparse(&mut delta, doc, track, view, &incoming, collision_policy)?;
    }
    Ok(edit_outcome(delta))
}

fn duplicate_track_sparse(
    delta: &mut EditDelta,
    doc: &TimelineDoc,
    track: TrackId,
    original: KeyTrack<'_>,
    incoming: &[PastedKey],
    policy: KeyCollisionPolicy,
) -> Result<()> {
    let (times, ids) = original.layout();
    let before = delta.forward_ops.len();
    let mut inserted_count = 0usize;
    for group in incoming.chunk_by(|a, b| a.sample.tick() == b.sample.tick()) {
        let first = group[0].sample;
        let last = group[group.len() - 1].sample;
        let existing = times
            .binary_search(&first.tick())
            .ok()
            .map(|i| (ids[i], original.at(i)));
        let collision = existing.is_some() || group.len() > 1;
        let key = match policy {
            KeyCollisionPolicy::Reject if collision => return Err(coincident()),
            KeyCollisionPolicy::KeepExisting if existing.is_some() => continue,
            KeyCollisionPolicy::KeepExisting => first,
            KeyCollisionPolicy::DualValuedKnot if collision => {
                let combined = combine(existing.map_or(first, |(_, key)| key), last);
                if let KeySample::Curve(ck) = combined {
                    validate_curve_key(ck)?;
                }
                combined
            }
            _ => last,
        };
        let id = if let Some((id, old)) = existing {
            if old != key {
                delta.forward_ops.push(key.edit_op(track, Some(id)));
            }
            id
        } else {
            let next_id = original
                .peek_next_key_at(inserted_count)
                .ok_or(CoreError::ArithmeticOverflow)?;
            inserted_count += 1;
            delta.forward_ops.push(key.edit_op(track, None));
            next_id
        };
        delta.selection.replace_initiating_keys.push((track, id));
    }
    note_dirty(doc, delta, track, before)
}

/// Inserts a shape-preserving key via De Casteljau subdivision on an authored cubic Bézier span.
pub fn plan_insert_bezier_key_on_span(
    doc: &TimelineDoc,
    track: TrackId,
    left_key: KeyId,
    right_key: KeyId,
    at: Tick,
) -> Result<EditOutcome> {
    doc.ensure_track_editable(track)?;
    let curve = doc.curve_track(track)?;
    let left_idx = curve
        .dense_index(left_key)
        .ok_or(CoreError::InvalidHandle("left key"))?;
    let right_idx = curve
        .dense_index(right_key)
        .ok_or(CoreError::InvalidHandle("right key"))?;
    if left_idx + 1 != right_idx {
        return Err(CoreError::EditRejected("curve span is no longer adjacent"));
    }
    let mut left = curve
        .key(left_key)
        .ok_or(CoreError::InvalidHandle("left key"))?;
    let mut right = curve
        .key(right_key)
        .ok_or(CoreError::InvalidHandle("right key"))?;
    let right_in_val = right.pre_value.unwrap_or(right.value);
    let split = crate::curve::insert_breakdown_span(
        left.tick,
        left.value,
        &left.tangent,
        right.tick,
        right_in_val,
        &right.tangent,
        at,
    )
    .ok_or(CoreError::EditRejected(
        "span is not a subdivisible cubic bezier",
    ))?;
    // Preserve outer linear extrapolation when it depended on the old endpoint-to-neighbor chord.
    if left_idx == 0
        && curve.pre_extrapolation == crate::curve::Extrapolation::Linear
        && left.tangent.in_dt == 0.0
    {
        let slope = crate::curve::extrapolation_endpoint_slope(
            None,
            (left.tick, left.value),
            (right.tick, right_in_val),
        );
        if slope.is_finite() {
            left.tangent.in_dt = -1.0;
            left.tangent.in_dv = -slope;
            left.tangent.tangent_mode = TangentMode::Free;
        }
    }
    if right_idx + 1 == curve.times().len()
        && curve.post_extrapolation == crate::curve::Extrapolation::Linear
        && right.tangent.out_dt == 0.0
    {
        let slope = crate::curve::extrapolation_endpoint_slope(
            None,
            (left.tick, left.value),
            (right.tick, right_in_val),
        );
        if slope.is_finite() {
            right.tangent.out_dt = 1.0;
            right.tangent.out_dv = slope;
            right.tangent.tangent_mode = TangentMode::Free;
        }
    }
    left.tangent.out_dt = split.left_out_handle.0;
    left.tangent.out_dv = split.left_out_handle.1;
    left.tangent.tangent_mode = match left.tangent.tangent_mode {
        TangentMode::Free | TangentMode::Vector => TangentMode::Free,
        _ => TangentMode::Aligned,
    };
    left.tangent
        .flags
        .set(crate::curve::TangentFlags::WEIGHTED, true);
    left.tangent
        .flags
        .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
    right.tangent.in_dt = split.right_in_handle.0;
    right.tangent.in_dv = split.right_in_handle.1;
    right.tangent.tangent_mode = match right.tangent.tangent_mode {
        TangentMode::Free | TangentMode::Vector => TangentMode::Free,
        _ => TangentMode::Aligned,
    };
    right
        .tangent
        .flags
        .set(crate::curve::TangentFlags::WEIGHTED, true);
    right
        .tangent
        .flags
        .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
    let inserted = CurveKey::new(
        at,
        split.value,
        crate::curve::KeyTangent {
            in_dt: split.in_handle.0,
            in_dv: split.in_handle.1,
            out_dt: split.out_handle.0,
            out_dv: split.out_handle.1,
            interpolation: crate::curve::Interpolation::CubicBezier,
            tangent_mode: TangentMode::Aligned,
            flags: crate::curve::TangentFlags::WEIGHTED,
        },
    );
    let mut delta = EditDelta::new(
        doc,
        alloc::vec![
            EditOp::UpdateCurveKeys {
                track,
                changes: alloc::vec![(left_key, left), (right_key, right)],
            },
            EditOp::InsertCurveKey {
                track,
                key: inserted,
            },
        ],
    );
    delta.dirty_tracks.push(track);
    Ok(edit_outcome(delta))
}

/// Move the leading edge first so adjacent selected keys can occupy vacated ticks.
pub(super) fn nudge_keys(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    offset: Tick,
) -> Result<EditDelta> {
    let mut delta = EditDelta::new(doc, Vec::new());
    for (track, indices) in selected_indices(doc, selection)? {
        doc.ensure_track_editable(track)?;
        let view = key_track(doc, track)?;
        let (times, ids) = view.layout();
        let mut changes = Vec::new();
        let first = delta.forward_ops.len();
        for &i in &indices {
            let tick = times[i]
                .checked_add(offset)
                .ok_or(CoreError::ArithmeticOverflow)?;
            if let Ok(j) = times.binary_search(&tick)
                && indices.binary_search(&j).is_err()
            {
                return Err(coincident());
            }
            let sample = view.at(i).at_tick(tick);
            if let KeySample::Curve(key) = sample {
                changes.push((ids[i], key));
            } else {
                delta.forward_ops.push(sample.edit_op(track, Some(ids[i])));
            }
        }
        if changes.is_empty() {
            if offset > Tick::ZERO {
                delta.forward_ops[first..].reverse();
            }
        } else {
            delta
                .forward_ops
                .push(EditOp::UpdateCurveKeys { track, changes });
        }
        delta.dirty_tracks.push(track);
    }
    Ok(delta)
}

/// Mirrors selected keys. Time reflection moves interpolation from the preceding selected key
/// onto the reflected key. Scalar knots are right-continuous after reflection, including at the
/// pivot, where the original left limit becomes the exact value. A preceding constant span
/// supplies that limit at its right endpoint. A time collision with an unselected key is
/// rejected. Value reflection requires a scalar curve selection.
pub fn plan_mirror_keys(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    axis: MirrorAxis,
) -> Result<EditOutcome> {
    if let MirrorAxis::Value(pivot) = axis {
        finite(pivot, "mirror value pivot")?;
    }
    plan_transform(
        doc,
        selection,
        KeyCollisionPolicy::Reject,
        |track, key, previous| match (axis, key) {
            (MirrorAxis::Time(pivot), mut key) => {
                let tick = offset_tick(pivot, pivot.diff_i128(key.tick()))?;
                match &mut key {
                    KeySample::Curve(key) => {
                        let mut mirrored =
                            reverse_curve_key(*key, previous.and_then(KeySample::curve));
                        if key.pre_value.is_none() && mirrored.pre_value == Some(mirrored.value) {
                            mirrored.pre_value = None;
                        }
                        *key = mirrored;
                    }
                    KeySample::Quat(key) => {
                        if let Some(KeySample::Quat(previous)) = previous {
                            key.reflect(previous);
                        }
                    }
                    KeySample::Discrete(_) => {}
                }
                Ok(key.at_tick(tick))
            }
            (MirrorAxis::Value(pivot), KeySample::Curve(mut key)) => {
                key.value = libm::fma(2.0, pivot, -key.value);
                key.pre_value = key.pre_value.map(|value| libm::fma(2.0, pivot, -value));
                key.tangent.in_dv = -key.tangent.in_dv;
                key.tangent.out_dv = -key.tangent.out_dv;
                Ok(KeySample::Curve(key))
            }
            (MirrorAxis::Value(_), _) => Err(CoreError::TrackKindMismatch { track }),
        },
    )
}

/// Rounds the selected keys to the requested grid, resolving coincidences within each track.
/// Frame and tick ties round away from zero. Musical grid ties choose the earlier grid point.
pub fn plan_quantize_keys(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    grid: QuantizeGrid,
    collision_policy: KeyCollisionPolicy,
) -> Result<EditOutcome> {
    match grid {
        QuantizeGrid::TickStep(step) if step <= Tick::ZERO => {
            return Err(CoreError::NonFiniteOrOutOfDomain("quantize tick step"));
        }
        QuantizeGrid::MusicalSubdivision { beats_per_step }
            if !beats_per_step.is_finite() || beats_per_step <= 0.0 =>
        {
            return Err(CoreError::NonFiniteOrOutOfDomain(
                "musical grid subdivision",
            ));
        }
        _ => {}
    }
    plan_transform(doc, selection, collision_policy, |_, key, _| {
        Ok(key.at_tick(quantized_tick(doc.timebase(), key.tick(), grid)?))
    })
}

/// Sets interpolation or tangent mode on selected curve keys. Recalculation reaches the ends
/// of affected continuous-acceleration chains and includes the selected keys' local neighbors.
pub fn plan_set_key_tangents(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    interp: Option<Interpolation>,
    tangent_mode: Option<TangentMode>,
    recalc_neighbors: bool,
) -> Result<EditOutcome> {
    let mut delta = EditDelta::new(doc, Vec::new());
    let mut scratch = TangentRecalc::default();
    for (track, indices) in selected_indices(doc, selection)? {
        let curve = doc.curve_track(track)?;
        let mut keys = curve_keys(curve);
        for &index in &indices {
            let tangent = &mut keys[index].tangent;
            tangent.interpolation = interp.unwrap_or(tangent.interpolation);
            tangent.tangent_mode = tangent_mode.unwrap_or(tangent.tangent_mode);
            if tangent.tangent_mode != TangentMode::Aligned {
                tangent
                    .flags
                    .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
            }
        }
        if recalc_neighbors {
            scratch.run(&mut keys, indices, curve.smooth_mode, curve.cyclic_handles)?;
        }
        plan_curve_values(doc, &mut delta, track, curve, &keys, None)?;
    }
    Ok(edit_outcome(delta))
}

/// Blends the immediate surrounding values into `at_tick` as one atomic edit. Each curve
/// needs a key strictly on either side, including when replacing the value of an existing knot.
/// The existing incoming branch is retained and finite factors may overshoot either neighbor.
pub fn plan_breakdown_tween(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    at_tick: Tick,
    factor: f64,
    tangent_mode: Option<TangentMode>,
) -> Result<EditOutcome> {
    validate_breakdown_factor(factor)?;
    let mut delta = EditDelta::new(doc, Vec::new());
    let mut scratch = TangentRecalc::default();
    for track in tracks.iter().copied().collect::<BTreeSet<_>>() {
        let curve = doc.curve_track(track)?;
        let tween = BreakdownKnot::new(curve, at_tick, tangent_mode)?;
        let mut keys = curve_keys(curve);
        tween.apply(&mut keys, factor, &mut scratch)?;
        plan_curve_values(doc, &mut delta, track, curve, &keys, tween.inserted_index())?;
    }
    Ok(edit_outcome(delta))
}

fn resolve_mapping(mapping: TrackMapping<'_>, source: TrackId) -> Result<TrackId> {
    match mapping {
        TrackMapping::SameTracks => Ok(source),
        TrackMapping::SingleTargetTrack(target) => Ok(target),
        TrackMapping::ExplicitMap(pairs) => {
            let mut targets = pairs
                .iter()
                .filter_map(|&(from, to)| (from == source).then_some(to));
            let target = targets.next().ok_or(CoreError::EditRejected(
                "clipboard track has no destination",
            ))?;
            if targets.next().is_some() {
                return Err(CoreError::EditRejected(
                    "clipboard track has multiple destinations",
                ));
            }
            Ok(target)
        }
    }
}

struct PastedKey {
    source: KeyId,
    same_track: bool,
    sample: KeySample,
}

fn paste_track(
    delta: &mut EditDelta,
    doc: &TimelineDoc,
    track: TrackId,
    incoming: &[PastedKey],
    policy: KeyCollisionPolicy,
) -> Result<()> {
    let kind = doc
        .track(track)
        .ok_or(CoreError::InvalidHandle("track"))?
        .kind();
    let original = KeyTrack::from_kind(track, kind)?;
    let (times, ids) = original.layout();
    let mut staged = None;
    let before = delta.forward_ops.len();
    for group in incoming.chunk_by(|a, b| a.sample.tick() == b.sample.tick()) {
        let first = group[0].sample;
        let last = group[group.len() - 1].sample;
        let existing = times
            .binary_search(&first.tick())
            .ok()
            .map(|i| (ids[i], original.at(i)));
        let collision = existing.is_some() || group.len() > 1;
        let key = match policy {
            KeyCollisionPolicy::Reject if collision => return Err(coincident()),
            KeyCollisionPolicy::KeepExisting if existing.is_some() => continue,
            KeyCollisionPolicy::KeepExisting => first,
            KeyCollisionPolicy::DualValuedKnot if collision => {
                combine(existing.map_or(first, |(_, key)| key), last)
            }
            _ => last,
        };
        let id = if let Some((id, _)) = existing.filter(|&(_, old)| old == key) {
            id
        } else {
            let staged = staged.get_or_insert_with(|| kind.clone());
            let id = key.write(staged, track, existing.map(|(id, _)| id))?;
            let final_track = KeyTrack::from_kind(track, staged)?;
            let final_index = final_track.index(id).expect("staged pasted key");
            if existing.is_none_or(|(_, old)| old != final_track.at(final_index)) {
                delta
                    .forward_ops
                    .push(key.edit_op(track, existing.map(|(id, _)| id)));
            }
            id
        };
        // The staged arena shares the original vacancies and receives inserts in
        // transaction order, so new handles match the subsequent publication.
        let written = if policy == KeyCollisionPolicy::KeepExisting {
            &group[..1]
        } else {
            group
        };
        for pasted in written {
            if pasted.same_track && pasted.source != id && original.index(pasted.source).is_some() {
                delta
                    .selection
                    .initiating_view
                    .push((track, pasted.source, id));
            }
        }
    }
    note_dirty(doc, delta, track, before)
}

fn plan_transform(
    doc: &TimelineDoc,
    selection: &SelectionSet,
    policy: KeyCollisionPolicy,
    mut transform: impl FnMut(TrackId, KeySample, Option<KeySample>) -> Result<KeySample>,
) -> Result<EditOutcome> {
    let mut delta = EditDelta::new(doc, Vec::new());
    for (track, selected) in selected_indices(doc, selection)? {
        let view = key_track(doc, track)?;
        validate_collision_policy(view, policy)?;
        let (times, ids) = view.layout();
        let mut staged = (0..ids.len()).map(|i| view.at(i)).collect::<Vec<_>>();
        // A mirrored quaternion track retains the outgoing mode at its final boundary.
        let mut previous = if matches!(view, KeyTrack::Quat(_)) {
            selected.last().map(|&i| staged[i])
        } else {
            None
        };
        let mut changed_any = false;
        for index in selected {
            let begin = staged[index];
            let changed = transform(track, begin, previous)?;
            if let KeySample::Curve(key) = changed {
                validate_curve_key(key)?;
            }
            changed_any |= changed != begin;
            staged[index] = changed;
            previous = Some(begin);
        }
        if !changed_any {
            continue;
        }
        let mut order: Vec<_> = (0..staged.len()).collect();
        order.sort_unstable_by_key(|&i| (staged[i].tick(), i));
        let mut replacement = Vec::with_capacity(staged.len());
        for group in order.chunk_by(|&a, &b| staged[a].tick() == staged[b].tick()) {
            let first = group[0];
            let last = group[group.len() - 1];
            let stationary = |i: usize| staged[i].tick() == times[i];
            let winner = match policy {
                KeyCollisionPolicy::OverwriteExisting => group
                    .iter()
                    .rfind(|&&i| !stationary(i))
                    .copied()
                    .unwrap_or(last),
                KeyCollisionPolicy::KeepExisting => group
                    .iter()
                    .find(|&&i| stationary(i))
                    .copied()
                    .unwrap_or(first),
                KeyCollisionPolicy::Reject if first != last => return Err(coincident()),
                _ => last,
            };
            let id = ids[winner];
            let mut key = staged[winner];
            if first != last {
                if policy == KeyCollisionPolicy::DualValuedKnot {
                    key = combine(staged[first], key);
                    validate_curve_key(key.curve().expect("merged scalar key"))?;
                }
                for &i in group.iter().filter(|&&i| i != winner) {
                    record_survivor(&mut delta, track, ids[i], id);
                }
            }
            replacement.push((id, key));
        }
        let before = delta.forward_ops.len();
        if matches!(view, KeyTrack::Curve(_)) {
            let min_tick = times[0].min(replacement[0].1.tick());
            let max_tick = times[times.len() - 1].max(replacement[replacement.len() - 1].1.tick());
            let keys = replacement
                .into_iter()
                .map(|(id, key)| (Some(id), key.curve().expect("scalar edit")))
                .collect();
            delta.forward_ops.push(EditOp::ReplaceCurveRange {
                track,
                min_tick,
                max_tick,
                keys,
            });
        } else {
            plan_timed_moves(&mut delta, track, view, &replacement)?;
        }
        note_dirty(doc, &mut delta, track, before)?;
    }
    Ok(edit_outcome(delta))
}

/// Use the same permutation planner for a projected Live track and an authoring command.
pub(crate) fn append_timed_projection(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    track: TrackId,
    projected: KeyTrack<'_>,
) -> Result<()> {
    let original = key_track(doc, track)?;
    let (times, ids) = original.layout();
    let (next, survivors) = projected.layout();
    if ids == survivors {
        // Free occupied ticks in dependency order. Left moves are safe in
        // ascending order and right moves in descending order.
        let before = delta.forward_ops.len();
        let mut emit = |i: usize| {
            let key = projected.at(i);
            if key != original.at(i) {
                delta.forward_ops.push(key.edit_op(track, Some(ids[i])));
            }
        };
        for i in 0..ids.len() {
            if next[i] <= times[i] {
                emit(i);
            }
        }
        for i in (0..ids.len()).rev() {
            if next[i] > times[i] {
                emit(i);
            }
        }
        return note_dirty(doc, delta, track, before);
    }
    let replacement = projected
        .layout()
        .1
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, projected.at(i)))
        .collect::<Vec<_>>();
    let before = delta.forward_ops.len();
    plan_timed_moves(delta, track, original, &replacement)?;
    note_dirty(doc, delta, track, before)
}

fn plan_timed_moves(
    delta: &mut EditDelta,
    track: TrackId,
    original: KeyTrack<'_>,
    replacement: &[(KeyId, KeySample)],
) -> Result<()> {
    let final_keys = replacement.iter().copied().collect::<BTreeMap<_, _>>();
    let mut occupied = BTreeSet::new();
    let mut pending = BTreeMap::new();
    for (i, &id) in original.layout().1.iter().enumerate() {
        let key = original.at(i);
        match final_keys.get(&id).copied() {
            None => delta.forward_ops.push(key.remove_op(track, id)),
            Some(next) => {
                occupied.insert(key.tick());
                if key.tick() != next.tick() {
                    pending.insert(next.tick(), (key.tick(), id, next));
                } else if key != next {
                    delta.forward_ops.push(next.edit_op(track, Some(id)));
                }
            }
        }
    }
    let mut ready = pending
        .keys()
        .filter(|tick| !occupied.contains(tick))
        .copied()
        .collect::<Vec<_>>();
    let mut cycle_parking_tick = None;
    while !pending.is_empty() {
        if let Some(target) = ready.pop() {
            let (from, id, key) = pending.remove(&target).expect("pending move");
            delta.forward_ops.push(key.edit_op(track, Some(id)));
            if pending.contains_key(&from) {
                ready.push(from);
            }
        } else {
            let parking = if let Some(tick) = cycle_parking_tick {
                tick
            } else {
                let mut tick = Tick::MIN;
                while occupied.contains(&tick)
                    || replacement
                        .binary_search_by_key(&tick, |&(_, key)| key.tick())
                        .is_ok()
                {
                    tick = offset_tick(tick, 1)?;
                }
                cycle_parking_tick = Some(tick);
                tick
            };
            let mut entry = pending.first_entry().expect("pending cycle");
            let (from, id, key) = entry.get_mut();
            ready.push(*from);
            *from = parking;
            delta
                .forward_ops
                .push(key.at_tick(parking).edit_op(track, Some(*id)));
        }
    }
    Ok(())
}

fn plan_curve_values(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    track: TrackId,
    curve: &CurveTrack,
    keys: &[CurveKey],
    inserted_index: Option<usize>,
) -> Result<()> {
    let source_index = |i| {
        (inserted_index != Some(i))
            .then(|| i - usize::from(inserted_index.is_some_and(|inserted| inserted < i)))
    };
    let changed = |&i: &usize| {
        source_index(i)
            .is_none_or(|source| !crate::transaction::same_key(keys[i], curve_key(curve, source)))
    };
    let mut indices = 0..keys.len();
    let Some(first) = indices.find(changed) else {
        return Ok(());
    };
    let last = indices.rfind(changed).unwrap_or(first);
    let before = delta.forward_ops.len();
    delta.forward_ops.push(EditOp::ReplaceCurveRange {
        track,
        min_tick: keys[first].tick,
        max_tick: keys[last].tick,
        keys: (first..=last)
            .map(|i| {
                (
                    source_index(i).map(|index| curve.dense_to_key()[index]),
                    keys[i],
                )
            })
            .collect(),
    });
    note_dirty(doc, delta, track, before)
}

fn selected_indices(
    doc: &TimelineDoc,
    selection: &SelectionSet,
) -> Result<BTreeMap<TrackId, Vec<usize>>> {
    let mut tracks = BTreeMap::<_, Vec<_>>::new();
    for &(track, id) in &selection.keys {
        let index = key_track(doc, track)?
            .index(id)
            .ok_or(CoreError::InvalidHandle("selected key"))?;
        tracks.entry(track).or_default().push(index);
    }
    for indices in tracks.values_mut() {
        indices.sort_unstable();
        indices.dedup();
    }
    Ok(tracks)
}

fn note_dirty(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    track: TrackId,
    before: usize,
) -> Result<()> {
    if delta.forward_ops.len() != before {
        doc.ensure_track_editable(track)?;
        delta.dirty_tracks.push(track);
    }
    Ok(())
}

fn edit_outcome(delta: EditDelta) -> EditOutcome {
    if delta.forward_ops.is_empty() {
        EditOutcome::NoChange
    } else {
        EditOutcome::Changed(delta)
    }
}

fn record_survivor(delta: &mut EditDelta, track: TrackId, source: KeyId, survivor: KeyId) {
    delta
        .selection
        .replaced_keys
        .push((track, source, survivor));
}

fn validate_collision_policy(track: KeyTrack<'_>, policy: KeyCollisionPolicy) -> Result<()> {
    if policy == KeyCollisionPolicy::DualValuedKnot && !matches!(track, KeyTrack::Curve(_)) {
        return Err(CoreError::EditRejected(
            "dual-valued knots require a scalar curve",
        ));
    }
    Ok(())
}

fn coincident() -> CoreError {
    CoreError::EditRejected("authoring edit contains coincident keys")
}

fn combine(earliest: KeySample, latest: KeySample) -> KeySample {
    let (KeySample::Curve(earliest), KeySample::Curve(latest)) = (earliest, latest) else {
        unreachable!("validated dual-valued collision")
    };
    KeySample::Curve(merge_curve_knot(earliest, latest))
}

fn quantized_tick(timebase: &Timebase, tick: Tick, grid: QuantizeGrid) -> Result<Tick> {
    let raw = i128::from(tick.0);
    let rounded = match grid {
        QuantizeGrid::FrameRate(rate) => {
            // Keep the frame index wide as a valid timebase can fit several frames into one tick.
            let num = i128::from(rate.num());
            let den = i128::from(timebase.ticks_per_second) * i128::from(rate.den());
            let frame = round_ratio(raw * num, den);
            round_ratio(frame * den, num)
        }
        QuantizeGrid::TickStep(step) => {
            let step = i128::from(step.0);
            round_ratio(raw, step) * step
        }
        QuantizeGrid::MusicalSubdivision { beats_per_step } => {
            return timebase
                .tempo_map
                .snap_musical_tick(tick.into(), beats_per_step)?
                .round_tick()
                .ok_or(CoreError::ArithmeticOverflow);
        }
    };
    narrow_tick(rounded)
}

fn round_ratio(num: i128, den: i128) -> i128 {
    let whole = num / den;
    let rem = num % den;
    whole
        + if rem.abs() * 2 >= den {
            rem.signum()
        } else {
            0
        }
}

fn narrow_tick(tick: i128) -> Result<Tick> {
    i64::try_from(tick)
        .map(Tick)
        .map_err(|_| CoreError::ArithmeticOverflow)
}

fn offset_tick(tick: Tick, offset: i128) -> Result<Tick> {
    narrow_tick(i128::from(tick.0) + offset)
}

fn finite(value: f64, field: &'static str) -> Result<()> {
    if !value.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain(field));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum KeyTrack<'a> {
    Curve(&'a CurveTrack),
    Quat(&'a QuatTrack),
    Discrete(&'a DiscreteTrack),
}

fn key_track(doc: &TimelineDoc, track: TrackId) -> Result<KeyTrack<'_>> {
    KeyTrack::from_kind(
        track,
        doc.track(track)
            .ok_or(CoreError::InvalidHandle("track"))?
            .kind(),
    )
}

impl<'a> KeyTrack<'a> {
    fn from_kind(track: TrackId, kind: &'a TrackKind) -> Result<Self> {
        match kind {
            TrackKind::Curve(curve) => Ok(Self::Curve(curve)),
            TrackKind::Quat(quats) => Ok(Self::Quat(quats)),
            TrackKind::Discrete(discrete) => Ok(Self::Discrete(discrete)),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }

    fn layout(self) -> (&'a [Tick], &'a [KeyId]) {
        match self {
            Self::Curve(curve) => (curve.times(), curve.dense_to_key()),
            Self::Quat(quats) => (quats.times(), quats.dense_to_key()),
            Self::Discrete(discrete) => (discrete.times(), discrete.dense_to_key()),
        }
    }

    fn index(self, id: KeyId) -> Option<usize> {
        match self {
            Self::Curve(curve) => curve.dense_index(id),
            Self::Quat(quats) => quats.dense_index(id),
            Self::Discrete(discrete) => discrete.dense_index(id),
        }
    }

    fn at(self, i: usize) -> KeySample {
        match self {
            Self::Curve(curve) => KeySample::Curve(curve_key(curve, i)),
            Self::Quat(quats) => KeySample::Quat(quat_key(quats, i)),
            Self::Discrete(discrete) => KeySample::Discrete(discrete_key(discrete, i)),
        }
    }

    fn peek_next_key_at(self, nth: usize) -> Option<KeyId> {
        match self {
            Self::Curve(curve) => curve.peek_next_key_at(nth),
            Self::Quat(quats) => quats.peek_next_key_at(nth),
            Self::Discrete(discrete) => discrete.peek_next_key_at(nth),
        }
    }
}

fn curve_keys(curve: &CurveTrack) -> Vec<CurveKey> {
    (0..curve.times().len())
        .map(|i| curve_key(curve, i))
        .collect()
}

fn curve_key(curve: &CurveTrack, i: usize) -> CurveKey {
    curve.key(curve.dense_to_key()[i]).expect("live scalar key")
}

pub(crate) fn quat_key(track: &QuatTrack, i: usize) -> QuatKey {
    QuatKey {
        tick: track.times()[i],
        quat: track.quats()[i],
        interp: track.interps()[i],
        in_tangent: track.in_tangents().get(i).copied().unwrap_or_default(),
        out_tangent: track.out_tangents().get(i).copied().unwrap_or_default(),
    }
}

fn discrete_key(track: &DiscreteTrack, i: usize) -> DiscreteKey {
    DiscreteKey {
        tick: track.times()[i],
        payload: track.payloads()[i],
    }
}

#[derive(Clone, Copy, PartialEq)]
enum KeySample {
    Curve(CurveKey),
    Quat(QuatKey),
    Discrete(DiscreteKey),
}

impl KeySample {
    fn tick(self) -> Tick {
        match self {
            Self::Curve(key) => key.tick,
            Self::Quat(key) => key.tick,
            Self::Discrete(key) => key.tick,
        }
    }

    fn at_tick(self, tick: Tick) -> Self {
        match self {
            Self::Curve(key) => Self::Curve(CurveKey { tick, ..key }),
            Self::Quat(key) => Self::Quat(QuatKey { tick, ..key }),
            Self::Discrete(key) => Self::Discrete(DiscreteKey { tick, ..key }),
        }
    }

    fn curve(self) -> Option<CurveKey> {
        match self {
            Self::Curve(key) => Some(key),
            _ => None,
        }
    }

    fn edit_op(self, track: TrackId, id: Option<KeyId>) -> EditOp {
        match (self, id) {
            (Self::Curve(key), None) => EditOp::InsertCurveKey { track, key },
            (Self::Curve(key), Some(id)) => EditOp::UpdateCurveKey { track, id, key },
            (
                Self::Quat(QuatKey {
                    tick,
                    quat,
                    interp,
                    in_tangent,
                    out_tangent,
                }),
                None,
            ) => EditOp::InsertQuatHermiteKey {
                track,
                tick,
                quat,
                interp,
                in_tangent,
                out_tangent,
            },
            (
                Self::Quat(QuatKey {
                    tick,
                    quat,
                    interp,
                    in_tangent,
                    out_tangent,
                }),
                Some(id),
            ) => EditOp::UpdateQuatHermiteKey {
                track,
                id,
                tick,
                quat,
                interp,
                in_tangent,
                out_tangent,
            },
            (Self::Discrete(DiscreteKey { tick, payload }), None) => EditOp::InsertDiscreteKey {
                track,
                tick,
                payload,
            },
            (Self::Discrete(DiscreteKey { tick, payload }), Some(id)) => {
                EditOp::UpdateDiscreteKey {
                    track,
                    id,
                    tick,
                    payload,
                }
            }
        }
    }

    fn remove_op(self, track: TrackId, id: KeyId) -> EditOp {
        match self {
            Self::Curve(_) => EditOp::RemoveCurveKey { track, id },
            Self::Quat(_) => EditOp::RemoveQuatKey { track, id },
            Self::Discrete(_) => EditOp::RemoveDiscreteKey { track, id },
        }
    }

    fn write(self, kind: &mut TrackKind, track: TrackId, id: Option<KeyId>) -> Result<KeyId> {
        match (self, kind, id) {
            (Self::Curve(key), TrackKind::Curve(curve), None) => curve.insert_key(key),
            (Self::Curve(key), TrackKind::Curve(curve), Some(id)) => {
                curve.update_key(id, key).map(|()| id)
            }
            (Self::Quat(key), TrackKind::Quat(quats), id) => quats.write_authored_key(
                id,
                key.tick,
                key.quat,
                key.interp,
                key.in_tangent,
                key.out_tangent,
            ),
            (Self::Discrete(key), TrackKind::Discrete(discrete), None) => {
                discrete.insert_key(key.tick, key.payload)
            }
            (Self::Discrete(key), TrackKind::Discrete(discrete), Some(id)) => {
                discrete.update_key(id, key.tick, key.payload).map(|()| id)
            }
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use crate::curve::{CurveSmoothMode, EasingDir, EasingKind, EasingSpec, KeyTangent};
    use crate::id::SessionId;
    use crate::transaction::{HistoryStack, apply_delta};

    use super::*;

    fn scalar(tick: i64, value: f64) -> CurveKey {
        CurveKey::new(
            Tick(tick),
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            },
        )
    }

    fn add_curve<const N: usize>(
        doc: &mut TimelineDoc,
        keys: [CurveKey; N],
    ) -> (TrackId, [KeyId; N]) {
        let mut curve = CurveTrack::default();
        let ids = keys.map(|key| curve.insert_key(key).unwrap());
        (doc.add_track(None, TrackKind::Curve(curve)).unwrap(), ids)
    }

    fn selection(keys: impl Into<Vec<(TrackId, KeyId)>>) -> SelectionSet {
        SelectionSet {
            keys: keys.into(),
            ..SelectionSet::default()
        }
    }

    #[test]
    fn clipboard_requires_mapping_across_documents_and_shifts_both_scalar_branches() {
        let mut source = TimelineDoc::new(DocId(1));
        let mut knot = scalar(10, 2.0);
        knot.pre_value = Some(-3.0);
        let (from, [a, b]) = add_curve(&mut source, [knot, scalar(20, 4.0)]);
        let clipboard = plan_copy_keys(&source, &selection([(from, b), (from, a)])).unwrap();
        assert_eq!(clipboard.anchor_tick, Tick(10));

        let mut target = TimelineDoc::new(DocId(2));
        let (to, _) = add_curve(&mut target, [scalar(90, 10.0), scalar(110, 20.0)]);
        assert!(matches!(
            plan_paste_keys(&target, &clipboard, PasteOptions::default()),
            Err(CoreError::DocumentMismatch {
                expected: DocId(2),
                actual: DocId(1)
            })
        ));
        let track_pairs = [(from, to)];
        let options = PasteOptions {
            time_mode: PasteTimeMode::AtPlayhead(Tick(100)),
            value_mode: PasteValueMode::RelativeToTrackAtTarget,
            track_mapping: TrackMapping::ExplicitMap(&track_pairs),
            ..PasteOptions::default()
        };
        let delta = plan_paste_keys(&target, &clipboard, options.clone())
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut target, &delta)
            .unwrap()
            .into_inner()
            .unwrap();
        let track = target.curve_track(to).unwrap();
        assert_eq!(track.times(), &[Tick(90), Tick(100), Tick(110)]);
        assert_eq!(track.values(), &[10.0, 15.0, 17.0]);
        assert_eq!(track.pre_value_by_key(track.dense_to_key()[1]), Some(10.0));

        let options = PasteOptions {
            time_mode: PasteTimeMode::Offset(Tick(-20)),
            value_mode: PasteValueMode::Additive(3.0),
            track_mapping: TrackMapping::SingleTargetTrack(to),
            ..options
        };
        let delta = plan_paste_keys(&target, &clipboard, options)
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut target, &delta)
            .unwrap()
            .into_inner()
            .unwrap();
        let track = target.curve_track(to).unwrap();
        assert_eq!(track.times()[..2], [Tick(-10), Tick(0)]);
        assert_eq!(track.values()[..2], [5.0, 7.0]);
        assert_eq!(track.pre_value_by_key(track.dense_to_key()[0]), Some(0.0));
    }

    #[test]
    fn paste_collision_redirects_only_the_initiating_selection() {
        let mut doc = TimelineDoc::new(DocId(3));
        let mut first = scalar(10, 4.0);
        first.tangent.out_dt = 1.0;
        first.tangent.out_dv = 2.0;
        let mut second = scalar(20, 8.0);
        second.pre_value = Some(6.0);
        second.tangent.in_dt = -3.0;
        second.tangent.in_dv = -1.0;
        let (track, [source, target]) = add_curve(&mut doc, [first, second]);
        let delta = plan_duplicate_keys(
            &doc,
            &selection([(track, source)]),
            Tick(10),
            KeyCollisionPolicy::DualValuedKnot,
        )
        .unwrap()
        .into_delta()
        .unwrap();
        assert_eq!(delta.selection.replaced_keys, []);
        assert_eq!(delta.selection.initiating_view, [(track, source, target)]);
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let merged = doc.curve_track(track).unwrap().key(target).unwrap();
        assert_eq!(
            merged,
            CurveKey {
                tick: Tick(20),
                pre_value: Some(6.0),
                tangent: KeyTangent {
                    in_dt: -3.0,
                    in_dv: -1.0,
                    ..first.tangent
                },
                ..first
            }
        );
    }

    #[test]
    fn foreign_paste_collision_preserves_unrelated_destination_selection() {
        let mut source = TimelineDoc::new(DocId(31));
        let (from, [copied]) = add_curve(&mut source, [scalar(10, 2.0)]);
        let clipboard = plan_copy_keys(&source, &selection([(from, copied)])).unwrap();
        let mut target = TimelineDoc::new(DocId(32));
        let (to, [untouched, survivor]) = add_curve(&mut target, [scalar(5, 3.0), scalar(10, 4.0)]);
        assert_eq!(copied, untouched);

        let delta = plan_paste_keys(
            &target,
            &clipboard,
            PasteOptions {
                track_mapping: TrackMapping::ExplicitMap(&[(from, to)]),
                ..PasteOptions::default()
            },
        )
        .unwrap()
        .into_delta()
        .unwrap();
        let applied = apply_delta(&mut target, &delta)
            .unwrap()
            .into_inner()
            .unwrap();
        assert_eq!(applied.receipt.selection.initiating_view, []);
        assert_eq!(applied.receipt.selection.replaced_keys, []);
        let mut selection = selection([(to, untouched), (to, survivor)]);
        selection.apply_track_survivor_map(&applied.receipt.selection.initiating_view);
        assert_eq!(selection.keys, [(to, untouched), (to, survivor)]);
        assert_eq!(
            target.curve_track(to).unwrap().key(survivor),
            Some(scalar(10, 2.0))
        );
    }

    #[test]
    fn quaternion_and_discrete_clipboards_retain_typed_payloads() {
        let mut source = TimelineDoc::new(DocId(4));
        let mut quat = QuatTrack::default();
        let rotation = [1.0, 0.0, 0.0, 0.0];
        let q = quat
            .insert_key(Tick(0), rotation, QuatInterp::Squad)
            .unwrap();
        let q_from = source.add_track(None, TrackKind::Quat(quat)).unwrap();
        let mut discrete = DiscreteTrack::default();
        let d = discrete.insert_key(Tick(5), PayloadId(99)).unwrap();
        let d_from = source
            .add_track(None, TrackKind::Discrete(discrete))
            .unwrap();
        let clipboard = plan_copy_keys(&source, &selection([(q_from, q), (d_from, d)])).unwrap();

        let mut target = TimelineDoc::new(DocId(5));
        let d_to = target
            .add_track(None, TrackKind::Discrete(DiscreteTrack::default()))
            .unwrap();
        let q_to = target
            .add_track(None, TrackKind::Quat(QuatTrack::default()))
            .unwrap();
        let mapping = [(q_from, q_to), (d_from, d_to)];
        let options = PasteOptions {
            track_mapping: TrackMapping::ExplicitMap(&mapping),
            time_mode: PasteTimeMode::AtPlayhead(Tick(10)),
            ..PasteOptions::default()
        };
        for track in [q_from, d_from] {
            let id = if track == q_from { q } else { d };
            let lone = plan_copy_keys(&source, &selection([(track, id)])).unwrap();
            assert!(matches!(
                plan_paste_keys(
                    &target,
                    &lone,
                    PasteOptions {
                        collision_policy: KeyCollisionPolicy::DualValuedKnot,
                        ..options.clone()
                    }
                ),
                Err(CoreError::EditRejected(_))
            ));
        }
        assert!(matches!(plan_paste_keys(&target, &clipboard, PasteOptions {
            track_mapping: TrackMapping::SingleTargetTrack(q_to), ..options.clone()
        }), Err(CoreError::TrackKindMismatch { track }) if track == q_to));

        let delta = plan_paste_keys(&target, &clipboard, options.clone())
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut target, &delta)
            .unwrap()
            .into_inner()
            .unwrap();
        let KeyTrack::Quat(quat) = key_track(&target, q_to).unwrap() else {
            panic!("quaternion track")
        };
        let KeyTrack::Discrete(discrete) = key_track(&target, d_to).unwrap() else {
            panic!("discrete track")
        };
        assert_eq!(
            quat_key(quat, 0),
            QuatKey {
                tick: Tick(10),
                quat: rotation,
                interp: QuatInterp::Squad,
                in_tangent: [0.0; 4],
                out_tangent: [0.0; 4],
            }
        );
        assert_eq!(
            discrete_key(discrete, 0),
            DiscreteKey {
                tick: Tick(15),
                payload: PayloadId(99)
            }
        );
        assert!(matches!(
            plan_paste_keys(&target, &clipboard, options.clone()).unwrap(),
            EditOutcome::NoChange
        ));
        assert!(matches!(
            plan_paste_keys(
                &target,
                &clipboard,
                PasteOptions {
                    collision_policy: KeyCollisionPolicy::Reject,
                    ..options
                }
            ),
            Err(CoreError::EditRejected(_))
        ));
    }

    #[test]
    fn time_and_value_mirrors_reflect_different_halves_of_dual_knots() {
        let mut doc = TimelineDoc::new(DocId(6));
        let mut a = scalar(0, 0.0);
        a.tangent.interpolation = Interpolation::Easing(EasingSpec {
            kind: EasingKind::Quad,
            dir: EasingDir::In,
        });
        let mut b = scalar(10, 5.0);
        b.pre_value = Some(-2.0);
        b.tangent = KeyTangent {
            in_dt: -3.0,
            in_dv: -1.0,
            out_dt: 2.0,
            out_dv: 3.0,
            interpolation: Interpolation::Constant,
            ..b.tangent
        };
        let (track, [first, pivot, last]) = add_curve(&mut doc, [a, b, scalar(20, 7.0)]);
        let delta = plan_mirror_keys(
            &doc,
            &selection([(track, first), (track, pivot), (track, last)]),
            MirrorAxis::Time(Tick(10)),
        )
        .unwrap()
        .into_delta()
        .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let curve = doc.curve_track(track).unwrap();
        assert_eq!(curve.dense_to_key(), &[last, pivot, first]);
        assert_eq!(curve.values(), &[5.0, -2.0, 0.0]);
        let reflected = curve.key(pivot).unwrap();
        assert_eq!(reflected.pre_value, Some(5.0));
        assert_eq!(
            reflected.tangent,
            KeyTangent {
                in_dt: -2.0,
                in_dv: 3.0,
                out_dt: 3.0,
                out_dv: -1.0,
                interpolation: Interpolation::Easing(EasingSpec {
                    kind: EasingKind::Quad,
                    dir: EasingDir::Out
                }),
                ..b.tangent
            }
        );
        assert_eq!(curve.key(last).unwrap().pre_value, Some(7.0));
        assert_eq!(
            curve.key(last).unwrap().tangent.interpolation,
            Interpolation::Constant
        );

        let delta = plan_mirror_keys(&doc, &selection([(track, pivot)]), MirrorAxis::Value(3.0))
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let updated = doc.curve_track(track).unwrap().key(pivot).unwrap();
        assert_eq!(
            updated,
            CurveKey {
                value: 8.0,
                pre_value: Some(1.0),
                tangent: KeyTangent {
                    in_dv: -3.0,
                    out_dv: 1.0,
                    ..reflected.tangent
                },
                ..reflected
            }
        );
    }

    #[test]
    fn mirror_swaps_native_key_positions_without_replacing_quat_or_discrete_handles() {
        let mut doc = TimelineDoc::new(DocId(7));
        let mut quat = QuatTrack::default();
        let q0 = quat
            .insert_key(Tick::MIN, [1.0, 0.0, 0.0, 0.0], QuatInterp::Slerp)
            .unwrap();
        let q1 = quat
            .insert_key(Tick(-2), [0.0, 1.0, 0.0, 0.0], QuatInterp::Squad)
            .unwrap();
        let q2 = quat
            .insert_key(Tick(2), [0.0, 0.0, 1.0, 0.0], QuatInterp::Constant)
            .unwrap();
        let q = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
        let mut discrete = DiscreteTrack::default();
        let d0 = discrete.insert_key(Tick(-4), PayloadId(7)).unwrap();
        let d1 = discrete.insert_key(Tick(4), PayloadId(8)).unwrap();
        let d = doc.add_track(None, TrackKind::Discrete(discrete)).unwrap();
        let keys = selection([(q, q1), (q, q2), (d, d0), (d, d1)]);
        assert!(matches!(
            plan_mirror_keys(&doc, &keys, MirrorAxis::Value(0.0)),
            Err(CoreError::TrackKindMismatch { .. })
        ));
        let delta = plan_mirror_keys(&doc, &keys, MirrorAxis::Time(Tick::ZERO))
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let KeyTrack::Quat(quat) = key_track(&doc, q).unwrap() else {
            panic!("quaternion track")
        };
        let KeyTrack::Discrete(discrete) = key_track(&doc, d).unwrap() else {
            panic!("discrete track")
        };
        assert_eq!(quat.dense_to_key(), &[q0, q2, q1]);
        assert_eq!(quat.interps()[1], QuatInterp::Squad);
        assert_eq!(discrete.dense_to_key(), &[d1, d0]);
        assert_eq!(discrete.payloads(), &[PayloadId(8), PayloadId(7)]);
    }

    #[test]
    fn quantize_remaps_track_local_ids_independently() {
        let mut doc = TimelineDoc::new(DocId(8));
        let (a, [a0, a1]) = add_curve(&mut doc, [scalar(8, 1.0), scalar(10, 2.0)]);
        let mut discrete = DiscreteTrack::default();
        let b0 = discrete.insert_key(Tick(-10), PayloadId(1)).unwrap();
        let b1 = discrete.insert_key(Tick(-6), PayloadId(2)).unwrap();
        let b = doc.add_track(None, TrackKind::Discrete(discrete)).unwrap();
        assert_eq!((a0, a1), (b0, b1));
        let mut keys = selection([(a, a0), (a, a1), (b, b0), (b, b1)]);
        let delta = plan_quantize_keys(
            &doc,
            &keys,
            QuantizeGrid::TickStep(Tick(10)),
            KeyCollisionPolicy::OverwriteExisting,
        )
        .unwrap()
        .into_delta()
        .unwrap();
        let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        assert_eq!(
            applied.receipt.selection.replaced_keys,
            [(a, a1, a0), (b, b0, b1)]
        );
        assert_eq!(applied.receipt.selection.initiating_view, []);
        keys.apply_track_survivor_map(&applied.receipt.selection.replaced_keys);
        assert_eq!(keys.keys, [(a, a0), (b, b1)]);
        assert_eq!(
            doc.curve_track(a).unwrap().key(a0).unwrap(),
            scalar(10, 1.0)
        );
        let KeyTrack::Discrete(discrete) = key_track(&doc, b).unwrap() else {
            panic!("discrete track")
        };
        assert_eq!(
            discrete_key(discrete, 0),
            DiscreteKey {
                tick: Tick(-10),
                payload: PayloadId(2)
            }
        );
    }

    #[test]
    fn quantize_uses_rational_frames_and_signed_integer_ties() {
        let timebase = Timebase::default();
        let grid = QuantizeGrid::FrameRate(FrameRate::NTSC_29_97);
        let frame = -300_000_000_001;
        let tick = FrameRate::NTSC_29_97
            .frame_to_tick(frame, timebase.ticks_per_second)
            .unwrap();
        assert_eq!(
            quantized_tick(&timebase, Tick(tick.0 - 1), grid).unwrap(),
            tick
        );
        assert_eq!(
            quantized_tick(&timebase, Tick(-5), QuantizeGrid::TickStep(Tick(10))).unwrap(),
            Tick(-10)
        );
        assert_eq!(
            quantized_tick(&timebase, Tick(5), QuantizeGrid::TickStep(Tick(10))).unwrap(),
            Tick(10)
        );
        assert_eq!(
            quantized_tick(
                &timebase,
                Tick(170_000_000),
                QuantizeGrid::MusicalSubdivision {
                    beats_per_step: 0.5
                }
            )
            .unwrap(),
            Tick(176_400_000)
        );
    }

    #[test]
    fn tangent_edit_resolves_the_entire_acceleration_chain_up_to_its_boundary() {
        let mut doc = TimelineDoc::new(DocId(9));
        let mut curve = CurveTrack::default();
        curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
        let mut ids = Vec::new();
        for (i, value) in [0.0, 2.0, 1.0, 3.0, 7.0, 5.0, 9.0, 10.0, 11.0]
            .into_iter()
            .enumerate()
        {
            let mode = if i == 1 || i == 7 {
                TangentMode::Free
            } else {
                TangentMode::Auto
            };
            ids.push(
                curve
                    .insert_key(CurveKey::new(
                        Tick(i as i64 * 10),
                        value,
                        KeyTangent {
                            tangent_mode: mode,
                            in_dt: -10.0 / 3.0,
                            out_dt: 10.0 / 3.0,
                            ..KeyTangent::default()
                        },
                    ))
                    .unwrap(),
            );
        }
        let beyond = curve.key(ids[8]).unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let delta = plan_set_key_tangents(
            &doc,
            &selection([(track, ids[1])]),
            None,
            Some(TangentMode::Auto),
            true,
        )
        .unwrap()
        .into_delta()
        .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let curve = doc.curve_track(track).unwrap();
        let keys = curve_keys(curve);
        assert!(keys[5].tangent.out_dv.abs() > 0.01);
        for knots in keys[..=7].windows(3) {
            let [left, mid, right] = knots else {
                unreachable!("three-knot window")
            };
            let left_accel = mid.value - 2.0 * (mid.value + mid.tangent.in_dv)
                + left.value
                + left.tangent.out_dv;
            let right_accel = mid.value - 2.0 * (mid.value + mid.tangent.out_dv)
                + right.value
                + right.tangent.in_dv;
            assert!((left_accel - right_accel).abs() < 1e-12);
        }
        assert_eq!(curve.key(ids[8]), Some(beyond));
    }

    #[test]
    fn breakdown_preserves_the_other_side_of_a_discontinuous_tangent_boundary() {
        let mut doc = TimelineDoc::new(DocId(33));
        let mut curve = CurveTrack::default();
        curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
        let manual = KeyTangent {
            tangent_mode: TangentMode::Free,
            ..KeyTangent::default()
        };
        let automatic = KeyTangent {
            tangent_mode: TangentMode::Auto,
            in_dt: -1.0,
            out_dt: 1.0,
            ..manual
        };
        let jump = CurveKey {
            pre_value: Some(1.0),
            ..CurveKey::new(Tick(6), 0.0, automatic)
        };
        let next = CurveKey::new(
            Tick(9),
            3.0,
            KeyTangent {
                in_dv: -1.25,
                out_dv: 1.25,
                ..automatic
            },
        );
        for key in [
            CurveKey::new(Tick(0), -3.0, manual),
            CurveKey::new(Tick(3), -2.0, manual),
            jump,
            next,
            CurveKey::new(
                Tick(12),
                6.0,
                KeyTangent {
                    in_dt: -1.0,
                    in_dv: -1.0,
                    ..manual
                },
            ),
        ] {
            curve.insert_key(key).unwrap();
        }
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let delta = plan_breakdown_tween(&doc, &[track], Tick(3), 0.5, None)
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let curve = doc.curve_track(track).unwrap();
        let recalculated = curve.tangents()[2];
        assert!((recalculated.in_dv + 2.5 / 3.0).abs() < 1e-15);
        assert_eq!(
            (recalculated.out_dt.to_bits(), recalculated.out_dv.to_bits()),
            (jump.tangent.out_dt.to_bits(), jump.tangent.out_dv.to_bits())
        );
        assert_eq!(curve_key(curve, 3), next);
    }

    #[test]
    fn breakdown_leaves_an_unaffected_cyclic_seam_outside_the_solve() {
        let mut doc = TimelineDoc::new(DocId(34));
        let mut curve = CurveTrack::default();
        curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
        curve.cyclic_handles = true;
        let extreme = f64::MAX;
        for (index, value) in [-extreme, extreme, 0.0, 0.0, 2.0, extreme, -extreme]
            .into_iter()
            .enumerate()
        {
            let tangent_mode = if index == 0 || index == 6 {
                TangentMode::Auto
            } else {
                TangentMode::Free
            };
            curve
                .insert_key(CurveKey::new(
                    Tick(index as i64),
                    value,
                    KeyTangent {
                        tangent_mode,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
        }
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let delta = plan_breakdown_tween(&doc, &[track], Tick(3), 0.5, None)
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let curve = doc.curve_track(track).unwrap();
        assert_eq!(curve.values()[3].to_bits(), 1.0_f64.to_bits());
        assert_eq!(
            curve.tangents()[0],
            KeyTangent {
                tangent_mode: TangentMode::Auto,
                ..KeyTangent::default()
            }
        );
    }

    #[test]
    fn no_change_plans_preserve_redo_and_peer_lease() {
        let mut doc = TimelineDoc::new(DocId(10));
        let (track, [_, id, _]) =
            add_curve(&mut doc, [scalar(0, 0.0), scalar(10, 1.0), scalar(20, 2.0)]);
        let update = EditDelta::new(
            &doc,
            vec![EditOp::UpdateCurveKey {
                track,
                id,
                key: scalar(10, 2.0),
            }],
        );
        let mut history = HistoryStack::default();
        history
            .record(
                apply_delta(&mut doc, &update)
                    .unwrap()
                    .into_inner()
                    .unwrap(),
                "Earlier edit",
            )
            .unwrap();
        history.undo(&mut doc).unwrap().unwrap();
        let lease = doc
            .begin_lease(SessionId(88), &[track], KeyCollisionPolicy::Reject)
            .unwrap();
        let stamp = (doc.history_head(), doc.publish_rev(), doc.preview_seq());
        let keys = selection([(track, id)]);
        let outcomes = [
            plan_duplicate_keys(&doc, &keys, Tick::ZERO, KeyCollisionPolicy::KeepExisting),
            plan_duplicate_keys(
                &doc,
                &keys,
                Tick::ZERO,
                KeyCollisionPolicy::OverwriteExisting,
            ),
            plan_mirror_keys(&doc, &keys, MirrorAxis::Time(Tick(10))),
            plan_mirror_keys(&doc, &keys, MirrorAxis::Value(1.0)),
            plan_quantize_keys(
                &doc,
                &keys,
                QuantizeGrid::TickStep(Tick(10)),
                KeyCollisionPolicy::Reject,
            ),
            plan_set_key_tangents(
                &doc,
                &keys,
                Some(Interpolation::Linear),
                Some(TangentMode::Free),
                true,
            ),
            plan_breakdown_tween(&doc, &[track], Tick(10), 0.5, None),
        ];
        for outcome in outcomes {
            assert!(matches!(outcome.unwrap(), EditOutcome::NoChange));
        }
        assert_eq!(
            (doc.history_head(), doc.publish_rev(), doc.preview_seq()),
            stamp
        );
        assert_eq!(doc.preview().active_lease(), Some(lease));
        assert_eq!(history.redo_label(), Some("Earlier edit"));
        history.redo(&mut doc).unwrap().unwrap();
        assert_eq!(
            doc.curve_track(track).unwrap().key(id),
            Some(scalar(10, 2.0))
        );
    }

    #[test]
    fn paste_options_v08_reverse_mirror_scale_offset_and_target_tracks() {
        let mut doc = TimelineDoc::new(DocId(810));
        let mut k0 = scalar(0, 2.0);
        k0.tangent.out_dt = 2.0;
        k0.tangent.out_dv = 1.0;
        let mut k1 = scalar(10, 6.0);
        k1.tangent.in_dt = -2.0;
        k1.tangent.in_dv = -3.0;
        let (src, [a, b]) = add_curve(&mut doc, [k0, k1]);
        let (dst, []) = add_curve(&mut doc, []);
        let clipboard = plan_copy_keys(&doc, &selection([(src, a), (src, b)])).unwrap();

        // Reverse time + mirror value (default midpoint = 4.0) + scale 2.0 + offset +1.0 + target_tracks.
        // Original: (0, 2.0), (10, 6.0)
        // Reversed ticks: a->10, b->0; offset AtPlayhead(100) -> 110 and 100.
        // Mirrored around 4.0: a: 2->6, b: 6->2.
        // Scaled by 2.0: a: 12, b: 4.
        // Offset +1.0: a: 13 (at 110), b: 5 (at 100).
        let opts = PasteOptions {
            time_mode: PasteTimeMode::AtPlayhead(Tick(100)),
            reverse_time: true,
            mirror_value: true,
            mirror_pivot: None,
            target_tracks: Some(vec![dst]),
            value_scale: 2.0,
            value_offset: 1.0,
            ..PasteOptions::default()
        };
        let delta = plan_paste_keys(&doc, &clipboard, opts)
            .unwrap()
            .into_delta()
            .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let out = doc.curve_track(dst).unwrap();
        assert_eq!(out.times(), &[Tick(100), Tick(110)]);
        assert_eq!(out.values(), &[5.0, 13.0]);

        // Mismatched target_tracks length rejected.
        assert!(matches!(
            plan_paste_keys(
                &doc,
                &clipboard,
                PasteOptions {
                    target_tracks: Some(vec![dst, src]),
                    ..PasteOptions::default()
                }
            ),
            Err(CoreError::EditRejected(_))
        ));

        // Non-finite scale rejected.
        assert!(matches!(
            plan_paste_keys(
                &doc,
                &clipboard,
                PasteOptions {
                    value_scale: f64::INFINITY,
                    ..PasteOptions::default()
                }
            ),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
    }

    #[test]
    fn set_key_tangents_clears_mirrored_weight_off_aligned_and_reverse_relative_paste_aligns() {
        use crate::curve::TangentFlags;

        let mut doc = TimelineDoc::new(DocId(811));
        let mut weighted = scalar(0, 2.0);
        weighted.tangent = KeyTangent {
            in_dt: -2.0,
            in_dv: -2.0,
            out_dt: 2.0,
            out_dv: 2.0,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::Aligned,
            flags: TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT,
        };
        let (src, [k0, k1]) = add_curve(&mut doc, [weighted, scalar(10, 8.0)]);

        // Switching tangent_mode away from Aligned must clear MIRRORED_WEIGHT.
        let delta = plan_set_key_tangents(
            &doc,
            &selection([(src, k0)]),
            None,
            Some(TangentMode::Free),
            false,
        )
        .unwrap()
        .into_delta()
        .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let after = doc.curve_track(src).unwrap().key(k0).unwrap().tangent;
        assert_eq!(after.tangent_mode, TangentMode::Free);
        assert!(after.is_weighted());
        assert!(!after.is_mirrored_weight());

        // Reverse + RelativeToTrackAtTarget aligns the reversed first key (last copied key)
        // with the destination track's value at target_tick.
        let clipboard = plan_copy_keys(&doc, &selection([(src, k0), (src, k1)])).unwrap();
        let (dst, _) = add_curve(&mut doc, [scalar(0, 100.0), scalar(200, 100.0)]);
        let paste = plan_paste_keys(
            &doc,
            &clipboard,
            PasteOptions {
                time_mode: PasteTimeMode::AtPlayhead(Tick(50)),
                value_mode: PasteValueMode::RelativeToTrackAtTarget,
                track_mapping: TrackMapping::SingleTargetTrack(dst),
                reverse_time: true,
                mirror_value: true,
                mirror_pivot: Some(5.0),
                ..PasteOptions::default()
            },
        )
        .unwrap()
        .into_delta()
        .unwrap();
        apply_delta(&mut doc, &paste).unwrap().into_inner().unwrap();
        let out = doc.curve_track(dst).unwrap();
        // Key landing at target_tick = 50 (from k1=8.0, mirrored around 5.0 -> 2.0) aligns to 100.0.
        // Key landing at tick = 60 (from k0=2.0, mirrored around 5.0 -> 8.0) shifts by +98.0 -> 106.0.
        let idx50 = out.times().binary_search(&Tick(50)).unwrap();
        let idx60 = out.times().binary_search(&Tick(60)).unwrap();
        assert!((out.values()[idx50] - 100.0).abs() < 1e-12);
        assert!((out.values()[idx60] - 106.0).abs() < 1e-12);
    }
}
