#![allow(clippy::float_cmp)] // Check exact transition and fade weights.

use alloc::vec::Vec;

use crate::curve::KeyTangent;
use crate::eval::sample_clips;
use crate::id::{DocId, PayloadId, ScalarCurveRef};
use crate::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack,
    TimelineDoc, TrackKind, TransitionCurve,
};
use crate::time::{FrameRate, Tick};

use super::{range, real, t};

#[test]
fn repeating_clips_sample_folded_media_and_signed_cycles_without_allocating() {
    for mode in [ClipLoopMode::Loop, ClipLoopMode::PingPong] {
        let mut doc = TimelineDoc::new(DocId(1));
        let track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut clip =
            Clip::new(range(100, 50), Tick(-12), FrameRate::FPS_24, PayloadId(0)).unwrap();
        clip.available_range = Some(range(0, 10));
        clip.loop_mode = mode;
        doc.add_clip(track, clip).unwrap();

        let ping = mode == ClipLoopMode::PingPong;
        let mut hits = Vec::with_capacity(2);
        let allocation = allocation_counter::measure(|| {
            for (time, folded, lap, reversed) in [
                (100.0, 8.0, -2, false),
                (102.0, if ping { 10.0 } else { 0.0 }, -1, ping),
                (111.5, if ping { 0.5 } else { 9.5 }, -1, ping),
                (112.0, 0.0, 0, false),
                (145.0, if ping { 7.0 } else { 3.0 }, 3, ping),
            ] {
                sample_clips(&doc, track, real(time), &mut hits).unwrap();
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].source_time, real(folded));
                assert_eq!(hits[0].cycle_index, lap);
                assert_eq!(hits[0].reversed_cycle, reversed);
                assert_eq!(hits[0].source_uv, ((folded / 10.0) as f32, 0.0));
            }
        });
        assert_eq!(allocation.bytes_total, 0);
    }
}

#[test]
fn repeating_clips_require_media_and_representable_unfolded_time() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(range(0, 1), Tick::MAX, FrameRate::FPS_24, PayloadId(0)).unwrap();
    clip.loop_mode = ClipLoopMode::Loop;
    clip.time_warp = ClipTimeWarp::Linear(0.0);
    assert!(doc.add_clip(track, clip.clone()).is_err());
    clip.available_range = Some(range(0, 0));
    assert!(doc.add_clip(track, clip.clone()).is_err());
    clip.available_range = Some(range(0, 1));
    clip.time_warp = ClipTimeWarp::Linear(1.0);
    assert!(doc.add_clip(track, clip.clone()).is_err());
    clip.time_warp = ClipTimeWarp::Linear(0.0);
    let id = doc.add_clip(track, clip).unwrap();
    let mut hits = Vec::new();
    sample_clips(&doc, track, t(0), &mut hits).unwrap();
    assert_eq!(hits[0].clip_id, id);
    assert_eq!(hits[0].source_time, t(0));
    assert_eq!(hits[0].cycle_index, i64::MAX);
}

