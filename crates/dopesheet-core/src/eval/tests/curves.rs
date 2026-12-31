#![allow(clippy::float_cmp)] // Check exact values and blend results.

use alloc::{vec, vec::Vec};

use proptest::prelude::*;

use crate::curve::{
    AngleUnit, CurveModifier, EulerOrder, Extrapolation, KeyTangent, QuatInterp, WaveBlend,
    WaveShape, euler_to_quat, eval_quat_edge,
};
use crate::error::CoreError;
use crate::eval::{
    BlendMode, CompiledCurveBatch, CursorState, CurveBatchPlan, CurveEvalRequest, EvalCursor,
    LayerCurveRequest, evaluate_curve_at, evaluate_curves_batch, evaluate_curves_batch_with_plan,
    evaluate_euler_group_to_quat, evaluate_layers_batch, evaluate_quat_at,
};
use crate::id::{DocId, TrackId};
use crate::model::{
    ChannelGroup, CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackFlags, TrackKind,
    TrackProperties,
};
use crate::time::{Tick, TickRange, TickReal};

use super::{linear, real, t};

#[cfg(feature = "edit")]
use crate::eval::{evaluate_curves_batch_view, evaluate_curves_batch_view_with_plan};
#[cfg(feature = "edit")]
use crate::model::preview::{KeyCollisionPolicy, ReadView};

fn add_curve(doc: &mut TimelineDoc, samples: &[CurveKey]) -> TrackId {
    let mut curve = CurveTrack::default();
    for &key in samples {
        curve.insert_key(key).unwrap();
    }
    doc.add_track(None, TrackKind::Curve(curve)).unwrap()
}

fn key(tick: i64, value: f64) -> CurveKey {
    CurveKey::new(Tick(tick), value, linear())
}

fn constant(doc: &mut TimelineDoc, value: f64) -> TrackId {
    let mut curve = CurveTrack::default();
    curve.set_default_value(value).unwrap();
    doc.add_track(None, TrackKind::Curve(curve)).unwrap()
}

fn request(track: TrackId, slot: usize, weight: f64, blend: BlendMode) -> CurveEvalRequest {
    CurveEvalRequest {
        track,
        slot,
        weight,
        blend,
    }
}

fn layer(
    track: TrackId,
    slot: usize,
    weight: f64,
    weight_track: Option<TrackId>,
    blend: BlendMode,
) -> LayerCurveRequest {
    LayerCurveRequest {
        track,
        slot,
        weight,
        weight_track,
        blend,
    }
}

fn set_flags(doc: &mut TimelineDoc, track: TrackId, flags: TrackFlags) {
    doc.set_track_properties(
        track,
        TrackProperties {
            flags,
            ..TrackProperties::default()
        },
    )
    .unwrap();
}

fn add_modified_curve(doc: &mut TimelineDoc) -> TrackId {
    let track = add_curve(doc, &[key(0, -1.0), key(8, 3.0), key(16, -2.0)]);
    doc.edit_curve_track(track, |curve| {
        curve.pre_extrapolation = Extrapolation::PingPong;
        curve.post_extrapolation = Extrapolation::CycleWithOffset;
        curve.set_modifiers(vec![
            CurveModifier::Stepped {
                step_ticks: Tick(2),
                offset_ticks: Tick(1),
                range: None,
            },
            CurveModifier::Wave {
                shape: WaveShape::Sine,
                blend: WaveBlend::Additive,
                period_ticks: 6.0,
                amplitude: 0.75,
                phase: 0.25,
                offset: 0.0,
                range: Some(TickRange::try_new(Tick(0), Tick(12))?),
            },
            CurveModifier::Limits {
                min_v: Some(-3.0),
                max_v: Some(3.5),
                range: None,
            },
        ])
    })
    .unwrap();
    track
}

#[test]
fn compiled_animated_override_recomputes_from_base_and_assigns_at_unit_weight() {
    let mut doc = TimelineDoc::new(DocId(102));
    let track = constant(&mut doc, -0.0);
    let control = add_curve(&mut doc, &[key(0, -1.0), key(10, 1.0), key(20, 2.0)]);
    let requests = [layer(track, 0, 1.0, Some(control), BlendMode::Override)];
    let mut batch = CompiledCurveBatch::compile_layers(&doc, &requests).unwrap();
    assert_eq!(batch.output_len(), 1);
    assert_eq!(batch.unique_track_count(), 2);

    let mut out = [f64::NAN; 2];
    for (tick, expected) in [(0, 2.0e16), (5, 1.0e16), (10, -0.0), (20, -1.0e16)] {
        let base = [1.0e16, -0.0];
        let mut reference = [0.0; 2];
        evaluate_layers_batch(&doc, &requests, t(tick), &base, &mut reference).unwrap();
        batch.evaluate(&doc, t(tick), &base, &mut out).unwrap();
        assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
        assert_eq!(out[0].to_bits(), f64::to_bits(expected));
    }
}

