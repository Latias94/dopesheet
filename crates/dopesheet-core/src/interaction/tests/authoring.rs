use super::projection::begin_immediate as begin;
use super::*;
use crate::CoreError;
use crate::curve::{
    BakeOptions, BakeStep, CurveModifier, ModifierBakePolicy, QuatInterp, SimplifyOptions,
    SmoothFilter, SmoothOptions, bake_curve, estimate_bake_samples, plan_bake_curve,
    plan_bake_modifiers, plan_clean_redundant_keys, plan_resample_curve, plan_simplify_curve,
    plan_simplify_curve_bezier, plan_smooth_curve,
};
use crate::interaction::{SelectionSet, ops::*};
use crate::model::{QuatTrack, TrackFlags, preview::KeyCollisionPolicy};
use crate::transaction::{AppliedDelta, EditOutcome, HistoryStack, apply_delta};
use proptest::prelude::*;

fn publish(doc: &mut TimelineDoc, plan: EditOutcome) -> AppliedDelta {
    apply_delta(doc, &plan.into_delta().unwrap())
        .unwrap()
        .into_inner()
        .unwrap()
}

fn stepped() -> CurveModifier {
    CurveModifier::Stepped {
        step_ticks: Tick(2),
        offset_ticks: Tick::ZERO,
        range: None,
    }
}

#[test]
fn field_edits_validate_inputs_retain_handles_and_skip_equal_replacements() {
    let mut doc = setup(903);
    let (t, [id, _]) = add_curve(&mut doc, None, [key(0, 1.0), key(9, 4.0)]);
    let clips = clip_track(&mut doc);
    let c = clip(&mut doc, clips, 0, 2);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let settings = CurveSettings::from(doc.curve_track(t).unwrap());
    let before = doc.stamp();
    for plan in [
        plan_update_curve_key(&doc, t, id, key(0, 1.0)),
        plan_replace_curve_keys(&doc, t, &[key(0, 1.0), key(9, 4.0)]),
        plan_set_curve_settings(&doc, t, settings),
        plan_set_curve_modifiers(&doc, t, vec![]),
        plan_set_track_flags(&doc, t, TrackFlags::default()),
        plan_move_track(&doc, t, None, 0),
        plan_move_sibling(&doc, t, false),
        plan_move_sibling(&doc, group, true),
        plan_update_clip(&doc, c, doc.clip(c).unwrap().clone()),
    ] {
        assert!(plan.unwrap().is_no_change());
    }
    assert!(plan_update_curve_key(&doc, t, id, key(9, 2.0)).is_err());
    assert!(plan_replace_curve_keys(&doc, t, &[key(1, 2.0), key(1, 3.0)]).is_err());
    assert!(plan_move_track(&doc, t, None, 4).is_err());
    assert!(plan_move_track(&doc, group, Some(group), 0).is_err());
    assert_eq!(doc.stamp(), before);
    let plan = plan_update_curve_key(&doc, t, id, key(0, 3.0)).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.curve_track(t).unwrap().key(id), Some(key(0, 3.0)));
    let plan = plan_replace_curve_keys(&doc, t, &[key(-1, 5.0), key(0, 7.0)]).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.curve_track(t).unwrap().key(id), Some(key(0, 7.0)));
    let settings = CurveSettings {
        cyclic_handles: !settings.cyclic_handles,
        ..settings
    };
    let plan = plan_set_curve_settings(&doc, t, settings).unwrap();
    publish(&mut doc, plan);
    assert_eq!(CurveSettings::from(doc.curve_track(t).unwrap()), settings);
    let plan = plan_set_curve_modifiers(&doc, t, vec![stepped()]).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.curve_track(t).unwrap().modifiers(), [stepped()]);
    let mut updated = doc.clip(c).unwrap().clone();
    updated.start = Tick(8);
    let plan = plan_update_clip(&doc, c, updated.clone()).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.clip(c), Some(&updated));
    let plan = plan_move_sibling(&doc, t, true).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.root_tracks(), [clips, t, group]);
    let plan = plan_move_track(&doc, t, Some(group), 0).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.children_of(group).unwrap(), [t]);
}

