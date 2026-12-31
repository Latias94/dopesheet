use alloc::{string::String, vec::Vec};
use core::ops::ControlFlow;

use proptest::prelude::*;

use crate::curve::{EasingDir, EasingKind, EasingSpec, Interpolation, KeyTangent};
use crate::eval::{
    EvalInterval, EventHit, EventHitKind, JumpEventPolicy, TraversalMode, sample_events_interval,
    sample_warped_clip_events, visit_events_interval,
};
use crate::id::{ClipId, DocId, PayloadId, ScalarCurveRef, TrackId};
use crate::model::{
    Clip, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, DiscreteTrack, Marker, MarkerTrack,
    TimelineDoc, TrackKind,
};
use crate::time::{FrameRate, Tick, TickReal};

use super::{linear, range, real, t};

fn discrete(doc: &mut TimelineDoc, times: impl IntoIterator<Item = i64>) -> TrackId {
    let mut track = DiscreteTrack::default();
    for (payload, tick) in times.into_iter().enumerate() {
        track
            .insert_key(Tick(tick), PayloadId(payload as u64))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Discrete(track)).unwrap()
}

fn markers(doc: &mut TimelineDoc, points: &[(i64, i64)]) -> TrackId {
    let track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    for &(start, duration) in points {
        doc.add_marker(
            track,
            Marker::new(range(start, duration), PayloadId(10), String::new()),
        )
        .unwrap();
    }
    track
}

fn edge_tick(hit: &EventHit) -> i64 {
    match hit.kind {
        EventHitKind::Discrete { tick, .. }
        | EventHitKind::MarkerStart { tick, .. }
        | EventHitKind::MarkerEnd { tick, .. } => tick.0,
    }
}

fn advance(start: i64, delta: i64) -> EvalInterval {
    EvalInterval {
        start: t(start),
        delta: t(delta),
        ..EvalInterval::default()
    }
}

#[test]
fn interval_helpers_fold_fractional_carries_and_unfolded_departures() {
    use core::cmp::Ordering;
    for (start, delta, laps, expected) in [
        (-10.25, 0.25, 1, -10.),
        (-10., -0.25, -1, -0.25),
        (21.5, -32., -4, -0.5),
        (-32.5, 42.5, 5, -10.),
        (20., 0., 0, -10.),
    ] {
        let interval = EvalInterval {
            start: real(start),
            delta: real(delta),
            loop_window: Some(range(-10, 10)),
            ..Default::default()
        };
        assert_eq!(interval.wrap_count(), laps);
        assert_eq!(interval.normalized_destination(), real(expected));
    }
    let interval = EvalInterval {
        start: TickReal(i128::MAX),
        delta: TickReal(1),
        loop_window: Some(range(0, 1)),
        ..Default::default()
    };
    assert_eq!(interval.wrap_count(), 1);
    assert_eq!(interval.direction(), Ordering::Greater);
    assert_eq!(interval.normalized_destination(), TickReal::ZERO);
    let seek = EvalInterval {
        mode: TraversalMode::Seek,
        ..advance(6, -10)
    };
    assert!(seek.is_seek());
    assert_eq!(seek.direction(), Ordering::Less);
    assert_eq!(seek.normalized_destination(), t(-4));
    assert_eq!(seek.wrap_count(), 0);
}

#[test]
fn cold_start_reverse_boundary_and_seek_obey_edge_ownership() {
    let mut doc = TimelineDoc::new(DocId(1));
    let states = discrete(&mut doc, [0, 4, 10]);
    let markers = markers(&mut doc, &[(0, 0), (2, 4)]);
    let tracks = [states, markers];
    let mut hits = Vec::new();
    let cold = EvalInterval {
        include_start_closed: true,
        ..advance(0, 0)
    };
    sample_events_interval(&doc, &tracks, cold, &mut hits).unwrap();
    assert!(matches!(
        hits.as_slice(),
        [
            EventHit {
                kind: EventHitKind::Discrete { tick: Tick(0), .. },
                ..
            },
            EventHit {
                kind: EventHitKind::MarkerStart { tick: Tick(0), .. },
                ..
            }
        ]
    ));

    sample_events_interval(&doc, &tracks, advance(0, 0), &mut hits).unwrap();
    assert_eq!(hits, []);
    sample_events_interval(&doc, &tracks, advance(0, 10), &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([2, 4, 6, 10]));
    assert!(matches!(hits[2].kind, EventHitKind::MarkerEnd { .. }));

    sample_events_interval(&doc, &tracks, advance(10, -10), &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([6, 4, 2, 0, 0]));
    let seek = EvalInterval {
        mode: TraversalMode::Seek,
        ..advance(10, -3)
    };
    sample_events_interval(&doc, &tracks, seek, &mut hits).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(edge_tick(&hits[0]), 4);
    assert_eq!(hits[0].timeline_time, t(7));
}