#[test]
fn compiled_layers_match_reference_flags_shared_controls_and_blend_order() {
    use crate::eval::{EvalPolicy, LockEvalBehavior, SoloInheritance};
    use BlendMode::{Additive, Override};
    let policy = EvalPolicy {
        lock: LockEvalBehavior::AncestorsOnly,
        solo_inheritance: SoloInheritance::SelfOnly,
        ..EvalPolicy::playback()
    };

    let mut doc = TimelineDoc::new(DocId(103));
    let a = add_curve(&mut doc, &[key(0, 1.25), key(12, 5.5)]);
    let b = constant(&mut doc, 2.25);
    let control = add_curve(&mut doc, &[key(0, -0.0), key(4, 2.5), key(8, -1.5)]);
    let modified = add_modified_curve(&mut doc);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let subgroup = doc.add_track(Some(group), TrackKind::Group).unwrap();
    let blocked = doc
        .add_track(Some(subgroup), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let muted = constant(&mut doc, 1000.0);
    set_flags(&mut doc, b, TrackFlags::LOCKED);
    set_flags(&mut doc, blocked, TrackFlags::SOLO);
    set_flags(&mut doc, control, TrackFlags::MUTE | TrackFlags::SOLO);
    set_flags(&mut doc, modified, TrackFlags::SOLO);
    set_flags(&mut doc, muted, TrackFlags::MUTE | TrackFlags::SOLO);

    let requests = [
        layer(a, 0, 1.0, Some(control), Override),
        layer(b, 0, -0.75, Some(modified), Additive),
        layer(b, 0, 0.25, None, Override),
        layer(b, 1, -0.5, Some(b), Additive),
        layer(blocked, 2, 1.0, Some(control), Override),
        layer(muted, 2, 1.0, Some(modified), Override),
        layer(b, 3, 1.0, None, Override),
    ];
    let base = [1.0e16, 0.5, -0.0, -7.0];
    let mut out = [f64::NAN; 4];
    let mut reference = out;
    let mut batch = CompiledCurveBatch::new();
    for (a_flags, group_flags) in [
        (TrackFlags::default(), TrackFlags::LOCKED),
        (TrackFlags::SOLO, TrackFlags::MUTE),
    ] {
        set_flags(&mut doc, a, a_flags);
        set_flags(&mut doc, group, group_flags);
        batch
            .compile_layers_with_policy(&doc, &requests, policy)
            .unwrap();
        assert_eq!(batch.unique_track_count(), 4);
        for time in [-2.5, 0.0, 0.5, 4.0, 5.75, 8.0, 11.5, 12.0, 17.25, 0.0].map(real) {
            evaluate_layers_batch(&doc, &requests, time, &base, &mut reference).unwrap();
            batch.evaluate(&doc, time, &base, &mut out).unwrap();
            assert_eq!(
                out.map(f64::to_bits),
                reference.map(f64::to_bits),
                "{time:?}"
            );
        }
        assert_no_allocations(|| {
            for tick in -3..20 {
                batch.evaluate(&doc, t(tick), &base, &mut out).unwrap();
            }
        });

        let static_layers = requests.map(|request| LayerCurveRequest {
            weight_track: None,
            ..request
        });
        batch
            .compile_layers_with_policy(&doc, &static_layers, policy)
            .unwrap();
        evaluate_layers_batch(&doc, &static_layers, t(4), &base, &mut reference).unwrap();
        batch.evaluate(&doc, t(4), &base, &mut out).unwrap();
        assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
    }
}

#[test]
fn compiled_layers_validate_non_finite_weights_even_for_inactive_writes() {
    let mut doc = TimelineDoc::new(DocId(104));
    let track = constant(&mut doc, 4.0);
    let muted = constant(&mut doc, 6.0);
    set_flags(&mut doc, muted, TrackFlags::MUTE);
    let overflow = add_curve(&mut doc, &[key(0, -f64::MAX), key(2, f64::MAX)]);
    doc.edit_curve_track(overflow, |curve| {
        curve.post_extrapolation = Extrapolation::CycleWithOffset;
        Ok(())
    })
    .unwrap();
    let two = constant(&mut doc, 2.0);
    let first = layer(track, 0, 1.0, None, BlendMode::Override);
    let base = [-0.0];
    let mut out = [f64::NAN];
    let mut reference = out;
    let mut batch = CompiledCurveBatch::new();
    for (control, weight, message) in [
        (overflow, 0.0, "animated layer weight"),
        (two, f64::MAX, "effective layer weight"),
    ] {
        let requests = [
            first,
            layer(muted, 0, weight, Some(control), BlendMode::Additive),
        ];
        batch.compile_layers_into(&doc, &requests).unwrap();
        let error = CoreError::NonFiniteOrOutOfDomain(message);
        assert_eq!(
            evaluate_layers_batch(&doc, &requests, t(4), &base, &mut reference),
            Err(error.clone())
        );
        assert_eq!(batch.evaluate(&doc, t(4), &base, &mut out), Err(error));
        assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
        assert_eq!(out.map(f64::to_bits), base.map(f64::to_bits));
    }

    for weight in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let requests = [layer(muted, 0, weight, Some(two), BlendMode::Additive)];
        let error = CoreError::NonFiniteOrOutOfDomain("curve blend weight");
        assert_eq!(
            evaluate_layers_batch(&doc, &requests, t(4), &base, &mut reference),
            Err(error.clone())
        );
        assert_eq!(batch.compile_layers_into(&doc, &requests), Err(error));
        assert!(!batch.is_valid_for(&doc));
    }
    batch.compile_layers_into(&doc, &[first]).unwrap();
    batch.evaluate(&doc, t(4), &base, &mut out).unwrap();
    assert_eq!(out, [4.0]);
}

fn assert_no_allocations(run: impl FnOnce()) {
    let allocation = allocation_counter::measure(run);
    assert_eq!(allocation.count_total, 0);
    assert_eq!(allocation.bytes_total, 0);
}

#[test]
fn compiled_modifiers_match_scalar_sampling_across_span_hits_and_seeks() {
    let mut doc = TimelineDoc::new(DocId(105));
    let modified = add_modified_curve(&mut doc);
    let raw = add_curve(&mut doc, &[key(0, 0.0), key(8, 2.0), key(16, -1.0)]);
    let requests = [
        request(modified, 1, 1.0, BlendMode::Override),
        request(raw, 0, 1.0, BlendMode::Override),
    ];
    let base = [-0.0, 1.0e16];
    let mut out = [f64::NAN; 2];
    let mut batch = CompiledCurveBatch::new();
    batch.compile_into(&doc, &requests).unwrap();
    let times = [-3.5, 0.0, 1.25, 1.5, 3.0, 8.25, 12.0, 16.0, 21.5, 1.25].map(real);
    let expected = times.map(|time| {
        [raw, modified].map(|track| {
            evaluate_curve_at(&doc, track, time, None)
                .unwrap()
                .to_bits()
        })
    });
    assert_no_allocations(|| {
        for (time, reference) in times.into_iter().zip(expected) {
            batch.evaluate(&doc, time, &base, &mut out).unwrap();
            assert_eq!(out.map(f64::to_bits), reference, "{time:?}");
        }
    });
}

#[test]
fn prewarmed_compilation_switches_layouts_with_sparse_track_handles() {
    use BlendMode::{Additive, Override};

    let mut compact_doc = TimelineDoc::new(DocId(111));
    let compact_track = constant(&mut compact_doc, 5.0);
    let compact_requests = [request(compact_track, 0, 1.0, Override)];
    let mut doc = TimelineDoc::new(DocId(106));
    for _ in 0..40 {
        doc.add_track(None, TrackKind::Group).unwrap();
    }
    let a = constant(&mut doc, -0.0);
    let b = add_modified_curve(&mut doc);
    let control = constant(&mut doc, 0.25);
    let last = 1024;
    let base = [1.0; 1025];
    let mut out = [f64::NAN; 1025];
    let mut reference = out;
    let direct = [request(b, 1, 1.0, Override), request(a, 0, 1.0, Override)];
    let shared = [direct[0], direct[1], request(b, 0, 1.0, Override)];
    let sparse = [
        request(b, last, 1.0, Override),
        request(a, 0, 1.0, Override),
    ];
    let blended = [sparse[0], sparse[1], request(b, last, 0.5, Additive)];
    let layers = [
        layer(a, last, 1.0, Some(control), Override),
        layer(b, 0, 1.0, None, Override),
        layer(a, 0, 2.0, Some(b), Additive),
        layer(b, last, 0.75, Some(control), Additive),
    ];
    let mut batch = CompiledCurveBatch::new();
    batch.prewarm(3, base.len(), layers.len());
    assert_no_allocations(|| {
        for _ in 0..2 {
            batch.compile_into(&compact_doc, &compact_requests).unwrap();
            batch
                .evaluate(&compact_doc, t(4), &base[..1], &mut out[..1])
                .unwrap();
            assert_eq!(out[0], 5.0);
            for requests in [&direct[..], &sparse, &shared, &blended] {
                batch.compile_into(&doc, requests).unwrap();
                evaluate_curves_batch(&doc, requests, t(4), &base, None, &mut reference).unwrap();
                batch.evaluate(&doc, t(4), &base, &mut out).unwrap();
                assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
            }
            batch.compile_layers_into(&doc, &layers).unwrap();
            batch.evaluate(&doc, t(4), &base, &mut out).unwrap();
        }
    });
    evaluate_layers_batch(&doc, &layers, t(4), &base, &mut reference).unwrap();
    assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
}

