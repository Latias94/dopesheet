mod clips;
mod curves;
mod events;
mod playback;
mod subsequence;

use crate::curve::{CurveModifier, Extrapolation, Interpolation, KeyTangent};
use crate::eval::{
    BlendMode, CurveEvalRequest, LayerBatchPlan, LayerCurveRequest, evaluate_curves_batch,
    evaluate_layers_batch, evaluate_layers_batch_with_plan,
};
use crate::id::{DocId, TrackId};
use crate::model::{CurveKey, CurveTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties};
use crate::time::{Tick, TickRange, TickReal};

fn t(tick: i64) -> TickReal {
    Tick(tick).into()
}

fn real(ticks: f64) -> TickReal {
    TickReal::try_from_f64(ticks).unwrap()
}

fn range(start: i64, duration: i64) -> TickRange {
    TickRange::try_new(Tick(start), Tick(duration)).unwrap()
}

fn linear() -> KeyTangent {
    KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    }
}

fn scalar(doc: &mut TimelineDoc, parent: Option<TrackId>, value: f64) -> TrackId {
    let mut curve = CurveTrack::default();
    curve.set_default_value(value).unwrap();
    doc.add_track(parent, TrackKind::Curve(curve)).unwrap()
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

#[test]
fn animated_layers_sample_modified_control_curves_independently_of_flags() {
    let mut doc = TimelineDoc::new(DocId(10));
    let a = scalar(&mut doc, None, 8.0);
    let b = scalar(&mut doc, None, 2.0);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(Tick(0), 0.0, linear()))
        .unwrap();
    curve
        .insert_key(CurveKey::new(Tick(8), 1.0, linear()))
        .unwrap();
    curve
        .add_modifier(CurveModifier::Limits {
            min_v: Some(0.25),
            max_v: None,
            range: None,
        })
        .unwrap();
    let control = doc.add_track(Some(group), TrackKind::Curve(curve)).unwrap();
    flags(&mut doc, group, TrackFlags::MUTE | TrackFlags::LOCKED);
    let requests = [
        LayerCurveRequest {
            track: a,
            slot: 0,
            weight: 0.5,
            weight_track: Some(control),
            blend: BlendMode::Override,
        },
        LayerCurveRequest {
            track: b,
            slot: 0,
            weight: 1.0,
            weight_track: None,
            blend: BlendMode::Additive,
        },
    ];
    let mut plan = LayerBatchPlan::new();
    let mut out = [0.0];
    for control_flags in [
        TrackFlags::SOLO,
        TrackFlags::MUTE,
        TrackFlags::SOLO | TrackFlags::MUTE,
    ] {
        flags(&mut doc, control, control_flags);
        evaluate_layers_batch_with_plan(&doc, &requests, &mut plan, t(0), &[0.0], &mut out)
            .unwrap();
        assert_eq!(out.map(f64::to_bits), [3.0_f64.to_bits()]);
        let allocs = allocation_counter::measure(|| {
            for time in 4..=8 {
                evaluate_layers_batch_with_plan(
                    &doc,
                    &requests,
                    &mut plan,
                    t(time),
                    &[0.0],
                    &mut out,
                )
                .unwrap();
                assert_eq!(out.map(f64::to_bits), [(2.0 + time as f64 / 2.0).to_bits()]);
            }
        });
        assert_eq!(allocs.bytes_total, 0);
    }
    flags(&mut doc, a, TrackFlags::SOLO);
    evaluate_layers_batch(&doc, &requests, t(4), &[0.0], &mut out).unwrap();
    assert_eq!(out.map(f64::to_bits), [2.0_f64.to_bits()]);
}

#[test]
fn fixed_layers_match_scalar_blend_order_and_respect_ancestor_flags() {
    let mut doc = TimelineDoc::new(DocId(10));
    let a = scalar(&mut doc, None, 1.0);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let b = scalar(&mut doc, Some(group), 3.0);
    let fixed = [
        CurveEvalRequest {
            track: a,
            slot: 0,
            weight: 1.0,
            blend: BlendMode::Override,
        },
        CurveEvalRequest {
            track: b,
            slot: 0,
            weight: 0.875,
            blend: BlendMode::Override,
        },
        CurveEvalRequest {
            track: a,
            slot: 1,
            weight: -0.35,
            blend: BlendMode::Additive,
        },
        CurveEvalRequest {
            track: b,
            slot: 1,
            weight: 0.0,
            blend: BlendMode::Override,
        },
    ];
    let layers = fixed.map(|req| LayerCurveRequest {
        track: req.track,
        slot: req.slot,
        weight: req.weight,
        blend: req.blend,
        weight_track: None,
    });
    let base = [1e100, -0.0];
    let mut expected = [0.0; 2];
    let mut actual = [0.0; 2];
    for b_flags in [
        TrackFlags::default(),
        TrackFlags::MUTE,
        TrackFlags::SOLO,
        TrackFlags::MUTE | TrackFlags::SOLO,
    ] {
        flags(&mut doc, b, b_flags);
        evaluate_curves_batch(&doc, &fixed, t(0), &base, None, &mut expected).unwrap();
        evaluate_layers_batch(&doc, &layers, t(0), &base, &mut actual).unwrap();
        assert_eq!(actual.map(f64::to_bits), expected.map(f64::to_bits));
    }
    flags(&mut doc, b, TrackFlags::SOLO);
    flags(&mut doc, group, TrackFlags::MUTE);
    evaluate_layers_batch(&doc, &layers, t(0), &base, &mut actual).unwrap();
    assert_eq!(
        actual.map(f64::to_bits),
        [1.0_f64.to_bits(), (-0.35_f64).to_bits()]
    );
}

