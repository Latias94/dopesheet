use super::*;
use crate::{ClipFades, FadeCurve, FadeEnvelope, TransitionEnvelope};

const CURVES: [FadeCurve; 4] = [
    FadeCurve::Linear,
    FadeCurve::SmoothStep,
    FadeCurve::CubicBezier {
        x1: 0.1,
        y1: 0.4,
        x2: 0.7,
        y2: 0.8,
    },
    FadeCurve::Exponential { exponent: 2.5 },
];

fn ramp(start: i64, duration: i64, curve: FadeCurve) -> FadeEnvelope {
    FadeEnvelope {
        start: Tick(start),
        duration: Tick(duration),
        curve,
    }
}

fn faded(start: i64, curve: FadeCurve) -> Clip {
    Clip {
        fades: ClipFades {
            incoming: Some(ramp(0, 70, curve)),
            outgoing: Some(ramp(30, 70, curve)),
        },
        ..media(start, start + 100)
    }
}

fn single(clip: Clip) -> (TimelineDoc, TrackId, ClipId) {
    let mut doc = TimelineDoc::new(DocId(1));
    let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let id = doc.add_clip(timeline, clip).unwrap();
    (doc, timeline, id)
}

fn apply(doc: &mut TimelineDoc, outcome: PlanOutcome) -> EditPlan {
    let plan = outcome.into_inner().unwrap();
    apply_plan(doc, &plan).unwrap().into_inner().unwrap();
    plan
}

fn weight(doc: &TimelineDoc, timeline: TrackId, tick: i64, payload: u64) -> u64 {
    let mut hits = Vec::with_capacity(2);
    sample_clips(doc, timeline, Tick(tick).into(), &mut hits).unwrap();
    hits.iter()
        .find(|hit| hit.payload == PayloadId(payload))
        .unwrap()
        .blend_weight
        .to_bits()
}

#[test]
fn review_split_preserves_exact_linear_weights_and_legacy_refit_is_explicit() {
    let mut clip = media(0, 100);
    clip.set_legacy_fades(Tick(40), Tick(25)).unwrap();
    let (mut doc, timeline, id) = single(clip);
    let weights = |doc: &TimelineDoc| [10, 20, 30].map(|t| weight(doc, timeline, t, 42));
    assert_eq!(weights(&doc), [0.25, 0.5, 0.75].map(f64::to_bits));
    let mut legacy = doc.clone();
    let split = plan_split(&doc, id, Tick(20)).unwrap();
    let record = apply(&mut doc, split).splits[0];
    assert_eq!(record.original_local_offset, Tick(20));
    assert_eq!(weights(&doc), [0.25, 0.5, 0.75].map(f64::to_bits));
    let split =
        plan_split_with_options(&legacy, id, Tick(20), NleEditOptions::refit_legacy()).unwrap();
    let right = apply(&mut legacy, split).splits[0].right;
    assert_eq!(weights(&legacy), [0.5, 1.0, 1.0].map(f64::to_bits));
    let left = legacy.clip(id).unwrap();
    assert_eq!(left.fades.incoming, Some(ramp(0, 20, FadeCurve::Linear)));
    assert!(left.fades.outgoing.is_none());
    assert!(legacy.clip(right).unwrap().fades.incoming.is_none());
    assert_eq!(
        legacy.clip(right).unwrap().fades.outgoing,
        Some(ramp(55, 25, FadeCurve::Linear))
    );
}

#[test]
fn repeated_slices_preserve_both_overlapping_ramps_at_fractional_ticks() {
    for curve in CURVES {
        let (mut doc, timeline, mut id) = single(faded(0, curve));
        let samples = |doc: &TimelineDoc| {
            let mut hits = Vec::with_capacity(2);
            (0..200)
                .map(|i| {
                    let time = TickReal::try_from_f64(f64::from(i) / 2.0).unwrap();
                    sample_clips(doc, timeline, time, &mut hits).unwrap();
                    hits[0].blend_weight.to_bits()
                })
                .collect::<Vec<_>>()
        };
        let original = samples(&doc);
        for cut in [15, 45, 55, 85] {
            let slice = plan_slice(&doc, id, Tick(cut)).unwrap();
            id = apply(&mut doc, slice).splits[0].right;
            assert_eq!(samples(&doc), original);
            let fades = doc.clip(id).unwrap().fades;
            assert_eq!(fades.incoming, Some(ramp(-cut, 70, curve)));
            assert_eq!(fades.outgoing, Some(ramp(30 - cut, 70, curve)));
        }
    }
}

