use alloc::vec::Vec;

use crate::eval::{
    EvalInterval, EventHitKind, SubSequenceBinding, SubSequenceConfig, SubSequenceRef,
    SubSequenceResolver, evaluate_subsequence_curves, sample_subsequence_clips,
    sample_subsequence_events,
};
use crate::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, DiscreteTrack,
};
use crate::{CoreError, FrameRate, PayloadId, ScalarCurveRef, TempoMap, Timebase};

use super::{
    CurveKey, CurveTrack, DocId, Tick, TickReal, TimelineDoc, TrackId, TrackKind, linear, range,
    real, scalar, t,
};

const SEQUENCE: PayloadId = PayloadId(42);

struct Resolver<'a>(&'a [(DocId, PayloadId, &'a TimelineDoc)]);

impl SubSequenceResolver for Resolver<'_> {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&TimelineDoc> {
        self.0.iter().find_map(|&(parent, key, child)| {
            (parent == reference.scope_doc_id && key == reference.target_key).then_some(child)
        })
    }
}

fn doc(id: u64, rate: i64) -> TimelineDoc {
    let mut doc = TimelineDoc::new(DocId(id));
    let tempo_map = TempoMap::try_new(rate, TempoMap::default().points().to_vec()).unwrap();
    doc.set_timebase(Timebase {
        ticks_per_second: rate,
        tempo_map,
        ..Timebase::default()
    })
    .unwrap();
    doc
}

fn track(doc: &mut TimelineDoc) -> TrackId {
    doc.add_track(
        None,
        TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
    )
    .unwrap()
}

fn clip(start: i64, duration: i64, source: i64) -> Clip {
    Clip::new(
        range(start, duration),
        Tick(source),
        FrameRate::FPS_24,
        SEQUENCE,
    )
    .unwrap()
}

fn add_events(doc: &mut TimelineDoc, ticks: &[i64]) -> TrackId {
    let mut track = DiscreteTrack::default();
    for &tick in ticks {
        track
            .insert_key(Tick(tick), PayloadId(tick as u64))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Discrete(track)).unwrap()
}

fn bind(track: TrackId) -> [SubSequenceBinding; 1] {
    [SubSequenceBinding {
        child_track: track,
        output_slot: 0,
    }]
}

fn advance(start: i64, delta: i64) -> EvalInterval {
    EvalInterval {
        start: t(start),
        delta: t(delta),
        ..EvalInterval::default()
    }
}

fn event_tick(kind: EventHitKind) -> Tick {
    let EventHitKind::Discrete { tick, .. } = kind else {
        panic!("expected a discrete edge")
    };
    tick
}

#[test]
fn nesting_uses_parent_scope_ping_pong_warp_and_rational_timebases() {
    let mut a = doc(1, 6);
    let mut b = doc(2, 9);
    let mut c = doc(3, 15);
    let at = track(&mut a);
    let bt = track(&mut b);
    let mut curve = CurveTrack::default();
    for (tick, value) in [(0, 0.0), (16, 16.0)] {
        curve
            .insert_key(CurveKey::new(Tick(tick), value, linear()))
            .unwrap();
    }
    let warp = a.add_track(None, TrackKind::Curve(curve.clone())).unwrap();
    let value = c.add_track(None, TrackKind::Curve(curve)).unwrap();
    let states = add_events(&mut c, &[5, 10]);
    let mut ab = clip(0, 16, 1);
    ab.loop_mode = ClipLoopMode::PingPong;
    ab.available_range = Some(range(0, 10));
    ab.warp_phase_offset = Tick(2);
    ab.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    let ab = a.add_clip(at, ab).unwrap();
    let bc = b.add_clip(bt, clip(5, 12, -1)).unwrap();
    let sequences = [(a.doc_id(), SEQUENCE, &b), (b.doc_id(), SEQUENCE, &c)];
    let resolver = Resolver(&sequences);
    let config = SubSequenceConfig::default();

    let mut out = [0.0];
    evaluate_subsequence_curves(
        &a,
        &resolver,
        &[at],
        &bind(value),
        t(10),
        config,
        &[0.0],
        &mut out,
    )
    .unwrap();
    assert_eq!(out.map(f64::to_bits), [7.5_f64.to_bits()]);
    let mut samples = Vec::new();
    sample_subsequence_clips(&a, &resolver, &[at], t(10), config, &mut samples).unwrap();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].clip.clip_id, ab);
    assert_eq!(samples[0].clip.source_time, t(7));
    assert_eq!(samples[0].clip.cycle_index, 1);
    assert!(samples[0].clip.reversed_cycle);
    assert_eq!(samples[0].child_time, real(10.5));
    assert_eq!(samples[1].clip.clip_id, bc);
    assert_eq!(samples[1].parent_doc_id, b.doc_id());
    assert_eq!(samples[1].child_doc_id, c.doc_id());
    assert_eq!(samples[1].depth, 2);
    assert_eq!(samples[1].child_time, real(7.5));

    let mut hits = Vec::new();
    for (step, expected) in [
        (advance(8, 4), [(10, 9), (5, 11)]),
        (advance(12, -4), [(5, 11), (10, 9)]),
    ] {
        sample_subsequence_events(&a, &resolver, &[at], step, config, &mut hits).unwrap();
        assert_eq!(hits.len(), 2);
        for (hit, (tick, time)) in hits.iter().zip(expected) {
            assert_eq!(hit.event.track_id, states);
            assert_eq!(hit.event.timeline_time, t(time));
            assert_eq!(event_tick(hit.event.kind), Tick(tick));
            assert_eq!(hit.doc_id, c.doc_id());
            assert_eq!(hit.depth, 2);
        }
    }
}

