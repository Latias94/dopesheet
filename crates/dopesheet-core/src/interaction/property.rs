//! Inspector edits share validation and transaction planning with direct manipulation.
use super::{
    EditCapabilities, SelectionSet, plan_set_key_tangents, plan_set_key_types,
    plan_set_tangent_weighted, plan_update_clip, plan_update_curve_key,
};
use crate::curve::{Interpolation, KeyTangent, TangentFlags, TangentMode};
use crate::model::preview::{TangentRecalc, validate_curve_key};
use crate::model::{ClipLoopMode, ClipTimeWarp, CurveKey, KeyframeType, TimelineDoc};
use crate::transaction::{EditDelta, EditOp, EditOutcome, same_key};
use crate::{
    ChannelGroupId, ClipId, CoreError, FadeEnvelope, KeyId, MarkerId, PayloadId, Result, Tick,
    TickRange, TrackId,
};
use alloc::{string::String, vec, vec::Vec};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyFieldEdit {
    Tick(Tick),
    Value(f64),
    InDt(f64),
    InDv(f64),
    OutDt(f64),
    OutDv(f64),
    PreValue(Option<f64>),
    Interpolation(Interpolation),
    TangentMode(TangentMode),
    KeyframeType(KeyframeType),
    TangentFlags(TangentFlags),
}
impl KeyFieldEdit {
    pub const fn required_capability(self) -> EditCapabilities {
        match self {
            Self::Tick(_) | Self::Value(_) | Self::PreValue(_) | Self::KeyframeType(_) => {
                EditCapabilities::KEY_EDIT
            }
            _ => EditCapabilities::TANGENT_EDIT,
        }
    }
    pub const fn label(self) -> &'static str {
        if self
            .required_capability()
            .contains(EditCapabilities::TANGENT_EDIT)
        {
            "Edit tangent"
        } else {
            "Edit key field"
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipFieldEdit {
    Start(Tick),
    Duration(Tick),
    SourceIn(Tick),
    LoopMode(ClipLoopMode),
    FadeIn(Tick),
    FadeOut(Tick),
    FadeEnvelope {
        incoming: bool,
        envelope: Option<FadeEnvelope>,
    },
    LinearSpeed(f64),
    ConvertToLinear,
}
impl ClipFieldEdit {
    pub const fn required_capability(self) -> EditCapabilities {
        EditCapabilities::CLIP_EDIT
    }
    pub const fn label(self) -> &'static str {
        "Edit clip field"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerFieldEdit {
    Start(Tick),
    Duration(Tick),
    Label(String),
    Payload(PayloadId),
    ColorToken(u32),
}
impl MarkerFieldEdit {
    pub const fn required_capability(&self) -> EditCapabilities {
        EditCapabilities::MARKER_EDIT
    }
    pub const fn label(&self) -> &'static str {
        "Edit marker field"
    }
}

pub fn plan_key_field_edit(
    doc: &TimelineDoc,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<EditOutcome> {
    use KeyFieldEdit as Field;
    doc.ensure_track_editable(track)?;
    if let Field::KeyframeType(kind) = edit {
        let delta = plan_set_key_types(doc, &[(track, id)], kind)?;
        return Ok(if delta.forward_ops.is_empty() {
            EditOutcome::NoChange
        } else {
            EditOutcome::Changed(delta)
        });
    }
    let old = doc
        .curve_track(track)?
        .key(id)
        .ok_or(CoreError::InvalidHandle("curve key"))?;
    if let Field::TangentFlags(flags) = edit {
        let probe = old.tangent.with_flags(flags);
        probe.validate_flags()?;
        let weighted = flags.contains(TangentFlags::WEIGHTED);
        let mirrored = flags.contains(TangentFlags::MIRRORED_WEIGHT);
        let delta = plan_set_tangent_weighted(doc, &[(track, id)], weighted, mirrored)?;
        return Ok(if delta.forward_ops.is_empty() {
            EditOutcome::NoChange
        } else {
            EditOutcome::Changed(delta)
        });
    }
    let mut key = old;
    match edit {
        Field::Tick(v) => key.tick = v,
        Field::Value(v) => key.value = v,
        Field::InDt(v) => key.tangent.in_dt = v,
        Field::InDv(v) => key.tangent.in_dv = v,
        Field::OutDt(v) => key.tangent.out_dt = v,
        Field::OutDv(v) => key.tangent.out_dv = v,
        Field::PreValue(v) => key.pre_value = v,
        Field::Interpolation(v) => key.tangent.interpolation = v,
        Field::TangentMode(v) => key.tangent.tangent_mode = v,
        Field::KeyframeType(_) | Field::TangentFlags(_) => unreachable!(),
    }
    if matches!(edit, Field::Interpolation(_) | Field::TangentMode(_)) {
        if crate::transaction::same_key(old, key) {
            return Ok(EditOutcome::NoChange);
        }
        validate_curve_key(key)?;
        let selection = SelectionSet {
            keys: vec![(track, id)],
            ..Default::default()
        };
        return plan_set_key_tangents(
            doc,
            &selection,
            Some(key.tangent.interpolation),
            Some(key.tangent.tangent_mode),
            true,
        );
    }
    plan_update_curve_key(doc, track, id, key)
}

/// Stages an upsert (update existing or optionally insert) of a single scalar curve key at `tick`,
/// preserving any `pre_value` step delta and recalculating affected automatic tangents.
pub(super) fn stage_curve_value_at_tick(
    doc: &TimelineDoc,
    delta: &mut EditDelta,
    track: TrackId,
    tick: Tick,
    value: f64,
    allow_insert: bool,
    tangent_recalc: &mut TangentRecalc,
) -> Result<()> {
    if !value.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("curve key value"));
    }
    let curve = doc.curve_track(track)?;
    let ids = curve.dense_to_key();
    if let Ok(idx) = curve.times().binary_search(&tick) {
        doc.ensure_track_editable(track)?;
        let mut keys: Vec<CurveKey> = (0..ids.len())
            .map(|i| curve.key(ids[i]).expect("live scalar key"))
            .collect();
        let old = keys[idx];
        if old.value.to_bits() == value.to_bits() {
            return Ok(());
        }
        let delta_v = value - old.value;
        if !delta_v.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("curve key delta"));
        }
        let mut updated = old;
        updated.value = value;
        if let Some(pre) = updated.pre_value.as_mut() {
            let shifted = *pre + delta_v;
            if !shifted.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("curve key pre_value"));
            }
            *pre = shifted;
        }
        validate_curve_key(updated)?;
        keys[idx] = updated;
        tangent_recalc.run(&mut keys, [idx], curve.smooth_mode, curve.cyclic_handles)?;
        let mut changes = Vec::new();
        for (i, &k) in keys.iter().enumerate() {
            validate_curve_key(k)?;
            let orig = curve.key(ids[i]).expect("live scalar key");
            if !same_key(orig, k) {
                changes.push((ids[i], k));
            }
        }
        if changes.len() == 1 {
            let (id, key) = changes[0];
            delta
                .forward_ops
                .push(EditOp::UpdateCurveKey { track, id, key });
            delta.dirty_tracks.push(track);
        } else if !changes.is_empty() {
            delta
                .forward_ops
                .push(EditOp::UpdateCurveKeys { track, changes });
            delta.dirty_tracks.push(track);
        }
    } else if allow_insert {
        doc.ensure_track_editable(track)?;
        let mut keys: Vec<CurveKey> = (0..ids.len())
            .map(|i| curve.key(ids[i]).expect("live scalar key"))
            .collect();
        let insert_idx = curve.times().partition_point(|&t| t < tick);
        let inserted = CurveKey::new(tick, value, KeyTangent::default());
        validate_curve_key(inserted)?;
        keys.insert(insert_idx, inserted);
        tangent_recalc.run(
            &mut keys,
            [insert_idx],
            curve.smooth_mode,
            curve.cyclic_handles,
        )?;
        validate_curve_key(keys[insert_idx])?;
        delta.forward_ops.push(EditOp::InsertCurveKey {
            track,
            key: keys[insert_idx],
        });
        let mut neighbor_changes = Vec::new();
        for (i, &k) in keys.iter().enumerate() {
            if i == insert_idx {
                continue;
            }
            validate_curve_key(k)?;
            let orig_idx = if i < insert_idx { i } else { i - 1 };
            let orig = curve.key(ids[orig_idx]).expect("live scalar key");
            if !same_key(orig, k) {
                neighbor_changes.push((ids[orig_idx], k));
            }
        }
        if !neighbor_changes.is_empty() {
            delta.forward_ops.push(EditOp::UpdateCurveKeys {
                track,
                changes: neighbor_changes,
            });
        }
        delta.dirty_tracks.push(track);
    }
    Ok(())
}