#[test]
fn trims_reveal_original_curves_and_match_live_projection() {
    for curve in CURVES {
        let original = faded(20, curve);
        let (mut doc, timeline, id) = single(original.clone());
        for (edge, delta) in [
            (TrimEdge::Head, 23),
            (TrimEdge::Tail, -27),
            (TrimEdge::Head, -23),
            (TrimEdge::Tail, 27),
        ] {
            let before = doc.clip(id).unwrap().clone();
            let edit = plan_trim(&doc, id, edge, delta).unwrap();
            apply(&mut doc, edit);
            let clip = doc.clip(id).unwrap();
            let placement = clip.range().unwrap();
            let projection = project_clip_fades_for_placement(
                &before,
                placement,
                FadePlacement::Trim,
                FadeSplitPolicy::PreserveEnvelopePhase,
            )
            .unwrap();
            assert_eq!(clip.fades, projection);
            for t in clip.start.0..placement.end().0 {
                assert_eq!(
                    weight(&doc, timeline, t, 42),
                    original
                        .fades
                        .evaluate_weight(Tick(t - 20).into())
                        .to_bits()
                );
            }
        }
        assert_eq!(doc.clip(id).unwrap().fades, original.fades);
        let legacy = NleEditOptions::refit_legacy();
        let head = plan_trim_with_options(&doc, id, TrimEdge::Head, 40, legacy).unwrap();
        apply(&mut doc, head);
        let tail = plan_trim_with_options(&doc, id, TrimEdge::Tail, -10, legacy).unwrap();
        apply(&mut doc, tail);
        let fades = doc.clip(id).unwrap().fades;
        assert_eq!(fades.incoming, Some(ramp(0, 50, curve)));
        assert_eq!(fades.outgoing, Some(ramp(0, 50, curve)));
    }
}

#[test]
fn structural_windows_use_original_offsets_before_ripple_displacement() {
    for curve in CURVES {
        let (original, timeline, _) = single(faded(0, curve));
        for (insert, delete, offset, delta) in [
            (true, false, 20, 15),
            (false, true, 35, -15),
            (false, false, 35, 0),
        ] {
            let mut doc = original.clone();
            let outcome = if insert {
                plan_insert(&doc, timeline, &media(20, 35))
            } else if delete {
                plan_ripple_delete(&doc, &[timeline], range(20, 35), MarkerRipplePolicy::Fixed)
            } else {
                plan_overwrite(&doc, timeline, &media(20, 35))
            }
            .unwrap();
            let split = apply(&mut doc, outcome).splits[0];
            assert_eq!(split.original_local_offset, Tick(offset));
            for t in (0..20).chain(offset..100) {
                let mapped = if t < 20 { t } else { t + delta };
                assert_eq!(
                    weight(&doc, timeline, mapped, 42),
                    weight(&original, timeline, t, 42)
                );
            }
        }
    }
}

#[test]
fn roll_slide_move_and_slip_keep_media_and_fade_clocks_independent() {
    for curve in CURVES {
        let (mut doc, timeline, a) = single(faded(0, curve));
        let b = doc.add_clip(timeline, faded(100, curve)).unwrap();
        let c = doc.add_clip(timeline, faded(200, curve)).unwrap();
        let fades = doc.clip(a).unwrap().fades;
        let roll = plan_roll(&doc, a, b, 10).unwrap();
        apply(&mut doc, roll);
        assert_eq!(doc.clip(a).unwrap().fades, fades);
        let rolled = doc.clip(b).unwrap().fades;
        assert_eq!(rolled.incoming, Some(ramp(-10, 70, curve)));
        assert_eq!(rolled.outgoing, Some(ramp(20, 70, curve)));
        let slide = plan_slide(&doc, b, -7).unwrap();
        apply(&mut doc, slide);
        assert_eq!(doc.clip(a).unwrap().fades, fades);
        assert_eq!(doc.clip(b).unwrap().fades, rolled);
        assert_eq!(
            doc.clip(c).unwrap().fades.incoming,
            Some(ramp(7, 70, curve))
        );
        let before = weight(&doc, timeline, 123, 42);
        let slip = plan_slip(&doc, b, 12).unwrap();
        apply(&mut doc, slip);
        assert_eq!(doc.clip(b).unwrap().source_in, Tick(12));
        assert_eq!(weight(&doc, timeline, 123, 42), before);
        let shift = plan_move(&doc, &[a, b, c], 20).unwrap();
        apply(&mut doc, shift);
        assert_eq!(weight(&doc, timeline, 143, 42), before);
    }
}