#[test]
fn crossfade_mixes_independent_branches_and_allows_sibling_reuse() {
    let mut a = doc(1, 10);
    let mut b = doc(2, 10);
    let mut c = doc(3, 10);
    let at = track(&mut a);
    let channel = scalar(&mut b, None, 1.0);
    assert_eq!(scalar(&mut c, None, 1.0), channel);
    let first = a.add_clip(at, clip(0, 10, 0)).unwrap();
    let mut second = clip(5, 10, 0);
    second.payload = PayloadId(43);
    let second = a.add_clip(at, second).unwrap();
    for sibling in [&b, &c] {
        let sequences = [
            (a.doc_id(), SEQUENCE, &b),
            (a.doc_id(), PayloadId(43), sibling),
        ];
        let resolver = Resolver(&sequences);
        let config = SubSequenceConfig::default();
        let mut values = [0.0];
        for base in [0.0, 12.0] {
            evaluate_subsequence_curves(
                &a,
                &resolver,
                &[at],
                &bind(channel),
                real(7.5),
                config,
                &[base],
                &mut values,
            )
            .unwrap();
            assert_eq!(values.map(f64::to_bits), [1.0_f64.to_bits()]);
        }
        let mut clips = Vec::new();
        sample_subsequence_clips(&a, &resolver, &[at], real(7.5), config, &mut clips).unwrap();
        assert_eq!(clips.len(), 2);
        assert_eq!(
            (clips[0].clip.clip_id, clips[1].clip.clip_id),
            (first, second)
        );
        assert_eq!(clips[0].child_doc_id, b.doc_id());
        assert_eq!(clips[1].child_doc_id, sibling.doc_id());
        assert!(
            clips
                .iter()
                .all(|clip| clip.blend_weight.to_bits() == 0.5_f64.to_bits())
        );
    }
}

#[test]
fn all_evaluators_report_ancestor_cycles_and_depth_exhaustion() {
    let mut a = doc(1, 10);
    let mut b = doc(2, 10);
    let at = track(&mut a);
    let bt = track(&mut b);
    a.add_clip(at, clip(0, 10, 0)).unwrap();
    b.add_clip(bt, clip(0, 10, 0)).unwrap();
    let sequences = [(a.doc_id(), SEQUENCE, &b), (b.doc_id(), SEQUENCE, &a)];
    let resolver = Resolver(&sequences);
    for (config, expected) in [
        (SubSequenceConfig::default(), CoreError::CycleDetected),
        (
            SubSequenceConfig { max_depth: 0 },
            CoreError::CapacityExceeded {
                required: 1,
                available: 0,
            },
        ),
    ] {
        let mut clips = Vec::new();
        let mut events = Vec::new();
        assert_eq!(
            sample_subsequence_clips(&a, &resolver, &[at], t(5), config, &mut clips),
            Err(expected.clone())
        );
        assert_eq!(
            sample_subsequence_events(&a, &resolver, &[at], advance(2, 5), config, &mut events),
            Err(expected.clone())
        );
        let mut values = [0.0];
        assert_eq!(
            evaluate_subsequence_curves(
                &a,
                &resolver,
                &[at],
                &[],
                t(5),
                config,
                &[1.0],
                &mut values
            ),
            Err(expected)
        );
        assert_eq!(clips, []);
        assert_eq!(events, []);
        assert_eq!(values.map(f64::to_bits), [1.0_f64.to_bits()]);
    }

    let mut chain = Vec::new();
    for id in 0..18 {
        let mut node = doc(id, 10);
        let track = track(&mut node);
        node.add_clip(track, clip(0, 10, 0)).unwrap();
        chain.push(node);
    }
    let refs: Vec<_> = chain
        .windows(2)
        .map(|pair| (pair[0].doc_id(), SEQUENCE, &pair[1]))
        .collect();
    let root_track = chain[0].root_tracks()[0];
    let config = SubSequenceConfig { max_depth: 255 };
    let mut clips = Vec::new();
    sample_subsequence_clips(
        &chain[0],
        &Resolver(&refs[..16]),
        &[root_track],
        t(5),
        config,
        &mut clips,
    )
    .unwrap();
    assert_eq!(clips.last().unwrap().depth, 16);
    assert_eq!(
        sample_subsequence_clips(
            &chain[0],
            &Resolver(&refs),
            &[root_track],
            t(5),
            config,
            &mut clips
        ),
        Err(CoreError::CapacityExceeded {
            required: 17,
            available: 16
        })
    );
}