#[cfg(feature = "edit")]
#[test]
fn compiled_curve_view_overlays_direct_and_blended_layouts_until_cancelled() {
    use crate::id::SessionId;

    let mut doc = TimelineDoc::new(DocId(107));
    let raw = add_curve(&mut doc, &[key(0, -1.0), key(8, 3.0), key(16, -2.0)]);
    let modified = add_modified_curve(&mut doc);
    let untouched = add_curve(&mut doc, &[key(0, -3.0), key(8, 5.0), key(16, 1.0)]);
    let direct = [
        request(untouched, 1, 1.0, BlendMode::Override),
        request(raw, 0, 1.0, BlendMode::Override),
    ];
    let sparse = [request(modified, 1, 1.0, BlendMode::Override)];
    let blended = [
        direct[0],
        request(modified, 0, 1.0, BlendMode::Override),
        request(untouched, 0, -0.5, BlendMode::Additive),
    ];
    let base = [-0.0, 8.0];
    let sample_time = real(4.25);
    let mut out = [f64::NAN; 2];
    for (leased, requests) in [
        (raw, &direct[..]),
        (modified, &sparse),
        (modified, &blended),
    ] {
        let mut batch = CompiledCurveBatch::new();
        batch.compile(&doc, requests, base.len()).unwrap();
        batch.evaluate(&doc, sample_time, &base, &mut out).unwrap();
        let committed = out.map(f64::to_bits);

        let lease = doc
            .begin_lease(SessionId(11), &[leased], KeyCollisionPolicy::Reject)
            .unwrap();
        for delta in [2.0, -4.0] {
            doc.update_lease_curve(lease, leased, |key| {
                Ok(CurveKey {
                    value: key.begin.value + delta,
                    ..key.begin
                })
            })
            .unwrap();
            for view in [
                ReadView::Committed,
                ReadView::Preview(lease),
                ReadView::ActivePreview,
            ] {
                for time in [sample_time, real(11.5), sample_time] {
                    let mut reference = [0.0; 2];
                    evaluate_curves_batch_view(
                        &doc,
                        requests,
                        view,
                        time,
                        &base,
                        None,
                        &mut reference,
                    )
                    .unwrap();
                    batch
                        .evaluate_view(&doc, view, time, &base, &mut out)
                        .unwrap();
                    assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
                    if time == sample_time && view != ReadView::Committed {
                        assert_ne!(out.map(f64::to_bits), committed);
                    }
                }
            }
        }
        assert_no_allocations(|| {
            for view in [ReadView::ActivePreview, ReadView::Preview(lease)] {
                for time in [sample_time, real(11.5), sample_time] {
                    batch
                        .evaluate_view(&doc, view, time, &base, &mut out)
                        .unwrap();
                }
            }
        });

        assert!(doc.cancel_lease(lease).unwrap());
        batch.evaluate(&doc, sample_time, &base, &mut out).unwrap();
        assert_eq!(out.map(f64::to_bits), committed);
        assert_eq!(
            batch.evaluate_view(&doc, ReadView::Preview(lease), sample_time, &base, &mut out),
            Err(CoreError::InvalidLease { lease })
        );
        assert_eq!(out.map(f64::to_bits), committed);
        assert_no_allocations(|| {
            for view in [ReadView::Committed, ReadView::ActivePreview] {
                batch
                    .evaluate_view(&doc, view, sample_time, &base, &mut out)
                    .unwrap();
                assert_eq!(out.map(f64::to_bits), committed);
            }
        });
    }
}

#[cfg(feature = "edit")]
#[test]
fn compiled_layer_view_samples_leased_weight_and_recomputes_solo() {
    use crate::eval::evaluate_curve_at_view;
    use crate::id::SessionId;

    let mut doc = TimelineDoc::new(DocId(108));
    let a = constant(&mut doc, -0.0);
    let b = constant(&mut doc, 6.0);
    let control = add_modified_curve(&mut doc);
    set_flags(&mut doc, a, TrackFlags::SOLO);
    set_flags(&mut doc, control, TrackFlags::MUTE | TrackFlags::SOLO);
    let requests = [
        layer(b, 1, 1.0, None, BlendMode::Additive),
        layer(a, 0, 1.0, Some(control), BlendMode::Override),
    ];
    let base = [9.0, -0.0];
    let mut out = [f64::NAN; 2];
    let mut batch = CompiledCurveBatch::compile_layers(&doc, &requests).unwrap();
    let time = real(12.25);
    batch.evaluate(&doc, time, &base, &mut out).unwrap();
    let committed = out.map(f64::to_bits);
    assert_eq!(committed[1], (-0.0_f64).to_bits());

    let lease = doc
        .begin_lease(SessionId(12), &[control], KeyCollisionPolicy::Reject)
        .unwrap();
    for value in [0.0, 1.0, -0.5, 2.0] {
        doc.update_lease_curve(lease, control, |key| Ok(CurveKey { value, ..key.begin }))
            .unwrap();
        for time in [time, real(5.75)] {
            let view = ReadView::Preview(lease);
            let weight = evaluate_curve_at_view(&doc, control, view, time, None).unwrap();
            let projected = [
                requests[0],
                LayerCurveRequest {
                    weight,
                    weight_track: None,
                    ..requests[1]
                },
            ];
            let mut reference = [0.0; 2];
            evaluate_layers_batch(&doc, &projected, time, &base, &mut reference).unwrap();
            assert_no_allocations(|| {
                batch
                    .evaluate_view(&doc, view, time, &base, &mut out)
                    .unwrap();
            });
            assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
        }
    }
    assert!(doc.cancel_lease(lease).unwrap());
    assert_no_allocations(|| {
        batch
            .evaluate_view(&doc, ReadView::ActivePreview, time, &base, &mut out)
            .unwrap();
    });
    assert_eq!(out.map(f64::to_bits), committed);
}