#[test]
fn warmed_events_preserve_exact_laps_without_allocating() {
    let mut doc = TimelineDoc::new(DocId(1));
    let states = discrete(&mut doc, [0, 3, 10]);
    let markers = markers(&mut doc, &[(1, 4)]);
    let tracks = [states, markers];
    let forward = EvalInterval {
        loop_window: Some(range(0, 10)),
        ..advance(0, 20)
    };
    let reverse = EvalInterval {
        start: t(20),
        delta: t(-20),
        ..forward
    };
    let mut hits = Vec::with_capacity(8);
    sample_events_interval(&doc, &tracks, forward, &mut hits).unwrap();
    let allocation = allocation_counter::measure(|| {
        for _ in 0..4 {
            sample_events_interval(&doc, &tracks, forward, &mut hits).unwrap();
            assert!(
                hits.iter()
                    .map(|hit| (edge_tick(hit), hit.lap, hit.timeline_time.floor_tick().0))
                    .eq([
                        (1, 0, 1),
                        (3, 0, 3),
                        (5, 0, 5),
                        (0, 1, 10),
                        (1, 1, 11),
                        (3, 1, 13),
                        (5, 1, 15),
                        (0, 2, 20),
                    ])
            );
            sample_events_interval(&doc, &tracks, reverse, &mut hits).unwrap();
            assert!(hits.iter().map(|hit| (edge_tick(hit), hit.lap)).eq([
                (5, 1),
                (3, 1),
                (1, 1),
                (0, 1),
                (5, 0),
                (3, 0),
                (1, 0),
                (0, 0),
            ]));
        }
    });
    assert_eq!(allocation.count_total, 0);
    assert_eq!(allocation.bytes_total, 0);
}

#[test]
fn streaming_can_stop_during_an_enormous_traversal() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = discrete(&mut doc, [0]);
    let interval = EvalInterval {
        loop_window: Some(range(0, 1)),
        ..advance(0, i64::MAX)
    };
    let mut count = 0;
    let control = visit_events_interval(&doc, &[track], interval, |hit| {
        count += 1;
        assert_eq!(hit.lap, count);
        if count == 4 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .unwrap();
    assert_eq!(control, ControlFlow::Break(()));
    assert_eq!(count, 4);
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn loops_match_an_unfolded_integer_edge_oracle(
        origin in -8_i64..8,
        duration in 1_i64..12,
        start in -50_i64..50,
        delta in -100_i64..100,
        cold in any::<bool>(),
    ) {
        let mut doc = TimelineDoc::new(DocId(1));
        let track = discrete(&mut doc, (origin - 1)..=(origin + duration));
        let interval = EvalInterval {
            start: real(start as f64 * 0.5),
            delta: real(delta as f64 * 0.5),
            loop_window: Some(range(origin, duration)),
            include_start_closed: cold,
            ..EvalInterval::default()
        };
        let end = start + delta;
        let mut expected = (-100..=100).flat_map(|lap| {
            (origin..origin + duration).filter_map(move |edge| {
                let time = 2 * (edge + lap * duration);
                let departs = if delta < 0 { time < start } else { time > start };
                let arrives = if delta < 0 { time >= end } else { time <= end };
                ((departs || (cold && time == start)) && arrives).then_some((edge, lap, time))
            })
        }).collect::<Vec<_>>();
        if delta < 0 {
            expected.reverse();
        }
        let mut hits = Vec::new();
        sample_events_interval(&doc, &[track], interval, &mut hits).unwrap();
        let actual = hits.iter().map(|hit| (edge_tick(hit), hit.lap, 2 * hit.timeline_time.floor_tick().0)).collect::<Vec<_>>();
        prop_assert_eq!(actual, expected);
    }
}

fn add_warped_clip(
    doc: &mut TimelineDoc,
    keys: &[CurveKey],
    start: i64,
    duration: i64,
    phase: i64,
) -> ClipId {
    let mut curve = CurveTrack::default();
    for &key in keys {
        curve.insert_key(key).unwrap();
    }
    let curve = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        range(start, duration),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    clip.warp_phase_offset = Tick(phase);
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(curve));
    doc.add_clip(track, clip).unwrap()
}

