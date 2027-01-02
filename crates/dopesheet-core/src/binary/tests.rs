use alloc::{string::String, vec, vec::Vec};

use proptest::prelude::*;

use crate::curve::{
    AngleUnit, CurveModifier, CurveSmoothMode, EasingDir, EasingKind, EasingSpec, EulerOrder,
    Extrapolation, Interpolation, KeyTangent, TangentMode, WaveBlend, WaveShape,
};
use crate::error::CoreError;
use crate::eval::{evaluate_curve_at, evaluate_quat_at};
use crate::id::{BindingSlotId, ChannelPathId, DocId, PayloadId, ScalarCurveRef, TrackId};
use crate::model::{
    ChannelGroup, Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey,
    CurveTrack, DiscreteTrack, Marker, MarkerTrack, QuatTrack, TargetBinding, TimelineDoc,
    TrackFlags, TrackKind, TrackProperties, TransitionCurve, UnitTag,
};
use crate::time::{
    FLICKS_PER_SECOND, FrameRate, SmallGrouping, TempoCurve, TempoMap, TempoPoint, Tick, TickRange,
    TimeSigChange, TimeSigMap, Timebase,
};

use super::{
    DSBIN_HEADER_LEN, DSBIN_MAGIC, DSBIN_VERSION, DecodeLimits, decode_doc, decode_doc_with_limits,
    encode_doc, encode_doc_into, inspect_header,
};