/// Atomically updates or inserts keys at `tick` only on member tracks of a
/// [`crate::model::ChannelGroup`] whose bit `(1 << i)` is set in `dirty_mask`.
/// Untouched channels are neither modified nor spuriously keyed.
pub fn plan_set_compound_values_masked(
    doc: &TimelineDoc,
    group_id: ChannelGroupId,
    tick: Tick,
    values: &[f64],
    dirty_mask: u8,
) -> Result<EditDelta> {
    let group = doc
        .channel_group(group_id)
        .ok_or(CoreError::InvalidHandle("channel group"))?;
    let tracks = group.tracks();
    if values.len() != tracks.len() {
        return Err(CoreError::EditRejected(
            "compound value count does not match channel group",
        ));
    }
    for (i, (&track, &value)) in tracks.iter().zip(values.iter()).enumerate() {
        if i >= 8 || (dirty_mask & (1u8 << i)) == 0 {
            continue;
        }
        if !value.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("compound channel value"));
        }
        doc.ensure_track_editable(track)?;
    }
    let mut delta = EditDelta::new(doc, Vec::new());
    let mut tangent_recalc = TangentRecalc::default();
    for (i, (&track, &value)) in tracks.iter().zip(values.iter()).enumerate() {
        if i >= 8 || (dirty_mask & (1u8 << i)) == 0 {
            continue;
        }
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
    Ok(delta)
}