#[test]
fn ancestor_lock_guards_processing_field_and_hierarchy_plans() {
    let mut doc = setup(904);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (t, [id]) = add_curve(&mut doc, Some(group), [key(0, 1.0)]);
    let clips = doc
        .add_track(Some(group), TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let c = clip(&mut doc, clips, 0, 3);
    let other = clip_track(&mut doc);
    let plan = plan_toggle_track_flag(&doc, group, TrackFlags::LOCKED).unwrap();
    publish(&mut doc, plan);
    let opts = BakeOptions::new(BakeStep::FixedTickStep(Tick(1)));
    let view = ReadView::Committed;
    for plan in [
        plan_bake_curve(&doc, t, view, opts),
        plan_bake_modifiers(&doc, t, view, opts),
        plan_resample_curve(&doc, t, view, opts),
        plan_simplify_curve(&doc, t, None, &[], SimplifyOptions::default()),
        plan_simplify_curve_bezier(&doc, t, None, &[], SimplifyOptions::default()),
        plan_smooth_curve(
            &doc,
            t,
            None,
            SmoothOptions {
                filter: SmoothFilter::MovingAverage { window_radius: 1 },
                pin_endpoints: true,
            },
        ),
        plan_clean_redundant_keys(&doc, t, None, 0.1),
        plan_update_curve_key(&doc, t, id, key(0, 3.0)),
        plan_replace_curve_keys(&doc, t, &[]),
        plan_set_curve_settings(&doc, t, CurveSettings::default()),
        plan_set_curve_modifiers(&doc, t, vec![stepped()]),
        plan_move_track(&doc, other, Some(group), 0),
        plan_move_track(&doc, t, None, 0),
        plan_move_sibling(&doc, t, true),
        plan_toggle_track_flag(&doc, t, TrackFlags::SOLO),
        plan_update_clip(&doc, c, doc.clip(c).unwrap().clone()),
    ] {
        assert_eq!(plan.unwrap_err(), CoreError::LockedTrack(group));
    }
    let plan = plan_toggle_track_flag(&doc, group, TrackFlags::LOCKED).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.locking_track(t).unwrap(), None);
}

#[test]
fn bake_cap_counts_endpoints_and_partial_modifier_removal_requires_opt_in() {
    let mut doc = setup(905);
    let (t, _) = add_curve(&mut doc, None, [key(0, 1.0), key(10, 3.0)]);
    let mut options = BakeOptions::new(BakeStep::FixedTickStep(Tick(3)));
    let view = ReadView::Committed;
    options.max_output_keys = Some(4);
    assert_eq!(estimate_bake_samples(&doc, t, view, options).unwrap(), 5);
    assert_eq!(
        bake_curve(&doc, t, view, options).unwrap_err(),
        CoreError::CapacityExceeded {
            required: 5,
            available: 4
        }
    );
    options.range = Some((Tick(0), Tick(0)));
    options.max_output_keys = Some(0);
    assert!(bake_curve(&doc, t, view, options).is_err());
    options.range = Some((Tick(0), Tick(8)));
    options.max_output_keys = Some(4);
    doc.edit_curve_track(t, |curve| curve.add_modifier(stepped()))
        .unwrap();
    assert!(plan_bake_curve(&doc, t, view, options).is_err());
    options.modifier_policy = ModifierBakePolicy::ClearTrackModifiers;
    let plan = plan_resample_curve(&doc, t, view, options).unwrap();
    publish(&mut doc, plan);
    let curve = doc.curve_track(t).unwrap();
    assert_eq!(
        curve.times(),
        [Tick(0), Tick(3), Tick(6), Tick(8), Tick(10)]
    );
    assert_eq!(curve.modifiers(), []);
}

proptest! {
    #[test]
    fn fixed_bake_estimate_matches_actual(start in -1000i64..1000, len in 0i64..120, step in 1i64..30) {
        let mut doc = setup(906);
        let (track, _) = add_curve(&mut doc, None, []);
        let options = BakeOptions {
            range: Some((Tick(start), Tick(start + len))),
            ..BakeOptions::new(BakeStep::FixedTickStep(Tick(step)))
        };
        let estimate = estimate_bake_samples(&doc, track, ReadView::Committed, options).unwrap();
        let samples = bake_curve(&doc, track, ReadView::Committed, options).unwrap();
        prop_assert_eq!(estimate, samples.len());
    }
}