#[test]
fn strict_fade_boundaries_stop_drags_and_reject_linked_cuts_atomically() {
    let mut clip = media(10, 110);
    clip.fades.incoming = Some(ramp(10, 20, FadeCurve::Linear));
    clip.fades.outgoing = Some(ramp(70, 15, FadeCurve::SmoothStep));
    let (mut doc, _, id) = single(clip);
    let audio = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let linked = add(&mut doc, audio, 0, 130);
    doc.add_link_group(&[linked, id]).unwrap();
    let strict = NleEditOptions::strict_reject();
    let stamp = doc.stamp();
    let expected = ConstraintBlocker::InsideFade {
        clip: id,
        side: FadeSide::Incoming,
        tick: Tick(21),
    };
    assert_eq!(
        check_split_with_options(&doc, linked, Tick(21), strict).unwrap_err(),
        expected.into()
    );
    assert_eq!(
        plan_split_with_options(&doc, linked, Tick(21), strict).unwrap_err(),
        expected.into()
    );
    let head = trim_feasibility_with_options(&doc, id, TrimEdge::Head, strict).unwrap();
    assert_eq!(head.contiguous_delta_range.1, 10);
    assert_eq!(head.max_blocker, Some(expected));
    let tail = trim_feasibility_with_options(&doc, id, TrimEdge::Tail, strict).unwrap();
    assert_eq!(tail.contiguous_delta_range.0, -15);
    assert_eq!(
        tail.min_blocker,
        Some(ConstraintBlocker::InsideFade {
            clip: id,
            side: FadeSide::Outgoing,
            tick: Tick(94)
        })
    );
    for t in [20, 40, 80, 95] {
        check_split_with_options(&doc, linked, Tick(t), strict).unwrap();
    }
    assert_eq!(doc.stamp(), stamp);
    let split = plan_split(&doc, linked, Tick(21)).unwrap();
    let plan = apply(&mut doc, split);
    let right = plan.splits.iter().find(|s| s.original == id).unwrap().right;
    assert_eq!(
        doc.clip(right).unwrap().fades.incoming,
        Some(ramp(-1, 20, FadeCurve::Linear))
    );
}

#[test]
fn phase_overflow_is_a_checked_planner_and_drag_blocker() {
    for (start, delta, limit) in [(i64::MIN + 3, 4, 3), (i64::MAX - 3, -4, -3)] {
        let mut clip = media(10, 110);
        clip.fades.incoming = Some(ramp(start, 20, FadeCurve::Linear));
        let (doc, timeline, id) = single(clip);
        let expected = ConstraintBlocker::FadePhaseOverflow { clip: id };
        assert_eq!(
            check_trim(&doc, id, TrimEdge::Head, delta).unwrap_err(),
            expected.into()
        );
        assert_eq!(
            plan_trim(&doc, id, TrimEdge::Head, delta).unwrap_err(),
            expected.into()
        );
        let bounds = trim_feasibility(&doc, id, TrimEdge::Head).unwrap();
        assert_eq!(bounds.clamp_delta(delta), limit);
        if delta > 0 {
            assert_eq!(bounds.max_blocker, Some(expected));
            assert_eq!(
                check_split(&doc, id, Tick(14)).unwrap_err(),
                expected.into()
            );
            let bounds = ripple_feasibility(&doc, &[timeline], Tick(14), auto_split()).unwrap();
            assert_eq!(bounds.contiguous_delta_range, (0, 0));
            assert_eq!(bounds.min_blocker, Some(expected));
        } else {
            assert_eq!(bounds.min_blocker, Some(expected));
        }
    }
}

fn auto_split() -> RippleOptions {
    RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        ..RippleOptions::default()
    }
}

