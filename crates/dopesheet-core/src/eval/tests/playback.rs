use crate::curve::{KeyTangent, QuatInterp};
use crate::eval::*;
use crate::model::{
    ChannelGroup, CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackFlags, TrackKind,
    TrackProperties,
};
use crate::{CoreError, DocId, Tick, TickReal, TrackId};

const IDENTITY: [f64; 4] = [0.0, 0.0, 0.0, 1.0];
const X: [f64; 4] = [1.0, 0.0, 0.0, 0.0];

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

fn axis(doc: &mut TimelineDoc, parent: Option<TrackId>, value: f64) -> TrackId {
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(Tick::ZERO, value, KeyTangent::default()))
        .unwrap();
    doc.add_track(parent, TrackKind::Curve(curve)).unwrap()
}

fn request(track: TrackId, slot: usize) -> CurveEvalRequest {
    CurveEvalRequest {
        track,
        slot,
        weight: 1.0,
        blend: BlendMode::Override,
    }
}

fn rotation(doc: &mut TimelineDoc, parent: Option<TrackId>) -> TrackId {
    let mut quat = QuatTrack::default();
    quat.insert_key(Tick::ZERO, X, QuatInterp::Constant)
        .unwrap();
    doc.add_track(parent, TrackKind::Quat(quat)).unwrap()
}

fn quat_request(track: TrackId) -> QuatEvalRequest {
    QuatEvalRequest {
        track,
        slot: 0,
        weight: 1.0,
        blend: QuatBlendMode::Override,
    }
}

#[test]
fn batches_default_to_playback_and_honor_explicit_hierarchy_filters() {
    let mut doc = TimelineDoc::new(DocId(31));
    let bone = doc.add_track(None, TrackKind::Group).unwrap();
    let x = axis(&mut doc, Some(bone), -0.0);
    let y = axis(&mut doc, Some(bone), 2.0);
    let rotation = rotation(&mut doc, Some(bone));
    let unrelated = axis(&mut doc, None, 9.0);
    let group = doc.add_channel_group(ChannelGroup::Vec2([x, y])).unwrap();
    let curves = [request(x, 0)];
    let layers = [LayerCurveRequest {
        track: x,
        slot: 0,
        weight: 1.0,
        weight_track: None,
        blend: BlendMode::Override,
    }];
    let quats = [quat_request(rotation)];
    let groups = [GroupEvalRequest::new(group)];
    flags(&mut doc, unrelated, TrackFlags::SOLO);

    let mut curve = CompiledCurveBatch::new();
    let mut layer = CompiledCurveBatch::new();
    let mut quat = CompiledQuatBatch::new();
    let mut packed = CompiledGroupBatch::new();
    let playback = EvalPolicy::playback();
    let raw = EvalPolicy::raw();
    let locked = TrackFlags::LOCKED;
    let muted = TrackFlags::MUTE;
    for (parent_flags, policy, expected) in [
        (locked, None, [true; 4]),
        (muted, None, [false; 4]),
        (locked, Some(playback), [true; 4]),
        (muted, Some(playback), [false; 4]),
        (muted, Some(raw), [true; 4]),
        (
            locked,
            Some(EvalPolicy {
                lock: LockEvalBehavior::AncestorsOnly,
                ..playback
            }),
            [false; 4],
        ),
        (
            locked,
            Some(EvalPolicy {
                solo_scope: SoloScope::Document,
                ..playback
            }),
            [false; 4],
        ),
        (
            TrackFlags::SOLO,
            Some(EvalPolicy {
                solo_scope: SoloScope::Document,
                ..playback
            }),
            [true; 4],
        ),
    ] {
        flags(&mut doc, bone, parent_flags);
        if let Some(policy) = policy {
            curve.compile_with_policy(&doc, &curves, 1, policy).unwrap();
            layer
                .compile_layers_with_policy(&doc, &layers, policy)
                .unwrap();
            quat.compile_with_policy(&doc, &quats, policy).unwrap();
            packed.compile_with_policy(&doc, &groups, policy).unwrap();
        } else {
            curve.compile(&doc, &curves, 1).unwrap();
            layer.compile_layers_into(&doc, &layers).unwrap();
            quat.compile_into(&doc, &quats).unwrap();
            packed.compile_into(&doc, &groups).unwrap();
            assert_eq!(curve.plan().unwrap().policy(), EvalPolicy::playback());
            assert_eq!(layer.plan().unwrap().policy(), EvalPolicy::playback());
            assert_eq!(quat.plan().unwrap().policy(), EvalPolicy::playback());
            assert_eq!(packed.plan().unwrap().policy(), EvalPolicy::playback());
        }
        for sentinel in [-777.0, 999.0] {
            for (batch, enabled) in [(&mut curve, expected[0]), (&mut layer, expected[1])] {
                let mut out = [sentinel];
                batch
                    .evaluate(&doc, TickReal::ZERO, &[7.0], &mut out)
                    .unwrap();
                assert_eq!(
                    out[0].to_bits(),
                    f64::to_bits(if enabled { -0.0 } else { 7.0 })
                );
            }
            let mut out = [IDENTITY];
            quat.evaluate(&doc, TickReal::ZERO, &mut out).unwrap();
            assert_eq!(
                out[0].map(f64::to_bits),
                (if expected[2] { X } else { IDENTITY }).map(f64::to_bits)
            );
            let mut out = [sentinel; 2];
            packed
                .evaluate_flat(&doc, TickReal::ZERO, &mut out)
                .unwrap();
            let reference = if expected[3] {
                [-0.0, 2.0]
            } else {
                [sentinel; 2]
            };
            assert_eq!(out.map(f64::to_bits), reference.map(f64::to_bits));
        }
    }
}