#[test]
fn playback_steps_across_short_looped_child_clips_in_travel_order() {
    let mut a = doc(1, 10);
    let mut b = doc(2, 10);
    let at = track(&mut a);
    add_events(&mut b, &[0, 1, 2]);
    let mut short = clip(3, 4, 0);
    short.available_range = Some(range(0, 2));
    short.loop_mode = ClipLoopMode::Loop;
    let first = a.add_clip(at, short).unwrap();
    let second = a.add_clip(at, clip(10, 2, 0)).unwrap();
    let sequences = [(a.doc_id(), SEQUENCE, &b)];
    let resolver = Resolver(&sequences);
    let config = SubSequenceConfig::default();
    let mut hits = Vec::new();
    for (step, expected) in [
        (
            advance(1, 12),
            [
                (first, 0, 3),
                (first, 1, 4),
                (first, 0, 5),
                (first, 1, 6),
                (second, 0, 10),
                (second, 1, 11),
            ],
        ),
        (
            advance(13, -12),
            [
                (second, 1, 11),
                (second, 0, 10),
                (first, 1, 6),
                (first, 0, 5),
                (first, 1, 4),
                (first, 0, 3),
            ],
        ),
    ] {
        sample_subsequence_events(&a, &resolver, &[at], step, config, &mut hits).unwrap();
        assert!(
            hits.iter()
                .map(|hit| (
                    hit.clip_id,
                    event_tick(hit.event.kind).0,
                    hit.event.timeline_time
                ))
                .eq(expected.map(|(clip, tick, time)| (clip, tick, t(time))))
        );
    }
}

#[test]
fn stepping_past_a_clip_excludes_its_end_and_the_warp_jump_there() {
    let mut a = doc(1, 10);
    let mut b = doc(2, 10);
    let mut c = doc(3, 10);
    let at = track(&mut a);
    let bt = track(&mut b);
    add_events(&mut c, &[0, 1, 3, 4, 5, 20, 22]);
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(Tick(0), 0.0, linear()))
        .unwrap();
    curve
        .insert_key(CurveKey {
            pre_value: Some(4.0),
            ..CurveKey::new(Tick(4), 22.0, linear())
        })
        .unwrap();
    let warp = b.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut warped = clip(0, 8, 0);
    warped.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    b.add_clip(bt, warped).unwrap();
    a.add_clip(at, clip(3, 4, 0)).unwrap();
    let sequences = [(a.doc_id(), SEQUENCE, &b), (b.doc_id(), SEQUENCE, &c)];
    let resolver = Resolver(&sequences);
    let mut hits = Vec::new();
    for (step, expected) in [(advance(2, 6), [0, 1, 3]), (advance(8, -6), [3, 1, 0])] {
        sample_subsequence_events(
            &a,
            &resolver,
            &[at],
            EvalInterval {
                jump_policy: crate::eval::JumpEventPolicy::Cross,
                ..step
            },
            SubSequenceConfig::default(),
            &mut hits,
        )
        .unwrap();
        assert!(
            hits.iter()
                .map(|hit| event_tick(hit.event.kind).0)
                .eq(expected)
        );
    }
}

#[test]
fn rational_conversion_preserves_wide_fractional_source_and_reports_overflow() {
    let mut a = doc(1, i64::MAX);
    let b = doc(2, i64::MAX - 1);
    let at = track(&mut a);
    let source = i64::MAX - 2;
    a.add_clip(at, clip(0, 1, source)).unwrap();
    let sequences = [(a.doc_id(), SEQUENCE, &b)];
    let resolver = Resolver(&sequences);
    let mut samples = Vec::new();
    let time = TickReal(17);
    sample_subsequence_clips(
        &a,
        &resolver,
        &[at],
        time,
        SubSequenceConfig::default(),
        &mut samples,
    )
    .unwrap();
    let source_q64 = t(source).0 + time.0;
    let div = i128::from(i64::MAX);
    assert_eq!(
        samples[0].child_time,
        TickReal(source_q64 - (source_q64 + div - 1) / div)
    );

    let mut a = doc(1, 10);
    let b = doc(2, 20);
    let at = track(&mut a);
    a.add_clip(at, clip(0, 1, source)).unwrap();
    let sequences = [(a.doc_id(), SEQUENCE, &b)];
    let resolver = Resolver(&sequences);
    assert_eq!(
        sample_subsequence_clips(
            &a,
            &resolver,
            &[at],
            time,
            SubSequenceConfig::default(),
            &mut samples
        ),
        Err(CoreError::ArithmeticOverflow)
    );
}