#[test]
fn only_disappearing_keys_follow_redo_and_forward_jumps() {
    let mut doc = setup(907);
    let (t, [a, b]) = add_curve(&mut doc, None, [key(1, 1.0), key(10, 2.0)]);
    let mut local = SelectionSet {
        keys: vec![(t, a)],
        ..Default::default()
    };
    let mut peer = local.clone();
    let plan =
        plan_duplicate_keys(&doc, &local, Tick(9), KeyCollisionPolicy::OverwriteExisting).unwrap();
    let applied = publish(&mut doc, plan);
    peer.apply_track_survivor_map(&applied.receipt.selection.replaced_keys);
    local.apply_track_survivor_map(&applied.receipt.selection.initiating_view);
    assert_eq!(local.keys, [(t, b)]);
    assert_eq!(peer.keys, [(t, a)]);
    let mut h = HistoryStack::default();
    h.record(applied, "duplicate").unwrap();
    h.undo(&mut doc).unwrap();
    assert_eq!(
        h.redo(&mut doc).unwrap().unwrap().selection,
        crate::transaction::SelectionRemap::default()
    );
    let lease = doc
        .begin_lease(SessionId(1), &[t], KeyCollisionPolicy::KeepExisting)
        .unwrap();
    doc.update_lease_curve(lease, t, |k| {
        Ok(CurveKey {
            tick: Tick(10),
            ..k.begin
        })
    })
    .unwrap();
    let proposal = doc.commit_lease(lease).unwrap();
    let plan = plan_commit_proposal(&doc, &proposal).unwrap();
    let merged = publish(&mut doc, plan);
    let expected = merged.receipt.selection.clone();
    assert_eq!(expected.replaced_keys, [(t, a, b)]);
    h.record(merged, "merge").unwrap();
    assert_eq!(
        h.undo(&mut doc).unwrap().unwrap().selection,
        crate::transaction::SelectionRemap::default()
    );
    assert_eq!(h.redo(&mut doc).unwrap().unwrap().selection, expected);
    h.undo(&mut doc).unwrap();
    let head = doc.stamp();
    let receipts = h.jump_to(&mut doc, head, 2).unwrap();
    assert_eq!(receipts[0].selection, expected);
}

fn quaternion_samples(doc: &TimelineDoc, track: TrackId, start: i64) -> Vec<[f64; 4]> {
    (0..=40)
        .map(|i| {
            crate::eval::evaluate_quat_at(
                doc,
                track,
                TickReal::try_from_f64(start as f64 + f64::from(i) * 0.25).unwrap(),
                None,
            )
            .unwrap()
        })
        .collect()
}

fn assert_samples(actual: &[[f64; 4]], expected: &[[f64; 4]]) {
    assert_eq!(actual.len(), expected.len());
    for (sample, reference) in actual.iter().zip(expected) {
        for (x, y) in sample.iter().zip(reference) {
            assert!((x - y).abs() < 1e-12);
        }
    }
}

proptest! {
    #[test]
    fn mixed_hermite_clipboard_and_mirror_preserve_fractional_samples(
        incoming in -0.25f64..0.25,
        outgoing in -0.25f64..0.25,
    ) {
        check_hermite_roundtrip(incoming, outgoing);
    }
}