#[test]
#[allow(deprecated)] // Same-length edits also recompile on the compatibility path.
fn scratch_rebinds_by_plan_identity_and_weights_cannot_change_topology() {
    let mut doc = TimelineDoc::new(DocId(32));
    let a = axis(&mut doc, None, -0.0);
    let b = axis(&mut doc, None, 42.0);
    let first = [request(a, 0), request(b, 1)];
    let second = [request(b, 0), request(a, 1)];
    let one = CompiledCurvePlan::compile(&doc, &first, 2).unwrap();
    let two = CompiledCurvePlan::compile(&doc, &second, 2).unwrap();
    let clone = one.clone();
    assert_eq!(one.plan_id(), clone.plan_id());
    assert!(one.plan_id() < two.plan_id());
    assert_eq!(one.publication_stamp(), doc.publication_stamp());
    assert_eq!(one.requirements(), two.requirements());
    let params = PlaybackParams::new(TickReal::ZERO);
    let mut scratch = PlaybackScratch::new();
    let base = [2.0, 4.0];
    let mut out = [-777.0; 2];
    assert!(matches!(
        one.evaluate(&doc, params, &mut scratch, &base, &mut out),
        Err(CoreError::CapacityExceeded { .. })
    ));
    assert_eq!(out.map(f64::to_bits), [-777.0; 2].map(f64::to_bits));
    scratch.prepare(&one.requirements()).unwrap();
    assert_eq!(
        allocation_counter::measure(|| {
            for (plan, expected) in [
                (&one, [-0.0, 42.0]),
                (&two, [42.0, -0.0]),
                (&clone, [-0.0, 42.0]),
            ] {
                plan.evaluate(&doc, params, &mut scratch, &base, &mut out)
                    .unwrap();
                assert_eq!(out.map(f64::to_bits), expected.map(f64::to_bits));
            }
            one.evaluate(
                &doc,
                params.with_weights(&[0.0, 0.5]),
                &mut scratch,
                &base,
                &mut out,
            )
            .unwrap();
            assert_eq!(out.map(f64::to_bits), [2.0, 23.0].map(f64::to_bits));
        })
        .bytes_total,
        0
    );
    for bad in [&[1.0][..], &[f64::NAN, 1.0]] {
        assert!(
            one.evaluate(
                &doc,
                params.with_weights(bad),
                &mut scratch,
                &base,
                &mut out
            )
            .is_err()
        );
        assert_eq!(out.map(f64::to_bits), [2.0, 23.0].map(f64::to_bits));
    }
    let mut batch = CompiledCurveBatch::new();
    batch.compile(&doc, &first, 2).unwrap();
    let old = batch.plan().unwrap().plan_id();
    batch
        .evaluate_sync(&doc, &second, params.time, &base, &mut out)
        .unwrap();
    assert_ne!(old, batch.plan().unwrap().plan_id());
    assert_eq!(out.map(f64::to_bits), [42.0, -0.0].map(f64::to_bits));
}

