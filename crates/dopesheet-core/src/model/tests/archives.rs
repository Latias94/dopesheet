use serde_json::{Value, json};

use crate::error::CoreError;
use crate::id::{KeyId, TrackId};
use crate::model::dto::{TimelineDocDto, TrackKindDto};

use super::*;

fn curve_document() -> (TimelineDoc, TrackId, KeyId) {
    let mut doc = TimelineDoc::new(DocId(10));
    let mut curve = CurveTrack::default();
    let removed = curve.insert_key(key(-8, 8.0)).unwrap();
    curve.insert_key(key(0, 1.0)).unwrap();
    curve
        .insert_key(CurveKey {
            pre_value: Some(3.0),
            ..key(2, 4.0)
        })
        .unwrap();
    curve.remove_key(removed).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    (doc, track, removed)
}

#[test]
fn archive_roundtrip_preserves_ids_and_rebuilds_derived_indices() {
    let (mut doc, track, removed) = curve_document();
    let old_track = doc.add_track(None, TrackKind::Group).unwrap();
    let clips = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut warped = clip(0, 100);
    warped.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(track));
    let a = doc.add_clip(clips, warped).unwrap();
    let b = doc.add_clip(clips, clip(10, 15)).unwrap();
    let disposable = doc.add_clip(clips, clip(20, 25)).unwrap();
    doc.remove_clip(clips, disposable).unwrap();
    let group = doc.add_link_group(&[a, b]).unwrap();
    let edge = doc.crossfade(clips, a, b).unwrap().id;
    doc.set_transition_curve(edge, TransitionCurve::SmoothStep)
        .unwrap();
    doc.remove_track(old_track).unwrap();
    let json = serde_json::to_string(&doc).unwrap();
    let mut restored: TimelineDoc = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_string(&restored).unwrap(), json);
    assert_eq!(restored.doc_id(), doc.doc_id());
    assert_eq!(restored.history_head(), doc.history_head());
    assert_eq!(restored.warp_dependents(track).collect::<Vec<_>>(), [a]);
    assert_eq!(
        restored.clip_track(clips).unwrap().max_end(),
        &[Tick(100); 2]
    );
    assert_eq!(restored.crossfade(clips, a, b).unwrap().id, edge);
    assert_eq!(
        restored.transition(edge).unwrap().curve(),
        TransitionCurve::SmoothStep
    );
    assert_eq!(restored.clip(b).unwrap().link_group, Some(group));
    assert_eq!(restored.link_group(group).unwrap().clips(), &[a, b]);
    let curve = restored.curve_track(track).unwrap();
    assert_eq!(curve.right_in_value(1), Some(3.0));
    assert_eq!(curve.dense_index(curve.dense_to_key()[0]), Some(0));
    assert!(curve.dense_index(removed).is_none());
    #[cfg(feature = "edit")]
    assert_eq!(
        restored
            .query_curve_range_bounds(
                track,
                super::super::preview::ReadView::Committed,
                Tick(0).into(),
                Tick(2).into()
            )
            .unwrap()
            .unwrap()
            .max_v,
        4.0
    );

    let restored_id = restored
        .edit_curve_track(track, |curve| curve.insert_key(key(8, 8.0)))
        .unwrap();
    assert_eq!(
        restored_id,
        doc.edit_curve_track(track, |curve| curve.insert_key(key(8, 8.0)))
            .unwrap()
    );
    assert_eq!(restored_id.index(), removed.index());
    assert_ne!(restored_id, removed);
    let fresh_clip = restored.add_clip(clips, clip(20, 25)).unwrap();
    assert_eq!(fresh_clip, doc.add_clip(clips, clip(20, 25)).unwrap());
    assert_eq!(fresh_clip.index(), disposable.index());
    assert_ne!(fresh_clip, disposable);
    let fresh_track = restored.add_track(None, TrackKind::Group).unwrap();
    assert_eq!(fresh_track, doc.add_track(None, TrackKind::Group).unwrap());
    assert_eq!(fresh_track.index(), old_track.index());
    assert_ne!(fresh_track, old_track);
}

#[test]
fn malformed_json_rejects_unordered_times_mismatched_lengths_and_nonfinite_values() {
    let (doc, _, _) = curve_document();
    let original = serde_json::to_value(&doc).unwrap();
    for (field, corrupt) in [
        ("times", json!([2, 0])),
        ("values", json!([1])),
        ("values", json!([1, null])),
    ] {
        let mut archive = original.clone();
        archive["tracks"]["live"][0][1]["kind"]["Curve"][field] = corrupt;
        assert!(
            serde_json::from_value::<TimelineDoc>(archive).is_err(),
            "accepted malformed {field}"
        );
    }
    let mut with_nan = original;
    with_nan["tracks"]["live"][0][1]["kind"]["Curve"]["values"][0] = json!(54321);
    let invalid_json = serde_json::to_string(&with_nan)
        .unwrap()
        .replace("54321", "NaN");
    assert!(serde_json::from_str::<TimelineDoc>(&invalid_json).is_err());

    let mut dto = TimelineDocDto::from(&doc);
    let TrackKindDto::Curve(curve) = &mut dto.tracks.live[0].1.kind else {
        panic!("curve DTO")
    };
    curve.values[0] = f64::NAN;
    assert!(matches!(
        TimelineDoc::try_from(dto),
        Err(CoreError::InvariantViolation(_))
    ));
}