/// Atomically updates or inserts keys across all member tracks of a [`crate::model::ChannelGroup`]
/// (`Vec2`, `Vec3`, `Vec4`, `ColorRgba`, `Euler`) at `tick` in one [`EditDelta`].
pub fn plan_set_compound_values(
    doc: &TimelineDoc,
    group_id: ChannelGroupId,
    tick: Tick,
    values: &[f64],
) -> Result<EditDelta> {
    plan_set_compound_values_masked(doc, group_id, tick, values, u8::MAX)
}

pub fn plan_clip_field_edit(
    doc: &TimelineDoc,
    clip_id: ClipId,
    edit: ClipFieldEdit,
) -> Result<EditOutcome> {
    use ClipFieldEdit as Field;
    let track = doc
        .clip_owner(clip_id)
        .ok_or(CoreError::InvalidHandle("clip"))?;
    doc.ensure_track_editable(track)?;
    let mut clip = doc
        .clip(clip_id)
        .ok_or(CoreError::InvalidHandle("clip"))?
        .clone();
    match edit {
        Field::Start(v) => clip.start = v,
        Field::Duration(v) => clip.duration = v,
        Field::SourceIn(v) => clip.source_in = v,
        Field::LoopMode(v) => clip.loop_mode = v,
        Field::FadeIn(v) => clip.set_fade_duration(true, v)?,
        Field::FadeOut(v) => clip.set_fade_duration(false, v)?,
        Field::FadeEnvelope {
            incoming: true,
            envelope,
        } => clip.fades.incoming = envelope,
        Field::FadeEnvelope {
            incoming: false,
            envelope,
        } => clip.fades.outgoing = envelope,
        Field::LinearSpeed(speed) => {
            let ClipTimeWarp::Linear(value) = &mut clip.time_warp else {
                return Err(CoreError::EditRejected(
                    "convert the curve warp before editing speed",
                ));
            };
            *value = speed;
        }
        Field::ConvertToLinear => {
            if matches!(clip.time_warp, ClipTimeWarp::Curve(_)) {
                clip.time_warp = ClipTimeWarp::Linear(1.0);
            }
        }
    }
    plan_update_clip(doc, clip_id, clip)
}

pub fn plan_marker_field_edit(
    doc: &TimelineDoc,
    marker_id: MarkerId,
    edit: MarkerFieldEdit,
) -> Result<EditOutcome> {
    let track = doc
        .marker_owner(marker_id)
        .ok_or(CoreError::InvalidHandle("marker"))?;
    doc.ensure_track_editable(track)?;
    let old = doc
        .marker(marker_id)
        .ok_or(CoreError::InvalidHandle("marker"))?;
    let mut marker = old.clone();
    match edit {
        MarkerFieldEdit::Start(v) => marker.range = TickRange::try_new(v, old.range.duration())?,
        MarkerFieldEdit::Duration(v) => marker.range = TickRange::try_new(old.range.start(), v)?,
        MarkerFieldEdit::Label(v) => marker.label = v,
        MarkerFieldEdit::Payload(v) => marker.payload = v,
        MarkerFieldEdit::ColorToken(v) => marker.color_token = v,
    }
    if marker.range == old.range
        && marker.label == old.label
        && marker.payload == old.payload
        && marker.color_token == old.color_token
    {
        return Ok(EditOutcome::NoChange);
    }
    let mut delta = EditDelta::new(
        doc,
        vec![EditOp::ReplaceMarker {
            track,
            id: marker_id,
            marker,
        }],
    );
    delta.dirty_tracks.push(track);
    Ok(EditOutcome::Changed(delta))
}