fn check_hermite_roundtrip(incoming: f64, outgoing: f64) {
    let mut doc = setup(910);
    let mut rotation = QuatTrack::default();
    let identity = [0.0, 0.0, 0.0, 1.0];
    let end = [0.0, 1.0, 0.0, 0.0];
    let first = rotation
        .insert_hermite_key(Tick(0), identity, [0.03; 4], [outgoing, 0.02, 0.01, 0.0])
        .unwrap();
    let last = rotation
        .insert_hermite_key(Tick(10), end, [incoming, 0.03, 0.01, 0.0], [0.0; 4])
        .unwrap();
    rotation
        .update_key(last, Tick(10), end, QuatInterp::Slerp)
        .unwrap();
    let source = doc.add_track(None, TrackKind::Quat(rotation)).unwrap();
    let selection = SelectionSet {
        keys: vec![(source, first), (source, last)],
        ..Default::default()
    };
    let expected = quaternion_samples(&doc, source, 0);
    let clipboard = plan_copy_keys(&doc, &selection).unwrap();
    let mut target = QuatTrack::default();
    target
        .insert_hermite_key(Tick(10), end, [0.7; 4], [0.8; 4])
        .unwrap();
    let dest = doc.add_track(None, TrackKind::Quat(target)).unwrap();
    let plan = plan_paste_keys(
        &doc,
        &clipboard,
        PasteOptions {
            track_mapping: TrackMapping::SingleTargetTrack(dest),
            ..Default::default()
        },
    )
    .unwrap();
    publish(&mut doc, plan);
    assert_samples(&quaternion_samples(&doc, dest, 0), &expected);
    let TrackKind::Quat(pasted) = doc.track(dest).unwrap().kind() else {
        unreachable!()
    };
    assert_eq!(
        pasted.interps(),
        &[QuatInterp::CubicHermite, QuatInterp::Slerp]
    );
    assert_eq!(pasted.out_tangents()[1].map(f64::to_bits), [0; 4]);
    let plan = plan_duplicate_keys(&doc, &selection, Tick(20), KeyCollisionPolicy::Reject).unwrap();
    publish(&mut doc, plan);
    assert_samples(&quaternion_samples(&doc, source, 20), &expected);
    for reversed in [true, false] {
        let plan = plan_mirror_keys(&doc, &selection, MirrorAxis::Time(Tick(5))).unwrap();
        publish(&mut doc, plan);
        let mut actual = quaternion_samples(&doc, source, 0);
        if reversed {
            actual.reverse();
        }
        assert_samples(&actual, &expected);
    }
    let roundtrip = plan_copy_keys(&doc, &selection).unwrap();
    assert_eq!(roundtrip, clipboard);
}