#[test]
fn archive_validates_tangent_domains_frame_rates_and_references() {
    let (doc, _, _) = curve_document();
    let original = serde_json::to_value(&doc).unwrap();
    let mut archives = [
        original.clone(),
        original.clone(),
        original.clone(),
        original,
    ];
    archives[0]["timebase"]["frame_rate"]["den"] = json!(0);
    archives[1]["tracks"]["live"][0][1]["kind"]["Curve"]["tangents"][0]["in_dt"] = json!(1.0);
    archives[2]["root_tracks"][0]["generation"] = json!(2);
    archives[3]["tracks"]["live"][0][1]["kind"]["Curve"]["dense_to_key"][0]["index"] =
        json!(u32::MAX);
    assert!(serde_json::from_value::<TimelineDoc>(archives[0].clone()).is_err());
    for archive in &archives[1..] {
        let dto = serde_json::from_value::<TimelineDocDto>(archive.clone()).unwrap();
        assert!(matches!(
            TimelineDoc::try_from(dto),
            Err(CoreError::InvariantViolation(_))
        ));
    }
}

#[test]
fn archive_rejects_nonunit_quats_and_invalid_marker_ranges() {
    let mut doc = TimelineDoc::new(DocId(11));
    let mut quats = QuatTrack::default();
    quats
        .insert_key(Tick::ZERO, [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    doc.add_track(None, TrackKind::Quat(quats)).unwrap();
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        markers,
        Marker::new(TickRange::default(), PayloadId(1), "hit".into()),
    )
    .unwrap();
    let archive = serde_json::to_value(&doc).unwrap();
    let mut invalid_range = archive.clone();
    invalid_range["markers"]["live"][0][1]["range"]["duration"] = Value::from(-1);
    assert!(serde_json::from_value::<TimelineDoc>(invalid_range).is_err());
    let mut invalid_quat = archive;
    invalid_quat["tracks"]["live"][0][1]["kind"]["Quat"]["quats"][0][3] = Value::from(5);
    assert!(serde_json::from_value::<TimelineDoc>(invalid_quat).is_err());
}

#[test]
fn archive_rejects_crossfades_without_media_handles() {
    let mut doc = TimelineDoc::new(DocId(12));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    doc.add_clip(track, clip(0, 100)).unwrap();
    doc.add_clip(track, clip(80, 180)).unwrap();
    let mut dto = TimelineDocDto::from(&doc);
    let tight = Some(TickRange::try_new(Tick::ZERO, Tick(100)).unwrap());
    for (_, entry) in &mut dto.clips.live {
        entry.available_range = tight;
    }
    assert!(
        TimelineDoc::try_from(dto).is_err(),
        "DTO restoration must enforce crossfade handle margins"
    );
}

#[test]
fn frozen_v01_json_archive_restores_with_v02_defaults() {
    // This fixture was emitted by the v0.1 serializer and is kept verbatim.
    let archive = include_str!("fixtures/v0.1.json");
    let doc: TimelineDoc = serde_json::from_str(archive).unwrap();
    assert_eq!(doc.doc_id(), DocId(42));
    assert_eq!(doc.root_tracks().len(), 4);
    let dto = TimelineDocDto::from(&doc);
    assert_eq!(dto.tracks.high_water, [] as [(u32, u32); 0]);
    assert_eq!(dto.clips.high_water, [] as [(u32, u32); 0]);
    assert_eq!(dto.transitions.high_water, [] as [(u32, u32); 0]);
    assert_eq!(dto.markers.high_water, [] as [(u32, u32); 0]);
    assert_eq!(dto.link_groups.high_water, [] as [(u32, u32); 0]);
    assert_eq!(dto.channel_groups.high_water, [] as [(u32, u32); 0]);
    let TrackKindDto::Curve(curve) = &dto.tracks.live[0].1.kind else {
        panic!("curve DTO")
    };
    assert_eq!(curve.modifiers, [] as [crate::curve::CurveModifier; 0]);
    assert_eq!(curve.key_high_water, [] as [(u32, u32); 0]);
    assert_eq!(
        crate::eval::evaluate_curve_at(&doc, doc.root_tracks()[0], Tick(5).into(), None).unwrap(),
        7.0
    );
    let TrackKindDto::Quat(quat) = &dto.tracks.live[1].1.kind else {
        panic!("quaternion DTO")
    };
    assert!(quat.in_tangents.is_empty() && quat.out_tangents.is_empty());
    assert_eq!(quat.key_high_water, [] as [(u32, u32); 0]);
    let TrackKindDto::Discrete(discrete) = &dto.tracks.live[2].1.kind else {
        panic!("discrete DTO")
    };
    assert_eq!(discrete.key_high_water, [] as [(u32, u32); 0]);
    assert_eq!(dto.clips.live[0].1.loop_mode, ClipLoopMode::Clamp);
}

#[test]
fn v02_archive_roundtrip_preserves_modifier_loop_and_hermite_schema() {
    use crate::curve::{CurveModifier, WaveBlend, WaveShape};

    let (mut doc, track, _) = curve_document();
    let modifiers = vec![
        CurveModifier::Stepped {
            step_ticks: Tick(2),
            offset_ticks: Tick(-1),
            range: None,
        },
        CurveModifier::Noise {
            scale_ticks: 1.5,
            strength: 3.0,
            phase_ticks: -0.5,
            seed: 123,
            octaves: 4,
            range: None,
        },
        CurveModifier::Wave {
            shape: WaveShape::Triangle,
            blend: WaveBlend::Multiplicative,
            period_ticks: 4.0,
            amplitude: 2.0,
            phase: 0.25,
            offset: 1.0,
            range: Some(TickRange::try_new(Tick(0), Tick(4)).unwrap()),
        },
        CurveModifier::Limits {
            min_v: Some(-5.0),
            max_v: None,
            range: None,
        },
    ];
    doc.edit_curve_track(track, |curve| curve.set_modifiers(modifiers.clone()))
        .unwrap();
    let mut quat = QuatTrack::default();
    quat.insert_hermite_key(
        Tick(0),
        [0.0, 0.0, 0.0, 1.0],
        [0.0; 4],
        [1.0, 0.0, 0.0, 0.0],
    )
    .unwrap();
    quat.insert_hermite_key(
        Tick(10),
        [0.0, 0.0, 0.0, -1.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0; 4],
    )
    .unwrap();
    let rotation = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut repeating = clip(0, 10);
    repeating.available_range = Some(TickRange::try_new(Tick::ZERO, Tick(10)).unwrap());
    repeating.loop_mode = ClipLoopMode::PingPong;
    let repeating = doc.add_clip(clips, repeating).unwrap();

    let json = serde_json::to_string(&doc).unwrap();
    let restored: TimelineDoc = serde_json::from_str(&json).unwrap();
    assert_ne!(restored.instance_id(), doc.instance_id());
    assert!(!json.contains("instance_id"));
    assert_eq!(serde_json::to_string(&restored).unwrap(), json);
    assert_eq!(restored.curve_track(track).unwrap().modifiers(), modifiers);
    assert_eq!(
        restored.clip(repeating).unwrap().loop_mode,
        ClipLoopMode::PingPong
    );
    assert_eq!(
        crate::eval::evaluate_quat_at(&restored, rotation, Tick(5).into(), None).unwrap(),
        crate::eval::evaluate_quat_at(&doc, rotation, Tick(5).into(), None).unwrap()
    );
    let mut malformed = TimelineDocDto::from(&restored);
    let TrackKindDto::Curve(curve) = &mut malformed.tracks.live[0].1.kind else {
        panic!("curve DTO")
    };
    curve.modifiers[0] = CurveModifier::Stepped {
        step_ticks: Tick::ZERO,
        offset_ticks: Tick::ZERO,
        range: None,
    };
    assert!(TimelineDoc::try_from(malformed).is_err());
}
#[test]
fn legacy_schema_rejects_mixed_fields_and_unknown_versions() {
    let original: Value = serde_json::from_str(include_str!("fixtures/v0.1.json")).unwrap();
    let doc: TimelineDoc = serde_json::from_value(original.clone()).unwrap();
    assert_eq!(doc.layer_order_policy(), LayerOrderPolicy::LegacySlotOrder);
    for (key, value) in [
        ("schema_version", json!(1)),
        ("schema_version", json!(3)),
        ("schema_version", Value::Null),
        ("layer_order_policy", json!("TrackTreePreorder")),
        ("layer_stack_direction", json!("BottomUp")),
        ("explicit_layer_order", json!([])),
    ] {
        let mut bad = original.clone();
        bad[key] = value;
        assert!(serde_json::from_value::<TimelineDoc>(bad).is_err());
    }
    let mut mixed = original;
    mixed["clips"]["live"][0][1]["fades"] = json!({"incoming":null,"outgoing":null});
    assert!(serde_json::from_value::<TimelineDoc>(mixed).is_err());
    let mut v2 = serde_json::to_value(&doc).unwrap();
    assert_eq!(v2["schema_version"], 2);
    assert!(v2["clips"]["live"][0][1].get("fade_in").is_none());
    v2["clips"]["live"][0][1]["fade_in"] = json!(1);
    assert!(serde_json::from_value::<TimelineDoc>(v2).is_err());
}

#[test]
fn v2_directed_transition_and_layer_order_survive_json() {
    use crate::model::{FadeCurve, FadeEnvelope, LayerStackDirection};
    let mut doc = TimelineDoc::new(DocId(3));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let phase = FadeEnvelope {
        start: Tick(-20),
        duration: Tick(45),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    };
    let mut left = clip(0, 100);
    left.fades.incoming = Some(phase);
    let a = doc.add_clip(track, left).unwrap();
    let b = doc.add_clip(track, clip(80, 180)).unwrap();
    let edge = doc.crossfade(track, a, b).unwrap().id;
    let envelope = TransitionEnvelope {
        phase,
        rising_clip: a,
    };
    doc.set_transition_envelope(edge, envelope).unwrap();
    doc.set_explicit_layer_order(vec![group, track]).unwrap();
    doc.set_layer_stack_direction(LayerStackDirection::BottomUp)
        .unwrap();
    let json = serde_json::to_string(&doc).unwrap();
    let restored: TimelineDoc = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.transition(edge).unwrap().envelope, envelope);
    assert_eq!(restored.clip(a).unwrap().fades.incoming, Some(phase));
    assert_eq!(restored.explicit_layer_order(), [group, track]);
    assert_eq!(
        restored.layer_stack_direction(),
        LayerStackDirection::BottomUp
    );
    #[cfg(feature = "binary")]
    {
        let bounded =
            TimelineDoc::from_json_str_with_limits(&json, &crate::binary::DecodeLimits::default())
                .unwrap();
        assert_eq!(serde_json::to_string(&bounded).unwrap(), json);
    }
    let value = serde_json::to_value(&doc).unwrap();
    let mut mixed = value.clone();
    mixed["transitions"]["live"][0][1]["curve"] = json!("Linear");
    assert!(serde_json::from_value::<TimelineDoc>(mixed).is_err());
    let mut bad = value.clone();
    bad["transitions"]["live"][0][1]["envelope"]["rising_clip"]["generation"] = json!(999);
    assert!(serde_json::from_value::<TimelineDoc>(bad).is_err());
    let mut duplicate = value;
    duplicate["explicit_layer_order"][1] = json!(group);
    assert!(serde_json::from_value::<TimelineDoc>(duplicate).is_err());
}