fn build_rich_doc() -> (TimelineDoc, TrackId, TrackId) {
    let mut doc = TimelineDoc::new(DocId(42));
    let timebase = Timebase {
        ticks_per_second: FLICKS_PER_SECOND,
        frame_rate: FrameRate::try_new(24_000, 1_001).unwrap(),
        tempo_map: TempoMap::try_new(
            FLICKS_PER_SECOND,
            vec![
                TempoPoint::try_new(0.0, 120.0, TempoCurve::LinearRamp).unwrap(),
                TempoPoint::try_new(4.0, 148.5, TempoCurve::Constant).unwrap(),
            ],
        )
        .unwrap(),
        time_sig_map: TimeSigMap::try_new(vec![
            TimeSigChange {
                bar: 0,
                numerator: 4,
                denominator: 4,
                beat_grouping: None,
            },
            TimeSigChange {
                bar: 2,
                numerator: 7,
                denominator: 8,
                beat_grouping: Some(SmallGrouping::try_new(&[2, 2, 3]).unwrap()),
            },
        ])
        .unwrap(),
    };
    doc.set_timebase(timebase).unwrap();

    let group = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        group,
        TrackProperties {
            name: String::from("Hero Rig"),
            flags: TrackFlags::from_bits(0x8000_0000),
            unit: UnitTag::Custom(77),
            binding: Some(TargetBinding {
                slot: BindingSlotId(3),
                channel: ChannelPathId(9),
            }),
        },
    )
    .unwrap();

    let mut curve = CurveTrack::default();
    curve.set_default_value(1.25).unwrap();
    curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
    curve.cyclic_handles = true;
    curve.pre_extrapolation = Extrapolation::PingPong;
    curve.post_extrapolation = Extrapolation::CycleWithOffset;
    let k0 = curve
        .insert_key(CurveKey {
            tick: Tick(0),
            value: 0.5,
            tangent: KeyTangent {
                in_dt: -10.0,
                in_dv: -0.2,
                out_dt: 15.0,
                out_dv: 0.4,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                flags: crate::curve::TangentFlags::WEIGHTED,
            },
            pre_value: None,
        })
        .unwrap();
    let k1 = curve
        .insert_key(CurveKey {
            tick: Tick(100),
            value: 2.5,
            tangent: KeyTangent {
                in_dt: -5.0,
                in_dv: 0.1,
                out_dt: 5.0,
                out_dv: -0.1,
                interpolation: Interpolation::Easing(EasingSpec {
                    kind: EasingKind::Elastic,
                    dir: EasingDir::InOut,
                }),
                tangent_mode: TangentMode::Aligned,
                flags: crate::curve::TangentFlags::empty(),
            },
            pre_value: Some(-1.0),
        })
        .unwrap();
    let k2 = curve
        .insert_key(CurveKey::new(
            Tick(200),
            3.0,
            KeyTangent {
                interpolation: Interpolation::Constant,
                tangent_mode: TangentMode::Vector,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let _ = curve.remove_key(k2).unwrap();
    let _ = (k0, k1);
    curve
        .add_modifier(CurveModifier::Stepped {
            step_ticks: Tick(12),
            offset_ticks: Tick(3),
            range: Some(TickRange::try_new(Tick(0), Tick(60)).unwrap()),
        })
        .unwrap();
    curve
        .add_modifier(CurveModifier::Noise {
            scale_ticks: 24.0,
            strength: 0.3,
            phase_ticks: 5.5,
            seed: 0xDEAD_BEEF_CAFE_BABE,
            octaves: 3,
            range: None,
        })
        .unwrap();
    curve
        .add_modifier(CurveModifier::Wave {
            shape: WaveShape::Triangle,
            blend: WaveBlend::Multiplicative,
            period_ticks: 50.0,
            amplitude: 0.25,
            phase: 0.125,
            offset: 1.0,
            range: Some(TickRange::try_new(Tick(20), Tick(80)).unwrap()),
        })
        .unwrap();
    curve
        .add_modifier(CurveModifier::Limits {
            min_v: Some(-5.0),
            max_v: Some(5.0),
            range: None,
        })
        .unwrap();
    let curve_id = doc.add_track(Some(group), TrackKind::Curve(curve)).unwrap();

    let mut curve_y = CurveTrack::default();
    curve_y
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    let curve_y_id = doc
        .add_track(Some(group), TrackKind::Curve(curve_y))
        .unwrap();

    let mut curve_z = CurveTrack::default();
    curve_z
        .insert_key(CurveKey::new(Tick(0), 10.0, KeyTangent::default()))
        .unwrap();
    let curve_z_id = doc
        .add_track(Some(group), TrackKind::Curve(curve_z))
        .unwrap();

    doc.add_channel_group(ChannelGroup::Euler {
        tracks: [curve_id, curve_y_id, curve_z_id],
        order: EulerOrder::Zxy,
        unit: AngleUnit::Radians,
    })
    .unwrap();

    let mut quat = QuatTrack::default();
    quat.insert_hermite_key(
        Tick(0),
        [0.0, 0.0, 0.0, 1.0],
        [0.0; 4],
        [4.0 / FLICKS_PER_SECOND as f64, 0.0, 0.0, 0.0],
    )
    .unwrap();
    quat.insert_hermite_key(
        Tick(FLICKS_PER_SECOND),
        [0.0, 0.0, 0.0, 1.0],
        [-4.0 / FLICKS_PER_SECOND as f64, 0.0, 0.0, 0.0],
        [0.0; 4],
    )
    .unwrap();
    let quat_id = doc.add_track(Some(group), TrackKind::Quat(quat)).unwrap();

    let mut discrete = DiscreteTrack::default();
    discrete.insert_key(Tick(10), PayloadId(9001)).unwrap();
    let _discrete_id = doc
        .add_track(Some(group), TrackKind::Discrete(discrete))
        .unwrap();

    let mut warp_curve = CurveTrack::default();
    warp_curve
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    warp_curve
        .insert_key(CurveKey::new(Tick(100), 100.0, KeyTangent::default()))
        .unwrap();
    let warp_id = doc.add_track(None, TrackKind::Curve(warp_curve)).unwrap();

    let clip_track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut c1 = Clip::new(
        TickRange::try_new(Tick(0), Tick(40)).unwrap(),
        Tick(0),
        FrameRate::try_new(24, 1).unwrap(),
        PayloadId(1),
    )
    .unwrap();
    c1.available_range = Some(TickRange::try_new(Tick(0), Tick(200)).unwrap());
    c1.loop_mode = ClipLoopMode::PingPong;
    c1.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_id));
    let c1_id = doc.add_clip(clip_track, c1).unwrap();

    let mut c2 = Clip::new(
        TickRange::try_new(Tick(30), Tick(40)).unwrap(),
        Tick(20),
        FrameRate::try_new(24, 1).unwrap(),
        PayloadId(2),
    )
    .unwrap();
    c2.available_range = Some(TickRange::try_new(Tick(0), Tick(200)).unwrap());
    c2.loop_mode = ClipLoopMode::Clamp;
    c2.time_warp = ClipTimeWarp::Linear(1.5);
    let c2_id = doc.add_clip(clip_track, c2).unwrap();

    let xfade = doc.crossfade(clip_track, c1_id, c2_id).unwrap().id;
    doc.set_transition_curve(xfade, TransitionCurve::SmoothStep)
        .unwrap();
    doc.add_link_group(&[c1_id, c2_id]).unwrap();

    let marker_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        marker_track,
        Marker {
            id: crate::id::MarkerId::from_raw(0, 0),
            range: TickRange::try_new(Tick(10), Tick(25)).unwrap(),
            payload: PayloadId(55),
            color_token: 0xFF88_22AA,
            label: String::from("Impact — 高潮"),
        },
    )
    .unwrap();

    (doc, curve_id, quat_id)
}

