#![allow(clippy::float_cmp)] // Check exact transition and fade weights.

use alloc::vec::Vec;

use crate::eval::sample_clips;
use crate::id::{DocId, PayloadId};
use crate::model::{
    Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, TimelineDoc, TrackKind, TransitionCurve,
};
use crate::time::{FrameRate, Tick};

use super::{range, real, t};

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
    left.fade_in = Tick(8);
    left.fade_out = Tick(18);
    left.available_range = Some(range(50, 100));
    left.warp_phase_offset = Tick(3);
    left.time_warp = ClipTimeWarp::Linear(-2.0);
    let mut right = Clip::new(range(10, 20), Tick(100), FrameRate::FPS_60, PayloadId(2)).unwrap();
    right.fade_in = Tick(18);
    right.fade_out = Tick(8);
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
