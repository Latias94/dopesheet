#![allow(clippy::float_cmp)]

use alloc::{collections::BTreeMap, vec, vec::Vec};

use proptest::prelude::*;

use crate::curve::{Interpolation, KeyTangent, QuatInterp};
use crate::id::{DocId, PayloadId, ScalarCurveRef};
use crate::time::{FrameRate, Tick, TickRange, TickReal};

use super::*;

fn key(tick: i64, value: f64) -> CurveKey {
    CurveKey::new(
        Tick(tick),
        value,
        KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        },
    )
}

fn clip(start: i64, end: i64) -> Clip {
    let range = TickRange::try_new(Tick(start), Tick(end - start)).unwrap();
    Clip::new(range, Tick::ZERO, FrameRate::FPS_24, PayloadId(7)).unwrap()
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn scalar_dual_valued_knot_keeps_the_incoming_endpoint_and_exact_value() {
    let mut curve = CurveTrack::default();
    let left = curve.insert_key(key(0, 0.0)).unwrap();
    let right = curve
        .insert_key(CurveKey {
            pre_value: Some(10.0),
            ..key(10, 40.0)
        })
        .unwrap();
    assert_eq!(curve.left_out_value(0), Some(0.0));
    assert_eq!(curve.right_in_value(1), Some(10.0));
    assert_eq!(curve.exact_value(1), Some(40.0));
    assert_eq!(curve.pre_value_by_key(right), Some(10.0));
    assert_eq!(curve.samples().held_value_at(Tick(5).into(), 0.0), 5.0);
    assert_eq!(curve.samples().held_value_at(Tick(10).into(), 0.0), 40.0);
    curve
        .update_key(
            right,
            CurveKey {
                tick: Tick(-10),
                ..curve.key(right).unwrap()
            },
        )
        .unwrap();
    assert_eq!(curve.dense_to_key(), &[right, left]);
    assert_eq!(curve.right_in_value(0), Some(10.0));
    curve.remove_key(right).unwrap();
    let replacement = curve.insert_key(key(-10, 12.0)).unwrap();
    assert_eq!(replacement.index(), right.index());
    assert_ne!(replacement.generation(), right.generation());
    assert_eq!(curve.dense_index(right), None);
    assert_eq!(curve.pre_values().entries(), []);
}

#[test]
fn quaternion_and_discrete_key_updates_keep_identity_and_order() {
    let mut quats = QuatTrack::default();
    let a = quats
        .insert_key(Tick(2), [0.0, 0.0, 0.0, 2.0], QuatInterp::Slerp)
        .unwrap();
    let b = quats
        .insert_key(Tick(6), [f64::MAX, f64::MAX, 0.0, 0.0], QuatInterp::Squad)
        .unwrap();
    assert_eq!(quats.quats()[0], [0.0, 0.0, 0.0, 1.0]);
    assert!(
        quats
            .update_key(b, Tick(1), [0.0; 4], QuatInterp::Constant)
            .is_err()
    );
    assert_eq!(quats.times(), &[Tick(2), Tick(6)]);
    quats
        .update_key(
            b,
            Tick(1),
            [f64::MIN_POSITIVE, 0.0, 0.0, 0.0],
            QuatInterp::Constant,
        )
        .unwrap();
    assert_eq!(quats.dense_to_key(), &[b, a]);
    assert_eq!(quats.dense_index(a), Some(1));
    assert_eq!(quats.remove_key(b).unwrap().1, [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(quats.dense_index(b), None);

    let mut discrete = DiscreteTrack::default();
    let a = discrete.insert_key(Tick(3), PayloadId(2)).unwrap();
    let b = discrete.insert_key(Tick(1), PayloadId(5)).unwrap();
    assert!(discrete.update_key(b, Tick(3), PayloadId(9)).is_err());
    discrete.update_key(b, Tick(4), PayloadId(9)).unwrap();
    assert_eq!(discrete.dense_to_key(), &[a, b]);
    assert_eq!(discrete.payloads(), &[PayloadId(2), PayloadId(9)]);
    assert_eq!(discrete.remove_key(a).unwrap(), (Tick(3), PayloadId(2)));
    assert_eq!(discrete.dense_index(a), None);
    assert_eq!(discrete.dense_index(b), Some(0));
}

#[test]
fn hierarchy_rejects_cycles_and_non_group_parents_without_publishing() {
    let mut doc = TimelineDoc::new(DocId(1));
    let root = doc.add_track(None, TrackKind::Group).unwrap();
    let group = doc.add_track(Some(root), TrackKind::Group).unwrap();
    let leaf = doc
        .add_track(Some(group), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    assert_eq!(doc.ancestors_of(leaf).collect::<Vec<_>>(), [group, root]);
    let head = doc.history_head();
    assert!(doc.reparent_track(root, Some(group)).is_err());
    assert!(doc.reparent_track(group, Some(leaf)).is_err());
    assert!(doc.remove_track(root).is_err());
    assert_eq!(doc.history_head(), head);
    doc.reparent_track(leaf, None).unwrap();
    assert_eq!(doc.root_tracks(), [root, leaf]);
    assert_eq!(doc.children_of(group).unwrap(), []);
    doc.remove_track(group).unwrap();
    let other = doc.add_track(Some(root), TrackKind::Group).unwrap();
    assert_eq!(other.index(), group.index());
    assert_ne!(other, group);
    assert!(doc.track(group).is_none());
}

#[test]
fn markers_are_sorted_and_link_membership_is_bidirectional() {
    let mut doc = TimelineDoc::new(DocId(2));
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let make_marker = |tick| {
        Marker::new(
            TickRange::try_new(Tick(tick), Tick::ZERO).unwrap(),
            PayloadId(1),
            "point".into(),
        )
    };
    let last = doc.add_marker(markers, make_marker(20)).unwrap();
    let first = doc.add_marker(markers, make_marker(5)).unwrap();
    let middle = doc.add_marker(markers, make_marker(5)).unwrap();
    let TrackKind::Marker(track) = doc.track(markers).unwrap().kind() else {
        panic!("marker track")
    };
    assert_eq!(track.markers(), &[first, middle, last]);
    doc.replace_marker(markers, last, make_marker(0)).unwrap();
    assert_eq!(doc.marker(last).unwrap().range.start(), Tick::ZERO);
    assert!(doc.remove_track(markers).is_err());
    doc.remove_marker(markers, middle).unwrap();
    assert!(doc.marker(middle).is_none());

    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let a = doc.add_clip(track, clip(0, 10)).unwrap();
    let b = doc.add_clip(track, clip(10, 20)).unwrap();
    let group = doc.add_link_group(&[b, a]).unwrap();
    assert_eq!(doc.link_group(group).unwrap().clips(), &[a, b]);
    assert_eq!(doc.clip(a).unwrap().link_group, Some(group));
    doc.remove_clip(track, b).unwrap();
    assert_eq!(doc.link_group(group).unwrap().clips(), &[a]);
    doc.remove_link_group(group).unwrap();
    assert_eq!(doc.clip(a).unwrap().link_group, None);
}

#[test]
fn nested_clips_preserve_the_long_hit_and_crossfade_authority() {
    let mut doc = TimelineDoc::new(DocId(3));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = doc.add_clip(track, clip(0, 100)).unwrap();
    let b = doc.add_clip(track, clip(1, 2)).unwrap();
    let c = doc.add_clip(track, clip(3, 4)).unwrap();
    let head = doc.history_head();
    assert!(doc.add_clip(track, clip(1, 8)).is_err());
    assert!(
        doc.set_clip_placement_policy(track, ClipPlacementPolicy::StrictNonOverlapping)
            .is_err()
    );
    assert_eq!(doc.history_head(), head);
    let index = doc.clip_track(track).unwrap();
    assert_eq!(index.clips(), &[a, b, c]);
    assert_eq!(index.max_end(), &[Tick(100); 3]);
    for (time, expected) in [
        (0, vec![0]),
        (1, vec![0, 1]),
        (2, vec![0]),
        (3, vec![0, 2]),
        (80, vec![0]),
        (100, vec![]),
    ] {
        assert_eq!(
            index.query_active_indices(Tick(time)).collect::<Vec<_>>(),
            expected
        );
    }
    let edge = doc.crossfade(track, a, c).unwrap().id;
    doc.set_transition_curve(edge, TransitionCurve::SmoothStep)
        .unwrap();
    doc.remove_clip(track, b).unwrap();
    assert_eq!(doc.crossfade(track, a, c).unwrap().id, edge);
    assert_eq!(
        doc.transition(edge).unwrap().curve(),
        TransitionCurve::SmoothStep
    );
    assert!(doc.crossfade(track, a, b).is_none());
    doc.remove_clip(track, c).unwrap();
    assert!(doc.transition(edge).is_none());
}

#[test]
fn source_map_checks_interior_warp_extrema_and_keeps_failed_edits_atomic() {
    let mut doc = TimelineDoc::new(DocId(4));
    let mut curve = CurveTrack::default();
    let a = curve
        .insert_key(CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                out_dt: 4.0,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    curve
        .insert_key(CurveKey::new(
            Tick(12),
            0.0,
            KeyTangent {
                in_dt: -4.0,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut media = clip(0, 12);
    media.available_range = Some(TickRange::try_new(Tick::ZERO, Tick(8)).unwrap());
    media.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    let id = doc.add_clip(track, media).unwrap();
    assert_eq!(doc.warp_dependents(warp).collect::<Vec<_>>(), [id]);
    let head = doc.history_head();
    assert!(
        doc.edit_curve_track(warp, |curve| {
            let mut raised = curve.key(a).unwrap();
            raised.tangent.out_dv = 30.0;
            curve.update_key(a, raised)
        })
        .is_err()
    );
    assert_eq!(doc.history_head(), head);
    assert_eq!(
        doc.clip_source_tick_at(id, Tick(4).into()).unwrap(),
        TickReal::ZERO
    );
    assert!(doc.remove_track(warp).is_err());
    doc.remove_clip(track, id).unwrap();
    assert!(doc.warp_dependents(warp).next().is_none());
    doc.remove_track(warp).unwrap();
}

#[test]
fn source_phase_preserves_samples_and_wide_linear_offsets() {
    let mut original = clip(0, 20);
    original.source_in = Tick(100);
    original.time_warp = ClipTimeWarp::Linear(-0.75);
    original.warp_phase_offset = Tick(3);
    let mut right = original.clone();
    right.duration = Tick(12);
    right.warp_phase_offset = Tick(11);
    let a = original
        .source_tick_at(TickReal::try_from_f64(8.5).unwrap(), None)
        .unwrap();
    let b = right
        .source_tick_at(TickReal::try_from_f64(0.5).unwrap(), None)
        .unwrap();
    assert_eq!(a, b);
    assert_eq!(b, TickReal::try_from_f64(91.375).unwrap());
    close(
        right.source_frame_at(TickReal::ZERO, None, 24).unwrap(),
        91.75,
    );

    let mut wide = clip(0, 3);
    wide.source_in = Tick::MIN;
    wide.warp_phase_offset = Tick::MAX;
    assert_eq!(
        wide.source_tick_at(TickReal::ZERO, None).unwrap(),
        Tick(-1).into()
    );
    assert_eq!(
        wide.source_tick_at(Tick(1).into(), None).unwrap(),
        TickReal::ZERO
    );
    wide.available_range = Some(TickRange::try_new(Tick(-1), Tick(3)).unwrap());
    assert!(wide.validate_clip_source_bounds(None).is_ok());
    assert!(
        wide.validate_source_window(Tick(-1), Tick(3), None)
            .is_err()
    );
}

#[test]
fn direct_edits_reject_crossfades_without_media_handles() {
    let mut doc = TimelineDoc::new(DocId(77));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut a = clip(0, 100);
    a.available_range = Some(TickRange::try_new(Tick(0), Tick(100)).unwrap());
    let mut b = clip(80, 180);
    b.available_range = Some(TickRange::try_new(Tick(0), Tick(100)).unwrap());
    doc.add_clip(track, a).unwrap();
    assert!(
        doc.add_clip(track, b).is_err(),
        "direct add_clip must enforce crossfade handle margins"
    );
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn stable_curve_keys_follow_random_inserts_removals_and_reorders(actions in prop::collection::vec((0_u8..4, -30_i64..31, any::<i16>()), 0..100)) {
        let mut curve = CurveTrack::default();
        let mut oracle = BTreeMap::new();
        let mut dead = Vec::new();
        for (action, tick, value) in actions {
            let sample = key(tick, f64::from(value));
            match action {
                0 => match oracle.entry(tick) {
                    alloc::collections::btree_map::Entry::Vacant(slot) => { slot.insert((curve.insert_key(sample).unwrap(), sample.value)); }
                    alloc::collections::btree_map::Entry::Occupied(_) => { prop_assert!(curve.insert_key(sample).is_err()); }
                },
                1 => {
                    if let Some((id, _)) = oracle.remove(&tick) {
                        prop_assert_eq!(curve.remove_key(id).unwrap().tick, Tick(tick));
                        dead.push(id);
                    }
                }
                2 => {
                    if let Some((&old, &(id, _))) = oracle.first_key_value() {
                        let result = curve.update_key(id, sample);
                        if old == tick || !oracle.contains_key(&tick) {
                            prop_assert!(result.is_ok());
                            oracle.remove(&old);
                            oracle.insert(tick, (id, sample.value));
                        } else {
                            prop_assert!(result.is_err());
                        }
                    }
                }
                _ => {
                    let ordered: Vec<_> = oracle.iter().rev().map(|(&t, &(id, value))| (id, key(-t, value))).collect();
                    curve.replace_keys_in_order(&ordered).unwrap();
                    oracle = ordered.iter().map(|&(id, sample)| (sample.tick.0, (id, sample.value))).collect();
                }
            }
            prop_assert_eq!(curve.times().len(), oracle.len());
            prop_assert_eq!(curve.values().len(), oracle.len());
            prop_assert_eq!(curve.tangents().len(), oracle.len());
            for (index, (&tick, &(id, value))) in oracle.iter().enumerate() {
                prop_assert_eq!(curve.times()[index], Tick(tick));
                prop_assert_eq!(curve.values()[index], value);
                prop_assert_eq!(curve.dense_to_key()[index], id);
                prop_assert_eq!(curve.dense_index(id), Some(index));
            }
            for &id in &dead {
                prop_assert_eq!(curve.dense_index(id), None);
            }
        }
    }

    #[test]
    fn clip_index_and_max_overlap_match_brute_force(input in prop::collection::vec((-20_i64..21, 1_i64..30), 0..40), allow_overlap in any::<bool>()) {
        let mut doc = TimelineDoc::new(DocId(5));
        let policy = if allow_overlap { ClipPlacementPolicy::AllowCrossfadeOverlap } else { ClipPlacementPolicy::StrictNonOverlapping };
        let limit = if allow_overlap { 2 } else { 1 };
        let track = doc.add_track(None, TrackKind::Clip(ClipTrack::new(policy))).unwrap();
        let mut oracle = Vec::new();
        for (start, duration) in input {
            let end = start + duration;
            let allowed = (start..end).all(|tick| oracle.iter().filter(|&&(a, b, _)| a <= tick && tick < b).count() < limit);
            let result = doc.add_clip(track, clip(start, end));
            prop_assert_eq!(result.is_ok(), allowed);
            if let Ok(id) = result {
                oracle.push((start, end, id));
            }
        }
        oracle.sort_unstable_by_key(|&(start, _, id)| (start, id));
        let index = doc.clip_track(track).unwrap();
        for tick in -22..53 {
            let expected: Vec<_> = oracle.iter().enumerate().filter_map(|(index, &(start, end, _))| (start <= tick && tick < end).then_some(index)).collect();
            prop_assert_eq!(index.query_active_indices(Tick(tick)).collect::<Vec<_>>(), expected);
        }
    }
}

#[cfg(feature = "serde")]
mod archives;
mod composition_schema;
#[cfg(feature = "edit")]
mod editing;

#[test]
fn legacy_transition_refits_when_the_overlap_changes() {
    let mut doc = TimelineDoc::new(DocId(222));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut left = clip(0, 100);
    left.set_legacy_fades(Tick(10), Tick(20)).unwrap();
    let a = doc.add_clip(track, left).unwrap();
    let b = doc.add_clip(track, clip(60, 160)).unwrap();
    let id = doc.crossfade(track, a, b).unwrap().id;
    doc.set_transition_curve(id, TransitionCurve::SmoothStep)
        .unwrap();
    doc.replace_clip(track, b, clip(80, 180)).unwrap();
    let expected =
        TransitionEnvelope::from_legacy_curve(Tick(20), TransitionCurve::SmoothStep, b).unwrap();
    assert_eq!(doc.transition(id).unwrap().envelope, expected);
    let restored = TimelineDoc::try_from(dto::TimelineDocDto::from(&doc)).unwrap();
    assert_eq!(
        restored.layer_order_policy(),
        LayerOrderPolicy::TrackTreePreorder
    );
    assert_eq!(restored.clip(a).unwrap().fades, doc.clip(a).unwrap().fades);
    assert_eq!(restored.transition(id).unwrap().envelope, expected);
    #[cfg(feature = "binary")]
    {
        let bytes = crate::binary::encode_doc(&doc).unwrap();
        let decoded = crate::binary::decode_doc(&bytes).unwrap();
        assert_eq!(
            decoded.layer_order_policy(),
            LayerOrderPolicy::TrackTreePreorder
        );
        assert_eq!(crate::binary::encode_doc(&decoded).unwrap(), bytes);

        let mut legacy_doc = doc.clone();
        legacy_doc
            .set_layer_order_policy(LayerOrderPolicy::LegacySlotOrder)
            .unwrap();
        let v1_bytes = crate::binary::encode_doc_v1_compatible(&legacy_doc).unwrap();
        let v1_decoded = crate::binary::decode_doc(&v1_bytes).unwrap();
        assert_eq!(
            v1_decoded.layer_order_policy(),
            LayerOrderPolicy::LegacySlotOrder
        );
        assert_eq!(
            v1_decoded.clip(a).unwrap().fades,
            doc.clip(a).unwrap().fades
        );
        assert_eq!(v1_decoded.transition(id).unwrap().envelope, expected);
    }
    #[cfg(feature = "serde")]
    {
        let json = serde_json::to_string(&doc).unwrap();
        assert!(json.contains("\"schema_version\":2"));
        let decoded: TimelineDoc = serde_json::from_str(&json).unwrap();
        assert_eq!(
            decoded.layer_order_policy(),
            LayerOrderPolicy::TrackTreePreorder
        );
        assert_eq!(decoded.clip(a).unwrap().fades, doc.clip(a).unwrap().fades);
        assert_eq!(decoded.transition(id).unwrap().envelope, expected);
        assert_eq!(serde_json::to_string(&decoded).unwrap(), json);
    }
}