#[test]
fn round_trip_preserves_every_canonical_feature_and_issues_fresh_instance_id() {
    let (doc, curve_id, quat_id) = build_rich_doc();
    let bytes = encode_doc(&doc).unwrap();
    let header = inspect_header(&bytes).unwrap();
    assert_eq!(header.version, DSBIN_VERSION);
    assert_eq!(header.flags, 0);
    assert_eq!(header.payload_len as usize, bytes.len() - DSBIN_HEADER_LEN);

    let restored = decode_doc(&bytes).unwrap();
    assert_ne!(restored.instance_id(), doc.instance_id());
    assert_eq!(restored.doc_id(), doc.doc_id());
    assert_eq!(restored.history_head(), doc.history_head());
    assert_eq!(restored.publish_rev(), doc.publish_rev());

    // Re-encoding the restored document must produce byte-identical output!
    let mut reencoded = Vec::new();
    encode_doc_into(&restored, &mut reencoded).unwrap();
    assert_eq!(bytes, reencoded);

    // Runtime evaluation parity on modified curve and CubicHermite quat track.
    for tick in [0, 15, 45, 75, 100, 150] {
        let orig = evaluate_curve_at(&doc, curve_id, Tick(tick).into(), None).unwrap();
        let dec = evaluate_curve_at(&restored, curve_id, Tick(tick).into(), None).unwrap();
        assert_eq!(orig.to_bits(), dec.to_bits());
    }
    let q_orig = evaluate_quat_at(&doc, quat_id, Tick(FLICKS_PER_SECOND / 2).into(), None).unwrap();
    let q_dec =
        evaluate_quat_at(&restored, quat_id, Tick(FLICKS_PER_SECOND / 2).into(), None).unwrap();
    assert_eq!(q_orig, q_dec);
}

#[cfg(feature = "edit")]
#[test]
fn dsbin_preserves_high_water_generation_marks_across_undo_branch_reload() {
    use crate::transaction::{EditDelta, EditOp, HistoryStack, apply_delta};

    let mut doc = TimelineDoc::new(DocId(77));
    let track = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut history = HistoryStack::default();

    let delta_ins = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: CurveKey::new(Tick(10), 1.0, KeyTangent::default()),
        }],
    );
    let applied = apply_delta(&mut doc, &delta_ins)
        .unwrap()
        .into_inner()
        .unwrap();
    history.record(applied, "insert k0").unwrap();
    let k0 = doc.curve_track(track).unwrap().dense_to_key()[0];

    let delta_del = EditDelta::new(&doc, vec![EditOp::RemoveCurveKey { track, id: k0 }]);
    let applied = apply_delta(&mut doc, &delta_del)
        .unwrap()
        .into_inner()
        .unwrap();
    history.record(applied, "delete k0").unwrap();

    // Re-insert in same slot (bumps generation to 2), then undo both to restore k0 (gen 1)
    // while slot 0 retains max_generation = 2.
    let delta_ins2 = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: CurveKey::new(Tick(20), 2.0, KeyTangent::default()),
        }],
    );
    let applied = apply_delta(&mut doc, &delta_ins2)
        .unwrap()
        .into_inner()
        .unwrap();
    history.record(applied, "insert gen2").unwrap();
    let k0_gen2 = doc.curve_track(track).unwrap().dense_to_key()[0];
    assert_ne!(k0, k0_gen2);

    history.undo(&mut doc).unwrap();
    history.undo(&mut doc).unwrap();
    assert_eq!(doc.curve_track(track).unwrap().dense_to_key()[0], k0);

    // Round-trip through .dsbin, then remove k0 and insert a new key:
    // MUST NOT reissue `k0_gen2`!
    let blob = encode_doc(&doc).unwrap();
    let mut restored = decode_doc(&blob).unwrap();
    let delta_del_after = EditDelta::new(&restored, vec![EditOp::RemoveCurveKey { track, id: k0 }]);
    apply_delta(&mut restored, &delta_del_after)
        .unwrap()
        .into_inner()
        .unwrap();
    let delta_new = EditDelta::new(
        &restored,
        vec![EditOp::InsertCurveKey {
            track,
            key: CurveKey::new(Tick(30), 3.0, KeyTangent::default()),
        }],
    );
    apply_delta(&mut restored, &delta_new)
        .unwrap()
        .into_inner()
        .unwrap();
    let fresh_id = restored.curve_track(track).unwrap().dense_to_key()[0];
    assert_ne!(fresh_id, k0);
    assert_ne!(fresh_id, k0_gen2);
    assert_eq!(fresh_id.generation(), k0_gen2.generation() + 1);
}