fn pair(start: i64, curve: FadeCurve) -> (TimelineDoc, TrackId, ClipId, ClipId) {
    let mut doc = TimelineDoc::new(DocId(2));
    let timeline = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let a = add(&mut doc, timeline, 0, 100);
    let mut second = media(start, 140);
    second.payload = PayloadId(43);
    let b = doc.add_clip(timeline, second).unwrap();
    let id = doc.crossfade(timeline, a, b).unwrap().id;
    doc.set_transition_envelope(
        id,
        TransitionEnvelope {
            phase: ramp(0, 100 - start, curve),
            rising_clip: b,
        },
    )
    .unwrap();
    (doc, timeline, a, b)
}

#[test]
fn splitting_either_partner_remaps_rising_lineage_across_order_flips_and_redo() {
    for curve in CURVES {
        let (mut doc, timeline, a, b) = pair(60, curve);
        let weights = |doc: &TimelineDoc| {
            [65, 75, 80, 85, 90, 95]
                .map(|tick| [42, 43].map(|payload| weight(doc, timeline, tick, payload)))
        };
        let before = weights(&doc);
        let plan = plan_split(&doc, a, Tick(80)).unwrap().into_inner().unwrap();
        let a2 = plan.splits[0].right;
        let mut history = HistoryStack::default();
        history
            .record(
                apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap(),
                "Split",
            )
            .unwrap();
        let flipped = doc.crossfade(timeline, b, a2).unwrap();
        assert_eq!(flipped.rising_clip(), b);
        assert_eq!(flipped.envelope.phase, ramp(-20, 40, curve));
        assert_eq!(weights(&doc), before);
        history.undo(&mut doc).unwrap().unwrap();
        assert_eq!(weights(&doc), before);
        history.redo(&mut doc).unwrap().unwrap();
        assert_eq!(weights(&doc), before);
        let second = plan_split(&doc, b, Tick(90)).unwrap();
        let b2 = apply(&mut doc, second).splits[0].right;
        let again = doc.crossfade(timeline, a2, b2).unwrap();
        assert_eq!(again.rising_clip(), b2);
        assert_eq!(again.envelope.phase, ramp(-30, 40, curve));
        assert_eq!(weights(&doc), before);
    }
}

#[test]
fn shortening_an_overlap_preserves_the_domain_unless_refit_is_requested() {
    for (curve, expected) in [
        (FadeCurve::Linear, 0.25_f64),
        (FadeCurve::SmoothStep, 0.15625),
    ] {
        let (mut doc, timeline, a, b) = pair(80, curve);
        let mut legacy = doc.clone();
        let original = doc.crossfade(timeline, a, b).unwrap().envelope;
        let preserve = plan_trim(&doc, a, TrimEdge::Tail, -10).unwrap();
        apply(&mut doc, preserve);
        assert_eq!(weight(&doc, timeline, 85, 43), expected.to_bits());
        assert_eq!(doc.crossfade(timeline, a, b).unwrap().envelope, original);
        let refit = plan_trim_with_options(
            &legacy,
            a,
            TrimEdge::Tail,
            -10,
            NleEditOptions {
                crossfade_edit: CrossfadeEditPolicy::RefitOverlap,
                ..NleEditOptions::default()
            },
        )
        .unwrap();
        apply(&mut legacy, refit);
        assert_eq!(weight(&legacy, timeline, 85, 43), 0.5_f64.to_bits());
        let head = plan_trim(&doc, b, TrimEdge::Head, 4).unwrap();
        apply(&mut doc, head);
        assert_eq!(weight(&doc, timeline, 85, 43), expected.to_bits());
        let projected = project_transition_envelope_for_placement(
            original,
            range(80, 100),
            range(84, 90),
            Tick::ZERO,
            b,
            CrossfadeEditPolicy::PreserveEnvelopePhase,
        )
        .unwrap();
        assert_eq!(doc.crossfade(timeline, a, b).unwrap().envelope, projected);
        for (id, edge, delta) in [(b, TrimEdge::Head, -4), (a, TrimEdge::Tail, 10)] {
            let expand = plan_trim(&doc, id, edge, delta).unwrap();
            apply(&mut doc, expand);
        }
        assert_eq!(doc.crossfade(timeline, a, b).unwrap().envelope, original);
    }
}