#[cfg(test)]
mod tests {
    use crate::id::DocId;
    use crate::model::{ChannelGroup, CurveTrack, TrackFlags, TrackKind};
    use crate::transaction::{HistoryStack, apply_delta};

    use super::*;

    #[test]
    fn compound_values_atomically_update_and_insert_with_single_undo() {
        let mut doc = TimelineDoc::new(DocId(820));
        let mut r = CurveTrack::default();
        r.insert_key(CurveKey::new(Tick(10), 0.25, KeyTangent::default()))
            .unwrap();
        let tr = doc.add_track(None, TrackKind::Curve(r)).unwrap();
        let tg = doc
            .add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
        let tb = doc
            .add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
        let ta = doc
            .add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
        let group_id = doc
            .add_channel_group(ChannelGroup::ColorRgba([tr, tg, tb, ta]))
            .unwrap();

        let delta =
            plan_set_compound_values(&doc, group_id, Tick(10), &[1.0, 0.5, 0.25, 0.8]).unwrap();
        let mut history = HistoryStack::default();
        let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        history.record(applied, "Set RGBA").unwrap();

        assert_eq!(doc.curve_track(tr).unwrap().values(), &[1.0]);
        assert_eq!(doc.curve_track(tg).unwrap().values(), &[0.5]);
        assert_eq!(doc.curve_track(tb).unwrap().values(), &[0.25]);
        assert_eq!(doc.curve_track(ta).unwrap().values(), &[0.8]);

        // Length mismatch & non-finite rejected.
        assert!(matches!(
            plan_set_compound_values(&doc, group_id, Tick(10), &[1.0, 0.5]),
            Err(CoreError::EditRejected(_))
        ));
        assert!(matches!(
            plan_set_compound_values(&doc, group_id, Tick(10), &[1.0, f64::NAN, 0.0, 1.0]),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));

        // Single undo reverts all 4 channels.
        history.undo(&mut doc).unwrap().unwrap();
        assert_eq!(doc.curve_track(tr).unwrap().values(), &[0.25]);
        assert_eq!(doc.curve_track(tg).unwrap().times(), []);

        // Locked channel rejects the whole compound edit atomically.
        let mut props = doc.track(tb).unwrap().properties().clone();
        props.flags.set(TrackFlags::LOCKED, true);
        doc.set_track_properties(tb, props).unwrap();
        assert!(matches!(
            plan_set_compound_values(&doc, group_id, Tick(10), &[1.0, 0.5, 0.25, 0.8]),
            Err(CoreError::LockedTrack(t)) if t == tb
        ));
    }

    #[test]
    fn key_field_edit_supports_keyframe_type_and_tangent_flags() {
        let mut doc = TimelineDoc::new(DocId(821));
        let mut curve = CurveTrack::default();
        let k0 = curve
            .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
            .unwrap();
        let k1 = curve
            .insert_key(CurveKey::new(
                Tick(30),
                10.0,
                KeyTangent {
                    in_dt: -5.0,
                    in_dv: -5.0,
                    out_dt: 5.0,
                    out_dv: 5.0,
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Aligned,
                    flags: TangentFlags::WEIGHTED,
                },
            ))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let kt_delta = plan_key_field_edit(
            &doc,
            track,
            k0,
            KeyFieldEdit::KeyframeType(KeyframeType::Extreme),
        )
        .unwrap()
        .into_delta()
        .unwrap();
        apply_delta(&mut doc, &kt_delta)
            .unwrap()
            .into_inner()
            .unwrap();
        assert_eq!(doc.key_type(track, k0), KeyframeType::Extreme);

        let tf_delta = plan_key_field_edit(
            &doc,
            track,
            k1,
            KeyFieldEdit::TangentFlags(TangentFlags::empty()),
        )
        .unwrap()
        .into_delta()
        .unwrap();
        apply_delta(&mut doc, &tf_delta)
            .unwrap()
            .into_inner()
            .unwrap();
        let t = doc.curve_track(track).unwrap().key(k1).unwrap().tangent;
        assert!(!t.is_weighted());
        assert!((t.in_dt - (-10.0)).abs() < 1e-12);
        assert!((t.in_dv - (-10.0)).abs() < 1e-12);
    }

