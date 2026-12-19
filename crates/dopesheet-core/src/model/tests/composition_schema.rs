use crate::curve::{CurveModifier, Extrapolation, WaveBlend, WaveShape, eval_quat_hermite};
use crate::eval::{
    BlendMode, CompiledCurveBatch, CursorState, CurveEvalRequest, EvalCursor, evaluate_curve_at,
    evaluate_quat_at, sample_clips,
};
use crate::model::dto::{TimelineDocDto, TrackKindDto};

use super::*;

fn constant_wave(offset: f64, range: Option<TickRange>) -> CurveModifier {
    CurveModifier::Wave {
        shape: WaveShape::Sine,
        blend: WaveBlend::Additive,
        period_ticks: 10.0,
        amplitude: 0.0,
        phase: 0.0,
        offset,
        range,
    }
}

#[test]
#[allow(deprecated)] // Exercise the v0.3 compatibility entry point.
fn canonical_restore_is_available_without_serde_and_instances_never_alias() {
    let mut doc = TimelineDoc::new(DocId(100));
    let mut curve = CurveTrack::default();
    let first = curve.insert_key(key(0, 0.0)).unwrap();
    curve.insert_key(key(10, 10.0)).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let dto = TimelineDocDto::from(&doc);
    let mut a = TimelineDoc::try_from(dto.clone()).unwrap();
    let mut b = TimelineDoc::try_from(dto).unwrap();
    assert_ne!(doc.instance_id(), a.instance_id());
    assert_ne!(a.instance_id(), b.instance_id());
    assert_ne!(a.clone().instance_id(), a.instance_id());
    a.edit_curve_track(track, |curve| curve.update_key(first, key(0, 2.0)))
        .unwrap();
    b.edit_curve_track(track, |curve| curve.update_key(first, key(0, 8.0)))
        .unwrap();
    assert_eq!(a.doc_id(), b.doc_id());
    assert_eq!(a.history_head(), b.history_head());
    assert_eq!(a.publish_rev(), b.publish_rev());
    assert_eq!(
        a.track(track).unwrap().revision(),
        b.track(track).unwrap().revision()
    );
    let requests = [CurveEvalRequest {
        track,
        slot: 0,
        weight: 1.0,
        blend: BlendMode::Override,
    }];
    let mut batch = CompiledCurveBatch::new();
    let mut out = [0.0];
    batch.compile(&a, &requests, 1).unwrap();
    batch
        .evaluate(&a, Tick(5).into(), &[0.0], &mut out)
        .unwrap();
    assert_eq!(out, [6.0]);
    assert!(!batch.is_valid_for(&b));
    assert!(matches!(
        batch.evaluate(&b, Tick(5).into(), &[0.0], &mut out),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert_eq!(out, [6.0]);
    batch
        .evaluate_sync(&b, &requests, Tick(5).into(), &[0.0], &mut out)
        .unwrap();
    assert_eq!(out, [9.0]);
}

#[test]
fn modifiers_are_ordered_validated_and_use_raw_time_for_range_membership() {
    let mut curve = CurveTrack::default();
    curve.insert_key(key(0, 0.0)).unwrap();
    curve.insert_key(key(20, 20.0)).unwrap();
    let range = TickRange::try_new(Tick(12), Tick(2)).unwrap();
    let step = CurveModifier::Stepped {
        step_ticks: Tick(10),
        offset_ticks: Tick::ZERO,
        range: None,
    };
    let second = CurveModifier::Stepped {
        step_ticks: Tick(6),
        offset_ticks: Tick::ZERO,
        range: Some(range),
    };
    let wave = constant_wave(20.0, Some(range));
    let limits = CurveModifier::Limits {
        min_v: None,
        max_v: Some(15.0),
        range: None,
    };
    curve
        .set_modifiers(vec![step, second, wave, limits])
        .unwrap();
    let original = curve.modifiers().to_vec();
    assert!(curve.reorder_modifiers(&[0, 1, 1, 3]).is_err());
    assert!(
        curve
            .set_modifiers(vec![CurveModifier::Stepped {
                step_ticks: Tick::ZERO,
                offset_ticks: Tick::ZERO,
                range: None
            }])
            .is_err()
    );
    assert_eq!(curve.modifiers(), original);
    let mut doc = TimelineDoc::new(DocId(101));
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut cursor = EvalCursor::new();
    assert_eq!(
        evaluate_curve_at(&doc, track, Tick(13).into(), Some(&mut cursor)).unwrap(),
        15.0
    );
    assert_eq!(cursor.state(), CursorState::At(Tick(13).into()));
    doc.edit_curve_track(track, |curve| curve.reorder_modifiers(&[0, 1, 3, 2]))
        .unwrap();
    assert_eq!(
        evaluate_curve_at(&doc, track, Tick(13).into(), None).unwrap(),
        26.0
    );
    assert_eq!(
        evaluate_curve_at(&doc, track, Tick(14).into(), None).unwrap(),
        10.0
    );
    assert!(range.contains_real(TickReal(TickReal::from_tick(Tick(14)).0 - 1)));
    assert!(!range.contains_real(Tick(14).into()));
    // The compiled API falls back to the reference path for modified tracks.
    let mut batch = CompiledCurveBatch::new();
    let requests = [CurveEvalRequest {
        track,
        slot: 0,
        weight: 1.0,
        blend: BlendMode::Override,
    }];
    batch.compile(&doc, &requests, 1).unwrap();
    let mut out = [0.0];
    for time in 11..=15 {
        batch
            .evaluate(&doc, Tick(time).into(), &[0.0], &mut out)
            .unwrap();
        assert_eq!(
            out[0],
            evaluate_curve_at(&doc, track, Tick(time).into(), None).unwrap()
        );
    }
}

#[test]
fn clip_curve_warp_uses_raw_held_values_even_with_modifiers() {
    let mut doc = TimelineDoc::new(DocId(102));
    let mut curve = CurveTrack::default();
    curve.insert_key(key(0, 2.0)).unwrap();
    curve.insert_key(key(10, 12.0)).unwrap();
    curve.pre_extrapolation = Extrapolation::Linear;
    curve.post_extrapolation = Extrapolation::CycleWithOffset;
    let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = clip(0, 20);
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    clip.warp_phase_offset = Tick(-5);
    clip.available_range = Some(TickRange::try_new(Tick(0), Tick(12)).unwrap());
    let id = doc.add_clip(track, clip).unwrap();
    doc.edit_curve_track(warp, |curve| {
        curve.set_modifiers(vec![
            CurveModifier::Stepped {
                step_ticks: Tick(10),
                offset_ticks: Tick::ZERO,
                range: None,
            },
            constant_wave(100.0, None),
        ])
    })
    .unwrap();
    assert_eq!(
        evaluate_curve_at(&doc, warp, Tick(5).into(), None).unwrap(),
        102.0
    );
    assert_eq!(
        doc.clip_source_tick_at(id, Tick(0).into()).unwrap(),
        Tick(2).into()
    );
    assert_eq!(
        doc.clip_source_tick_at(id, Tick(10).into()).unwrap(),
        Tick(7).into()
    );
    assert_eq!(
        doc.clip_source_tick_at(id, Tick(20).into()).unwrap(),
        Tick(12).into()
    );
    let mut active = Vec::with_capacity(2);
    sample_clips(&doc, track, Tick(10).into(), &mut active).unwrap();
    assert_eq!(active[0].source_time, Tick(7).into());
    assert_eq!(active[0].cycle_index, 0);
    assert!(!active[0].reversed_cycle);
    assert!(TimelineDoc::try_from(TimelineDocDto::from(&doc)).is_ok());
}

#[test]
fn media_loop_laps_own_half_open_seams_at_fractional_and_extreme_ticks() {
    let lo = Tick(-5);
    let hi = Tick(5);
    for lap in -3_i128..=3 {
        let seam = Tick((lap * 10 - 5) as i64);
        let reverse = lap & 1 != 0;
        let looped = fold_media_tick(seam.into(), lo, hi, ClipLoopMode::Loop).unwrap();
        assert_eq!(
            looped,
            FoldedMediaSample {
                folded: lo.into(),
                lap,
                reversed: false
            }
        );
        let ping = fold_media_tick(seam.into(), lo, hi, ClipLoopMode::PingPong).unwrap();
        assert_eq!(
            ping,
            FoldedMediaSample {
                folded: if reverse { hi } else { lo }.into(),
                lap,
                reversed: reverse
            }
        );
        let before = TickReal(TickReal::from_tick(seam).0 - 1);
        assert_eq!(
            fold_media_tick(before, lo, hi, ClipLoopMode::Loop)
                .unwrap()
                .folded,
            TickReal(TickReal::from_tick(hi).0 - 1)
        );
        let ping_before = fold_media_tick(before, lo, hi, ClipLoopMode::PingPong).unwrap();
        assert_eq!(ping_before.lap, lap - 1);
        assert_eq!(
            ping_before.folded,
            if reverse {
                TickReal(TickReal::from_tick(hi).0 - 1)
            } else {
                TickReal(TickReal::from_tick(lo).0 + 1)
            }
        );
    }
    assert_eq!(
        fold_media_tick(Tick::MAX.into(), Tick::MIN, Tick::MAX, ClipLoopMode::Loop).unwrap(),
        FoldedMediaSample {
            folded: Tick::MIN.into(),
            lap: 1,
            reversed: false
        }
    );
    let extreme = fold_media_tick(
        TickReal(i128::MAX),
        Tick::MIN,
        Tick(i64::MIN + 1),
        ClipLoopMode::PingPong,
    )
    .unwrap();
    assert_eq!(extreme.lap, i128::from(u64::MAX));
    assert_eq!(extreme.folded, TickReal(i128::MIN + 1));
    assert!(extreme.reversed);
    assert!(fold_media_tick(Tick::ZERO.into(), lo, lo, ClipLoopMode::Loop).is_err());
    assert!(fold_media_tick(Tick::ZERO.into(), hi, lo, ClipLoopMode::Clamp).is_err());
    assert_eq!(
        fold_media_tick(Tick::MAX.into(), lo, hi, ClipLoopMode::Clamp)
            .unwrap()
            .folded,
        hi.into()
    );
}

#[test]
fn native_hermite_keeps_quaternion_signs_and_lazy_derivatives() {
    let q0 = [0.0, 0.0, 0.0, 1.0];
    let q1 = [0.0, 0.0, 0.0, -1.0];
    let tangent = [0.2, 0.0, 0.0, 0.0];
    assert_eq!(
        eval_quat_hermite(q0, tangent, q1, [0.0; 4], 10.0, 0.5),
        [1.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(eval_quat_hermite(q0, [0.0; 4], q1, [0.0; 4], 10.0, 0.5), q0);
    let mut track = QuatTrack::default();
    let right = track.insert_key(Tick(10), q1, QuatInterp::Slerp).unwrap();
    assert_eq!(track.in_tangents.capacity(), 0);
    let left = track
        .insert_hermite_key(Tick(0), q0, [0.0; 4], tangent)
        .unwrap();
    assert_eq!(track.out_tangents(), &[tangent, [0.0; 4]]);
    assert!(
        track
            .update_hermite_key(left, Tick(1), q0, [f64::NAN; 4], tangent)
            .is_err()
    );
    assert_eq!(track.times(), &[Tick(0), Tick(10)]);
    let third = track
        .insert_hermite_key(Tick(20), q1, tangent, tangent)
        .unwrap();
    track
        .update_key(third, Tick(-10), q1, QuatInterp::CubicHermite)
        .unwrap();
    assert_eq!(track.out_tangents(), &[tangent, tangent, [0.0; 4]]);
    track.remove_key(third).unwrap();
    let mut doc = TimelineDoc::new(DocId(103));
    let id = doc.add_track(None, TrackKind::Quat(track)).unwrap();
    assert_eq!(
        evaluate_quat_at(&doc, id, Tick(5).into(), None).unwrap(),
        [1.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(
        evaluate_quat_at(&doc, id, Tick(10).into(), None).unwrap(),
        q1
    );
    let dto = TimelineDocDto::from(&doc);
    let restored = TimelineDoc::try_from(dto.clone()).unwrap();
    assert_eq!(
        evaluate_quat_at(&restored, id, Tick(5).into(), None).unwrap(),
        [1.0, 0.0, 0.0, 0.0]
    );
    let mut malformed = dto;
    let TrackKindDto::Quat(quat) = &mut malformed.tracks.live[0].1.kind else {
        panic!("quaternion DTO")
    };
    quat.in_tangents.clear();
    assert!(TimelineDoc::try_from(malformed).is_err());
    doc.edit_quat_track(id, |track| {
        track.update_key(left, Tick(0), q0, QuatInterp::Squad)?;
        assert_eq!(track.out_tangents(), &[tangent, [0.; 4]]);
        assert_eq!(track.dense_index(right), Some(1));
        track.remove_key(left)?;
        assert_eq!(track.in_tangents.capacity(), 0);
        assert_eq!(track.out_tangents.capacity(), 0);
        Ok(())
    })
    .unwrap();
}

#[test]
fn hermite_preserves_cancelling_derivatives_and_wide_endpoint_distance() {
    let q0 = [0.0, 0.0, 0.0, 1.0];
    let q1 = [0.6, 0.0, 0.0, -0.8];
    let tangent = [f64::MAX, 0.0, 0.0, 0.0];
    let midpoint = eval_quat_hermite(q0, tangent, q1, tangent, 10.0, 0.5);
    let expected = crate::curve::normalize_quat([0.3, 0.0, 0.0, 0.1]).unwrap();
    for (actual, expected) in midpoint.into_iter().zip(expected) {
        close(actual, expected);
    }
    let overflow = eval_quat_hermite(q0, tangent, q1, [0.0; 4], 10.0, 0.5);
    close(overflow[0], 1.0);
    close(overflow[3], 0.0);

    let mut curve = QuatTrack::default();
    curve
        .insert_hermite_key(Tick::MIN, q0, [0.0; 4], [0.0; 4])
        .unwrap();
    curve
        .insert_hermite_key(Tick::MAX, q0, [1.0, 0.0, 0.0, 0.0], [0.0; 4])
        .unwrap();
    let mut doc = TimelineDoc::new(DocId(110));
    let track = doc.add_track(None, TrackKind::Quat(curve)).unwrap();
    let value = evaluate_quat_at(&doc, track, Tick(i64::MAX - 1).into(), None).unwrap();
    close(value[0], -core::f64::consts::FRAC_1_SQRT_2);
    close(value[3], core::f64::consts::FRAC_1_SQRT_2);
}

#[cfg(feature = "edit")]
mod editing;
