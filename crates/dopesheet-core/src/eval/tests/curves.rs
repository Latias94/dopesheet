#![allow(clippy::float_cmp)] // Check exact values and blend results.

use alloc::{vec, vec::Vec};

use proptest::prelude::*;

use crate::curve::{
    AngleUnit, EulerOrder, Extrapolation, KeyTangent, QuatInterp, euler_to_quat, eval_quat_edge,
};
use crate::eval::{
    BlendMode, CursorState, CurveEvalRequest, EvalCursor, evaluate_curve_at, evaluate_curves_batch,
    evaluate_euler_group_to_quat, evaluate_quat_at,
};
use crate::id::{DocId, TrackId};
use crate::model::{
    ChannelGroup, CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackFlags, TrackKind,
    TrackProperties,
};
use crate::time::{Tick, TickReal};

use super::{linear, real, t};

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
    use crate::eval::{evaluate_curve_at_view, evaluate_curves_batch_view};
    use crate::id::SessionId;
    use crate::model::preview::{KeyCollisionPolicy, ReadView};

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
fn planned_batch_matches_unsorted_multi_block_eval_and_allocates_zero_bytes() {
    use super::super::{CurveBatchPlan, evaluate_curves_batch_with_plan};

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
