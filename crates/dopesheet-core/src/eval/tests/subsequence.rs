use crate::eval::subsequence::{
    ChannelSelector, CompiledSubSequencePlan, InstanceSelector, LogicalSubSequenceBinding,
    SubSequenceBudgets,
};
use crate::eval::{EvalPolicy, ZeroWeightEventPolicy};
use crate::model::{LayerOrderPolicy, LayerStackDirection};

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
#[test]
fn nested_tree_order_controls_clips_curves_and_simultaneous_events() {
    let mut root = doc(10, 10);
    let rt = track(&mut root);
    root.add_clip(rt, clip(0, 100, 0)).unwrap();
    let mut child = doc(11, 10);
    let a = track(&mut child);
    let b = track(&mut child);
    child.add_clip(a, clip(0, 100, 0)).unwrap();
    child.add_clip(b, clip(0, 100, 0)).unwrap();
    let curve_a = scalar(&mut child, None, 1.0);
    let curve_b = scalar(&mut child, None, 2.0);
    let events_a = add_events(&mut child, &[1]);
    let events_b = add_events(&mut child, &[1]);
    child.move_track(b, None, Some(a)).unwrap();
    child.move_track(curve_b, None, Some(curve_a)).unwrap();
    child.move_track(events_b, None, Some(events_a)).unwrap();
    let leaf = doc(12, 10);
    let check = |child: &TimelineDoc, reverse: bool| {
        let refs = [
            (root.doc_id(), SEQUENCE, child),
            (child.doc_id(), SEQUENCE, &leaf),
        ];
        let resolver = Resolver(&refs);
        let mut samples = Vec::new();
        sample_subsequence_clips(
            &root,
            &resolver,
            &[rt],
            t(10),
            SubSequenceConfig::default(),
            &mut samples,
        )
        .unwrap();
        let nested: Vec<_> = samples
            .iter()
            .filter(|s| s.depth == 2)
            .map(|s| s.parent_track)
            .collect();
        assert_eq!(nested, if reverse { [b, a] } else { [a, b] });
        let mut out = [0.0];
        evaluate_subsequence_curves(
            &root,
            &resolver,
            &[rt],
            &[bind(curve_a)[0], bind(curve_b)[0]],
            t(10),
            SubSequenceConfig::default(),
            &[0.0],
            &mut out,
        )
        .unwrap();
        assert_eq!(
            out[0].to_bits(),
            if reverse { 1.0_f64 } else { 2.0_f64 }.to_bits()
        );
        let mut hits = Vec::new();
        sample_subsequence_events(
            &root,
            &resolver,
            &[rt],
            advance(0, 2),
            SubSequenceConfig::default(),
            &mut hits,
        )
        .unwrap();
        assert_eq!(
            [hits[0].event.track_id, hits[1].event.track_id],
            if reverse {
                [events_b, events_a]
            } else {
                [events_a, events_b]
            }
        );
    };
    check(&child, true);
    child
        .set_layer_order_policy(LayerOrderPolicy::LegacySlotOrder)
        .unwrap();
    check(&child, false);
    child
        .set_explicit_layer_order(alloc::vec![b, a, curve_b, curve_a, events_b, events_a])
        .unwrap();
    child.move_track(a, None, Some(b)).unwrap();
    check(&child, true);
    child
        .set_layer_stack_direction(LayerStackDirection::BottomUp)
        .unwrap();
    check(&child, false);
}