#[test]
fn zero_and_vector_clamped_tangent_drags_skip_publication() {
    use crate::view::{ViewMode, YAxisMode};
    let mut doc = setup(911);
    let third = 40.0 / 3.0;
    let middle = CurveKey::new(
        Tick(100),
        2.0,
        KeyTangent {
            in_dt: -third,
            in_dv: 0.0,
            out_dt: third,
            out_dv: 0.0,
            tangent_mode: TangentMode::Free,
            interpolation: Interpolation::CubicBezier,
            flags: crate::curve::TangentFlags::empty(),
        },
    );
    let (t, [_, id, _]) = add_curve(&mut doc, None, [key(60, 0.0), middle, key(140, 4.0)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.selection.keys.push((t, id));
    let mut history = HistoryStack::default();
    let stamp = doc.stamp();
    let handle_x = (100.0 + third) as f32;
    let handle_y = 148.0_f32;
    for x in [handle_x, handle_x + 12.0] {
        begin(&mut view, &mut doc, (handle_x, handle_y));
        view.handle_input(&mut doc, motion((x, handle_y))).unwrap();
        assert!(
            view.commit_and_apply_uncontrolled(&mut doc, &mut history)
                .unwrap()
                .is_none()
        );
        assert_eq!(doc.stamp(), stamp);
        assert_eq!(history.undo_len(), 0);
    }
}

#[test]
fn stale_or_cloned_clipboard_sources_do_not_redirect_live_selections() {
    use crate::interaction::TrackMapping;
    let mut doc = setup(912);
    let (track, [source, _]) = add_curve(&mut doc, None, [key(1, 1.0), key(10, 4.0)]);
    let selected = SelectionSet {
        keys: vec![(track, source)],
        ..Default::default()
    };
    let copied = plan_copy_keys(&doc, &selected).unwrap();
    let mut cloned = doc.clone();
    doc.edit_curve_track(track, |curve| curve.remove_key(source))
        .unwrap();

    assert!(matches!(
        plan_paste_keys(&cloned, &copied, PasteOptions::default()),
        Err(crate::CoreError::EditRejected(_))
    ));
    for target in [&mut doc, &mut cloned] {
        for offset in [9, 15] {
            let plan = plan_paste_keys(
                target,
                &copied,
                PasteOptions {
                    track_mapping: if target.instance_id() == copied.source_instance {
                        TrackMapping::SameTracks
                    } else {
                        TrackMapping::SingleTargetTrack(track)
                    },
                    time_mode: PasteTimeMode::Offset(Tick(offset)),
                    ..Default::default()
                },
            )
            .unwrap();
            let applied = publish(target, plan);
            assert_eq!(
                applied.receipt.selection,
                crate::transaction::SelectionRemap::default()
            );
        }
    }
}

#[test]
fn deleting_last_hermite_keeps_authored_slerp_endpoint_through_copy_and_archive() {
    let mut doc = setup(914);
    let mut rotation = QuatTrack::default();
    let identity = [0., 0., 0., 1.];
    let incoming = [0.05, 0.1, 0.2, 0.];
    let first = rotation
        .insert_hermite_key(Tick(0), identity, [0.; 4], [0.; 4])
        .unwrap();
    let last = rotation
        .insert_hermite_key(Tick(10), identity, incoming, [0.25; 4])
        .unwrap();
    rotation
        .update_key(last, Tick(10), identity, QuatInterp::Slerp)
        .unwrap();
    rotation.remove_key(first).unwrap();
    assert_eq!(rotation.in_tangents(), &[incoming]);
    let track = doc.add_track(None, TrackKind::Quat(rotation)).unwrap();
    let selection = SelectionSet {
        keys: vec![(track, last)],
        ..Default::default()
    };
    let copy = plan_duplicate_keys(&doc, &selection, Tick(10), KeyCollisionPolicy::Reject).unwrap();
    publish(&mut doc, copy);
    #[cfg(feature = "binary")]
    let mut doc = crate::binary::decode_doc(&crate::binary::encode_doc(&doc).unwrap()).unwrap();
    doc.edit_quat_track(track, |curve| {
        assert_eq!(curve.in_tangents(), &[incoming, incoming]);
        assert_eq!(curve.out_tangents(), &[[0.25; 4]; 2]);
        curve.update_key(last, Tick(10), identity, QuatInterp::CubicHermite)?;
        assert_eq!(curve.in_tangents()[1], incoming);
        Ok(())
    })
    .unwrap();
}

#[test]
fn field_plans_keep_signed_zero_in_keys_modifiers_and_fades() {
    use crate::{FadeCurve, FadeEnvelope};
    let mut doc = setup(611);
    let (track, [id]) = add_curve(&mut doc, None, [key(10, 0.)]);
    let signed = key(10, -0.);
    assert!(
        !plan_replace_curve_keys(&doc, track, &[signed])
            .unwrap()
            .is_no_change()
    );
    let plan = plan_update_curve_key(&doc, track, id, signed).unwrap();
    publish(&mut doc, plan);
    assert_eq!(
        doc.curve_track(track).unwrap().values()[0].to_bits(),
        (-0.0_f64).to_bits()
    );
    let lane = clip_track(&mut doc);
    let id = clip(&mut doc, lane, 0, 30);
    for zero in [0., -0.] {
        let modifier = CurveModifier::Limits {
            min_v: Some(zero),
            max_v: None,
            range: None,
        };
        let plan = plan_set_curve_modifiers(&doc, track, vec![modifier]).unwrap();
        publish(&mut doc, plan);
        let mut updated = doc.clip(id).unwrap().clone();
        updated.fades.incoming = Some(FadeEnvelope {
            start: Tick(0),
            duration: Tick(10),
            curve: FadeCurve::CubicBezier {
                x1: zero,
                y1: 0.,
                x2: 1.,
                y2: 1.,
            },
        });
        let plan = plan_update_clip(&doc, id, updated).unwrap();
        publish(&mut doc, plan);
    }
    let FadeCurve::CubicBezier { x1, .. } = doc.clip(id).unwrap().fades.incoming.unwrap().curve
    else {
        unreachable!()
    };
    assert_eq!(x1.to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn duration_field_edit_preserves_the_supplied_fade_domain() {
    let mut doc = setup(612);
    let track = clip_track(&mut doc);
    let id = clip(&mut doc, track, 0, 30);
    let mut updated = doc.clip(id).unwrap().clone();
    updated.set_legacy_fades(Tick(0), Tick(5)).unwrap();
    doc.replace_clip(track, id, updated.clone()).unwrap();
    let fades = updated.fades;
    updated.duration = Tick(60);
    let plan = plan_update_clip(&doc, id, updated).unwrap();
    publish(&mut doc, plan);
    assert_eq!(doc.clip(id).unwrap().fades, fades);
}