#[test]
fn repeating_clip_validation_checks_unfolded_interior_extrema() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut curve = CurveTrack::default();
    for (tick, out_dv, in_dv) in [(0, 16.0, 0.0), (12, 0.0, 16.0)] {
        curve
            .insert_key(CurveKey::new(
                Tick(tick),
                0.0,
                KeyTangent {
                    out_dt: 4.0,
                    in_dt: -4.0,
                    out_dv,
                    in_dv,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut clip = Clip::new(
        range(0, 12),
        Tick(i64::MAX - 5),
        FrameRate::FPS_24,
        PayloadId(0),
    )
    .unwrap();
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    clip.available_range = Some(range(0, 10));
    clip.loop_mode = ClipLoopMode::PingPong;
    assert_eq!(
        doc.add_clip(track, clip),
        Err(crate::CoreError::ArithmeticOverflow)
    );
}

#[cfg(feature = "serde")]
#[test]
fn repeating_media_archive_roundtrips_and_revalidates_the_loop_range() {
    use crate::model::dto::TimelineDocDto;

    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(range(0, 40), Tick::ZERO, FrameRate::FPS_24, PayloadId(0)).unwrap();
    clip.available_range = Some(range(0, 10));
    clip.loop_mode = ClipLoopMode::PingPong;
    let id = doc.add_clip(track, clip).unwrap();
    let archive = serde_json::to_string(&doc).unwrap();
    let restored: TimelineDoc = serde_json::from_str(&archive).unwrap();
    let mut hits = Vec::with_capacity(2);
    sample_clips(&restored, track, t(33), &mut hits).unwrap();
    assert_eq!(hits[0].clip_id, id);
    assert_eq!(hits[0].cycle_index, 3);
    assert!(hits[0].reversed_cycle);
    assert_eq!(hits[0].source_time, t(7));

    let mut dto = TimelineDocDto::from(&restored);
    dto.clips.live[0].1.available_range = None;
    assert!(TimelineDoc::try_from(dto).is_err());
}

#[test]
fn prefix_index_finds_a_long_clip_around_and_between_nested_clips() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut add = |start, duration| {
        let clip = Clip::new(
            range(start, duration),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(start as u64),
        )
        .unwrap();
        doc.add_clip(track, clip).unwrap()
    };
    let long = add(0, 100);
    let first = add(1, 1);
    let second = add(3, 1);
    let mut hits = Vec::with_capacity(2);
    for (time, expected) in [
        (t(1), &[long, first][..]),
        (t(2), &[long]),
        (real(3.5), &[long, second]),
        (t(4), &[long]),
        (t(99), &[long]),
        (t(100), &[]),
    ] {
        sample_clips(&doc, track, time, &mut hits).unwrap();
        assert!(
            hits.iter()
                .map(|hit| hit.clip_id)
                .eq(expected.iter().copied())
        );
    }
}

#[test]
fn warmed_clips_use_a_single_crossfade_and_the_canonical_source_map() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut left = Clip::new(range(0, 20), Tick(120), FrameRate::FPS_24, PayloadId(1)).unwrap();
    left.set_legacy_fades(Tick(8), Tick(18)).unwrap();
    left.available_range = Some(range(50, 100));
    left.warp_phase_offset = Tick(3);
    left.time_warp = ClipTimeWarp::Linear(-2.0);
    let mut right = Clip::new(range(10, 20), Tick(100), FrameRate::FPS_60, PayloadId(2)).unwrap();
    right.set_legacy_fades(Tick(18), Tick(8)).unwrap();
    let left = doc.add_clip(track, left).unwrap();
    let right = doc.add_clip(track, right).unwrap();
    let transition = doc.crossfade(track, left, right).unwrap().id;
    doc.set_transition_curve(transition, TransitionCurve::SmoothStep)
        .unwrap();

    let mut hits = Vec::with_capacity(2);
    sample_clips(&doc, track, real(12.5), &mut hits).unwrap();
    let allocation = allocation_counter::measure(|| {
        for _ in 0..4 {
            sample_clips(&doc, track, real(12.5), &mut hits).unwrap();
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].clip_id, left);
            assert_eq!(hits[1].clip_id, right);
            assert_eq!(hits[0].blend_weight, 0.84375);
            assert_eq!(hits[1].blend_weight, 0.15625);
            assert_eq!(hits[0].local_time, real(12.5));
            assert_eq!(hits[0].source_time, t(89));
            assert_eq!(hits[0].source_uv, (0.39, 0.0));
            assert_eq!(hits[1].source_uv, (0.125, 0.0));
            sample_clips(&doc, track, t(2), &mut hits).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].blend_weight, 0.25);
            sample_clips(&doc, track, t(28), &mut hits).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].blend_weight, 0.25);
        }
    });
    assert_eq!(allocation.count_total, 0);
    assert_eq!(allocation.bytes_total, 0);
}

#[test]
fn phased_fades_and_reversed_transitions_sample_without_allocating() {
    use crate::{ClipFades, FadeCurve, FadeEnvelope, TransitionEnvelope};

    let mut doc = TimelineDoc::new(DocId(12));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let phase = FadeEnvelope {
        start: Tick(-10),
        duration: Tick(40),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    };
    let mut clip = Clip::new(range(0, 30), Tick::ZERO, FrameRate::FPS_60, PayloadId(1)).unwrap();
    clip.fades = ClipFades {
        incoming: Some(phase),
        outgoing: Some(phase),
    };
    let a = doc.add_clip(track, clip).unwrap();
    let b = doc
        .add_clip(
            track,
            Clip::new(range(20, 30), Tick::ZERO, FrameRate::FPS_60, PayloadId(2)).unwrap(),
        )
        .unwrap();
    let transition = doc.crossfade(track, a, b).unwrap().id;
    doc.set_transition_envelope(
        transition,
        TransitionEnvelope {
            phase,
            rising_clip: a,
        },
    )
    .unwrap();
    let mut hits = Vec::with_capacity(2);
    sample_clips(&doc, track, t(25), &mut hits).unwrap();
    let allocation = allocation_counter::measure(|| {
        for _ in 0..16 {
            for (tick, expected) in [(0, 0.0625), (10, 0.25), (15, 0.140_625)] {
                sample_clips(&doc, track, t(tick), &mut hits).unwrap();
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].blend_weight, expected);
            }
            // The transition replaces the two clip fades. The earlier clip rises.
            sample_clips(&doc, track, t(25), &mut hits).unwrap();
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].clip_id, a);
            assert_eq!(hits[0].blend_weight, 0.140_625);
            assert_eq!(hits[1].blend_weight, 0.859_375);
        }
    });
    assert_eq!(allocation.count_total, 0);
    assert_eq!(allocation.bytes_total, 0);
}

#[test]
fn nested_clip_crossfade_uses_true_overlap_intersection() {
    let mut doc = TimelineDoc::new(DocId(11));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let outer = doc
        .add_clip(
            track,
            Clip::new(range(0, 100), Tick::ZERO, FrameRate::FPS_24, PayloadId(1)).unwrap(),
        )
        .unwrap();
    let inner = doc
        .add_clip(
            track,
            Clip::new(range(20, 20), Tick::ZERO, FrameRate::FPS_24, PayloadId(2)).unwrap(),
        )
        .unwrap();
    let mut hits = Vec::with_capacity(2);
    sample_clips(&doc, track, t(39), &mut hits).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].clip_id, outer);
    assert_eq!(hits[1].clip_id, inner);
    assert!((hits[1].blend_weight - 19.0 / 20.0).abs() < 1e-12);
    assert!((hits[0].blend_weight - 1.0 / 20.0).abs() < 1e-12);
}