#[test]
fn hostile_framing_crc_and_limit_checks_fail_atomically() {
    let (doc, _, _) = build_rich_doc();
    let valid = encode_doc(&doc).unwrap();

    // Bad magic.
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_doc(&bad_magic),
        Err(CoreError::InvariantViolation(_))
    ));

    // Unsupported version.
    let mut bad_ver = valid.clone();
    bad_ver[4..6].copy_from_slice(&3u16.to_le_bytes());
    assert!(matches!(
        decode_doc(&bad_ver),
        Err(CoreError::InvariantViolation(_))
    ));

    // Non-zero flags.
    let mut bad_flags = valid.clone();
    bad_flags[6..8].copy_from_slice(&1u16.to_le_bytes());
    assert!(matches!(
        decode_doc(&bad_flags),
        Err(CoreError::InvariantViolation(_))
    ));

    // Bitflip in payload triggers CRC mismatch.
    let mut flipped = valid.clone();
    flipped[DSBIN_HEADER_LEN + 3] ^= 0x01;
    assert!(matches!(
        decode_doc(&flipped),
        Err(CoreError::InvariantViolation("dsbin crc32 mismatch"))
    ));

    // Trailing byte rejected.
    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(matches!(
        decode_doc(&trailing),
        Err(CoreError::InvariantViolation(
            "dsbin payload length mismatch"
        ))
    ));

    // Truncated header & payload rejected.
    assert!(decode_doc(&valid[..DSBIN_HEADER_LEN - 1]).is_err());
    assert!(decode_doc(&valid[..valid.len() - 1]).is_err());

    // Input size limit enforced.
    let tight_input = DecodeLimits {
        max_input_bytes: valid.len() - 1,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_doc_with_limits(&valid, tight_input),
        Err(CoreError::CapacityExceeded { .. })
    ));

    // Peak memory budget enforced before full materialization.
    let tight_mem = DecodeLimits {
        max_peak_memory_bytes: 256,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_doc_with_limits(&valid, tight_mem),
        Err(CoreError::CapacityExceeded { .. })
    ));

    // Modifier limit enforced.
    let tight_mods = DecodeLimits {
        max_modifiers_per_track: 2,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_doc_with_limits(&valid, tight_mods),
        Err(CoreError::CapacityExceeded { .. })
    ));

    // String limit enforced.
    let tight_str = DecodeLimits {
        max_string_bytes: 3,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_doc_with_limits(&valid, tight_str),
        Err(CoreError::CapacityExceeded { .. })
    ));

    // Every single-byte bitflip across the entire blob must be rejected cleanly.
    for idx in 0..valid.len() {
        let mut mutated = valid.clone();
        mutated[idx] ^= 0x80;
        assert!(
            decode_doc(&mutated).is_err(),
            "bitflip at byte {idx} was accepted"
        );
    }

    // Forged huge declared length with valid CRC fails immediately before allocating.
    let mut forged_payload = vec![0u8; 64];
    forged_payload[32..36].copy_from_slice(&u32::MAX.to_le_bytes()); // fake huge count
    let mut forged = Vec::with_capacity(DSBIN_HEADER_LEN + forged_payload.len());
    forged.extend_from_slice(&DSBIN_MAGIC);
    forged.extend_from_slice(&DSBIN_VERSION.to_le_bytes());
    forged.extend_from_slice(&0u16.to_le_bytes());
    forged.extend_from_slice(&(forged_payload.len() as u32).to_le_bytes());
    forged.extend_from_slice(&super::crc32::crc32(&forged_payload).to_le_bytes());
    forged.extend_from_slice(&forged_payload);
    assert!(decode_doc(&forged).is_err());
}

#[test]
fn memoized_shared_warp_validation_defeats_quadratic_amplification_and_enforces_work_budget() {
    let mut doc = TimelineDoc::new(DocId(99));
    let mut warp = CurveTrack::default();
    for i in 0..500_i64 {
        warp.insert_key(CurveKey::new(
            Tick(i * 10),
            (i * 10) as f64,
            KeyTangent::default(),
        ))
        .unwrap();
    }
    let warp_id = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
    let clip_track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
        )
        .unwrap();

    // 200 clips all referencing the same 500-key warp window [0..1000] would cost 200 * 100 = 20_000
    // unmemoized scan units, but with memoization it costs only ~100 + 200 = ~300 scan units!
    for i in 0..200_i64 {
        let mut c = Clip::new(
            TickRange::try_new(Tick(i * 1_000), Tick(1_000)).unwrap(),
            Tick(0),
            FrameRate::try_new(24, 1).unwrap(),
            PayloadId(i as u64),
        )
        .unwrap();
        c.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_id));
        doc.add_clip(clip_track, c).unwrap();
    }

    let bytes = encode_doc(&doc).unwrap();

    // Budget comfortably above memoized cost (~1,500) yet far below unmemoized cost (~20,000+)!
    let memoized_ok = DecodeLimits {
        max_validation_work_units: 3_000,
        ..DecodeLimits::default()
    };
    assert!(decode_doc_with_limits(&bytes, memoized_ok).is_ok());

    // Tiny work budget cleanly rejects with CapacityExceeded.
    let too_tight = DecodeLimits {
        max_validation_work_units: 50,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_doc_with_limits(&bytes, too_tight),
        Err(CoreError::CapacityExceeded { .. })
    ));
}

