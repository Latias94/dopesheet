use super::*;
use crate::DocId;
use crate::curve::{eval_quat_edge, quat_dot};
use crate::model::TrackFlags;
use crate::model::{CurveTrack, TrackProperties};
use proptest::prelude::*;

const X: [f64; 4] = [1.0, 0.0, 0.0, 0.0];
const Y: [f64; 4] = [0.0, 1.0, 0.0, 0.0];
const INTERPOLATIONS: [QuatInterp; 4] = [
    QuatInterp::Constant,
    QuatInterp::Slerp,
    QuatInterp::Squad,
    QuatInterp::CubicHermite,
];

fn request(track: TrackId, slot: usize) -> QuatEvalRequest {
    QuatEvalRequest {
        track,
        slot,
        weight: 1.0,
        blend: QuatBlendMode::Override,
    }
}

fn add_track(
    doc: &mut TimelineDoc,
    parent: Option<TrackId>,
    keys: &[(Tick, [f64; 4])],
    interp: QuatInterp,
) -> TrackId {
    let mut track = QuatTrack::default();
    for &(tick, quat) in keys {
        track.insert_key(tick, quat, interp).unwrap();
    }
    doc.add_track(parent, TrackKind::Quat(track)).unwrap()
}

fn flags(doc: &mut TimelineDoc, track: TrackId, flags: TrackFlags) {
    doc.set_track_properties(
        track,
        TrackProperties {
            flags,
            ..TrackProperties::default()
        },
    )
    .unwrap();
}

proptest! {
    #[test]
    fn batch_matches_reference_bit_for_bit_on_nonuniform_edges(
        left in 1_i64..500,
        edge in 500_i64..2000,
        right in 1_i64..400,
        orientation in -1.0_f64..1.0,
        tangent in -0.1_f64..0.1,
        fraction in 0.0_f64..1.0,
        regime in 0_u8..4,
    ) {
        let mut doc = TimelineDoc::new(DocId(11));
        let (q0, q1) = match regime {
            0 => (IDENTITY_QUAT, X.map(|value| -value)),
            1 => (IDENTITY_QUAT, [1e-8, 0.0, 0.0, -1.0]),
            2 => (IDENTITY_QUAT, X),
            _ => ([1.0, orientation, 0.3, -0.4], [0.2, -0.1, -0.5, orientation]),
        };
        let ticks = [-left, 0, edge, edge + right].map(Tick);
        let mut requests = [request(TrackId::from_raw(0, 0), 0); 4];
        for (slot, interp) in INTERPOLATIONS.into_iter().enumerate() {
            let mut track = QuatTrack::default();
            let (previous, next) = if regime == 2 {
                ([1.0, 0.0, 0.0, 1e-8], [1e-8, 0.0, 0.0, 1.0])
            } else {
                ([-0.5, orientation, 0.3, 0.2], [0.2, -0.7, orientation, -1.0])
            };
            for (tick, quat) in ticks.into_iter().zip([previous, q0, q1, next]) {
                if interp == QuatInterp::CubicHermite {
                    track.insert_hermite_key(tick, quat, [tangent, 0.0, 0.3, -0.5], [0.1, -tangent, 0.0, 0.7]).unwrap();
                } else {
                    track.insert_key(tick, quat, interp).unwrap();
                }
            }
            let track = doc.add_track(None, TrackKind::Quat(track)).unwrap();
            requests[slot] = request(track, slot);
        }
        let mut batch = CompiledQuatBatch::new();
        batch.compile_into(&doc, &requests).unwrap();
        let sample = TickReal::try_from_f64(edge as f64 * fraction).unwrap();
        let mut out = [IDENTITY_QUAT; 4];
        // Move through the same span, cross keys in both directions, and sample held endpoints.
        for time in [
            sample, TickReal(sample.0 + 1), Tick(edge / 2).into(), ticks[2].into(),
            ticks[3].into(), Tick(edge + right + 1).into(), ticks[1].into(),
            TickReal(-1), ticks[0].into(), Tick(-left - 1).into(), sample,
        ] {
            batch.evaluate(&doc, time, &mut out).unwrap();
            for (request, actual) in requests.into_iter().zip(out) {
                let expected = evaluate_quat_at(&doc, request.track, time, None).unwrap();
                prop_assert_eq!(actual.map(f64::to_bits), expected.map(f64::to_bits));
            }
        }
    }
}