#[test]
fn looping_warp_visits_every_lap_in_both_directions() {
    use crate::model::ClipLoopMode;

    for (mode, forward) in [
        (
            ClipLoopMode::Loop,
            [(5, 0, 103), (0, 1, 108), (5, 1, 113), (0, 2, 118)],
        ),
        (
            ClipLoopMode::PingPong,
            [(5, 0, 103), (10, 1, 108), (5, 1, 113), (0, 2, 118)],
        ),
    ] {
        let mut doc = TimelineDoc::new(DocId(1));
        let id = add_warped_clip(
            &mut doc,
            &[
                CurveKey::new(Tick(0), 2.0, linear()),
                CurveKey::new(Tick(20), 22.0, linear()),
            ],
            100,
            20,
            0,
        );
        let owner = doc
            .tracks()
            .find_map(|(id, entry)| matches!(entry.kind(), TrackKind::Clip(_)).then_some(id))
            .unwrap();
        let mut clip = doc.clip(id).unwrap().clone();
        clip.available_range = Some(range(0, 10));
        clip.loop_mode = mode;
        doc.replace_clip(owner, id, clip).unwrap();
        let states = discrete(&mut doc, [0, 5, 10]);
        let mut hits = Vec::with_capacity(4);
        let allocation = allocation_counter::measure(|| {
            for (step, expected) in [
                (advance(0, 20), forward),
                (
                    advance(20, -20),
                    [forward[3], forward[2], forward[1], forward[0]],
                ),
            ] {
                sample_warped_clip_events(&doc, id, step, &[states], &mut hits).unwrap();
                assert!(
                    hits.iter()
                        .map(|hit| (edge_tick(hit), hit.lap))
                        .eq(expected.map(|(tick, lap, _)| (tick, lap)))
                );
                for (hit, (_, _, tick)) in hits.iter().zip(expected) {
                    assert!(hit.timeline_time.diff_f64(t(tick)).abs() < 1e-10);
                }
            }
        });
        assert_eq!(allocation.bytes_total, 0);
    }
}

#[test]
fn warped_visitor_limits_lap_work_and_can_stop_early() {
    use crate::CoreError;
    use crate::eval::visit_warped_clip_events;
    use crate::model::ClipLoopMode;

    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(range(0, 1), Tick::ZERO, FrameRate::FPS_24, PayloadId(1)).unwrap();
    clip.available_range = Some(range(0, 10));
    clip.loop_mode = ClipLoopMode::Loop;
    clip.time_warp = ClipTimeWarp::Linear(-1e18);
    let clip = doc.add_clip(track, clip).unwrap();
    let states = discrete(&mut doc, [0, 5]);
    let mut visited = 0;
    let step = advance(0, 1);
    let result = visit_warped_clip_events(&doc, clip, step, &[states], 2, |hit| {
        visited += 1;
        assert_eq!(
            (edge_tick(&hit), hit.lap),
            (if visited % 2 == 0 { 0 } else { 5 }, -((visited + 1) / 2))
        );
        ControlFlow::Continue(())
    });
    assert_eq!(
        result,
        Err(CoreError::CapacityExceeded {
            required: 3,
            available: 2
        })
    );
    assert_eq!(visited, 4);
    let stop = visit_warped_clip_events(&doc, clip, step, &[states], 1, |hit| {
        assert_eq!((edge_tick(&hit), hit.lap), (5, -1));
        ControlFlow::Break(())
    });
    assert_eq!(stop, Ok(ControlFlow::Break(())));
}

#[test]
fn looped_jumps_cross_each_lap_or_seek_to_the_folded_landing() {
    use crate::model::ClipLoopMode;

    let mut doc = TimelineDoc::new(DocId(1));
    let id = add_warped_clip(
        &mut doc,
        &[
            CurveKey::new(
                Tick(0),
                2.0,
                KeyTangent {
                    interpolation: Interpolation::Constant,
                    ..KeyTangent::default()
                },
            ),
            CurveKey::new(Tick(5), 22.0, linear()),
        ],
        100,
        10,
        0,
    );
    let owner = doc
        .tracks()
        .find_map(|(id, entry)| matches!(entry.kind(), TrackKind::Clip(_)).then_some(id))
        .unwrap();
    let mut clip = doc.clip(id).unwrap().clone();
    clip.available_range = Some(range(0, 10));
    clip.loop_mode = ClipLoopMode::PingPong;
    doc.replace_clip(owner, id, clip).unwrap();
    let states = discrete(&mut doc, [0, 5, 10]);
    let mut hits = Vec::new();
    let step = advance(0, 10);
    sample_warped_clip_events(
        &doc,
        id,
        EvalInterval {
            jump_policy: JumpEventPolicy::Cross,
            ..step
        },
        &[states],
        &mut hits,
    )
    .unwrap();
    assert!(
        hits.iter()
            .map(|hit| (edge_tick(hit), hit.lap))
            .eq([(5, 0), (10, 1), (5, 1), (0, 2)])
    );
    assert!(hits.iter().all(|hit| hit.timeline_time == t(105)));
    sample_warped_clip_events(&doc, id, step, &[states], &mut hits).unwrap();
    assert!(
        hits.iter()
            .map(|hit| (edge_tick(hit), hit.lap))
            .eq([(0, 2)])
    );
    assert_eq!(hits[0].timeline_time, t(105));
}