#[test]
fn overwrite_ripple_and_insert_carry_both_halves_of_a_transition() {
    for curve in CURVES {
        let (original, timeline, _, _) = pair(60, curve);
        for (edit, offset, shift) in [
            ("overwrite", 85, 0),
            ("insert", 75, 10),
            ("delete", 85, -10),
            ("ripple", 75, 10),
        ] {
            let mut doc = original.clone();
            let outcome = match edit {
                "overwrite" => plan_overwrite(&doc, timeline, &media(75, 85)),
                "insert" => plan_insert(&doc, timeline, &media(75, 85)),
                "delete" => {
                    plan_ripple_delete(&doc, &[timeline], range(75, 85), MarkerRipplePolicy::Fixed)
                }
                _ => plan_ripple(&doc, &[timeline], Tick(75), 10, auto_split()),
            }
            .unwrap();
            let plan = apply(&mut doc, outcome);
            assert_eq!(plan.splits.len(), 2);
            for t in (60..75).chain(offset..100) {
                let mapped = if t < 75 { t } else { t + shift };
                for payload in [42, 43] {
                    assert_eq!(
                        weight(&doc, timeline, mapped, payload),
                        weight(&original, timeline, t, payload),
                        "{edit} at {t}"
                    );
                }
            }
        }
    }
}

#[test]
fn strict_transition_edits_share_blockers_across_structural_and_drag_paths() {
    let (doc, timeline, a, b) = pair(60, FadeCurve::Linear);
    let strict = NleEditOptions::strict_reject();
    let expected = ConstraintBlocker::SplitInsideTransition(a);
    let clip = media(75, 85);
    for result in [
        check_overwrite_with_options(&doc, timeline, &clip, strict),
        check_insert_with_options(&doc, timeline, &clip, strict),
        check_ripple_with_options(&doc, &[timeline], Tick(75), 10, auto_split(), strict),
        check_ripple_delete_with_options(
            &doc,
            &[timeline],
            range(75, 85),
            MarkerRipplePolicy::Fixed,
            strict,
        ),
        check_trim_with_options(&doc, a, TrimEdge::Tail, -1, strict),
    ] {
        assert_eq!(result.unwrap_err(), expected.into());
    }
    let ripple =
        ripple_feasibility_with_options(&doc, &[timeline], Tick(75), auto_split(), strict).unwrap();
    assert_eq!(ripple.contiguous_delta_range, (0, 0));
    assert_eq!(ripple.min_blocker, Some(expected));
    let trim = trim_feasibility_with_options(&doc, a, TrimEdge::Tail, strict).unwrap();
    assert_eq!(trim.contiguous_delta_range.0, 0);
    assert_eq!(trim.min_blocker, Some(expected));
    let motion = move_feasibility_with_options(&doc, &[b], strict).unwrap();
    assert_eq!(motion.contiguous_delta_range.1, 0);
    assert_eq!(
        motion.max_blocker,
        Some(ConstraintBlocker::SplitInsideTransition(b))
    );
}

#[test]
fn overlap_phase_overflow_blocks_exact_edits_and_continuous_motion() {
    let (mut doc, timeline, a, b) = pair(60, FadeCurve::Linear);
    let edge = *doc.crossfade(timeline, a, b).unwrap();
    doc.set_transition_envelope(
        edge.id,
        TransitionEnvelope {
            phase: ramp(i64::MIN + 2, 40, FadeCurve::Linear),
            rising_clip: b,
        },
    )
    .unwrap();
    let blocker = ConstraintBlocker::FadePhaseOverflow { clip: b };
    assert_eq!(check_split(&doc, a, Tick(63)).unwrap_err(), blocker.into());
    assert_eq!(check_move(&doc, &[b], 3).unwrap_err(), blocker.into());
    for bounds in [
        move_feasibility(&doc, &[b]).unwrap(),
        trim_feasibility(&doc, b, TrimEdge::Head).unwrap(),
    ] {
        assert_eq!(bounds.contiguous_delta_range.1, 2);
        assert_eq!(bounds.max_blocker, Some(blocker));
    }
    let shift = plan_move(&doc, &[a, b], 100).unwrap();
    apply(&mut doc, shift);
    assert_eq!(
        doc.crossfade(timeline, a, b).unwrap().envelope.phase.start,
        Tick(i64::MIN + 2)
    );
}