#[test]
fn squad_routes_near_antipodal_controls_through_the_key_midpoint() {
    let mut doc = TimelineDoc::new(DocId(12));
    let track = add_track(
        &mut doc,
        None,
        &[
            (Tick(-7), [1.0, 0.0, 0.0, 1e-8]),
            (Tick(0), IDENTITY_QUAT),
            (Tick(40), X.map(|value| -value)),
            (Tick(63), [1e-8, 0.0, 0.0, 1.0]),
        ],
        QuatInterp::Squad,
    );
    let (_, quats) = quat_entry(&doc, track).unwrap();
    let edge = prepare_track_edge(quats, 1);
    assert!(edge.control_dot < -(1.0 - 1e-8));
    assert!(edge.q1[0] > 0.0);
    let midpoint = quat_slerp(quats.quats()[1], quats.quats()[2], 0.5);
    let key = |index: usize| (quats.times()[index], quats.quats()[index]);
    let mut batch = CompiledQuatBatch::new();
    batch.compile_into(&doc, &[request(track, 0)]).unwrap();
    let mut out = [IDENTITY_QUAT];
    for tick in [10, 20, 30] {
        let time = Tick(tick).into();
        batch.evaluate(&doc, time, &mut out).unwrap();
        // Both routed subarcs use already selected representatives. At the
        // midpoint the inner and outer paths give the same orientation.
        if tick == 20 {
            assert!(quat_dot(midpoint, out[0]) > 1.0 - 1e-15);
        }
        let standalone = eval_quat_edge(
            Some(key(0)),
            key(1),
            key(2),
            Some(key(3)),
            time,
            QuatInterp::Squad,
        );
        assert_eq!(out[0].map(f64::to_bits), standalone.map(f64::to_bits));
    }
}

#[test]
fn hermite_fallback_and_wide_endpoints_preserve_authored_signs() {
    let mut doc = TimelineDoc::new(DocId(13));
    let negative = IDENTITY_QUAT.map(|value| -value);
    let mut requests = [request(TrackId::from_raw(0, 0), 0); 3];
    for (slot, slope) in [0.0, 1e-13, 1e-11].into_iter().enumerate() {
        let mut track = QuatTrack::default();
        track
            .insert_hermite_key(Tick(0), IDENTITY_QUAT, [0.0; 4], [slope, 0.0, 0.0, 0.0])
            .unwrap();
        track
            .insert_hermite_key(Tick(8), negative, [0.0; 4], [0.0; 4])
            .unwrap();
        requests[slot] = request(doc.add_track(None, TrackKind::Quat(track)).unwrap(), slot);
    }
    let mut wide = QuatTrack::default();
    wide.insert_hermite_key(Tick::MIN, IDENTITY_QUAT, [0.0; 4], [0.0; 4])
        .unwrap();
    wide.insert_hermite_key(Tick::MAX, negative, X, [0.0; 4])
        .unwrap();
    let wide = doc.add_track(None, TrackKind::Quat(wide)).unwrap();
    let mut batch = CompiledQuatBatch::new();
    batch.compile_into(&doc, &requests).unwrap();
    let mut out = [IDENTITY_QUAT; 3];
    batch.evaluate(&doc, Tick(4).into(), &mut out).unwrap();
    assert_eq!(out[0].map(f64::to_bits), IDENTITY_QUAT.map(f64::to_bits));
    assert_eq!(out[1].map(f64::to_bits), IDENTITY_QUAT.map(f64::to_bits));
    assert!(quat_dot(out[2], X) > 1.0 - 1e-15);
    let reference = evaluate_quat_at(&doc, requests[2].track, Tick(4).into(), None).unwrap();
    assert_eq!(out[2].map(f64::to_bits), reference.map(f64::to_bits));
    batch.evaluate(&doc, Tick(6).into(), &mut out).unwrap();
    assert!(out.iter().all(|quat| quat[3] < 0.0));
    batch.evaluate(&doc, Tick(8).into(), &mut out).unwrap();
    assert_eq!(out[0].map(f64::to_bits), negative.map(f64::to_bits));

    batch.compile_into(&doc, &[request(wide, 0)]).unwrap();
    for time in [
        TickReal(i128::MIN),
        TickReal(-1),
        TickReal(TickReal::from(Tick::MAX).0 - 1),
        TickReal(i128::MAX),
    ] {
        batch.evaluate(&doc, time, &mut out).unwrap();
        assert_eq!(
            out[0].map(f64::to_bits),
            evaluate_quat_at(&doc, wide, time, None)
                .unwrap()
                .map(f64::to_bits)
        );
    }
}