#[test]
fn rational_chain_is_step_invariant_in_both_directions() {
    for rates in [[3, 1, 3], [6, 9, 15]] {
        for mode in [
            ClipLoopMode::Clamp,
            ClipLoopMode::Loop,
            ClipLoopMode::PingPong,
        ] {
            for warp in [
                None,
                Some(crate::curve::Interpolation::Linear),
                Some(crate::curve::Interpolation::Easing(
                    crate::curve::EasingSpec::default(),
                )),
            ] {
                let mut root = doc(1, rates[0]);
                let mut middle = doc(2, rates[1]);
                let mut leaf = doc(3, rates[2]);
                let rt = track(&mut root);
                let mt = track(&mut middle);
                let mut outer = clip(0, 20, 0);
                if let Some(interpolation) = warp {
                    let mut curve = CurveTrack::default();
                    for i in [0, 20] {
                        curve
                            .insert_key(CurveKey::new(
                                Tick(i),
                                i as f64,
                                crate::curve::KeyTangent {
                                    interpolation,
                                    ..linear()
                                },
                            ))
                            .unwrap();
                    }
                    outer.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(
                        root.add_track(None, TrackKind::Curve(curve)).unwrap(),
                    ));
                }
                root.add_clip(rt, outer).unwrap();
                let mut inner = clip(0, 40, 0);
                inner.loop_mode = mode;
                if mode != ClipLoopMode::Clamp {
                    inner.available_range = Some(range(0, 2));
                }
                middle.add_clip(mt, inner).unwrap();
                for _ in 0..2 {
                    add_events(&mut leaf, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
                }
                let channel = scalar(&mut leaf, None, 9.0);
                let refs = [
                    (root.doc_id(), SEQUENCE, &middle),
                    (middle.doc_id(), SEQUENCE, &leaf),
                ];
                let resolver = Resolver(&refs);
                let plan = CompiledSubSequencePlan::compile(
                    &root,
                    &resolver,
                    &[rt],
                    &[bind(channel)[0].into()],
                    EvalPolicy::playback(),
                    SubSequenceBudgets::default(),
                )
                .unwrap();
                let mut ws = plan.workspace().unwrap();
                let mut out = [0.0];
                let mut sample = || {
                    plan.evaluate_curves(t(4), &[0.0], &mut out, &mut ws)
                        .unwrap();
                    assert_eq!(out[0].to_bits(), 9.0_f64.to_bits());
                    let hits = plan.sample_events(advance(0, 13), &mut ws).unwrap();
                    assert_ne!(hits, []);
                };
                sample();
                assert_eq!(allocation_counter::measure(sample).bytes_total, 0);
                let mut step = |from, to| {
                    plan.sample_events(advance(from, to - from), &mut ws)
                        .unwrap()
                        .to_vec()
                };
                let nonlinear = matches!(warp, Some(crate::curve::Interpolation::Easing(_)));
                for (a, b, c) in [(0, 1, 2), (2, 1, 0), (0, 6, 13), (13, 6, 0)] {
                    let whole = step(a, c);
                    if !nonlinear || b == 6 {
                        assert_ne!(whole, []);
                    }
                    let mut split = step(a, b);
                    split.extend(step(b, c));
                    assert_eq!(
                        whole, split,
                        "rates={rates:?} loop={mode:?} warp={warp:?} step={a},{b},{c}"
                    );
                }
                if !nonlinear && rates[0] == 3 {
                    let first = step(0, 1);
                    assert_eq!(first.len(), 2);
                    assert!(
                        first.iter().all(|h| h.event.timeline_time == t(1)
                            && event_tick(h.event.kind) == Tick(1))
                    );
                }
            }
        }
    }
}