#[cfg(feature = "binary")]
#[test]
fn bounded_json_applies_raw_and_canonical_limits() {
    use crate::binary::DecodeLimits;
    let fixture = include_bytes!("fixtures/v0.1.json");
    let limits = DecodeLimits::default();
    let migrated = TimelineDoc::from_json_slice_with_limits(fixture, &limits).unwrap();
    let v2 = serde_json::to_string(&migrated).unwrap();
    let restored = TimelineDoc::from_json_str_with_limits(&v2, &limits).unwrap();
    assert_eq!(serde_json::to_string(&restored).unwrap(), v2);
    for tight in [
        DecodeLimits {
            max_input_bytes: fixture.len() - 1,
            ..limits
        },
        DecodeLimits {
            max_peak_memory_bytes: 64,
            ..limits
        },
        DecodeLimits {
            max_total_clips: 0,
            ..limits
        },
        DecodeLimits {
            max_tracks: 3,
            ..limits
        },
        DecodeLimits {
            max_total_keys: 0,
            ..limits
        },
        DecodeLimits {
            max_validation_work_units: 1,
            ..limits
        },
    ] {
        assert!(matches!(
            TimelineDoc::from_json_slice_with_limits(fixture, &tight),
            Err(CoreError::CapacityExceeded { .. })
        ));
    }
    assert!(TimelineDoc::from_json_str_with_limits(&(v2 + "{}"), &limits).is_err());
}

#[cfg(feature = "binary")]
#[test]
fn bounded_json_counts_externally_tagged_enums_towards_depth() {
    let (doc, _, _) = curve_document();
    let mut value = serde_json::to_value(doc).unwrap();
    // The document, arena, live list, entry, track, enum and payload use seven levels.
    let limits = crate::binary::DecodeLimits::default();
    let mut nested = Value::Null;
    for _ in 0..57 {
        nested = json!({"Nested": nested});
    }
    for valid in [true, false] {
        value["tracks"]["live"][0][1]["kind"]["Curve"]["extra"] = nested.clone();
        let input = serde_json::to_string(&value).unwrap();
        assert_eq!(
            TimelineDoc::from_json_str_with_limits(&input, &limits).is_ok(),
            valid
        );
        nested = json!({"Nested": nested});
    }
}