proptest! {
    #[test]
    fn random_and_mutated_bytes_never_panic_or_oom(noise in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode_doc(&noise);
    }

    #[test]
    fn valid_curves_roundtrip_bit_identical(
        key_count in 0usize..32,
        seed in any::<u64>(),
        default_val in -1000.0f64..1000.0f64,
    ) {
        let mut doc = TimelineDoc::new(DocId(seed));
        let mut curve = CurveTrack::default();
        curve.set_default_value(default_val).unwrap();
        let mut t = -1000_i64;
        for i in 0..key_count {
            t += 1 + ((seed.wrapping_add(i as u64) % 97) as i64);
            let val = ((i as f64) * 1.375) - 10.0;
            curve.insert_key(CurveKey::new(Tick(t), val, KeyTangent::default())).unwrap();
        }
        let track_id = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let bytes = encode_doc(&doc).unwrap();
        let restored = decode_doc(&bytes).unwrap();
        let reencoded = encode_doc(&restored).unwrap();
        prop_assert_eq!(bytes, reencoded);
        prop_assert_eq!(
            doc.curve_track(track_id).unwrap().times(),
            restored.curve_track(track_id).unwrap().times()
        );
        prop_assert_eq!(
            doc.curve_track(track_id).unwrap().values(),
            restored.curve_track(track_id).unwrap().values()
        );
    }
}

fn budgets(values: [usize; 8], work: u64) -> DecodeLimits {
    DecodeLimits {
        max_input_bytes: values[0],
        max_tracks: values[1],
        max_total_keys: values[2],
        max_total_clips: values[3],
        max_total_markers: values[4],
        max_modifiers_per_track: values[5],
        max_string_bytes: values[6],
        max_peak_memory_bytes: values[7],
        max_validation_work_units: work,
    }
}

proptest! {
    #[test]
    fn budget_intersection_is_a_meet(
        a in any::<[usize; 8]>(), b in any::<[usize; 8]>(), c in any::<[usize; 8]>(),
        x in any::<u64>(), y in any::<u64>(), z in any::<u64>(),
    ) {
        let expected = budgets(core::array::from_fn(|i| a[i].min(b[i])), x.min(y));
        let (a, b, c) = (budgets(a, x), budgets(b, y), budgets(c, z));
        let zero = budgets([0; 8], 0);
        prop_assert_eq!(a.intersect(b), expected);
        prop_assert_eq!(a.intersect(b), b.intersect(a));
        prop_assert_eq!(a.intersect(a), a);
        prop_assert_eq!(a.intersect(zero), zero);
        prop_assert_eq!(a.intersect(b).intersect(c), a.intersect(b.intersect(c)));
    }
}

#[test]
fn frozen_v1_archive_migrates_and_reencodes_exactly() {
    // v1 empty document, DocId 42, default tempo and meter.
    const GOLDEN: &[u8] = &[
        68, 83, 66, 84, 1, 0, 0, 0, 162, 0, 0, 0, 171, 16, 167, 157, 42, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 154, 14, 42, 0, 0, 0,
        0, 60, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 94, 64,
        0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0,
    ];
    let doc = decode_doc(GOLDEN).unwrap();
    assert_eq!(
        doc.layer_order_policy(),
        crate::LayerOrderPolicy::LegacySlotOrder
    );
    assert_eq!(super::encode_doc_v1_compatible(&doc).unwrap(), GOLDEN);
    let mut reused = alloc::vec![0xff; GOLDEN.len() + 10];
    let ptr = reused.as_ptr();
    super::encode_doc_v1_compatible_into(&doc, &mut reused).unwrap();
    assert_eq!(reused, GOLDEN);
    assert_eq!(reused.as_ptr(), ptr);
    let migrated = decode_doc(&encode_doc(&doc).unwrap()).unwrap();
    assert_eq!(super::encode_doc_v1_compatible(&migrated).unwrap(), GOLDEN);
    assert!(super::encode_doc_v1_compatible(&TimelineDoc::new(DocId(42))).is_err());
}
fn reframe(mut bytes: Vec<u8>) -> Vec<u8> {
    let len = (bytes.len() - DSBIN_HEADER_LEN) as u32;
    bytes[8..12].copy_from_slice(&len.to_le_bytes());
    let crc = super::crc32::crc32(&bytes[DSBIN_HEADER_LEN..]);
    bytes[12..16].copy_from_slice(&crc.to_le_bytes());
    bytes
}