#[test]
fn animated_layers_validate_handles_slots_and_finite_weights() {
    let mut doc = TimelineDoc::new(DocId(10));
    let track = scalar(&mut doc, None, 1.0);
    let control = scalar(&mut doc, None, f64::MAX);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let valid = LayerCurveRequest {
        track,
        slot: 0,
        weight: 2.0,
        weight_track: None,
        blend: BlendMode::Override,
    };
    let mut out = [0.0];
    for invalid in [
        LayerCurveRequest {
            track: group,
            ..valid
        },
        LayerCurveRequest {
            weight_track: Some(group),
            ..valid
        },
        LayerCurveRequest {
            weight_track: Some(TrackId::from_raw(999, 0)),
            ..valid
        },
        LayerCurveRequest {
            weight_track: Some(control),
            ..valid
        },
        LayerCurveRequest { slot: 1, ..valid },
        LayerCurveRequest {
            weight: f64::NAN,
            ..valid
        },
    ] {
        assert!(evaluate_layers_batch(&doc, &[valid, invalid], t(0), &[1.0], &mut out).is_err());
        assert_eq!(out.map(f64::to_bits), [1.0_f64.to_bits()]);
    }
    assert!(evaluate_layers_batch(&doc, &[valid], t(0), &[], &mut out).is_err());

    let mut curve = CurveTrack::default();
    curve.post_extrapolation = Extrapolation::Linear;
    curve
        .insert_key(CurveKey::new(Tick(0), 0.0, linear()))
        .unwrap();
    curve
        .insert_key(CurveKey::new(Tick(1), f64::MAX, linear()))
        .unwrap();
    let overflowing = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let invalid = LayerCurveRequest {
        weight: 0.0,
        weight_track: Some(overflowing),
        ..valid
    };
    assert_eq!(
        evaluate_layers_batch(&doc, &[invalid], t(2), &[1.0], &mut out),
        Err(crate::CoreError::NonFiniteOrOutOfDomain(
            "animated layer weight"
        )),
    );
}

#[test]
fn runtime_views_fall_back_to_committed_tracks_and_reject_expired_leases() {
    use super::{
        EvalInterval, ReadView, evaluate_quat_at_view, sample_clips_view,
        sample_events_interval_view,
    };
    use crate::model::{ClipTrack, DiscreteTrack, QuatTrack};
    use crate::{LeaseId, PayloadId, SessionId};
    use alloc::vec::Vec;
    let mut doc = TimelineDoc::new(DocId(740));
    let q = doc
        .add_track(None, TrackKind::Quat(QuatTrack::default()))
        .unwrap();
    let mut discrete = DiscreteTrack::default();
    discrete.insert_key(Tick(2), PayloadId(1)).unwrap();
    let d = doc.add_track(None, TrackKind::Discrete(discrete)).unwrap();
    let c = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clips = Vec::new();
    let mut hits = Vec::new();
    let interval = EvalInterval {
        delta: t(5),
        ..EvalInterval::default()
    };
    for view in [ReadView::Committed, ReadView::ActivePreview] {
        assert_eq!(
            evaluate_quat_at_view(&doc, q, t(2), view, None).unwrap(),
            [0., 0., 0., 1.]
        );
        sample_clips_view(&doc, c, t(2), view, &mut clips).unwrap();
        assert_eq!(clips.len(), 0);
        sample_events_interval_view(&doc, d, interval, view, None, &mut hits).unwrap();
        assert_eq!(hits.len(), 1);
    }
    let stale = ReadView::Preview(LeaseId {
        instance_id: doc.instance_id(),
        doc_id: doc.doc_id(),
        owner: SessionId(1),
        lease_seq: 1,
        base_head: doc.history_head(),
    });
    assert!(evaluate_quat_at_view(&doc, q, t(2), stale, None).is_err());
    assert!(sample_clips_view(&doc, c, t(2), stale, &mut clips).is_err());
    assert!(sample_events_interval_view(&doc, d, interval, stale, None, &mut hits).is_err());
}

#[test]
fn locked_parent_matches_compiled_playback_layers() {
    let mut doc = TimelineDoc::new(DocId(606));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let track = scalar(&mut doc, Some(group), 3.);
    flags(&mut doc, group, TrackFlags::LOCKED);
    let requests = [LayerCurveRequest {
        track,
        slot: 0,
        weight: 1.,
        weight_track: None,
        blend: BlendMode::Override,
    }];
    let mut batch = super::CompiledCurveBatch::new();
    batch.compile_layers_into(&doc, &requests).unwrap();
    let mut actual = [0.];
    let mut reference = [0.];
    batch.evaluate(&doc, t(0), &[0.], &mut actual).unwrap();
    evaluate_layers_batch(&doc, &requests, t(0), &[0.], &mut reference).unwrap();
    assert_eq!(actual.map(f64::to_bits), [3_f64.to_bits()]);
    assert_eq!(actual.map(f64::to_bits), reference.map(f64::to_bits));
}