#[test]
fn prepared_scratch_is_exclusive_and_reusable_across_storage_families() {
    let mut doc = TimelineDoc::new(DocId(33));
    let x = axis(&mut doc, None, 5.0);
    let y = axis(&mut doc, None, -0.0);
    let q = rotation(&mut doc, None);
    let group = doc.add_channel_group(ChannelGroup::Vec2([x, y])).unwrap();
    let packed = CompiledGroupPlan::compile(&doc, &[GroupEvalRequest::new(group)]).unwrap();
    let quat = CompiledQuatPlan::compile(&doc, &[quat_request(q)]).unwrap();
    let params = PlaybackParams::new(TickReal::ZERO);
    let mut scratch = PlaybackScratch::new();
    let mut out = [-777.0; 2];
    let mut rot = [IDENTITY];
    assert!(matches!(
        packed.evaluate(&doc, params, &mut scratch, &mut out),
        Err(CoreError::CapacityExceeded { .. })
    ));
    scratch.prepare(&packed.requirements()).unwrap();
    assert!(matches!(
        quat.evaluate(&doc, params, &mut scratch, &mut rot),
        Err(CoreError::CapacityExceeded { .. })
    ));
    scratch.prepare(&quat.requirements()).unwrap();
    assert_eq!(
        allocation_counter::measure(|| {
            for _ in 0..4 {
                packed
                    .evaluate(&doc, params, &mut scratch, &mut out)
                    .unwrap();
                quat.evaluate(&doc, params, &mut scratch, &mut rot).unwrap();
                assert_eq!(out.map(f64::to_bits), [5.0, -0.0].map(f64::to_bits));
                assert_eq!(rot[0].map(f64::to_bits), X.map(f64::to_bits));
            }
        })
        .bytes_total,
        0
    );
    flags(&mut doc, x, TrackFlags::MUTE);
    assert!(matches!(
        packed.evaluate(&doc, params, &mut scratch, &mut out),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
}

#[test]
fn sequence_solo_combines_external_selection_with_runtime_gains_across_families() {
    let mut doc = TimelineDoc::new(DocId(37));
    let parent = doc.add_track(None, TrackKind::Group).unwrap();
    let x = axis(&mut doc, Some(parent), -0.0);
    let y = axis(&mut doc, None, 8.0);
    let z = axis(&mut doc, None, 3.0);
    let solo_q = rotation(&mut doc, Some(parent));
    let plain_q = rotation(&mut doc, None);
    let xy = doc.add_channel_group(ChannelGroup::Vec2([x, y])).unwrap();
    let yz = doc.add_channel_group(ChannelGroup::Vec2([y, z])).unwrap();
    flags(&mut doc, parent, TrackFlags::SOLO);
    let policy = EvalPolicy {
        solo_scope: SoloScope::Sequence,
        ..EvalPolicy::playback()
    };
    let curve = CompiledCurvePlan::compile_with_policy(
        &doc,
        &[
            CurveEvalRequest {
                weight: 0.0,
                ..request(x, 0)
            },
            request(y, 1),
        ],
        2,
        policy,
    )
    .unwrap();
    let quat = CompiledQuatPlan::compile_with_policy(
        &doc,
        &[
            QuatEvalRequest {
                weight: 0.0,
                ..quat_request(solo_q)
            },
            QuatEvalRequest {
                slot: 1,
                ..quat_request(plain_q)
            },
        ],
        policy,
    )
    .unwrap();
    let packed = CompiledGroupPlan::compile_with_policy(
        &doc,
        &[
            GroupEvalRequest {
                group: xy,
                weight: 0.0,
            },
            GroupEvalRequest::new(yz),
        ],
        policy,
    )
    .unwrap();
    let mut scratch = PlaybackScratch::new();
    for req in [
        curve.requirements(),
        quat.requirements(),
        packed.requirements(),
    ] {
        scratch.prepare(&req).unwrap();
    }
    let base = [7.0; 2];
    let params = PlaybackParams::new(TickReal::ZERO);
    for (external, weights, expected, rotations, axes) in [
        (false, None, [7.0, 8.0], [IDENTITY, X], [7.0, 7.0, 8.0, 3.0]),
        (true, None, base, [IDENTITY; 2], [7.0; 4]),
        (
            false,
            Some(&[1.0, 1.0][..]),
            [-0.0, 7.0],
            [X, IDENTITY],
            [-0.0, 7.0, 7.0, 7.0],
        ),
        (
            true,
            Some(&[1.0, 1.0][..]),
            [-0.0, 7.0],
            [X, IDENTITY],
            [-0.0, 7.0, 7.0, 7.0],
        ),
        (
            false,
            Some(&[0.0, 1.0][..]),
            [7.0, 8.0],
            [IDENTITY, X],
            [7.0, 7.0, 8.0, 3.0],
        ),
    ] {
        let params = PlaybackParams {
            weights,
            sequence_solo: external,
            ..params
        };
        let mut out = [-777.0; 2];
        let mut rot = [IDENTITY; 2];
        let mut flat = [7.0; 4];
        curve
            .evaluate(&doc, params, &mut scratch, &base, &mut out)
            .unwrap();
        quat.evaluate(&doc, params, &mut scratch, &mut rot).unwrap();
        packed
            .evaluate(&doc, params, &mut scratch, &mut flat)
            .unwrap();
        assert_eq!(out.map(f64::to_bits), expected.map(f64::to_bits));
        assert_eq!(
            rot.map(|q| q.map(f64::to_bits)),
            rotations.map(|q| q.map(f64::to_bits))
        );
        assert_eq!(flat.map(f64::to_bits), axes.map(f64::to_bits));
    }
}

#[cfg(feature = "edit")]
#[test]
fn plans_reject_earlier_updates_in_the_same_lease_and_preview_scalar_axes() {
    use crate::model::preview::{KeyCollisionPolicy, ReadView};
    let mut doc = TimelineDoc::new(DocId(34));
    let x = axis(&mut doc, None, 1.0);
    let y = axis(&mut doc, None, 2.0);
    let q = rotation(&mut doc, None);
    let group = doc.add_channel_group(ChannelGroup::Vec2([x, y])).unwrap();
    let curve = CompiledCurvePlan::compile(&doc, &[request(x, 0)], 1).unwrap();
    let packed = CompiledGroupPlan::compile(&doc, &[GroupEvalRequest::new(group)]).unwrap();
    let quat = CompiledQuatPlan::compile(&doc, &[quat_request(q)]).unwrap();
    let mut scratch = PlaybackScratch::new();
    scratch.prepare(&packed.requirements()).unwrap();
    scratch.prepare(&quat.requirements()).unwrap();
    let lease = doc
        .begin_lease(crate::SessionId(2), &[x], KeyCollisionPolicy::Reject)
        .unwrap();
    let params = PlaybackParams::new(TickReal::ZERO);
    let stale = params.with_view(EvalReadView::from_view(&doc, ReadView::ActivePreview).unwrap());
    doc.update_lease_curve(lease, x, |key| {
        Ok(CurveKey {
            value: 8.0,
            ..key.begin
        })
    })
    .unwrap();
    let live = params.with_view(EvalReadView::from_view(&doc, ReadView::Preview(lease)).unwrap());
    let mut out = [-777.0; 2];
    let mut rot = [IDENTITY];
    let error = CoreError::InvalidLease { lease };
    assert_eq!(
        packed.evaluate(&doc, stale, &mut scratch, &mut out),
        Err(error.clone())
    );
    assert_eq!(
        quat.evaluate(&doc, stale, &mut scratch, &mut rot),
        Err(error.clone())
    );
    assert_eq!(
        curve.evaluate(&doc, stale, &mut scratch, &[0.0], &mut out[..1]),
        Err(error)
    );
    assert_eq!(out.map(f64::to_bits), [-777.0; 2].map(f64::to_bits));
    assert_eq!(
        allocation_counter::measure(|| {
            for (params, expected) in [(live, 8.0), (params, 1.0), (live, 8.0)] {
                packed
                    .evaluate(&doc, params, &mut scratch, &mut out)
                    .unwrap();
                assert_eq!(out.map(f64::to_bits), [expected, 2.0].map(f64::to_bits));
                curve
                    .evaluate(&doc, params, &mut scratch, &[0.0], &mut out[..1])
                    .unwrap();
                assert_eq!(out[0].to_bits(), f64::to_bits(expected));
                quat.evaluate(&doc, params, &mut scratch, &mut rot).unwrap();
                assert_eq!(rot[0].map(f64::to_bits), X.map(f64::to_bits));
            }
        })
        .bytes_total,
        0
    );
}

#[test]
fn document_effective_solo_respects_external_group_siblings_and_skips_group_only_solo() {
    let mut doc = TimelineDoc::new(DocId(35));
    let solo_group = doc.add_track(None, TrackKind::Group).unwrap();
    flags(&mut doc, solo_group, TrackFlags::SOLO);
    let in_plan_muted = axis(&mut doc, Some(solo_group), 10.0);
    flags(&mut doc, in_plan_muted, TrackFlags::MUTE);
    let external_sibling = axis(&mut doc, Some(solo_group), 20.0);
    let unrelated = axis(&mut doc, None, 30.0);

    let policy = EvalPolicy {
        solo_scope: SoloScope::Document,
        ..EvalPolicy::playback()
    };

    // Plan contains muted child `in_plan_muted` + `unrelated`. External sibling `external_sibling`
    // inherits SOLO from `solo_group` and is unmuted -> `unrelated` MUST be silenced.
    let mut batch = CompiledCurveBatch::new();
    batch
        .compile_with_policy(
            &doc,
            &[request(in_plan_muted, 0), request(unrelated, 1)],
            2,
            policy,
        )
        .unwrap();
    let mut out = [0.0; 2];
    batch
        .evaluate(&doc, TickReal::ZERO, &[1.0, 2.0], &mut out)
        .unwrap();
    assert_eq!(out, [1.0, 2.0]);

    // Same when `in_plan_muted` is unmuted but has zero request weight: `external_sibling`
    // still activates effective document solo so `unrelated` stays silenced.
    flags(&mut doc, in_plan_muted, TrackFlags::default());
    let zero_req = CurveEvalRequest {
        track: in_plan_muted,
        slot: 0,
        weight: 0.0,
        blend: BlendMode::Override,
    };
    batch
        .compile_with_policy(&doc, &[zero_req, request(unrelated, 1)], 2, policy)
        .unwrap();
    batch
        .evaluate(&doc, TickReal::ZERO, &[1.0, 2.0], &mut out)
        .unwrap();
    assert_eq!(out, [1.0, 2.0]);

    // Now mute `external_sibling` and `in_plan_muted`: `solo_group` itself is only a Group
    // with no unmuted leaf writers -> `has_effective_solo` is false -> `unrelated` MUST play!
    flags(&mut doc, in_plan_muted, TrackFlags::MUTE);
    flags(&mut doc, external_sibling, TrackFlags::MUTE);
    #[cfg(feature = "edit")]
    assert!(!doc.has_effective_solo());
    batch
        .compile_with_policy(&doc, &[request(unrelated, 0)], 1, policy)
        .unwrap();
    let mut out1 = [0.0];
    batch
        .evaluate(&doc, TickReal::ZERO, &[1.0], &mut out1)
        .unwrap();
    assert_eq!(out1, [30.0]);
}