#[test]
fn sparse_slots_and_path_selectors_preserve_bits_without_allocating() {
    let mut root = doc(1, 10);
    let mut a = doc(2, 10);
    let mut b = doc(3, 10);
    let ta = scalar(&mut a, None, 11.0);
    let tb = scalar(&mut b, None, 22.0);
    assert_eq!(ta, tb);
    add_events(&mut a, &[0, 1, 2]);
    add_events(&mut b, &[0, 1, 2]);
    let mut paths = Vec::new();
    let mut roots = Vec::new();
    for payload in [SEQUENCE, PayloadId(43), SEQUENCE] {
        let rt = track(&mut root);
        roots.push(rt);
        let mut c = clip(0, 20, 0);
        c.payload = payload;
        c.set_legacy_fade_in(Tick(11)).unwrap();
        paths.push(root.add_clip(rt, c).unwrap());
    }
    let refs = [
        (root.doc_id(), SEQUENCE, &a),
        (root.doc_id(), PayloadId(43), &b),
    ];
    let resolver = Resolver(&refs);
    let bindings = [
        LogicalSubSequenceBinding {
            instance: InstanceSelector::InstancePath(alloc::vec![paths[0]]),
            channel: ChannelSelector::ScopedTrack {
                doc: a.doc_id(),
                track: ta,
            },
            output_slot: 0,
        },
        LogicalSubSequenceBinding {
            instance: InstanceSelector::Asset(SubSequenceRef {
                scope_doc_id: root.doc_id(),
                target_key: PayloadId(43),
            }),
            channel: ChannelSelector::LegacyTrack(tb),
            output_slot: 1,
        },
    ];
    let budgets = SubSequenceBudgets {
        max_hits: 16,
        ..SubSequenceBudgets::default()
    };
    let plan = CompiledSubSequencePlan::compile(
        &root,
        &resolver,
        &roots,
        &bindings,
        EvalPolicy::playback(),
        budgets,
    )
    .unwrap();
    let mut workspace = plan.workspace().unwrap();
    let base = [0.0, 0.0, 3.0, -0.0, f64::from_bits(0x7ff8_0000_0000_0001)];
    let mut out = [0.0; 5];
    let mut run = || {
        plan.evaluate_curves(t(2), &base, &mut out, &mut workspace)
            .unwrap();
        assert_eq!(
            out.map(f64::to_bits),
            [2.0, 4.0, 3.0, -0.0, base[4]].map(f64::to_bits)
        );
        let hits = plan.sample_events(advance(0, 2), &mut workspace).unwrap();
        assert_eq!(hits.len(), 6);
        assert_eq!(hits[0].instance_path.clips(), [paths[0]]);
        assert_eq!(hits[2].instance_path.clips(), [paths[2]]);
        assert_ne!(hits[0].instance_path, hits[2].instance_path);
    };
    run();
    let allocation = allocation_counter::measure(|| {
        for _ in 0..20 {
            run();
        }
    });
    assert_eq!(allocation.bytes_total, 0);
    let cold = EvalInterval {
        include_start_closed: true,
        ..advance(0, 1)
    };
    assert_eq!(plan.sample_events(cold, &mut workspace).unwrap().len(), 6);
    let skip = EvalPolicy {
        zero_weight_events: ZeroWeightEventPolicy::SkipZeroGain,
        ..EvalPolicy::playback()
    };
    let filtered =
        CompiledSubSequencePlan::compile(&root, &resolver, &roots, &bindings, skip, budgets)
            .unwrap();
    assert_eq!(
        filtered.sample_events(cold, &mut workspace).unwrap().len(),
        3
    );
    let mut small = crate::eval::subsequence::SubSequenceWorkspace::new(SubSequenceBudgets {
        max_hits: 1,
        ..budgets
    })
    .unwrap();
    assert!(matches!(
        plan.sample_events(cold, &mut small),
        Err(CoreError::CapacityExceeded { .. })
    ));
    assert_eq!(plan.sample_events(advance(4, 1), &mut small).unwrap(), []);
}
#[test]
fn compiled_target_bindings_obey_ancestor_filters_solo_and_budgets() {
    use crate::eval::LockEvalBehavior;
    use crate::id::{BindingSlotId, ChannelPathId};
    use crate::model::{TargetBinding, TrackFlags, TrackProperties};
    let mut root = doc(10, 6);
    let rt = track(&mut root);
    root.add_clip(rt, clip(0, 5, 0)).unwrap();
    let mut child = doc(11, 6);
    let group = child.add_track(None, TrackKind::Group).unwrap();
    let solo = scalar(&mut child, Some(group), 5.0);
    let other = scalar(&mut child, None, 9.0);
    let muted = scalar(&mut child, None, 12.0);
    let target = TargetBinding {
        slot: BindingSlotId(77),
        channel: ChannelPathId(12),
    };
    super::flags(&mut child, group, TrackFlags::SOLO | TrackFlags::LOCKED);
    for (id, flags) in [
        (solo, TrackFlags::default()),
        (other, TrackFlags::default()),
        (muted, TrackFlags::MUTE),
    ] {
        child
            .set_track_properties(
                id,
                TrackProperties {
                    binding: Some(target),
                    flags,
                    ..TrackProperties::default()
                },
            )
            .unwrap();
    }
    let bindings = [LogicalSubSequenceBinding {
        instance: InstanceSelector::AnyInstance,
        channel: ChannelSelector::TargetBinding(target),
        output_slot: 0,
    }];
    let refs = [(root.doc_id(), SEQUENCE, &child)];
    let resolver = Resolver(&refs);
    let budgets = SubSequenceBudgets {
        max_hits: 0,
        ..SubSequenceBudgets::default()
    };
    let compile = |policy, budgets| {
        CompiledSubSequencePlan::compile(&root, &resolver, &[rt], &bindings, policy, budgets)
    };
    let locked = EvalPolicy {
        lock: LockEvalBehavior::SelfAndAncestors,
        ..EvalPolicy::playback()
    };
    for (policy, value) in [
        (EvalPolicy::playback(), 5.0_f64),
        (locked, 9.0),
        (EvalPolicy::raw(), 12.0),
    ] {
        let plan = compile(policy, budgets).unwrap();
        let mut out = [0.0];
        plan.evaluate_curves(t(1), &[3.0], &mut out, &mut plan.workspace().unwrap())
            .unwrap();
        assert_eq!(out[0].to_bits(), value.to_bits());
    }
    for tight in [
        SubSequenceBudgets {
            max_instances: 1,
            ..budgets
        },
        SubSequenceBudgets {
            max_instructions: 1,
            ..budgets
        },
    ] {
        assert!(matches!(
            compile(EvalPolicy::raw(), tight),
            Err(CoreError::CapacityExceeded { .. })
        ));
    }
    let plan = compile(
        EvalPolicy::raw(),
        SubSequenceBudgets {
            max_nodes: 1,
            ..budgets
        },
    )
    .unwrap();
    let mut out = [0.0];
    assert!(matches!(
        plan.evaluate_curves(t(1), &[3.0], &mut out, &mut plan.workspace().unwrap()),
        Err(CoreError::CapacityExceeded { .. })
    ));
    assert_eq!(out[0].to_bits(), 0.0_f64.to_bits());
}