#[test]
fn cubic_warp_visits_both_sides_and_owns_the_turn_once() {
    let mut doc = TimelineDoc::new(DocId(1));
    let keys = [
        CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                out_dt: 4.0,
                out_dv: 16.0,
                ..KeyTangent::default()
            },
        ),
        CurveKey::new(
            Tick(12),
            0.0,
            KeyTangent {
                in_dt: -4.0,
                in_dv: 16.0,
                ..KeyTangent::default()
            },
        ),
    ];
    let clip = add_warped_clip(&mut doc, &keys, 100, 8, 2);
    let states = discrete(&mut doc, [9, 12]);
    let mut hits = Vec::new();
    for interval in [advance(0, 8), advance(8, -8)] {
        sample_warped_clip_events(&doc, clip, interval, &[states], &mut hits).unwrap();
        assert!(hits.iter().map(edge_tick).eq([9, 12, 9]));
        for (hit, expected) in hits.iter().zip(if interval.delta > TickReal::ZERO {
            [101, 104, 107]
        } else {
            [107, 104, 101]
        }) {
            assert!(hit.timeline_time.diff_f64(t(expected)).abs() < 1e-9);
        }
    }
    sample_warped_clip_events(&doc, clip, advance(0, 4), &[states], &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([9, 12]));
    sample_warped_clip_events(&doc, clip, advance(4, 4), &[states], &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([9]));
}

#[test]
fn constant_warp_jumps_can_seek_or_cross_and_plateaus_hold() {
    let mut doc = TimelineDoc::new(DocId(1));
    let keys = [
        CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                interpolation: Interpolation::Constant,
                ..KeyTangent::default()
            },
        ),
        CurveKey {
            pre_value: Some(6.0),
            ..CurveKey::new(Tick(10), 20.0, linear())
        },
        CurveKey::new(Tick(20), 20.0, linear()),
    ];
    let clip = add_warped_clip(&mut doc, &keys, 100, 20, 0);
    let states = discrete(&mut doc, [0, 5, 15, 20]);
    let markers = markers(&mut doc, &[(12, 0)]);
    let tracks = [states, markers];
    let mut hits = Vec::new();
    let seek = advance(0, 20);
    let cross = EvalInterval {
        jump_policy: JumpEventPolicy::Cross,
        ..seek
    };
    sample_warped_clip_events(&doc, clip, seek, &tracks, &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([20]));
    assert_eq!(hits[0].timeline_time, t(110));
    sample_warped_clip_events(&doc, clip, cross, &tracks, &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([5, 12, 15, 20]));
    assert!(hits.iter().all(|hit| hit.timeline_time == t(110)));

    let reverse = EvalInterval {
        start: t(10),
        delta: t(-1),
        ..cross
    };
    sample_warped_clip_events(&doc, clip, reverse, &tracks, &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([15, 12, 5, 0]));
    assert!(hits.iter().all(|hit| hit.timeline_time == t(110)));

    let cold = EvalInterval {
        include_start_closed: true,
        ..advance(12, 8)
    };
    sample_warped_clip_events(&doc, clip, cold, &tracks, &mut hits).unwrap();
    assert!(hits.iter().map(edge_tick).eq([20]));
    assert_eq!(hits[0].timeline_time, t(112));
}