#[test]
fn batch_validates_publication_and_output_before_writing() {
    let mut doc = TimelineDoc::new(DocId(14));
    let track = add_track(&mut doc, None, &[(Tick(0), X)], QuatInterp::Slerp);
    let mut batch = CompiledQuatBatch::new();
    let time = Tick::ZERO.into();
    let mut out = [Y];
    let requests = [request(track, 0)];
    assert!(batch.evaluate(&doc, time, &mut out).is_err());
    batch.compile_into(&doc, &requests).unwrap();
    assert!(batch.is_valid_for(&doc));
    assert_eq!(batch.output_len(), 1);
    assert!(matches!(
        batch.evaluate(&doc, time, &mut []),
        Err(CoreError::CapacityExceeded { .. })
    ));
    let foreign = TimelineDoc::new(DocId(15));
    assert!(matches!(
        batch.evaluate(&foreign, time, &mut out),
        Err(CoreError::DocumentMismatch { .. })
    ));
    let clone = doc.clone();
    assert_ne!(clone.instance_id(), doc.instance_id());
    assert!(matches!(
        batch.evaluate(&clone, time, &mut out),
        Err(CoreError::InstanceMismatch { .. })
    ));
    flags(&mut doc, track, TrackFlags::HIDDEN);
    assert!(!batch.is_valid_for(&doc));
    assert!(matches!(
        batch.evaluate(&doc, time, &mut out),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert_eq!(
        out.map(|quat| quat.map(f64::to_bits)),
        [Y.map(f64::to_bits)]
    );

    for weight in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let invalid = QuatEvalRequest {
            weight,
            ..requests[0]
        };
        assert!(matches!(
            batch.compile_into(&doc, &[requests[0], invalid]),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        assert!(batch.evaluate(&doc, time, &mut out).is_err());
    }
    assert_eq!(
        batch.compile_into(&doc, &[request(track, usize::MAX)]),
        Err(CoreError::ArithmeticOverflow)
    );
    batch.compile_into(&doc, &requests).unwrap();
    batch.evaluate(&doc, time, &mut out).unwrap();
    assert_eq!(out[0].map(f64::to_bits), X.map(f64::to_bits));
}

#[test]
fn batch_applies_global_solo_ancestor_mute_and_ordered_blends() {
    use crate::eval::{EvalPolicy, SoloActivation, SoloScope};
    let mut doc = TimelineDoc::new(DocId(16));
    let root = doc.add_track(None, TrackKind::Group).unwrap();
    let child = doc.add_track(Some(root), TrackKind::Group).unwrap();
    let x = add_track(&mut doc, Some(root), &[(Tick(0), X)], QuatInterp::Constant);
    let y = add_track(&mut doc, Some(child), &[(Tick(0), Y)], QuatInterp::Constant);
    let negative = add_track(
        &mut doc,
        None,
        &[(Tick(0), X.map(|value| -value))],
        QuatInterp::Constant,
    );
    let empty = add_track(&mut doc, Some(root), &[], QuatInterp::Constant);
    let unrelated = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut out = [IDENTITY_QUAT; 6];
    let time = Tick(9).into();
    let partial = |track, slot, weight, blend| QuatEvalRequest {
        track,
        slot,
        weight,
        blend,
    };
    let requests = [
        request(x, 0),
        request(x, 1),
        partial(y, 0, 0.25, QuatBlendMode::Override),
        partial(y, 0, 0.5, QuatBlendMode::Slerp),
        request(negative, 2),
        partial(negative, 3, 2.0, QuatBlendMode::Slerp),
        request(empty, 4),
        partial(y, 5, -1.0, QuatBlendMode::Override),
    ];
    let policy = EvalPolicy {
        solo_scope: SoloScope::Document,
        solo_activation: SoloActivation::Flagged,
        ..EvalPolicy::playback()
    };
    let mut batch = CompiledQuatBatch::new();
    batch.compile_with_policy(&doc, &requests, policy).unwrap();
    out[3] = X;
    out[4] = X;
    batch.evaluate(&doc, time, &mut out).unwrap();
    assert_eq!(batch.unique_track_count(), 4);
    assert_eq!(
        out.map(|quat| quat.map(f64::to_bits)),
        [
            quat_slerp(quat_slerp(X, Y, 0.25), Y, 0.5),
            X,
            X.map(|value| -value),
            X,
            IDENTITY_QUAT,
            IDENTITY_QUAT,
        ]
        .map(|quat| quat.map(f64::to_bits))
    );

    flags(&mut doc, unrelated, TrackFlags::SOLO);
    batch.compile_with_policy(&doc, &requests, policy).unwrap();
    assert_eq!(batch.unique_track_count(), 0);
    out = [Y; 6];
    batch.evaluate(&doc, time, &mut out).unwrap();
    assert_eq!(
        out.map(|quat| quat.map(f64::to_bits)),
        [Y.map(f64::to_bits); 6]
    );

    flags(&mut doc, root, TrackFlags::SOLO);
    flags(&mut doc, child, TrackFlags::MUTE);
    flags(&mut doc, y, TrackFlags::SOLO);
    batch.compile_with_policy(&doc, &requests, policy).unwrap();
    batch.evaluate(&doc, time, &mut out).unwrap();
    assert_eq!(batch.unique_track_count(), 2);
    assert_eq!(
        out.map(|quat| quat.map(f64::to_bits)),
        [X, X, Y, Y, IDENTITY_QUAT, Y].map(|quat| quat.map(f64::to_bits))
    );
}

#[test]
fn warm_compile_switches_layouts_and_evaluates_without_allocating() {
    const TRACK_COUNT: usize = 12;
    let mut doc = TimelineDoc::new(DocId(17));
    let tracks: [_; TRACK_COUNT] = core::array::from_fn(|index| {
        add_track(
            &mut doc,
            None,
            &[
                (Tick(-1), X),
                (Tick(0), IDENTITY_QUAT),
                (Tick(40), Y),
                (Tick(48), X),
            ],
            INTERPOLATIONS[index % INTERPOLATIONS.len()],
        )
    });
    let direct: [_; TRACK_COUNT] = core::array::from_fn(|slot| request(tracks[slot], slot));
    let mut blended = direct;
    blended[1].slot = 0;
    blended[1].blend = QuatBlendMode::Slerp;
    blended[1].weight = 0.25;
    let mut shared = blended;
    shared[1].track = tracks[0];
    let mut batch = CompiledQuatBatch::new();
    batch.compile_into(&doc, &direct).unwrap();
    assert_eq!(batch.plan.layout, WriteLayout::Direct);
    let compile = allocation_counter::measure(|| {
        batch.compile_into(&doc, &blended).unwrap();
        assert_eq!(batch.plan.layout, WriteLayout::Blend);
        batch.compile_into(&doc, &shared).unwrap();
        assert_eq!(batch.unique_track_count(), tracks.len() - 1);
        batch.compile_into(&doc, &direct).unwrap();
        assert_eq!(batch.plan.layout, WriteLayout::Direct);
    });
    assert_eq!(compile.bytes_total, 0);
    assert_eq!(compile.count_total, 0);

    let mut out = [IDENTITY_QUAT; TRACK_COUNT];
    for requests in [direct, blended, shared] {
        batch.compile_into(&doc, &requests).unwrap();
        batch.evaluate(&doc, Tick(1).into(), &mut out).unwrap();
        let evaluate = allocation_counter::measure(|| {
            for tick in (2..55).chain((-3..40).rev()) {
                out.fill(IDENTITY_QUAT);
                batch.evaluate(&doc, Tick(tick).into(), &mut out).unwrap();
            }
        });
        assert_eq!(evaluate.bytes_total, 0);
        assert_eq!(evaluate.count_total, 0);
    }
}

#[cfg(feature = "edit")]
#[test]
fn compiled_quat_plan_respects_active_preview_without_polluting_committed_cache() {
    use crate::SessionId;
    use crate::eval::EvalReadView;
    use crate::model::preview::{KeyCollisionPolicy, LocalEditIntent};

    let mut doc = TimelineDoc::new(DocId(411));
    let track = add_track(
        &mut doc,
        None,
        &[(Tick(0), IDENTITY_QUAT), (Tick(100), X)],
        QuatInterp::Slerp,
    );
    let key1 = doc
        .resolve_quat_track(track, crate::ReadView::Committed)
        .unwrap()
        .dense_to_key()[1];

    let plan = CompiledQuatPlan::compile(&doc, &[request(track, 0)]).unwrap();
    let mut scratch = PlaybackScratch::new();
    scratch.prepare(&plan.requirements()).unwrap();

    let assert_quat_close = |a: [f64; 4], b: [f64; 4]| {
        assert!(
            quat_dot(a, b).abs() > 1.0 - 1e-12,
            "quaternions diverged: a={a:?}, b={b:?}"
        );
    };

    // Warm committed span cache.
    let mut committed_out = [IDENTITY_QUAT];
    plan.evaluate(
        &doc,
        PlaybackParams::new(Tick(50).into()),
        &mut scratch,
        &mut committed_out,
    )
    .unwrap();
    let expected_committed = evaluate_quat_at(&doc, track, Tick(50).into(), None).unwrap();
    assert_quat_close(committed_out[0], expected_committed);

    // Begin a live quaternion preview lease shifting key1 from Tick(100) to Tick(60).
    let lease = doc
        .begin_multi_key_lease(
            SessionId(1),
            &[],
            &[(track, alloc::vec![key1])],
            &[],
            KeyCollisionPolicy::default(),
            LocalEditIntent::default(),
        )
        .unwrap();
    doc.update_multi_key_lease(lease, |_, k| Ok(k.begin), |_, _, _| Ok(Tick(60)))
        .unwrap();
    let (active_lease, preview_seq) = doc.active_preview_stamp().unwrap();
    assert_eq!(active_lease, lease);
    let preview_stamp = crate::PreviewStamp {
        lease: active_lease,
        preview_seq,
    };

    // Plan must evaluate preview rotation matching evaluate_quat_at_view(ActivePreview).
    let mut preview_out = [IDENTITY_QUAT];
    plan.evaluate(
        &doc,
        PlaybackParams::new(Tick(50).into()).with_view(EvalReadView::Preview(preview_stamp)),
        &mut scratch,
        &mut preview_out,
    )
    .unwrap();
    let expected_preview = evaluate_quat_at_view(
        &doc,
        track,
        Tick(50).into(),
        crate::ReadView::ActivePreview,
        None,
    )
    .unwrap();
    assert_quat_close(preview_out[0], expected_preview);
    assert!(
        (preview_out[0][0] - committed_out[0][0]).abs() > 0.1,
        "preview sample should differ from committed rotation"
    );

    // Committed evaluation immediately afterward must still return committed rotation (no cache pollution).
    let mut committed_after = [IDENTITY_QUAT];
    plan.evaluate(
        &doc,
        PlaybackParams::new(Tick(50).into()),
        &mut scratch,
        &mut committed_after,
    )
    .unwrap();
    assert_quat_close(committed_after[0], expected_committed);
}