#[test]
fn workspace_capacity_errors_preserve_every_output_bit() {
    use crate::eval::subsequence::SubSequenceWorkspace;
    let mut root = doc(1, 10);
    let lane = track(&mut root);
    root.add_clip(lane, clip(0, 100, 0)).unwrap();
    let mut child = doc(2, 10);
    let curve = scalar(&mut child, None, 2.);
    let refs = [(root.doc_id(), SEQUENCE, &child)];
    let resolver = Resolver(&refs);
    let plan = CompiledSubSequencePlan::compile(
        &root,
        &resolver,
        &[lane],
        &[bind(curve)[0].into()],
        EvalPolicy::playback(),
        SubSequenceBudgets::default(),
    )
    .unwrap();
    for (max_depth, max_slots, max_nodes) in [(0, 1, 100), (1, 0, 100), (1, 1, 0)] {
        let mut workspace = SubSequenceWorkspace::new(SubSequenceBudgets {
            max_depth,
            max_slots,
            max_nodes,
            max_hits: 0,
            ..SubSequenceBudgets::default()
        })
        .unwrap();
        let mut out = [-0., f64::from_bits(0x7ff8_0000_0000_0001)];
        let before = out.map(f64::to_bits);
        assert!(matches!(
            plan.evaluate_curves(t(1), &[3., 4.], &mut out, &mut workspace),
            Err(CoreError::CapacityExceeded { .. })
        ));
        assert_eq!(out.map(f64::to_bits), before);
    }
}

#[test]
fn explicit_root_order_is_independent_of_child_order() {
    let mut root = doc(1, 10);
    let a = track(&mut root);
    let b = track(&mut root);
    let mut child = doc(2, 10);
    let x = track(&mut child);
    let y = track(&mut child);
    for id in [a, b] {
        root.add_clip(id, clip(0, 100, 0)).unwrap();
    }
    for id in [x, y] {
        child.add_clip(id, clip(0, 100, 0)).unwrap();
    }
    child.move_track(y, None, Some(x)).unwrap();
    let leaf = doc(3, 10);
    for (policy, expected) in [
        (LayerOrderPolicy::LegacySlotOrder, [x, y]),
        (LayerOrderPolicy::default(), [y, x]),
    ] {
        child.set_layer_order_policy(policy).unwrap();
        let refs = [
            (root.doc_id(), SEQUENCE, &child),
            (child.doc_id(), SEQUENCE, &leaf),
        ];
        let mut samples = Vec::new();
        sample_subsequence_clips(
            &root,
            &Resolver(&refs),
            &[b, a, b],
            t(1),
            SubSequenceConfig::default(),
            &mut samples,
        )
        .unwrap();
        let tracks = |depth| {
            samples
                .iter()
                .filter(|s| s.depth == depth)
                .map(|s| s.parent_track)
                .collect::<Vec<_>>()
        };
        assert_eq!(tracks(1), [b, a]);
        assert_eq!(tracks(2), expected.repeat(2));
    }
}

#[test]
fn exact_order_precedes_quantization_and_checked_overflow() {
    let mut root = doc(10, 1);
    let mut slower = doc(11, 1_i64 << 60);
    let mut faster = doc(12, (1_i64 << 60) + 1);
    let mut tracks = Vec::new();
    // Both events project into the same Q64.64 bucket. The faster child
    // must win even though the slower child is discovered first.
    for key in [SEQUENCE, PayloadId(43)] {
        let rt = track(&mut root);
        tracks.push(rt);
        let mut c = clip(0, 1, 0);
        c.payload = key;
        c.time_warp = ClipTimeWarp::Linear(32.0);
        root.add_clip(rt, c).unwrap();
    }
    add_events(&mut slower, &[1]);
    add_events(&mut faster, &[1]);
    let refs = [
        (root.doc_id(), SEQUENCE, &slower),
        (root.doc_id(), PayloadId(43), &faster),
    ];
    let resolver = Resolver(&refs);
    let plan = CompiledSubSequencePlan::compile(
        &root,
        &resolver,
        &tracks,
        &[],
        EvalPolicy::playback(),
        SubSequenceBudgets::default(),
    )
    .unwrap();
    let mut ws = plan.workspace().unwrap();
    for (start, delta, expected) in [
        (0, 1, [faster.doc_id(), slower.doc_id()]),
        (1, -1, [slower.doc_id(), faster.doc_id()]),
    ] {
        let interval = EvalInterval {
            start: TickReal(start),
            delta: TickReal(delta),
            ..EvalInterval::default()
        };
        let hits = plan.sample_events(interval, &mut ws).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].event.timeline_time, hits[1].event.timeline_time);
        assert_eq!([hits[0].doc_id, hits[1].doc_id], expected);
    }
    assert_eq!(
        plan.sample_events(advance(0, 1), &mut ws),
        Err(CoreError::ArithmeticOverflow)
    );
}