#[cfg(feature = "edit")]
#[test]
fn compiled_view_validates_batch_and_output_before_explicit_lease() {
    use crate::id::SessionId;

    let mut doc = TimelineDoc::new(DocId(109));
    let track = constant(&mut doc, 4.0);
    let mut foreign = TimelineDoc::new(DocId(110));
    let lease = foreign
        .begin_lease(SessionId(11), &[], KeyCollisionPolicy::Reject)
        .unwrap();
    let view = ReadView::Preview(lease);
    let base = [1.0];
    let mut out = [-0.0];
    let mut batch = CompiledCurveBatch::new();
    batch
        .compile_into(&doc, &[request(track, 0, 1.0, BlendMode::Override)])
        .unwrap();

    assert_eq!(
        batch.evaluate_view(&doc, view, t(0), &base, &mut out),
        Err(CoreError::InvalidLease { lease })
    );
    assert!(matches!(
        batch.evaluate_view(&doc, view, t(0), &[], &mut out),
        Err(CoreError::InvariantViolation(_))
    ));
    assert!(matches!(
        batch.evaluate_view(&doc.clone(), view, t(0), &base, &mut out),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(matches!(
        batch.evaluate_view(&foreign, view, t(0), &base, &mut out),
        Err(CoreError::DocumentMismatch { .. })
    ));
    set_flags(&mut doc, track, TrackFlags::MUTE);
    assert!(matches!(
        batch.evaluate_view(&doc, view, t(0), &base, &mut out),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert_eq!(out[0].to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn extrapolation_and_dual_valued_endpoints() {
    let mut doc = TimelineDoc::new(DocId(1));
    let first = CurveKey {
        pre_value: Some(-3.0),
        ..key(0, 0.0)
    };
    let middle = CurveKey {
        pre_value: Some(2.0),
        ..key(2, 6.0)
    };
    let last = CurveKey {
        pre_value: Some(8.0),
        ..key(4, 10.0)
    };
    let track = add_curve(&mut doc, &[first, middle, last]);
    let cases = [
        (Extrapolation::Hold, -3.0, 10.0),
        (Extrapolation::Linear, -4.0, 11.0),
        (Extrapolation::Cycle, 7.0, 1.0),
        (Extrapolation::CycleWithOffset, -3.0, 11.0),
        (Extrapolation::PingPong, 1.0, 7.0),
    ];
    let mut cursor = EvalCursor::new();
    assert_eq!(cursor.state(), CursorState::Unstarted);
    for (mode, before, after) in cases {
        doc.edit_curve_track(track, |curve| {
            curve.pre_extrapolation = mode;
            curve.post_extrapolation = mode;
            Ok(())
        })
        .unwrap();
        for (tick, expected) in [
            (-1, before),
            (0, 0.0),
            (1, 1.0),
            (2, 6.0),
            (3, 7.0),
            (4, 10.0),
            (5, after),
        ] {
            assert_eq!(
                evaluate_curve_at(&doc, track, t(tick), Some(&mut cursor)).unwrap(),
                expected
            );
            assert_eq!(cursor.state(), CursorState::At(t(tick)));
        }
    }
    cursor.invalidate();
    assert_eq!(cursor.state(), CursorState::At(t(5)));
    cursor.reset();
    assert_eq!(cursor.state(), CursorState::Unstarted);

    let empty = constant(&mut doc, 5.0);
    let one = add_curve(
        &mut doc,
        &[CurveKey {
            pre_value: Some(100.0),
            ..key(2, -0.0)
        }],
    );
    assert_eq!(
        evaluate_curve_at(&doc, empty, t(-1), Some(&mut cursor)).unwrap(),
        5.0
    );
    assert_eq!(
        evaluate_curve_at(&doc, one, t(-1), Some(&mut cursor))
            .unwrap()
            .to_bits(),
        (-0.0_f64).to_bits()
    );
}

#[cfg(feature = "serde")]
#[test]
fn cursor_switches_between_tracks_with_equal_revisions() {
    use crate::model::dto::TimelineDocDto;

    let mut doc = TimelineDoc::new(DocId(1));
    let one = add_curve(&mut doc, &[key(0, 0.0), key(10, 15.0), key(20, 200.0)]);
    let two = add_curve(&mut doc, &[key(-10, 3.0), key(0, -2.0), key(20, 50.0)]);
    let mut dto = TimelineDocDto::from(&doc);
    for (_, track) in &mut dto.tracks.live {
        track.revision = 1;
    }
    let doc = TimelineDoc::try_from(dto).unwrap();
    let mut cursor = EvalCursor::new();
    for (track, time) in [
        (one, t(1)),
        (two, t(1)),
        (one, t(11)),
        (two, t(-1)),
        (one, t(11)),
    ] {
        let cached = evaluate_curve_at(&doc, track, time, Some(&mut cursor)).unwrap();
        assert_eq!(
            cached.to_bits(),
            evaluate_curve_at(&doc, track, time, None)
                .unwrap()
                .to_bits()
        );
    }
}

#[cfg(feature = "edit")]
#[test]
fn preview_cursor_switches_views_updates_and_collapsed_keys() {
    use crate::eval::evaluate_curve_at_view;
    use crate::id::SessionId;

    let mut doc = TimelineDoc::new(DocId(1));
    let track = add_curve(&mut doc, &[key(0, 1.0), key(10, 9.0), key(20, 11.0)]);
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::DualValuedKnot)
        .unwrap();
    let mut cursors = [EvalCursor::new()];
    let mut out = [0.0];
    for factor in [1.0, -1.0, 0.0, 0.5] {
        doc.scale_lease_curve(lease, track, Tick(5), factor)
            .unwrap();
        if factor == 0.0 {
            let view = ReadView::Preview(lease);
            assert_eq!(
                evaluate_curve_at_view(&doc, track, view, t(5), None).unwrap(),
                11.0
            );
            assert_eq!(evaluate_curve_at(&doc, track, t(5), None).unwrap(), 5.0);
        }
        for (view, time) in [
            (ReadView::Committed, t(7)),
            (ReadView::Preview(lease), t(5)),
            (ReadView::ActivePreview, t(7)),
            (ReadView::Committed, t(13)),
        ] {
            let expected = evaluate_curve_at_view(&doc, track, view, time, None).unwrap();
            let cached =
                evaluate_curve_at_view(&doc, track, view, time, Some(&mut cursors[0])).unwrap();
            assert_eq!(cached.to_bits(), expected.to_bits());
            evaluate_curves_batch_view(
                &doc,
                &[request(track, 0, 1.0, BlendMode::Override)],
                view,
                time,
                &[0.0],
                Some(&mut cursors),
                &mut out,
            )
            .unwrap();
            assert_eq!(out[0].to_bits(), expected.to_bits());
        }
    }
    doc.cancel_lease(lease).unwrap();
    assert!(
        evaluate_curve_at_view(
            &doc,
            track,
            ReadView::Preview(lease),
            t(1),
            Some(&mut cursors[0])
        )
        .is_err()
    );
    assert_eq!(
        evaluate_curve_at_view(
            &doc,
            track,
            ReadView::ActivePreview,
            t(5),
            Some(&mut cursors[0])
        )
        .unwrap(),
        5.0
    );
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn cursor_matches_stateless_in_both_directions_and_after_seeks(
        values in prop::collection::vec(-1000.0_f64..1000.0, 2..14),
        seeks in prop::collection::vec(-300_i64..500, 1..70),
        extrap in 0_usize..5,
    ) {
        let mut doc = TimelineDoc::new(DocId(1));
        let mut other = TimelineDoc::new(DocId(2));
        let mode = [Extrapolation::Hold, Extrapolation::Linear, Extrapolation::Cycle, Extrapolation::CycleWithOffset, Extrapolation::PingPong][extrap];
        let make_curve = |spacing, bias| {
            let mut curve = CurveTrack::default();
            curve.pre_extrapolation = mode;
            curve.post_extrapolation = mode;
            for (index, &value) in values.iter().enumerate() {
                let tangent = KeyTangent {
                    in_dt: -1.3,
                    out_dt: 3.0,
                    in_dv: -1.0,
                    out_dv: 2.0,
                    ..KeyTangent::default()
                };
                let mut key = CurveKey::new(Tick(index as i64 * spacing + bias), value, tangent);
                key.pre_value = (index % 3 == 0).then_some(value - 3.0);
                curve.insert_key(key).unwrap();
            }
            TrackKind::Curve(curve)
        };
        let track = doc.add_track(None, make_curve(7, -9)).unwrap();
        let other_track = other.add_track(None, make_curve(6, 3)).unwrap();
        let mut cursor = EvalCursor::new();
        for (index, step) in (-40..210).chain((-40..210).rev()).chain(seeks).enumerate() {
            let (doc, track) = if index % 9 == 0 { (&other, other_track) } else { (&doc, track) };
            let time = real(step as f64 * 0.5);
            let cached = evaluate_curve_at(doc, track, time, Some(&mut cursor)).unwrap();
            let bare = evaluate_curve_at(doc, track, time, None).unwrap();
            prop_assert_eq!(cached.to_bits(), bare.to_bits());
            prop_assert_eq!(cursor.state(), CursorState::At(time));
        }
    }

    #[test]
    fn single_writer_has_general_blend_rounding(base in -1.0e100_f64..1.0e100, value in -1.0e95_f64..1.0e95) {
        let mut doc = TimelineDoc::new(DocId(1));
        let track = constant(&mut doc, value);
        let zero = constant(&mut doc, -0.0);
        let first = request(track, 0, 1.0, BlendMode::Override);
        let second = request(zero, 0, 1.0, BlendMode::Additive);
        let mut fast = [0.0];
        let mut general = [0.0];
        evaluate_curves_batch(&doc, &[first], t(0), &[base], None, &mut fast).unwrap();
        evaluate_curves_batch(&doc, &[first, second], t(0), &[base], None, &mut general).unwrap();
        prop_assert_eq!(fast[0].to_bits(), general[0].to_bits());
        prop_assert_eq!(fast[0].to_bits(), value.to_bits());
    }
}

#[test]
fn full_override_layouts_match_ordered_writes_bit_for_bit() {
    let mut doc = TimelineDoc::new(DocId(201));
    let values = [10.0, -0.0, 30.0];
    let tracks = values.map(|value| constant(&mut doc, value));
    #[cfg(feature = "edit")]
    doc.begin_lease(crate::SessionId(1), &tracks, KeyCollisionPolicy::Reject)
        .unwrap();
    let mut compiled = CompiledCurveBatch::new();
    let mut layers = CompiledCurveBatch::new();
    let mut cases = 0;
    for width in 1_usize..=3 {
        let base = [7.0, 8.0, 9.0];
        for slots in 0..width.pow(3) {
            for sources in 0..27_usize {
                let mut expected = base;
                let requests = [0, 1, 2].map(|i| {
                    let source = sources / 3_usize.pow(i) % 3;
                    let slot = slots / width.pow(i) % width;
                    expected[slot] = values[source];
                    request(tracks[source], slot, 1.0, BlendMode::Override)
                });
                let static_layers =
                    requests.map(|r| layer(r.track, r.slot, r.weight, None, r.blend));
                compiled.compile(&doc, &requests, width).unwrap();
                layers.compile_layers_into(&doc, &static_layers).unwrap();
                for sentinel in [-777.0, 999.0] {
                    let check = |mode: &str, run: &mut dyn FnMut(&[f64], &mut [f64])| {
                        let mut out = [sentinel; 3];
                        run(&base[..width], &mut out[..width]);
                        for slot in 0..width {
                            assert_eq!(
                                out[slot].to_bits(),
                                expected[slot].to_bits(),
                                "{mode}, width={width}, slot={slot}, requests={requests:?}"
                            );
                        }
                    };
                    check("scalar", &mut |base, out| {
                        evaluate_curves_batch(&doc, &requests, t(0), base, None, out).unwrap();
                    });
                    check("layers", &mut |base, out| {
                        evaluate_layers_batch(&doc, &static_layers, t(0), base, out).unwrap();
                    });
                    #[cfg(feature = "edit")]
                    check("scalar preview", &mut |base, out| {
                        evaluate_curves_batch_view(
                            &doc,
                            &requests,
                            ReadView::ActivePreview,
                            t(0),
                            base,
                            None,
                            out,
                        )
                        .unwrap();
                    });
                    for (mode, batch) in [
                        ("compiled", &mut compiled),
                        ("compiled layers", &mut layers),
                    ] {
                        check(mode, &mut |base, out| {
                            batch.evaluate(&doc, t(0), base, out).unwrap();
                        });
                        #[cfg(feature = "edit")]
                        check(mode, &mut |base, out| {
                            batch
                                .evaluate_view(&doc, ReadView::ActivePreview, t(0), base, out)
                                .unwrap();
                        });
                    }
                }
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 972);
}

#[test]
fn override_preserves_endpoints_and_avoids_overflow_in_all_mixers() {
    use crate::eval::curve_eval::blend_override;

    let mut doc = TimelineDoc::new(DocId(202));
    let control = constant(&mut doc, 1.0);
    for (base, value, weight, expected) in [
        (-1.0e308, 1.0e308, 0.5, 0.0),
        (1.0e308, -1.0e308, 0.5, 0.0),
        (-1.0e308, 1.0e308, 1.25, 1.5e308),
        (-1.0e308, 1.0e308, -0.25, -1.5e308),
        (0.1, 0.9, 0.3, 0.1 + (0.9 - 0.1) * 0.3),
        (-0.0, 1.0, 0.0, -0.0),
        (1.0, -0.0, 1.0, -0.0),
        (2.0, 5.0, -0.5, 0.5),
        (2.0, 5.0, 1.5, 6.5),
    ] {
        let expected = f64::to_bits(expected);
        assert_eq!(blend_override(base, value, weight).to_bits(), expected);
        let track = constant(&mut doc, value);
        let requests = [request(track, 0, weight, BlendMode::Override)];
        let mut out = [-777.0];
        evaluate_curves_batch(&doc, &requests, t(0), &[base], None, &mut out).unwrap();
        assert_eq!(out[0].to_bits(), expected);
        let mut compiled = CompiledCurveBatch::new();
        compiled.compile(&doc, &requests, 1).unwrap();
        out.fill(999.0);
        compiled.evaluate(&doc, t(0), &[base], &mut out).unwrap();
        assert_eq!(out[0].to_bits(), expected);
        let layers = [layer(track, 0, weight, Some(control), BlendMode::Override)];
        out.fill(-777.0);
        evaluate_layers_batch(&doc, &layers, t(0), &[base], &mut out).unwrap();
        assert_eq!(out[0].to_bits(), expected);
        compiled.compile_layers_into(&doc, &layers).unwrap();
        out.fill(999.0);
        compiled.evaluate(&doc, t(0), &[base], &mut out).unwrap();
        assert_eq!(out[0].to_bits(), expected);
    }
}

#[test]
fn full_override_does_not_cancel_against_large_base() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = constant(&mut doc, 1.0);
    let zero = constant(&mut doc, 0.0);
    let req = request(track, 0, 1.0, BlendMode::Override);
    let nop = request(zero, 0, 1.0, BlendMode::Additive);
    let mut single = [0.0];
    let mut multi = [0.0];
    evaluate_curves_batch(&doc, &[req], t(0), &[1.0e16], None, &mut single).unwrap();
    evaluate_curves_batch(&doc, &[req, nop], t(0), &[1.0e16], None, &mut multi).unwrap();
    assert_eq!(single[0], 1.0);
    assert_eq!(multi[0], 1.0);
}

#[test]
fn batch_preserves_blend_order_flags_and_base_across_stationary_frames() {
    let mut doc = TimelineDoc::new(DocId(1));
    let a = constant(&mut doc, 12.0);
    let b = constant(&mut doc, 6.0);
    let mute = constant(&mut doc, 300.0);
    doc.set_track_properties(
        mute,
        TrackProperties {
            flags: TrackFlags::MUTE | TrackFlags::SOLO,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    let requests = [
        request(b, 2, 1.0, BlendMode::Override),
        request(a, 0, 0.5, BlendMode::Override),
        request(mute, 0, 1.0, BlendMode::Override),
        request(b, 0, 2.0, BlendMode::Additive),
        request(a, 0, 0.25, BlendMode::Override),
        request(b, 2, 0.0, BlendMode::Additive),
    ];
    let base = [4.0, 25.0, 7.0];
    let mut out = [f64::NAN; 3];
    let mut cursors = [EvalCursor::new(); 6];
    for _ in 0..4 {
        evaluate_curves_batch(&doc, &requests, t(5), &base, Some(&mut cursors), &mut out).unwrap();
        assert_eq!(out, [18.0, 25.0, 6.0]);
    }
    assert_eq!(cursors[2].state(), CursorState::Unstarted);
    assert_eq!(cursors[5].state(), CursorState::Unstarted);
    doc.set_track_properties(
        b,
        TrackProperties {
            flags: TrackFlags::SOLO,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    evaluate_curves_batch(&doc, &requests, t(5), &base, Some(&mut cursors), &mut out).unwrap();
    assert_eq!(out, [16.0, 25.0, 6.0]);
}

#[test]
fn warmed_batch_has_no_heap_allocations_at_a_thousand_channels() {
    let mut doc = TimelineDoc::new(DocId(1));
    let requests = (0..1000)
        .map(|slot| {
            let track = add_curve(&mut doc, &[key(0, 0.0), key(10, 10.0), key(20, 30.0)]);
            request(track, slot, 1.0, BlendMode::Override)
        })
        .collect::<Vec<_>>();
    let base = vec![3.0; requests.len()];
    let mut out = vec![0.0; requests.len()];
    let mut cursors = vec![EvalCursor::new(); requests.len()];
    evaluate_curves_batch(&doc, &requests, t(3), &base, Some(&mut cursors), &mut out).unwrap();
    let allocation = allocation_counter::measure(|| {
        for tick in 4..20 {
            evaluate_curves_batch(
                &doc,
                &requests,
                t(tick),
                &base,
                Some(&mut cursors),
                &mut out,
            )
            .unwrap();
        }
        assert!(out.iter().all(|&value| value == 28.0));
    });
    assert_eq!(allocation.count_total, 0);
    assert_eq!(allocation.bytes_total, 0);
}

#[test]
fn quaternion_sampling_preserves_keys_and_uses_nonuniform_squad_neighbors() {
    let mut doc = TimelineDoc::new(DocId(1));
    let mut quats = QuatTrack::default();
    for (tick, z) in [(0, 0.0), (3, 120.0), (40, 240.0), (61, 360.0)] {
        let mut q = euler_to_quat([0.0, 0.0, z], EulerOrder::Xyz, AngleUnit::Degrees);
        if tick == 40 {
            q = q.map(|value| -value);
        }
        quats.insert_key(Tick(tick), q, QuatInterp::Squad).unwrap();
    }
    let keys: [_; 4] = core::array::from_fn(|i| (quats.times()[i], quats.quats()[i]));
    let track = doc.add_track(None, TrackKind::Quat(quats)).unwrap();
    let mut cursor = EvalCursor::new();
    let expected = eval_quat_edge(
        Some(keys[0]),
        keys[1],
        keys[2],
        Some(keys[3]),
        t(17),
        QuatInterp::Squad,
    );
    assert_eq!(
        evaluate_quat_at(&doc, track, t(17), Some(&mut cursor))
            .unwrap()
            .map(f64::to_bits),
        expected.map(f64::to_bits)
    );
    for i in [2, 1, 0, 3] {
        assert_eq!(
            evaluate_quat_at(&doc, track, TickReal::from(keys[i].0), Some(&mut cursor))
                .unwrap()
                .map(f64::to_bits),
            keys[i].1.map(f64::to_bits)
        );
    }

    let x = add_curve(&mut doc, &[key(0, 0.0), key(16, 1440.0)]);
    let y = constant(&mut doc, 20.0);
    let z = constant(&mut doc, -10.0);
    let order = EulerOrder::Zyx;
    let unit = AngleUnit::Degrees;
    let group = doc
        .add_channel_group(ChannelGroup::Euler {
            tracks: [x, y, z],
            order,
            unit,
        })
        .unwrap();
    let mut cursors = [EvalCursor::new(); 3];
    assert_eq!(
        evaluate_euler_group_to_quat(&doc, group, t(1), Some(&mut cursors))
            .unwrap()
            .map(f64::to_bits),
        euler_to_quat([90.0, 20.0, -10.0], order, unit).map(f64::to_bits)
    );
}

#[test]
fn rejected_plan_rebuild_preserves_the_original_block_ranges() {
    let mut doc = TimelineDoc::new(DocId(203));
    let track = constant(&mut doc, 4.0);
    let requests = [1024, 0].map(|slot| request(track, slot, 1.0, BlendMode::Override));
    let base = vec![7.0; 1025];
    let mut out = vec![-777.0; base.len()];
    let mut plan = CurveBatchPlan::new();
    plan.build(&requests, base.len()).unwrap();
    for width in [1025, 1] {
        let invalid = [
            requests[1],
            CurveEvalRequest {
                slot: width,
                ..requests[0]
            },
        ];
        assert_eq!(
            plan.build(&invalid, width),
            Err(CoreError::InvalidHandle("curve output slot"))
        );
        out.fill(-777.0);
        evaluate_curves_batch_with_plan(&doc, &requests, &plan, t(0), &base, None, &mut out)
            .unwrap();
        assert_eq!(out[0], 4.0);
        assert_eq!(out[1024], 4.0);
        assert_eq!(&out[1..1024], &base[1..1024]);
    }
}

#[test]
fn cross_block_remaps_preserve_request_order_without_allocating() {
    for solo in [false, true] {
        let mut doc = TimelineDoc::new(DocId(204));
        let first = add_curve(&mut doc, &[key(0, 10.0)]);
        let last = constant(&mut doc, 20.0);
        if solo {
            set_flags(&mut doc, first, TrackFlags::SOLO);
            set_flags(&mut doc, last, TrackFlags::SOLO);
        }
        #[cfg(feature = "edit")]
        {
            let lease = doc
                .begin_lease(crate::SessionId(1), &[first], KeyCollisionPolicy::Reject)
                .unwrap();
            doc.update_lease_curve(lease, first, |key| {
                Ok(CurveKey {
                    value: 15.0,
                    ..key.begin
                })
            })
            .unwrap();
        }
        let mut requests = [
            request(first, 1024, 1.0, BlendMode::Override),
            request(last, 0, 1.0, BlendMode::Override),
        ];
        let mut plan = CurveBatchPlan::new();
        let base = vec![7.0; 1025];
        let mut out = vec![-777.0; base.len()];
        plan.build(&requests, base.len()).unwrap();
        requests[0].slot = 0;
        // Expected results for the committed key (10) and its preview (15).
        for (blend, expected) in [
            (BlendMode::Override, [20.0, 20.0]),
            (BlendMode::Additive, [30.0, 35.0]),
        ] {
            requests[1].blend = blend;
            assert_no_allocations(|| {
                evaluate_curves_batch_with_plan(
                    &doc,
                    &requests,
                    &plan,
                    t(0),
                    &base,
                    None,
                    &mut out,
                )
                .unwrap();
            });
            assert_eq!(out[0], expected[0]);
            assert_eq!(out[1..], base[1..]);
            #[cfg(feature = "edit")]
            {
                out.fill(999.0);
                assert_no_allocations(|| {
                    evaluate_curves_batch_view_with_plan(
                        &doc,
                        &requests,
                        &plan,
                        ReadView::ActivePreview,
                        t(0),
                        &base,
                        None,
                        &mut out,
                    )
                    .unwrap();
                });
                assert_eq!(out[0], expected[1]);
                assert_eq!(out[1..], base[1..]);
            }
        }
    }
}

#[test]
fn batch_errors_follow_request_order_and_leave_output_untouched() {
    for solo in [false, true] {
        let mut doc = TimelineDoc::new(DocId(205));
        let track = constant(&mut doc, 12.0);
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        if solo {
            set_flags(&mut doc, track, TrackFlags::SOLO);
        }
        #[cfg(feature = "edit")]
        let view = ReadView::Preview(
            doc.begin_lease(crate::SessionId(1), &[track], KeyCollisionPolicy::Reject)
                .unwrap(),
        );
        let base = vec![7.0; 1025];
        let mut requests = [1, 1024, 0].map(|slot| request(track, slot, 1.0, BlendMode::Override));
        let mut plan = CurveBatchPlan::new();
        plan.build(&requests, base.len()).unwrap();
        // The last request executes before the second in block order.
        requests[2].weight = f64::NAN;
        for (invalid, error) in [
            (
                request(group, 1024, 0.0, BlendMode::Override),
                CoreError::TrackKindMismatch { track: group },
            ),
            (
                request(track, 1025, 1.0, BlendMode::Override),
                CoreError::InvalidHandle("curve output slot"),
            ),
            (
                requests[1],
                CoreError::NonFiniteOrOutOfDomain("curve blend weight"),
            ),
        ] {
            requests[1] = invalid;
            let mut out = vec![-777.0; base.len()];
            let check = |result, out: &[f64]| {
                assert_eq!(result, Err(error.clone()));
                assert!(out.iter().all(|&value| value == -777.0));
            };
            check(
                evaluate_curves_batch(&doc, &requests, t(0), &base, None, &mut out),
                &out,
            );
            check(
                evaluate_curves_batch_with_plan(
                    &doc,
                    &requests,
                    &plan,
                    t(0),
                    &base,
                    None,
                    &mut out,
                ),
                &out,
            );
            #[cfg(feature = "edit")]
            {
                check(
                    evaluate_curves_batch_view(&doc, &requests, view, t(0), &base, None, &mut out),
                    &out,
                );
                check(
                    evaluate_curves_batch_view_with_plan(
                        &doc,
                        &requests,
                        &plan,
                        view,
                        t(0),
                        &base,
                        None,
                        &mut out,
                    ),
                    &out,
                );
            }
        }
    }
}

#[test]
fn planned_batch_matches_unsorted_multi_block_eval_and_allocates_zero_bytes() {
    let mut doc = TimelineDoc::new(DocId(99));
    let tracks = [
        add_curve(&mut doc, &[key(0, 1.0), key(10, 5.0)]),
        add_curve(&mut doc, &[key(0, -2.0), key(10, 6.0)]),
        add_curve(&mut doc, &[key(0, 10.0), key(10, 20.0)]),
    ];
    let slots = 3500;
    let mut requests = Vec::with_capacity(256);
    // Deliberately unsorted across all four 1024-slot blocks, with multiple writers per slot.
    for i in 0..128 {
        let slot = (i * 997) % slots;
        requests.push(request(tracks[i % 3], slot, 0.5, BlendMode::Override));
        requests.push(request(
            tracks[(i + 1) % 3],
            slot,
            0.25,
            BlendMode::Additive,
        ));
    }
    let base: Vec<f64> = (0..slots).map(|i| (i as f64) * 0.1).collect();
    let mut expected = vec![0.0; slots];
    let mut actual = vec![0.0; slots];
    let mut cursors_expected = vec![EvalCursor::new(); requests.len()];
    let mut cursors_actual = vec![EvalCursor::new(); requests.len()];

    let mut plan = CurveBatchPlan::new();
    plan.build(&requests, slots).unwrap();
    evaluate_curves_batch(
        &doc,
        &requests,
        t(4),
        &base,
        Some(&mut cursors_expected),
        &mut expected,
    )
    .unwrap();
    evaluate_curves_batch_with_plan(
        &doc,
        &requests,
        &plan,
        t(4),
        &base,
        Some(&mut cursors_actual),
        &mut actual,
    )
    .unwrap();
    assert_eq!(actual, expected);

    let allocs = allocation_counter::measure(|| {
        for tick in 0..10 {
            evaluate_curves_batch_with_plan(
                &doc,
                &requests,
                &plan,
                t(tick),
                &base,
                Some(&mut cursors_actual),
                &mut actual,
            )
            .unwrap();
        }
    });
    assert_eq!(allocs.count_total, 0);
    assert_eq!(allocs.bytes_total, 0);
}

#[test]
#[allow(deprecated)] // Exercise the v0.3 compatibility entry point.
fn compiled_batch_matches_all_modes_flags_extrapolation_and_allocates_zero_bytes() {
    use crate::error::CoreError;
    use crate::eval::CompiledCurveBatch;

    let mut doc = TimelineDoc::new(DocId(101));
    let other_doc = TimelineDoc::new(DocId(202));

    // Mode A: 1:1 unique-track full override in permuted slot order (tests bucket-sorted direct identity path).
    let slot_count = 64;
    let unique_tracks: Vec<TrackId> = (0..slot_count)
        .map(|i| {
            let mut curve = CurveTrack::default();
            curve.pre_extrapolation = match i % 5 {
                0 => Extrapolation::Hold,
                1 => Extrapolation::Linear,
                2 => Extrapolation::Cycle,
                3 => Extrapolation::CycleWithOffset,
                _ => Extrapolation::PingPong,
            };
            curve.post_extrapolation = curve.pre_extrapolation;
            let mut k0 = key(0, i as f64);
            if i % 4 == 0 {
                k0.pre_value = Some(-(i as f64) - 1.0);
            }
            let mut k1 = key(10, (i as f64) * 2.5 + 1.0);
            if i % 3 == 0 {
                k1.pre_value = Some((i as f64) * 1.5);
            }
            curve.insert_key(k0).unwrap();
            curve.insert_key(k1).unwrap();
            curve.insert_key(key(20, (i as f64) * 0.5 - 3.0)).unwrap();
            doc.add_track(None, TrackKind::Curve(curve)).unwrap()
        })
        .collect();

    let permuted_requests: Vec<CurveEvalRequest> = (0..slot_count)
        .map(|i| {
            let slot = (i * 19) % slot_count;
            request(unique_tracks[i], slot, 1.0, BlendMode::Override)
        })
        .collect();
    let base: Vec<f64> = (0..slot_count).map(|i| 100.0 + i as f64).collect();
    let mut expected = vec![f64::NAN; slot_count];
    let mut actual = vec![f64::NAN; slot_count];

    let mut compiled = CompiledCurveBatch::new();
    assert!(!compiled.is_valid_for(&doc));
    assert!(matches!(
        compiled.evaluate(&doc, t(5), &base, &mut actual),
        Err(CoreError::InvariantViolation(_))
    ));

    compiled
        .compile(&doc, &permuted_requests, slot_count)
        .unwrap();
    assert!(compiled.is_valid_for(&doc));
    assert_eq!(compiled.output_len(), slot_count);
    assert_eq!(compiled.unique_track_count(), slot_count);
    assert_eq!(compiled.active_write_count(), slot_count);
    assert!(matches!(
        compiled.evaluate(&other_doc, t(5), &base, &mut actual),
        Err(CoreError::DocumentMismatch { .. })
    ));

    for tick in [-5, 0, 3, 10, 14, 20, 27] {
        evaluate_curves_batch(
            &doc,
            &permuted_requests,
            t(tick),
            &base,
            None,
            &mut expected,
        )
        .unwrap();
        compiled
            .evaluate(&doc, t(tick), &base, &mut actual)
            .unwrap();
        assert_eq!(
            actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            "Mode A mismatch at tick {tick}"
        );
    }

    // Mode A steady-state 0 B allocation check
    let alloc_a = allocation_counter::measure(|| {
        for tick in 1..20 {
            compiled
                .evaluate(&doc, t(tick), &base, &mut actual)
                .unwrap();
        }
    });
    assert_eq!(alloc_a.bytes_total, 0);

    // Mode B: sparse direct override (subset of slots overridden, remaining keep base).
    let sparse_requests = [
        request(unique_tracks[2], 15, 1.0, BlendMode::Override),
        request(unique_tracks[5], 3, 1.0, BlendMode::Override),
        request(unique_tracks[9], 60, 1.0, BlendMode::Override),
    ];
    compiled
        .compile(&doc, &sparse_requests, slot_count)
        .unwrap();
    evaluate_curves_batch(&doc, &sparse_requests, t(7), &base, None, &mut expected).unwrap();
    compiled.evaluate(&doc, t(7), &base, &mut actual).unwrap();
    assert_eq!(actual, expected);

    // Mode C: shared tracks + unsorted multi-block + multi-writer + MUTE + SOLO + zero-weight.
    let big_slots = 2500;
    let big_base: Vec<f64> = (0..big_slots).map(|i| (i as f64) * 0.25).collect();
    let mut big_expected = vec![0.0; big_slots];
    let mut big_actual = vec![0.0; big_slots];
    let muted = unique_tracks[0];
    let soloed = unique_tracks[1];
    doc.set_track_properties(
        muted,
        TrackProperties {
            flags: TrackFlags::MUTE | TrackFlags::SOLO,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    // Stale check after doc edit
    assert!(!compiled.is_valid_for(&doc));
    assert!(matches!(
        compiled.evaluate(&doc, t(7), &base, &mut actual),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));

    let mut multi_requests = Vec::with_capacity(600);
    for i in 0..200 {
        let slot = (i * 997) % big_slots;
        multi_requests.push(request(
            unique_tracks[i % 8],
            slot,
            0.5,
            BlendMode::Override,
        ));
        multi_requests.push(request(
            unique_tracks[(i + 1) % 8],
            slot,
            0.25,
            BlendMode::Additive,
        ));
        multi_requests.push(request(
            unique_tracks[(i + 2) % 8],
            slot,
            if i % 5 == 0 { 0.0 } else { 1.0 },
            BlendMode::Override,
        ));
    }
    compiled.compile(&doc, &multi_requests, big_slots).unwrap();
    // Unique active tracks <= 7 (track 0 is muted).
    assert!(compiled.unique_track_count() <= 7);

    evaluate_curves_batch(
        &doc,
        &multi_requests,
        t(6),
        &big_base,
        None,
        &mut big_expected,
    )
    .unwrap();
    compiled
        .evaluate(&doc, t(6), &big_base, &mut big_actual)
        .unwrap();
    assert_eq!(big_actual, big_expected);

    // Warm steady-state evaluate + warm recompile must both allocate 0 B.
    let alloc_c = allocation_counter::measure(|| {
        for tick in 0..10 {
            compiled
                .evaluate(&doc, t(tick), &big_base, &mut big_actual)
                .unwrap();
        }
        compiled.compile(&doc, &multi_requests, big_slots).unwrap();
        compiled
            .evaluate(&doc, t(4), &big_base, &mut big_actual)
            .unwrap();
    });
    assert_eq!(alloc_c.bytes_total, 0);

    // Enable SOLO on an active track: evaluate_sync auto-rebinds and matches evaluate_curves_batch.
    doc.set_track_properties(
        soloed,
        TrackProperties {
            flags: TrackFlags::SOLO,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    assert!(!compiled.is_valid_for(&doc));
    evaluate_curves_batch(
        &doc,
        &multi_requests,
        t(8),
        &big_base,
        None,
        &mut big_expected,
    )
    .unwrap();
    compiled
        .evaluate_sync(&doc, &multi_requests, t(8), &big_base, &mut big_actual)
        .unwrap();
    assert_eq!(compiled.unique_track_count(), 1);
    assert_eq!(big_actual, big_expected);
}

#[cfg(feature = "edit")]
#[test]
#[allow(deprecated)] // Exercise the v0.3 compatibility entry point.
fn solo_tracking_and_compiled_batch_stay_consistent_across_undo_redo() {
    use crate::eval::CompiledCurveBatch;
    use crate::transaction::{EditDelta, EditOp, HistoryStack, apply_delta};

    let mut doc = TimelineDoc::new(DocId(303));
    let a = constant(&mut doc, 10.0);
    let b = constant(&mut doc, 20.0);
    let requests = [
        request(a, 0, 1.0, BlendMode::Override),
        request(b, 1, 1.0, BlendMode::Override),
    ];
    let base = [1.0, 2.0];
    let mut out = [0.0; 2];
    let mut batch = CompiledCurveBatch::new();
    batch.compile(&doc, &requests, 2).unwrap();
    batch.evaluate(&doc, t(0), &base, &mut out).unwrap();
    assert_eq!(out, [10.0, 20.0]);

    let mut history = HistoryStack::new(16);
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::SetTrackProperties {
            track: a,
            properties: TrackProperties {
                flags: TrackFlags::SOLO,
                ..TrackProperties::default()
            },
        }],
    );
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    history.record(applied, "solo track a").unwrap();
    assert!(!batch.is_valid_for(&doc));
    batch
        .evaluate_sync(&doc, &requests, t(0), &base, &mut out)
        .unwrap();
    assert_eq!(out, [10.0, 2.0]);

    // Undo clears SOLO and invalidates batch
    history.undo(&mut doc).unwrap();
    assert!(!batch.is_valid_for(&doc));
    batch
        .evaluate_sync(&doc, &requests, t(0), &base, &mut out)
        .unwrap();
    assert_eq!(out, [10.0, 20.0]);

    // Redo restores SOLO and matches evaluate_curves_batch
    history.redo(&mut doc).unwrap();
    let mut expected = [0.0; 2];
    evaluate_curves_batch(&doc, &requests, t(0), &base, None, &mut expected).unwrap();
    batch
        .evaluate_sync(&doc, &requests, t(0), &base, &mut out)
        .unwrap();
    assert_eq!(out, expected);
    assert_eq!(out, [10.0, 2.0]);
}

#[cfg(feature = "serde")]
#[test]
#[allow(deprecated)] // Exercise the v0.3 compatibility entry point.
fn dto_roundtrip_restores_solo_tracking_for_batch_evaluation() {
    use crate::eval::CompiledCurveBatch;
    use crate::model::dto::TimelineDocDto;

    let mut doc = TimelineDoc::new(DocId(404));
    let a = constant(&mut doc, 7.0);
    let b = constant(&mut doc, 9.0);
    doc.set_track_properties(
        a,
        TrackProperties {
            flags: TrackFlags::SOLO,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    let restored = TimelineDoc::try_from(TimelineDocDto::from(&doc)).unwrap();
    let requests = [
        request(a, 0, 1.0, BlendMode::Override),
        request(b, 1, 1.0, BlendMode::Override),
    ];
    let base = [1.0, 2.0];
    let mut direct = [0.0; 2];
    let mut compiled_out = [0.0; 2];
    evaluate_curves_batch(&restored, &requests, t(0), &base, None, &mut direct).unwrap();
    let mut batch = CompiledCurveBatch::new();
    batch
        .evaluate_sync(&restored, &requests, t(0), &base, &mut compiled_out)
        .unwrap();
    assert_eq!(direct, [7.0, 2.0]);
    assert_eq!(compiled_out, [7.0, 2.0]);
}