#[test]
fn tagged_sections_are_bounded_exact_and_never_downgrade() {
    let doc = TimelineDoc::new(DocId(3));
    let bytes = encode_doc(&doc).unwrap();
    let header = &bytes[..16];
    let core = &bytes[16..];
    let optional = [99, 0, 0, 0, 2, 0, 0, 0, 7, 8];
    let mut required = optional;
    required[2] = 1;
    let extra = reframe([header, &optional, core].concat());
    let restored = decode_doc(&extra).unwrap();
    assert_eq!(encode_doc(&restored).unwrap(), bytes);
    for payload in [
        optional.to_vec(),
        [core, core].concat(),
        [core, &required].concat(),
        [core, &[0]].concat(),
    ] {
        assert!(decode_doc(&reframe([header, &payload].concat())).is_err());
    }
    for (offset, delta) in [(18, 1), (18, 2), (20, 1), (20, 255), (24, 4)] {
        let mut bad = bytes.clone();
        bad[offset] = bad[offset].wrapping_add(delta);
        assert!(decode_doc(&reframe(bad)).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    trailing[20] += 1;
    assert!(decode_doc(&reframe(trailing)).is_err());
    let limits = DecodeLimits {
        max_validation_work_units: 4,
        ..DecodeLimits::default()
    };
    assert!(decode_doc_with_limits(&extra, limits).is_err());
    let empty = [99, 0, 0, 0, 0, 0, 0, 0];
    let flooded = reframe([bytes.as_slice(), &empty.repeat(1024)].concat());
    assert!(matches!(
        decode_doc(&flooded),
        Err(CoreError::CapacityExceeded { .. })
    ));
    let mut legacy = doc;
    legacy
        .set_layer_order_policy(crate::LayerOrderPolicy::LegacySlotOrder)
        .unwrap();
    let mut mislabeled = super::encode_doc_v1_compatible(&legacy).unwrap();
    mislabeled[4] = 2;
    assert!(decode_doc(&mislabeled).is_err());
}

#[test]
fn all_envelope_domains_and_explicit_composition_round_trip() {
    use crate::model::{
        ClipFades, FadeCurve, FadeEnvelope, LayerOrderPolicy, LayerStackDirection,
        TransitionEnvelope,
    };
    let mut doc = TimelineDoc::new(DocId(88));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut add = |start| {
        doc.add_clip(
            track,
            Clip::new(
                TickRange::try_new(Tick(start), Tick(100)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(9),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let a = add(0);
    let b = add(60);
    let edge = doc.crossfade(track, a, b).unwrap().id;
    doc.set_layer_order_policy(LayerOrderPolicy::LegacySlotOrder)
        .unwrap();
    let legacy = super::encode_doc_v1_compatible(&doc).unwrap();
    let restored = decode_doc(&legacy).unwrap();
    assert_eq!(
        restored.transition(edge).unwrap().envelope,
        doc.transition(edge).unwrap().envelope
    );
    let fade = |curve| FadeEnvelope {
        start: Tick(-8),
        duration: Tick(110),
        curve,
    };
    let envelope = TransitionEnvelope {
        phase: fade(FadeCurve::SmoothStep),
        rising_clip: a,
    };
    doc.set_transition_envelope(edge, envelope).unwrap();
    assert!(super::encode_doc_v1_compatible(&doc).is_err());
    for (id, incoming, outgoing) in [
        (a, FadeCurve::Linear, FadeCurve::SmoothStep),
        (
            b,
            FadeCurve::CubicBezier {
                x1: 0.1,
                y1: 0.4,
                x2: 0.7,
                y2: 0.9,
            },
            FadeCurve::Exponential { exponent: 2.5 },
        ),
    ] {
        let mut clip = doc.clip(id).unwrap().clone();
        clip.fades = ClipFades {
            incoming: Some(fade(incoming)),
            outgoing: Some(fade(outgoing)),
        };
        doc.replace_clip(track, id, clip).unwrap();
    }
    assert!(super::encode_doc_v1_compatible(&doc).is_err());
    doc.set_explicit_layer_order(vec![group, track]).unwrap();
    doc.set_layer_stack_direction(LayerStackDirection::BottomUp)
        .unwrap();
    let bytes = encode_doc(&doc).unwrap();
    let decoded = decode_doc(&bytes).unwrap();
    assert_eq!(decoded.layer_order_policy(), LayerOrderPolicy::Explicit);
    assert_eq!(
        decoded.layer_stack_direction(),
        LayerStackDirection::BottomUp
    );
    assert_eq!(decoded.explicit_layer_order(), [group, track]);
    assert_eq!(decoded.transition(edge).unwrap().envelope, envelope);
    for id in [a, b] {
        assert_eq!(decoded.clip(id).unwrap().fades, doc.clip(id).unwrap().fades);
    }
    assert_eq!(encode_doc(&decoded).unwrap(), bytes);
    let mut offset = 16;
    while offset < bytes.len() {
        let len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start + len;
        let mut duplicate = bytes.clone();
        duplicate.extend_from_slice(&bytes[offset..end]);
        assert!(decode_doc(&reframe(duplicate)).is_err());
        let mut missing = bytes.clone();
        missing.drain(offset..end);
        assert!(decode_doc(&reframe(missing)).is_err());
        match bytes[offset] {
            2 | 3 => {
                let mut stale = bytes.clone();
                stale[start + 8] ^= 1;
                assert!(decode_doc(&reframe(stale)).is_err());
                let mut bad = bytes.clone();
                if bytes[offset] == 3 {
                    bad[end - 1] ^= 1;
                } else {
                    bad[end - 8..end].copy_from_slice(&f64::NAN.to_le_bytes());
                }
                assert!(decode_doc(&reframe(bad)).is_err());
            }
            4 => {
                let mut bad = bytes.clone();
                bad.copy_within(end - 8..end, end - 16);
                assert!(decode_doc(&reframe(bad)).is_err());
            }
            _ => {}
        }
        offset = end;
    }
}

#[test]
fn dsbin_v2_tags_5_6_7_round_trip_and_strict_v1_rejection() {
    use crate::binary::encode_doc_v1_compatible;
    use crate::curve::{QuatInterp, TangentFlags};
    use crate::model::{DiscreteKind, KeyframeType, LayerOrderPolicy, PayloadMeta, PayloadMetaKey};

    let mut doc = TimelineDoc::new(DocId(801));
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                in_dt: -10.0,
                in_dv: -2.0,
                out_dt: 10.0,
                out_dv: 2.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::empty(), // explicitly non-weighted Aligned!
            },
        ))
        .unwrap();
    let k1 = curve
        .insert_key(CurveKey::new(
            Tick(60),
            5.0,
            KeyTangent {
                in_dt: -12.0,
                in_dv: -1.0,
                out_dt: 12.0,
                out_dv: 1.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT,
            },
        ))
        .unwrap();
    curve.set_key_type(k0, KeyframeType::Extreme).unwrap();
    curve.set_key_type(k1, KeyframeType::Breakdown).unwrap();
    let t_curve = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let mut quat = QuatTrack::default();
    let q0 = quat
        .insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    quat.set_key_type(q0, KeyframeType::MovingHold).unwrap();
    let t_quat = doc.add_track(None, TrackKind::Quat(quat)).unwrap();

    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    let d0 = disc.insert_key(Tick(10), PayloadId(7)).unwrap();
    disc.set_key_type(d0, KeyframeType::Jitter).unwrap();
    let t_disc = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();

    doc.upsert_payload_meta(
        PayloadMetaKey::Global(PayloadId(7)),
        PayloadMeta {
            label: "Walk".into(),
            color_token: 3,
        },
    )
    .unwrap();
    doc.upsert_payload_meta(
        PayloadMetaKey::Track(t_disc, PayloadId(7)),
        PayloadMeta {
            label: "Sprint".into(),
            color_token: 5,
        },
    )
    .unwrap();

    // v2 round-trip preserves Tags 5, 6, and 7 bit-for-bit (including explicit non-weighted Aligned).
    let bytes = encode_doc(&doc).unwrap();
    let decoded = decode_doc(&bytes).unwrap();
    assert_eq!(
        decoded.curve_track(t_curve).unwrap().key_type(k0),
        KeyframeType::Extreme
    );
    assert_eq!(
        decoded.curve_track(t_curve).unwrap().key_type(k1),
        KeyframeType::Breakdown
    );
    assert_eq!(
        decoded.curve_track(t_curve).unwrap().tangents()[0].flags,
        TangentFlags::empty()
    );
    assert_eq!(
        decoded.curve_track(t_curve).unwrap().tangents()[1].flags,
        TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT
    );
    let TrackKind::Quat(dq) = decoded.track(t_quat).unwrap().kind() else {
        unreachable!();
    };
    assert_eq!(dq.key_type(q0), KeyframeType::MovingHold);
    let TrackKind::Discrete(dd) = decoded.track(t_disc).unwrap().kind() else {
        unreachable!();
    };
    assert_eq!(dd.kind(), DiscreteKind::Enum);
    assert_eq!(dd.key_type(d0), KeyframeType::Jitter);
    assert_eq!(
        decoded
            .resolve_payload_meta(t_disc, PayloadId(7))
            .unwrap()
            .label,
        "Sprint"
    );
    assert_eq!(encode_doc(&decoded).unwrap(), bytes);

    // Strict v1 downgrade rejection for every new v0.8 semantic feature.
    let mut base = TimelineDoc::new(DocId(802));
    base.set_layer_order_policy(LayerOrderPolicy::LegacySlotOrder)
        .unwrap();
    let mut c = CurveTrack::default();
    let ck = c
        .insert_key(CurveKey::new(
            Tick(0),
            1.0,
            KeyTangent {
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::WEIGHTED,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let tc = base.add_track(None, TrackKind::Curve(c)).unwrap();
    // Baseline legacy-compatible doc succeeds.
    assert!(encode_doc_v1_compatible(&base).is_ok());

    // 1. Non-weighted Aligned cannot round-trip v1 losslessly.
    let mut non_weighted = base.clone();
    non_weighted
        .edit_curve_track(tc, |track| {
            let mut k = track.key(ck).unwrap();
            k.tangent.flags = TangentFlags::empty();
            track.update_key(ck, k)
        })
        .unwrap();
    assert!(encode_doc_v1_compatible(&non_weighted).is_err());

    // 2. MIRRORED_WEIGHT cannot round-trip v1 losslessly.
    let mut mirrored = base.clone();
    mirrored
        .edit_curve_track(tc, |track| {
            let mut k = track.key(ck).unwrap();
            k.tangent.flags = TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT;
            track.update_key(ck, k)
        })
        .unwrap();
    assert!(encode_doc_v1_compatible(&mirrored).is_err());

    // 3. KeyframeType cannot round-trip v1 losslessly.
    let mut typed = base.clone();
    typed
        .edit_curve_track(tc, |track| track.set_key_type(ck, KeyframeType::Extreme))
        .unwrap();
    assert!(encode_doc_v1_compatible(&typed).is_err());

    // 4. PayloadMetaTable cannot round-trip v1 losslessly.
    let mut with_meta = base.clone();
    with_meta
        .upsert_payload_meta(
            PayloadMetaKey::Global(PayloadId(1)),
            PayloadMeta {
                label: "Idle".into(),
                color_token: 1,
            },
        )
        .unwrap();
    assert!(encode_doc_v1_compatible(&with_meta).is_err());

    // 5. Bounded JSON decoding enforces max_total_keys and max_string_bytes on payload_meta.
    #[cfg(feature = "serde")]
    {
        let mut meta_doc = TimelineDoc::new(DocId(91));
        meta_doc
            .upsert_payload_meta(
                PayloadMetaKey::Global(PayloadId(1)),
                PayloadMeta {
                    label: "LongLabel".into(),
                    color_token: 1,
                },
            )
            .unwrap();
        meta_doc
            .upsert_payload_meta(
                PayloadMetaKey::Global(PayloadId(2)),
                PayloadMeta {
                    label: "B".into(),
                    color_token: 2,
                },
            )
            .unwrap();
        let json =
            serde_json::to_string(&crate::model::dto::TimelineDocDto::from(&meta_doc)).unwrap();
        let tight_keys = DecodeLimits {
            max_total_keys: 1,
            ..DecodeLimits::default()
        };
        assert!(TimelineDoc::from_json_str_with_limits(&json, &tight_keys).is_err());
        let tight_str = DecodeLimits {
            max_string_bytes: 4,
            ..DecodeLimits::default()
        };
        assert!(TimelineDoc::from_json_str_with_limits(&json, &tight_str).is_err());

        // Reject tangent_flags_explicit: false.
        let bad_explicit = json.replace(
            "\"tangent_flags_explicit\":true",
            "\"tangent_flags_explicit\":false",
        );
        assert!(
            TimelineDoc::from_json_str_with_limits(&bad_explicit, &DecodeLimits::default())
                .is_err()
        );
    }
}

#[test]
fn dsbin_v2_roundtrips_50_crossfade_transitions_with_empty_trailing_arenas() {
    let mut doc = TimelineDoc::new(DocId(92));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    // 51 overlapping clips produce 50 crossfade transitions with empty trailing arenas,
    // exercising exact 32-byte v2 transition wire sizing in `read_arena`.
    for i in 0..51_i64 {
        let clip = Clip::new(
            TickRange::try_new(Tick(i * 50), Tick(75)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(i as u64 + 1),
        )
        .unwrap();
        doc.add_clip(track, clip).unwrap();
    }
    assert_eq!(doc.clip_track(track).unwrap().clips().len(), 51);

    let bytes = encode_doc(&doc).unwrap();
    let decoded = decode_doc(&bytes).unwrap();
    assert_eq!(decoded.clip_track(track).unwrap().clips().len(), 51);
    let clips = decoded.clip_track(track).unwrap().clips();
    for pair in clips.windows(2) {
        assert!(decoded.crossfade(track, pair[0], pair[1]).is_some());
    }
}