#[test]
fn bounce_easing_and_elastic_endpoint_jumps_are_partitioned() {
    let mut doc = TimelineDoc::new(DocId(1));
    let shape = |kind, dir| KeyTangent {
        interpolation: Interpolation::Easing(EasingSpec { kind, dir }),
        ..KeyTangent::default()
    };
    let bounce = add_warped_clip(
        &mut doc,
        &[
            CurveKey::new(Tick(0), 0.0, shape(EasingKind::Bounce, EasingDir::Out)),
            CurveKey::new(Tick(100), 100.0, linear()),
        ],
        0,
        100,
        0,
    );
    let elastic = add_warped_clip(
        &mut doc,
        &[
            CurveKey::new(Tick(0), 0.0, shape(EasingKind::Elastic, EasingDir::In)),
            CurveKey::new(Tick(100), 8192.0, linear()),
        ],
        0,
        100,
        0,
    );
    let bounce_key = discrete(&mut doc, [99]);
    let elastic_key = discrete(&mut doc, [-2]);
    let mut hits = Vec::new();
    sample_warped_clip_events(&doc, bounce, advance(0, 100), &[bounce_key], &mut hits).unwrap();
    assert_eq!(hits.len(), 7);
    assert!(
        hits.windows(2)
            .all(|pair| pair[0].timeline_time < pair[1].timeline_time)
    );

    let cross = EvalInterval {
        jump_policy: JumpEventPolicy::Cross,
        ..advance(0, 1)
    };
    sample_warped_clip_events(&doc, elastic, cross, &[elastic_key], &mut hits).unwrap();
    assert!(
        hits.iter()
            .any(|hit| edge_tick(hit) == -2 && hit.timeline_time == t(0))
    );
}

#[test]
fn linear_clip_uses_wide_source_and_timeline_origins() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let origin = i64::MIN + 20;
    let start = i64::MAX - 20;
    let mut clip = Clip::new(
        range(start, 8),
        Tick(origin),
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    clip.warp_phase_offset = Tick(2);
    clip.time_warp = ClipTimeWarp::Linear(2.0);
    let clip = doc.add_clip(track, clip).unwrap();
    let events = discrete(&mut doc, [origin + 8, origin + 9]);
    let mut hits = Vec::new();
    sample_warped_clip_events(&doc, clip, advance(0, 8), &[events], &mut hits).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].timeline_time, t(start + 2));
    assert_eq!(
        hits[1].timeline_time,
        TickReal(t(start + 2).0 + (1_i128 << 63))
    );
}

#[test]
fn point_marker_advance_matches_oracle_forward_reverse_and_same_tick_zero_alloc() {
    let mut doc = TimelineDoc::new(DocId(17));
    let track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let mut expected_ids = Vec::with_capacity(600);
    for i in 0_i64..500 {
        let tick = i * 2;
        let id = doc
            .add_marker(
                track,
                Marker::new(range(tick, 0), PayloadId(i as u64), "pt".into()),
            )
            .unwrap();
        expected_ids.push((tick, id));
        if i % 50 == 0 {
            // Same-tick pair to verify ascending track order even during reverse traversal.
            let dup = doc
                .add_marker(
                    track,
                    Marker::new(range(tick, 0), PayloadId(10_000 + i as u64), "dup".into()),
                )
                .unwrap();
            expected_ids.push((tick, dup));
        }
    }

    let mut hits = Vec::with_capacity(expected_ids.len());
    let forward = EvalInterval {
        start: t(0),
        delta: t(1000),
        include_start_closed: true,
        ..EvalInterval::default()
    };
    let reverse = EvalInterval {
        start: t(1000),
        delta: t(-1000),
        include_start_closed: false,
        ..EvalInterval::default()
    };
    sample_events_interval(&doc, &[track], forward, &mut hits).unwrap();
    let actual_fwd: Vec<_> = hits
        .iter()
        .map(|h| match h.kind {
            EventHitKind::MarkerStart {
                marker_id, tick, ..
            } => (tick.0, marker_id),
            other => panic!("unexpected hit {other:?}"),
        })
        .collect();
    assert_eq!(actual_fwd, expected_ids);

    sample_events_interval(&doc, &[track], reverse, &mut hits).unwrap();
    let mut expected_rev = expected_ids.clone();
    // Reverse order of ticks, preserving ascending track order within identical ticks.
    expected_rev.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let actual_rev: Vec<_> = hits
        .iter()
        .map(|h| match h.kind {
            EventHitKind::MarkerStart {
                marker_id, tick, ..
            } => (tick.0, marker_id),
            other => panic!("unexpected hit {other:?}"),
        })
        .collect();
    assert_eq!(actual_rev, expected_rev);

    let allocs = allocation_counter::measure(|| {
        sample_events_interval(&doc, &[track], forward, &mut hits).unwrap();
        sample_events_interval(&doc, &[track], reverse, &mut hits).unwrap();
    });
    assert_eq!(allocs.count_total, 0);
    assert_eq!(allocs.bytes_total, 0);
}