    #[test]
    fn compound_values_recalculate_auto_tangents_and_preserve_pre_value_step() {
        let mut doc = TimelineDoc::new(DocId(822));
        let mut x = CurveTrack::default();
        x.insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
            .unwrap();
        let mut mid = CurveKey::new(Tick(10), 10.0, KeyTangent::default());
        mid.pre_value = Some(6.0); // step delta = -4.0
        let mid_id = x.insert_key(mid).unwrap();
        x.insert_key(CurveKey::new(Tick(20), 20.0, KeyTangent::default()))
            .unwrap();
        let tx = doc.add_track(None, TrackKind::Curve(x)).unwrap();

        let mut y = CurveTrack::default();
        y.insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
            .unwrap();
        y.insert_key(CurveKey::new(Tick(20), 20.0, KeyTangent::default()))
            .unwrap();
        let ty = doc.add_track(None, TrackKind::Curve(y)).unwrap();

        let group_id = doc.add_channel_group(ChannelGroup::Vec2([tx, ty])).unwrap();
        let delta = plan_set_compound_values(&doc, group_id, Tick(10), &[30.0, 40.0]).unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();

        let cx = doc.curve_track(tx).unwrap();
        let updated_mid = cx.key(mid_id).unwrap();
        assert_eq!(updated_mid.value, 30.0);
        // pre_value step preserved: 6.0 + (30.0 - 10.0) = 26.0
        assert_eq!(updated_mid.pre_value, Some(26.0));
        // Auto tangents on neighbor keys recalculated.
        assert!(cx.tangents()[0].out_dv > 0.0);

        let cy = doc.curve_track(ty).unwrap();
        assert_eq!(cy.times(), &[Tick(0), Tick(10), Tick(20)]);
        assert_eq!(cy.values(), &[0.0, 40.0, 20.0]);
        assert!(cy.tangents()[0].out_dv > 0.0);
        assert!(cy.tangents()[2].in_dv > 0.0 || cy.tangents()[2].in_dv < 0.0);
    }

    #[test]
    fn compound_values_masked_never_inserts_keys_on_untouched_channels() {
        let mut doc = TimelineDoc::new(DocId(823));
        let mut x = CurveTrack::default();
        x.insert_key(CurveKey::new(Tick(10), 1.0, KeyTangent::default()))
            .unwrap();
        let tx = doc.add_track(None, TrackKind::Curve(x)).unwrap();
        // Y has no key at Tick(10); Z has a key at Tick(0) only and is locked.
        let ty = doc
            .add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
        let mut z = CurveTrack::default();
        z.insert_key(CurveKey::new(Tick(0), 5.0, KeyTangent::default()))
            .unwrap();
        let tz = doc.add_track(None, TrackKind::Curve(z)).unwrap();
        let mut props = doc.track(tz).unwrap().properties().clone();
        props.flags.set(TrackFlags::LOCKED, true);
        doc.set_track_properties(tz, props).unwrap();

        let group_id = doc
            .add_channel_group(ChannelGroup::Vec3([tx, ty, tz]))
            .unwrap();

        // Only channel 0 (X) is dirty: Y must NOT get a key inserted, locked Z must NOT block.
        let delta =
            plan_set_compound_values_masked(&doc, group_id, Tick(10), &[9.0, 99.0, 99.0], 0b001)
                .unwrap();
        apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        assert_eq!(doc.curve_track(tx).unwrap().times(), &[Tick(10)]);
        assert_eq!(doc.curve_track(tx).unwrap().values(), &[9.0]);
        assert_eq!(doc.curve_track(ty).unwrap().times(), []);
        assert_eq!(doc.curve_track(tz).unwrap().times(), &[Tick(0)]);

        // Zero mask returns an empty no-op delta without inserting keys.
        let empty =
            plan_set_compound_values_masked(&doc, group_id, Tick(10), &[0.0, 0.0, 0.0], 0).unwrap();
        assert!(empty.forward_ops.is_empty());

        // Marking locked channel Z dirty rejects cleanly.
        assert!(matches!(
            plan_set_compound_values_masked(&doc, group_id, Tick(10), &[9.0, 0.0, 7.0], 0b100),
            Err(CoreError::LockedTrack(t)) if t == tz
        ));
    }
}
