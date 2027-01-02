use super::*;
use crate::model::{DocumentRevisions, TrackFlags, TrackProperties};
use crate::transaction::{EditDelta, EditOp, HistoryStack, apply_delta};
use crate::view::{
    TimelineViewSnapshot, TrackFilter, UpdatedLayers, ViewMode, YAxisMode, build_view_snapshot,
    project_track_rows, update_view_snapshot,
};

pub(super) fn begin_immediate(
    view: &mut TimelineSession,
    doc: &mut TimelineDoc,
    point: Point,
) -> LeaseId {
    view.profile.drag_threshold_px = 0.;
    super::begin(view, doc, point)
}

fn check_projection(
    doc: &mut TimelineDoc,
    view: &TimelineSession,
    snapshot: &mut TimelineViewSnapshot,
) -> UpdatedLayers {
    let layers = update_view_snapshot(doc, view, snapshot).unwrap();
    assert_reference(doc, view, snapshot);
    layers
}

#[track_caller]
fn assert_reference(
    doc: &mut TimelineDoc,
    view: &TimelineSession,
    snapshot: &TimelineViewSnapshot,
) {
    let mut reference = TimelineViewSnapshot::default();
    build_view_snapshot(
        doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut reference,
    )
    .unwrap();
    let stamp = snapshot.view_stamp.unwrap();
    assert_eq!(stamp.session_id, view.id());
    assert_eq!(stamp.document, doc.revisions());
    assert_eq!(stamp.view, view.revisions());
    assert_eq!(snapshot.identity, reference.identity);
    assert_eq!(snapshot.ruler_ticks, reference.ruler_ticks);
    assert_eq!(snapshot.visible_rows, reference.visible_rows);
    assert_eq!(snapshot.row_metrics, reference.row_metrics);
    assert_eq!(snapshot.curve_count(), reference.curve_count());
    for i in 0..reference.curve_count() {
        let expected = reference.curve_ranges(i).unwrap();
        assert_eq!(snapshot.curve_ranges(i), Some(expected));
        assert_eq!(
            snapshot.curve_ranges_for_track(expected.track_id),
            Some(expected)
        );
    }
    assert_eq!(snapshot.dopesheet_keys, reference.dopesheet_keys);
    assert_eq!(snapshot.summary_keys, reference.summary_keys);
    assert_eq!(snapshot.density_spans, reference.density_spans);
    assert_eq!(snapshot.hold_spans, reference.hold_spans);
    assert_eq!(snapshot.curve_segments, reference.curve_segments);
    assert_eq!(snapshot.curve_key_lod_alpha, reference.curve_key_lod_alpha);
    assert_eq!(snapshot.polyline_points, reference.polyline_points);
    assert_eq!(snapshot.m4_strips, reference.m4_strips);
    assert_eq!(snapshot.m4_points, reference.m4_points);
    assert_eq!(snapshot.graph_keys, reference.graph_keys);
    assert_eq!(snapshot.interaction, reference.interaction);
    assert_eq!(snapshot.m4_spans, reference.m4_spans);
    assert_eq!(snapshot.clips, reference.clips);
    assert_eq!(snapshot.clip_media_segments, reference.clip_media_segments);
    assert_eq!(snapshot.crossfades, reference.crossfades);
    assert_eq!(snapshot.markers, reference.markers);
    assert_eq!(snapshot.y_axis_info, reference.y_axis_info);
    assert_eq!(snapshot.playhead_x_px, reference.playhead_x_px);
    assert_eq!(snapshot.work_range_x_px, reference.work_range_x_px);
    assert_eq!(snapshot.loop_range_x_px, reference.loop_range_x_px);
    assert_eq!(snapshot.loop_selection_x_px, reference.loop_selection_x_px);
    assert_eq!(snapshot.loop_enabled, reference.loop_enabled);
    assert_eq!(snapshot.snap_guides_px, reference.snap_guides_px);
    assert_eq!(snapshot.value_snap_guide_px, reference.value_snap_guide_px);
    assert_eq!(snapshot.ghost_keys, reference.ghost_keys);
    assert_eq!(snapshot.selection_rect, reference.selection_rect);
    assert_eq!(snapshot.retime_cage_px, reference.retime_cage_px);
    assert_eq!(snapshot.ripple_ghosts_px, reference.ripple_ghosts_px);
}

#[test]
fn outliner_rows_include_inherited_locks_and_reuse_storage() {
    let mut doc = setup(110);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        group,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    let (track, _) = add_curve(&mut doc, Some(group), [key(90, 0.)]);
    for _ in 0..4 {
        clip_track(&mut doc);
    }
    let mut view = session(1);
    view.viewport.canvas_px.1 = 76.;
    let mut rows = Vec::new();
    let metrics =
        project_track_rows(&doc, &view.viewport, &view.overlay_input(), &mut rows).unwrap();
    assert_eq!(metrics.total_rows, 6);
    assert_eq!(metrics.content_height_px, 144.);
    assert_eq!(metrics.max_scroll_y_px, 96.);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].locked && rows[0].effective_locked);
    assert_eq!(rows[1].track_id, track);
    assert!(!rows[1].locked && rows[1].effective_locked);
    let mut snapshot = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut snapshot);
    assert_eq!(snapshot.visible_rows, rows);
    let alloc = allocation_counter::measure(|| {
        for _ in 0..16 {
            assert_eq!(
                project_track_rows(&doc, &view.viewport, &view.overlay_input(), &mut rows).unwrap(),
                metrics
            );
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    assert!(view.scroll_tracks(&doc, 500.).unwrap());
    assert_eq!(view.viewport.scroll_y_px, 96.);
    assert!(!view.clamp_track_scroll(&doc).unwrap());
    assert!(view.scroll_tracks(&doc, f32::NAN).is_err());
    let before = view.revisions();
    assert!(view.toggle_collapsed(&doc, group).unwrap());
    assert_eq!(view.viewport.scroll_y_px, 72.);
    let after = view.revisions();
    assert!(after.visibility > before.visibility && after.viewport > before.viewport);
    assert!(
        view.set_track_filter(
            &doc,
            TrackFilter {
                animated_only: true,
                ..Default::default()
            }
        )
        .unwrap()
    );
    assert_eq!(view.viewport.scroll_y_px, 0.);
    view.viewport.canvas_px.0 = 0.;
    assert!(project_track_rows(&doc, &view.viewport, &view.overlay_input(), &mut rows).is_err());
    assert_eq!(rows.len(), 0);
}

#[test]
fn direct_and_mixed_publications_and_restores_stamp_only_affected_tiers() {
    let mut doc = setup(111);
    assert_eq!(doc.revisions(), DocumentRevisions::default());
    let (track, [id]) = add_curve(&mut doc, None, [key(80, 0.)]);
    assert_eq!(
        doc.revisions(),
        DocumentRevisions {
            structure: 1,
            data: 0,
            timebase: 0
        }
    );
    doc.edit_curve_track(track, |curve| curve.insert_key(key(150, 1.)))
        .unwrap();
    let mut base = doc.timebase().clone();
    base.frame_rate = FrameRate::FPS_25;
    doc.set_timebase(base.clone()).unwrap();
    assert_eq!(
        doc.revisions(),
        DocumentRevisions {
            structure: 1,
            data: 2,
            timebase: 3
        }
    );
    doc.set_track_properties(
        track,
        TrackProperties {
            name: "changed".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        doc.revisions(),
        DocumentRevisions {
            structure: 4,
            data: 2,
            timebase: 3
        }
    );
    let mut history = HistoryStack::default();
    base.frame_rate = FrameRate::FPS_120;
    for (ops, mask) in [
        (
            vec![EditOp::UpdateCurveKey {
                track,
                id,
                key: key(80, 2.),
            }],
            (false, true, false),
        ),
        (
            vec![EditOp::SetTrackProperties {
                track,
                properties: TrackProperties::default(),
            }],
            (true, false, false),
        ),
        (
            vec![EditOp::SetTimebase {
                timebase: base.clone(),
            }],
            (false, false, true),
        ),
        (
            vec![
                EditOp::InsertCurveKey {
                    track,
                    key: key(160, 1.),
                },
                EditOp::AddTrack {
                    parent: None,
                    kind: TrackKind::Group,
                },
                EditOp::SetTimebase {
                    timebase: crate::Timebase::default(),
                },
            ],
            (true, true, true),
        ),
    ] {
        let prior = doc.revisions();
        let delta = EditDelta::new(&doc, ops);
        let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        history.record(applied, "change").unwrap();
        for step in 0..3 {
            if step == 1 {
                history.undo(&mut doc).unwrap().unwrap();
            }
            if step == 2 {
                history.redo(&mut doc).unwrap().unwrap();
            }
            let rev = doc.publish_rev();
            assert_eq!(
                doc.revisions(),
                DocumentRevisions {
                    structure: if mask.0 { rev } else { prior.structure },
                    data: if mask.1 { rev } else { prior.data },
                    timebase: if mask.2 { rev } else { prior.timebase }
                }
            );
        }
    }
    assert_eq!(doc.clone().revisions(), doc.revisions());
}

#[test]
fn incremental_matches_reference_during_direct_changes_preview_publication_and_errors() {
    let mut doc = setup(112);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let row = clip_track(&mut doc);
    clip(&mut doc, row, 200, 270);
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    let mut snapshot = TimelineViewSnapshot::default();
    assert!(check_projection(&mut doc, &view, &mut snapshot).rows);
    assert_eq!(
        check_projection(&mut doc, &view, &mut snapshot),
        UpdatedLayers::default()
    );
    let first = view.revisions();
    view.selection.keys.push((track, a));
    assert!(check_projection(&mut doc, &view, &mut snapshot).selection);
    view.retime_cage_enabled = true;
    view.selection.keys.push((track, b));
    check_projection(&mut doc, &view, &mut snapshot);
    assert!(snapshot.retime_cage_px.is_some());
    view.selection.keys.pop();
    check_projection(&mut doc, &view, &mut snapshot);
    assert!(snapshot.retime_cage_px.is_none());
    view.selection.keys[0] = (track, b);
    assert!(check_projection(&mut doc, &view, &mut snapshot).selection);
    assert!(view.revisions().selection > first.selection);
    view.viewport.scroll_y_px = 9.;
    assert!(check_projection(&mut doc, &view, &mut snapshot).rows);
    view.viewport.pan_x(17.).unwrap();
    assert!(check_projection(&mut doc, &view, &mut snapshot).ruler);
    view.track_filter.name_query = "xxx".into();
    check_projection(&mut doc, &view, &mut snapshot);
    view.track_filter.name_query.clear();
    view.viewport = viewport();
    view.playback_mut().set_loop_range(Some(range(20, 360)));
    assert!(check_projection(&mut doc, &view, &mut snapshot).overlay);
    view.handle_input(&mut doc, motion((80., 40.))).unwrap();
    assert!(check_projection(&mut doc, &view, &mut snapshot).hover);
    let lease = begin_immediate(&mut view, &mut doc, (80., 40.));
    check_projection(&mut doc, &view, &mut snapshot);
    view.handle_input(&mut doc, motion((100., 40.))).unwrap();
    check_projection(&mut doc, &view, &mut snapshot);
    let mut peer = session(2);
    peer.follow_active_preview = true;
    let mut other = TimelineViewSnapshot::default();
    check_projection(&mut doc, &peer, &mut other);
    assert_eq!(snapshot.identity, other.identity);
    assert_ne!(snapshot.view_stamp, other.view_stamp);
    let mut history = HistoryStack::default();
    let out = view
        .handle_input_uncontrolled(&mut doc, &mut history, up((100., 40.)))
        .unwrap();
    assert!(out.changes.document_changed);
    assert!(doc.validate_lease(lease).is_err());
    check_projection(&mut doc, &view, &mut snapshot);
    #[cfg(feature = "nle")]
    {
        view.handle_input(&mut doc, down((225., 64.), Modifiers::default()))
            .unwrap();
        let moved = view.handle_input(&mut doc, motion((240., 64.))).unwrap();
        assert!(moved.changes.overlay_changed);
        assert!(
            view.handle_input(&mut doc, motion((240., 64.)))
                .unwrap()
                .changes
                .is_empty()
        );
        check_projection(&mut doc, &view, &mut snapshot);
        let mut out = view.handle_input(&mut doc, up((240., 64.))).unwrap();
        assert!(out.nle_plan().is_some() && !out.changes.document_changed);
        view.apply_input_outcome(&mut doc, &mut history, &mut out)
            .unwrap()
            .unwrap();
        assert!(out.changes.document_changed);
        assert!(!out.changes.preview_changed);
        check_projection(&mut doc, &view, &mut snapshot);
    }
    let lease = begin_immediate(&mut view, &mut doc, (100., 40.));
    check_projection(&mut doc, &view, &mut snapshot);
    doc.cancel_lease(lease).unwrap();
    assert!(update_view_snapshot(&mut doc, &view, &mut snapshot).is_err());
    assert!(snapshot.identity.is_none() && snapshot.view_stamp.is_none());
    assert_eq!(snapshot.visible_rows.len(), 0);
    view.sync_document(&mut doc).unwrap();
    check_projection(&mut doc, &view, &mut snapshot);
    view.viewport.time_spanned = f64::NAN;
    assert!(update_view_snapshot(&mut doc, &view, &mut snapshot).is_err());
    assert!(snapshot.identity.is_none() && snapshot.view_stamp.is_none());
    assert_eq!(snapshot.ruler_ticks.len(), 0);
}

#[test]
fn pure_playback_keeps_dense_geometry_and_cage_and_allocates_nothing() {
    let mut doc = setup(113);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let mut dense = CurveTrack::default();
    for i in 0..4000 {
        dense.insert_key(key(i, libm::sin(i as f64))).unwrap();
    }
    doc.add_track(None, TrackKind::Curve(dense)).unwrap();
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    view.viewport.time_spanned = 4000.;
    view.retime_cage_enabled = true;
    view.selection.keys.extend([(track, a), (track, b)]);
    view.sync_document(&mut doc).unwrap();
    let mut snapshot = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut snapshot);
    assert_ne!(snapshot.m4_strips.len(), 0);
    let before = view.revisions();
    let points = snapshot.m4_points.as_ptr();
    view.playback_mut().play();
    let alloc = allocation_counter::measure(|| {
        for _ in 0..64 {
            let out = view
                .handle_input(&mut doc, TimelineInput::TickDt(real(3)))
                .unwrap();
            assert!(out.changes.playhead_changed && !out.changes.overlay_changed);
            assert_eq!(
                update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap(),
                UpdatedLayers {
                    playhead: true,
                    ..Default::default()
                }
            );
            assert_eq!(snapshot.m4_points.as_ptr(), points);
        }
    });
    assert_eq!((alloc.count_total, alloc.bytes_total), (0, 0));
    assert_eq!(
        view.revisions(),
        crate::view::ViewRevisions {
            playhead: before.playhead + 64,
            ..before
        }
    );
    assert_eq!(
        check_projection(&mut doc, &view, &mut snapshot),
        UpdatedLayers::default()
    );
}

#[test]
fn no_op_move_in_a_mixed_edit_keeps_structure_watermark_through_restore() {
    let mut doc = setup(117);
    let (track, _) = add_curve(&mut doc, None, [key(80, 0.)]);
    let structure = doc.revisions().structure;
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::MoveTrack {
                track,
                parent: None,
                insert_before: None,
            },
            EditOp::InsertCurveKey {
                track,
                key: key(100, 1.),
            },
        ],
    );
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    let mut history = HistoryStack::default();
    history.record(applied, "add key").unwrap();
    assert_eq!(doc.revisions().structure, structure);
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        doc.revisions(),
        DocumentRevisions {
            structure,
            data: doc.publish_rev(),
            timebase: 0
        }
    );
}

proptest::proptest! {
    #[test]
    fn repeated_public_edits_and_playback_preserve_projection_parity(
        events in proptest::collection::vec(0_u8..10, 1..32)
    ) {
        let mut doc = setup(118);
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let (track, [a, b]) = add_curve(&mut doc, Some(group), [key(80, 0.0), key(140, 1.0)]);
        let mut view = session(1);
        view.selection.keys.push((track, a));
        let mut snapshot = TimelineViewSnapshot::default();
        for event in events {
            let before = view.revisions();
            match event {
                0 => view.viewport.pan_x(3.0).unwrap(),
                1 => view.viewport.scroll_y_px += 1.0,
                2 => view.selection.keys[0] = (track, a),
                3 => view.selection.keys[0] = (track, b),
                4 => view.track_filter.selected_only = !view.track_filter.selected_only,
                5 => { view.toggle_collapsed(&doc, group).unwrap(); }
                6 => view.follow_active_preview = !view.follow_active_preview,
                7 => view.viewport.mode = ViewMode::Split {
                    split_ratio: 0.5, y_mode: YAxisMode::Normalized,
                },
                8 => view.playback_mut().set_loop_range(Some(range(50, 150))),
                _ => { let tick = view.playback().playhead().floor_tick().0 + 3; view.playback_mut().seek(real(tick)); },
            }
            check_projection(&mut doc, &view, &mut snapshot);
            let after = view.revisions();
            proptest::prop_assert!(after.viewport >= before.viewport);
            proptest::prop_assert!(after.selection >= before.selection);
            proptest::prop_assert!(after.visibility >= before.visibility);
            proptest::prop_assert!(after.playhead >= before.playhead);
            proptest::prop_assert!(after.overlay >= before.overlay);
        }
    }
}

#[test]
fn incremental_projection_accepts_unbound_and_clears_foreign_instances() {
    let mut doc = setup(137);
    add_curve(&mut doc, None, [key(80, 1.)]);
    let mut foreign = doc.clone();
    let mut view = session(1);
    let mut snapshot = TimelineViewSnapshot::default();
    update_view_snapshot(&mut foreign, &view, &mut snapshot).unwrap();
    view.sync_document(&mut doc).unwrap();
    for other in [&mut foreign, &mut setup(138)] {
        update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
        assert!(snapshot.identity.is_some());
        let err = update_view_snapshot(other, &view, &mut snapshot).unwrap_err();
        if doc.doc_id() == other.doc_id() {
            assert!(matches!(err, crate::CoreError::InstanceMismatch { .. }));
        } else {
            assert!(matches!(err, crate::CoreError::DocumentMismatch { .. }));
        }
        assert!(snapshot.identity.is_none() && snapshot.view_stamp.is_none());
        assert!(snapshot.visible_rows.is_empty() && snapshot.dopesheet_keys.is_empty());
    }
}

use crate::view::{
    ProjectionDamage as Damage, update_view_snapshot_detailed, update_view_snapshot_with_changes,
};

#[track_caller]
fn expect_update(
    doc: &mut TimelineDoc,
    view: &TimelineSession,
    out: &mut TimelineViewSnapshot,
    layers: UpdatedLayers,
    damage: &[Damage],
    warmed: bool,
) {
    let allocations = allocation_counter::measure(|| {
        let update = update_view_snapshot_detailed(doc, view, out).unwrap();
        assert_eq!(update.layers, layers);
        assert_eq!(update.damage, damage);
        assert!(!update.full_rebuild);
    });
    if warmed {
        assert_eq!(allocations.bytes_total, 0);
    }
    assert_reference(doc, view, out);
}

#[test]
fn layer_damage_and_allocations_follow_independent_dependencies() {
    let mut doc = setup(501);
    let (track, [a, _]) = add_curve(&mut doc, None, [key(80, 0.), key(170, 1.)]);
    let clips = clip_track(&mut doc);
    clip(&mut doc, clips, 120, 160);
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let overlay = UpdatedLayers {
        overlay: true,
        ..Default::default()
    };
    let style = UpdatedLayers {
        selection: true,
        controls: true,
        ..Default::default()
    };
    let hover = UpdatedLayers {
        hover: true,
        ..Default::default()
    };
    for pass in 0..3 {
        let warmed = pass != 0;
        view.playback_mut().seek(real(300 + pass));
        expect_update(
            &mut doc,
            &view,
            &mut out,
            UpdatedLayers {
                playhead: true,
                ..Default::default()
            },
            &[Damage::Playhead],
            warmed,
        );
        for point in [(80., 40.), (140., 64.), (240., 90.)] {
            view.handle_input(&mut doc, motion(point)).unwrap();
            expect_update(
                &mut doc,
                &view,
                &mut out,
                UpdatedLayers {
                    controls: point.0 < 240.,
                    ..hover
                },
                &[Damage::Styles],
                warmed,
            );
        }
        view.selection.keys.push((track, a));
        expect_update(&mut doc, &view, &mut out, style, &[Damage::Styles], warmed);
        view.selection.keys.clear();
        expect_update(&mut doc, &view, &mut out, style, &[Damage::Styles], warmed);
        view.set_loop_range(Some(range(60, 200)));
        expect_update(
            &mut doc,
            &view,
            &mut out,
            overlay,
            &[Damage::Overlay],
            warmed,
        );
        view.set_loop_enabled(false);
        assert_eq!(view.loop_selection(), Some(range(60, 200)));
        expect_update(
            &mut doc,
            &view,
            &mut out,
            overlay,
            &[Damage::Overlay],
            warmed,
        );
        view.handle_input(&mut doc, down((240., 90.), Modifiers::default()))
            .unwrap();
        for (idx, p) in [(250., 95.), (260., 98.)].into_iter().enumerate() {
            view.handle_input(&mut doc, motion(p)).unwrap();
            expect_update(
                &mut doc,
                &view,
                &mut out,
                UpdatedLayers {
                    hover: idx == 0,
                    ..overlay
                },
                &[Damage::Overlay],
                warmed,
            );
        }
        view.handle_input(&mut doc, up((260., 98.))).unwrap();
        expect_update(
            &mut doc,
            &view,
            &mut out,
            UpdatedLayers {
                hover: true,
                ..overlay
            },
            &[Damage::Overlay],
            warmed,
        );
        for scroll in [7., 0.] {
            view.viewport.scroll_y_px = scroll;
            expect_update(
                &mut doc,
                &view,
                &mut out,
                UpdatedLayers {
                    rows: true,
                    geometry: true,
                    ..overlay
                },
                &[Damage::Rows, Damage::StorageRebased, Damage::Overlay],
                warmed,
            );
        }
        let saved = view.viewport;
        for step in 0..3 {
            match step {
                0 => view.viewport.pan_x(10.).unwrap(),
                1 => view.viewport.zoom_x_at(80., 1.2, 1., 10000.).unwrap(),
                _ => view.viewport = saved,
            }
            expect_update(
                &mut doc,
                &view,
                &mut out,
                UpdatedLayers {
                    ruler: true,
                    geometry: true,
                    curves: true,
                    playhead: true,
                    ..overlay
                },
                &[
                    Damage::Transform,
                    Damage::StorageRebased,
                    Damage::Overlay,
                    Damage::Playhead,
                ],
                warmed,
            );
        }
    }
}

#[test]
fn committed_peer_refreshes_identity_while_follower_reprojects_only_leased_tracks() {
    let mut doc = setup(502);
    let (track, [id, _]) = add_curve(&mut doc, None, [key(100, 0.), key(200, 2.)]);
    add_curve(&mut doc, None, [key(50, 1.), key(210, -1.)]);
    let mut owner = session(1);
    let mut reader = session(2);
    reader.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Normalized,
    };
    let mut follower = session(3);
    follower.viewport = reader.viewport;
    follower.follow_active_preview = true;
    let mut committed = TimelineViewSnapshot::default();
    let mut live = TimelineViewSnapshot::default();
    check_projection(&mut doc, &reader, &mut committed);
    check_projection(&mut doc, &follower, &mut live);
    owner
        .handle_input(&mut doc, down((100., 40.), Modifiers::default()))
        .unwrap();
    assert_eq!(owner.selection.keys, [(track, id)]);
    assert_eq!(owner.profile.drag_threshold_px, 4.);
    owner.handle_input(&mut doc, motion((103., 40.))).unwrap();
    assert!(doc.preview().active_lease().is_none());
    for (i, p) in [104., 105., 110., 120., 200., 110.].into_iter().enumerate() {
        owner.handle_input(&mut doc, motion((p, 40.))).unwrap();
        assert!(doc.preview().change_scope().is_some());
        expect_update(
            &mut doc,
            &reader,
            &mut committed,
            UpdatedLayers::default(),
            &[],
            true,
        );
        assert_eq!(committed.identity.unwrap().preview_seq, doc.preview_seq());
        // Colliding at x=200 and separating back at x=110 changes flat primitive counts (rebases storage).
        let expected_damage: &[Damage] = if i == 4 || i == 5 {
            &[Damage::Track(track), Damage::StorageRebased]
        } else {
            &[Damage::Track(track)]
        };
        expect_update(
            &mut doc,
            &follower,
            &mut live,
            UpdatedLayers {
                geometry: true,
                curves: true,
                ..Default::default()
            },
            expected_damage,
            i > 1,
        );
    }
    owner.cancel_gesture(&mut doc).unwrap();
    expect_update(
        &mut doc,
        &reader,
        &mut committed,
        UpdatedLayers::default(),
        &[],
        true,
    );
    expect_update(
        &mut doc,
        &follower,
        &mut live,
        UpdatedLayers {
            geometry: true,
            curves: true,
            ..Default::default()
        },
        &[Damage::Track(track)],
        true,
    );
    assert_eq!(live.identity, committed.identity);
}

#[test]
fn pending_click_and_stale_press_never_lease_or_publish() {
    let mut doc = setup(503);
    let (track, [id]) = add_curve(&mut doc, None, [key(80, 1.)]);
    let mut view = session(1);
    for stage in 0..3 {
        view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
            .unwrap();
        assert!(doc.preview().active_lease().is_none());
        assert_eq!(view.selection.keys, [(track, id)]);
        match stage {
            0 => {
                view.handle_input(&mut doc, up((80., 40.))).unwrap();
            }
            1 => {
                view.selection.keys.clear();
            }
            _ => {
                clip_track(&mut doc);
            }
        }
        view.handle_input(&mut doc, motion((115., 40.))).unwrap();
        assert!(doc.preview().active_lease().is_none());
        assert_eq!(view.captured_button(), None);
        assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(80)]);
    }
}

#[test]
fn publication_damage_matches_oracle_after_rename_edit_history_and_collapse() {
    let mut doc = setup(504);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (track, [a, _]) = add_curve(&mut doc, Some(group), [key(80, 1.), key(160, 0.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Normalized,
    };
    let mut out = TimelineViewSnapshot::default();
    let mut history = HistoryStack::default();
    check_projection(&mut doc, &view, &mut out);
    for i in 0..8 {
        let receipt = match i {
            2 | 4 => history.undo(&mut doc).unwrap().unwrap(),
            3 | 5 => history.redo(&mut doc).unwrap().unwrap(),
            _ => {
                if i == 7 {
                    view.track_filter.name_query = "match".into();
                    check_projection(&mut doc, &view, &mut out);
                }
                let op = if i == 1 {
                    EditOp::UpdateCurveKey {
                        track,
                        id: a,
                        key: key(93, 2.),
                    }
                } else {
                    EditOp::SetTrackProperties {
                        track,
                        properties: TrackProperties {
                            name: match i {
                                0 => "first",
                                6 => "match",
                                _ => "hidden",
                            }
                            .into(),
                            ..Default::default()
                        },
                    }
                };
                let delta = EditDelta::new(&doc, vec![op]);
                let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
                let receipt = applied.receipt.clone();
                history.record(applied, "Edit").unwrap();
                receipt
            }
        };
        view.sync_document(&mut doc).unwrap();
        let alloc = allocation_counter::measure(|| {
            let update = update_view_snapshot_with_changes(
                &mut doc,
                &view,
                &mut out,
                [receipt.change_scope()],
            )
            .unwrap();
            assert!(!update.full_rebuild && !update.layers.ruler && !update.layers.playhead);
            assert!(update.layers.rows);
            if i == 0 || i == 6 {
                assert_eq!(
                    update.layers,
                    UpdatedLayers {
                        rows: true,
                        ..Default::default()
                    }
                );
                assert_eq!(update.damage, [Damage::Rows]);
            } else {
                assert!(update.layers.geometry && update.layers.curves);
            }
        });
        if i >= 3 {
            assert_eq!(alloc.bytes_total, 0);
        }
        assert_reference(&mut doc, &view, &out);
    }
    view.track_filter.name_query.clear();
    check_projection(&mut doc, &view, &mut out);
    for _ in 0..4 {
        view.toggle_collapsed(&doc, group).unwrap();
        expect_update(
            &mut doc,
            &view,
            &mut out,
            UpdatedLayers {
                rows: true,
                geometry: true,
                curves: true,
                ..Default::default()
            },
            &[Damage::Rows, Damage::Layout, Damage::StorageRebased],
            true,
        );
    }
}

#[test]
fn missing_publication_prefix_rebuilds_all_layers_without_allocating() {
    let mut doc = setup(516);
    let (track, [id, _]) = add_curve(&mut doc, None, [key(80, 1.), key(160, 0.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Normalized,
    };
    let mut out = TimelineViewSnapshot::default();
    let all = check_projection(&mut doc, &view, &mut out);
    // Simulate a pane whose first receipt has already fallen out of the log.
    for tick in [90, 105, 120] {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::UpdateCurveKey {
                track,
                id,
                key: key(tick, 2.),
            }],
        );
        let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        if tick != 90 {
            view.sync_document(&mut doc).unwrap();
            let alloc = allocation_counter::measure(|| {
                let update = update_view_snapshot_with_changes(
                    &mut doc,
                    &view,
                    &mut out,
                    [applied.receipt.change_scope()],
                )
                .unwrap();
                assert_eq!(update.full_rebuild, tick == 105);
                if update.full_rebuild {
                    assert_eq!(update.layers, all);
                    assert_eq!(update.damage, [Damage::FullRebuild]);
                } else {
                    assert_eq!(update.damage, [Damage::Rows, Damage::Track(track)]);
                }
            });
            if tick == 105 {
                assert_eq!(alloc.bytes_total, 0);
            }
            assert_reference(&mut doc, &view, &out);
        }
    }
}

#[test]
fn normalized_handles_and_value_drag_match_the_oracle_without_allocating() {
    let mut doc = setup(514);
    let mut center = key(100, 2.);
    center.tangent.interpolation = Interpolation::CubicBezier;
    center.tangent.out_dt = 10.;
    center.tangent.out_dv = 0.5;
    let (track, [_, id, _]) = add_curve(&mut doc, None, [key(60, 0.), center, key(140, 4.)]);
    add_curve(&mut doc, None, [key(250, -1.), key(300, 1.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    for i in 0..4 {
        view.selection.keys.push((track, id));
        expect_update(
            &mut doc,
            &view,
            &mut out,
            UpdatedLayers {
                selection: true,
                controls: true,
                ..Default::default()
            },
            &[Damage::Styles, Damage::Handles(track)],
            i > 1,
        );
        view.selection.keys.clear();
        expect_update(
            &mut doc,
            &view,
            &mut out,
            UpdatedLayers {
                selection: true,
                controls: true,
                ..Default::default()
            },
            &[Damage::Styles, Damage::Handles(track)],
            i > 1,
        );
    }
    view.selection.keys.push((track, id));
    check_projection(&mut doc, &view, &mut out);
    for origin in [(110., 122.5), (100., 154.)] {
        view.handle_input(&mut doc, down(origin, Modifiers::default()))
            .unwrap();
        for (index, dy) in [5., 10., 15., 20.].into_iter().enumerate() {
            view.handle_input(&mut doc, motion((origin.0, origin.1 - dy)))
                .unwrap();
            assert!(doc.preview().change_scope().is_some());
            if index == 0 {
                check_projection(&mut doc, &view, &mut out);
            } else {
                expect_update(
                    &mut doc,
                    &view,
                    &mut out,
                    UpdatedLayers {
                        geometry: true,
                        curves: true,
                        selection: true,
                        controls: true,
                        ..Default::default()
                    },
                    &[Damage::Track(track)],
                    dy >= 15.,
                );
            }
        }
        view.cancel_gesture(&mut doc).unwrap();
        check_projection(&mut doc, &view, &mut out);
    }
}

#[test]
fn graph_hit_uses_the_collision_survivor_at_the_rendered_knot() {
    let mut doc = setup(515);
    let (track, [first, second]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 0.)]);
    let lease = doc
        .begin_lease(
            SessionId(2),
            &[track],
            crate::model::preview::KeyCollisionPolicy::KeepExisting,
        )
        .unwrap();
    doc.update_lease_curve(lease, track, |point| {
        Ok(CurveKey {
            tick: Tick(140),
            ..point.begin
        })
    })
    .unwrap();
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.follow_active_preview = true;
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.graph_keys.len(), 1);
    let knot = out.graph_keys[0];
    assert_eq!(knot.key_id, second);
    assert_ne!(knot.key_id, first);
    let crate::interaction::HitTarget::Key { keys, .. } =
        view.hit_test(&doc, (knot.position_px[0], knot.position_px[1]))
    else {
        panic!("missing survivor")
    };
    assert_eq!(keys.primary, second);
    assert_eq!(keys.companion_count, 0);
}

#[cfg(feature = "nle")]
#[test]
fn ghost_and_snap_guide_motion_only_damage_overlays() {
    let mut doc = setup(516);
    let row = clip_track(&mut doc);
    clip(&mut doc, row, 60, 140);
    add_curve(&mut doc, None, [key(100, 0.), key(130, 1.)]);
    let mut view = session(1);
    view.snap_config.enabled_time = true;
    view.snap_config.snap_frame_grid = false;
    let mut out = TimelineViewSnapshot::default();
    view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
        .unwrap();
    check_projection(&mut doc, &view, &mut out);
    for (index, x) in [120., 150., 120., 150.].into_iter().enumerate() {
        view.handle_input(&mut doc, motion((x, 40.))).unwrap();
        expect_update(
            &mut doc,
            &view,
            &mut out,
            UpdatedLayers {
                overlay: true,
                ..Default::default()
            },
            &[Damage::Overlay],
            index > 0,
        );
        assert_eq!(out.snap_guides_px.len(), 1);
        assert_eq!(out.ripple_ghosts_px.len(), 1);
    }
}

#[test]
fn live_reflow_and_marker_commits_refresh_only_affected_rows() {
    use crate::model::{Marker, MarkerTrack};
    let mut doc = setup(520);
    let track = clip_track(&mut doc);
    clip(&mut doc, track, 80, 160);
    let other = clip_track(&mut doc);
    clip(&mut doc, other, 100, 220);
    let marker_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let mut view = session(1);
    view.ripple_options.preview = crate::nle::RipplePreviewMode::LiveReflow;
    let mut out = TimelineViewSnapshot::default();
    view.handle_input(&mut doc, down((100., 40.), Modifiers::default()))
        .unwrap();
    check_projection(&mut doc, &view, &mut out);
    #[cfg(feature = "nle")]
    {
        for (i, x) in [115., 135., 100., 145.].into_iter().enumerate() {
            view.handle_input(&mut doc, motion((x, 40.))).unwrap();
            expect_update(
                &mut doc,
                &view,
                &mut out,
                UpdatedLayers {
                    geometry: true,
                    selection: true,
                    overlay: true,
                    ..Default::default()
                },
                &[Damage::Track(track), Damage::Overlay],
                i > 0,
            );
        }
        view.cancel_gesture(&mut doc).unwrap();
    }
    check_projection(&mut doc, &view, &mut out);
    let mut history = HistoryStack::default();
    for i in 0..4 {
        let op = EditOp::AddMarker {
            track: marker_track,
            marker: Marker::new(range(20 + i, 20 + i), PayloadId(1), "cue".into()),
        };
        let delta = EditDelta::new(&doc, vec![op]);
        let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        let receipt = applied.receipt.clone();
        history.record(applied, "Marker").unwrap();
        view.sync_document(&mut doc).unwrap();
        let update =
            update_view_snapshot_with_changes(&mut doc, &view, &mut out, [receipt.change_scope()])
                .unwrap();
        assert_eq!(
            update.layers,
            UpdatedLayers {
                geometry: true,
                selection: true,
                rows: true,
                ..Default::default()
            }
        );
        assert_eq!(
            update.damage,
            [
                Damage::Rows,
                Damage::Track(marker_track),
                Damage::StorageRebased
            ]
        );
        assert_reference(&mut doc, &view, &out);
    }
}

#[test]
fn profile_commands_live_modifiers_and_visibility_scopes_are_observed() {
    use crate::interaction::{
        ArrowStepMode, DragModifier, PlayheadHitMode, SnapTrackScope, TimelineCommand,
    };
    let mut doc = setup(521);
    let (track, [id, _]) = add_curve(&mut doc, None, [key(80, 0.), key(150, 1.)]);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    add_curve(&mut doc, Some(group), [key(105, 0.)]);
    let mut view = session(1);
    view.toggle_collapsed(&doc, group).unwrap();
    view.playback_mut().seek(real(80));
    view.profile.arrow_step_mode = ArrowStepMode::NextKey;
    view.execute_command(&mut doc, TimelineCommand::StepForward)
        .unwrap();
    assert_eq!(view.playback().playhead(), real(150));
    view.profile.arrow_step_mode = ArrowStepMode::Tick(Tick(70));
    view.handle_input(
        &mut doc,
        TimelineInput::KeyDown {
            key: TimelineKey::Left,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.playback().playhead(), real(80));
    assert!(matches!(
        view.hit_test(&doc, (80., 40.)),
        crate::interaction::HitTarget::Key { .. }
    ));
    view.profile.playhead_hit_mode = PlayheadHitMode::GlobalPriority;
    assert_eq!(
        view.hit_test(&doc, (80., 40.)),
        crate::interaction::HitTarget::Playhead
    );
    view.profile.playhead_hit_mode = PlayheadHitMode::RulerOnly;
    view.profile.disable_snap = DragModifier::Alt;
    view.profile.fine_drag = DragModifier::Ctrl;
    view.profile.fine_drag_scale = 0.5;
    view.snap_config.enabled_time = true;
    view.snap_config.snap_playhead = false;
    view.snap_config.snap_frame_grid = false;
    view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
        .unwrap();
    for (scope, mods, expected) in [
        (SnapTrackScope::FilteredTree, Modifiers::default(), 104),
        (SnapTrackScope::AllTracks, Modifiers::default(), 105),
        (
            SnapTrackScope::AllTracks,
            Modifiers {
                alt: true,
                ..Default::default()
            },
            104,
        ),
        (
            SnapTrackScope::AllTracks,
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
            92,
        ),
    ] {
        view.profile.snap_scope = scope;
        view.handle_input(
            &mut doc,
            TimelineInput::PointerMove {
                pointer_px: (104., 40.),
                modifiers: mods,
            },
        )
        .unwrap();
        let keys = preview_keys(&doc, track, view.read_view());
        assert_eq!(keys[0].0, id);
        assert_eq!(keys[0].1.tick, Tick(expected));
    }
    view.execute_command(&mut doc, TimelineCommand::Cancel)
        .unwrap();
    assert!(doc.preview().active_lease().is_none());
}

#[test]
fn incremental_warp_and_cyclic_edits_preserve_other_tracks_and_normalization() {
    use crate::curve::{CurveModifier, Extrapolation};
    use crate::model::{ClipLoopMode, ClipTimeWarp, UnitTag};
    let mut doc = setup(522);
    let (warp, [_, mid, _]) = add_curve(&mut doc, None, [key(0, 0.), key(40, 130.), key(80, 0.)]);
    let row = clip_track(&mut doc);
    let mut clip = Clip::new(range(0, 80), Tick(1000), FrameRate::FPS_24, PayloadId(1)).unwrap();
    clip.available_range = Some(range(1000, 1100));
    clip.loop_mode = ClipLoopMode::Loop;
    clip.time_warp = ClipTimeWarp::Curve(crate::ScalarCurveRef(warp));
    doc.add_clip(row, clip).unwrap();
    let mut cyclic = CurveTrack::default();
    cyclic.post_extrapolation = Extrapolation::CycleWithOffset;
    cyclic.insert_key(key(10, 0.)).unwrap();
    let last = cyclic.insert_key(key(50, 1.)).unwrap();
    let cycle = doc.add_track(None, TrackKind::Curve(cyclic)).unwrap();
    doc.set_track_properties(
        cycle,
        TrackProperties {
            unit: UnitTag::Meters,
            ..Default::default()
        },
    )
    .unwrap();
    let mut modified = CurveTrack::default();
    modified.insert_key(key(0, 0.)).unwrap();
    let end = modified.insert_key(key(90, 3.)).unwrap();
    modified
        .add_modifier(CurveModifier::Stepped {
            step_ticks: Tick(5),
            offset_ticks: Tick(0),
            range: None,
        })
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(modified)).unwrap();
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::GroupedByUnit,
    };
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.y_axis_info.effective_mode, YAxisMode::Normalized);
    for n in 0..4 {
        for (owner, id, tick, value) in [
            (warp, mid, 40, 210.),
            (cycle, last, 50, 2.),
            (track, end, 90, 7.),
        ] {
            let delta = EditDelta::new(
                &doc,
                vec![EditOp::UpdateCurveKey {
                    track: owner,
                    id,
                    key: key(tick, value + f64::from(n)),
                }],
            );
            let receipt = apply_delta(&mut doc, &delta)
                .unwrap()
                .into_inner()
                .unwrap()
                .receipt;
            view.sync_document(&mut doc).unwrap();
            let alloc = allocation_counter::measure(|| {
                let update = update_view_snapshot_with_changes(
                    &mut doc,
                    &view,
                    &mut out,
                    [receipt.change_scope()],
                )
                .unwrap();
                assert!(update.layers.curves && update.layers.geometry && !update.layers.ruler);
                assert!(update.damage.contains(&Damage::Track(owner)));
                if owner == warp {
                    assert!(update.damage.contains(&Damage::Track(row)));
                }
            });
            if n > 1 {
                assert_eq!(alloc.bytes_total, 0);
            }
            assert_reference(&mut doc, &view, &out);
        }
    }
}

#[test]
fn dropping_the_graph_invalidates_retained_curves() {
    let mut doc = setup(620);
    add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let mut view = session(1);
    let mut out = TimelineViewSnapshot::default();
    for mode in [
        ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ViewMode::Split {
            split_ratio: 0.5,
            y_mode: YAxisMode::Raw,
        },
    ] {
        view.viewport.mode = mode;
        check_projection(&mut doc, &view, &mut out);
        assert_eq!(out.graph_keys.len(), 2);
        view.viewport.mode = ViewMode::DopeSheet;
        assert!(check_projection(&mut doc, &view, &mut out).curves);
        assert!(out.damage().contains(&Damage::Transform));
        assert_eq!(out.graph_keys.len(), 0);
    }
}

#[test]
fn clipped_crossfade_carries_full_phase_direction_and_local_offset() {
    use crate::{FadeCurve, FadeEnvelope, TransitionEnvelope, model::ClipPlacementPolicy};
    let mut doc = setup(621);
    let lane = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = clip(&mut doc, lane, 0, 100);
    let b = clip(&mut doc, lane, 50, 150);
    let id = doc.crossfade(lane, a, b).unwrap().id;
    let envelope = TransitionEnvelope {
        rising_clip: a,
        phase: FadeEnvelope {
            start: Tick(-3),
            duration: Tick(60),
            curve: FadeCurve::Linear,
        },
    };
    doc.set_transition_envelope(id, envelope).unwrap();
    let mut view = session(1);
    let mut out = TimelineViewSnapshot::default();
    for start in [0, 65] {
        view.viewport.time_min = real(start);
        check_projection(&mut doc, &view, &mut out);
        let edge = out.crossfades[0];
        assert_eq!(edge.envelope, envelope);
        assert_eq!(edge.visible_offset, Tick((start - 50).max(0)));
    }
    let mut edge = out.crossfades[0];
    let start = 1_i64 << 53;
    edge.visible_start_local = TickReal::ZERO;
    edge.visible_end_local = real(start + 1);
    edge.envelope.phase.start = Tick(start);
    edge.envelope.phase.duration = Tick(1);
    for (fraction, expected) in [
        (0., 0.),
        (1., 1.),
        (1.5, 1.),
        (f64::NAN, 0.),
        (f64::INFINITY, 0.),
    ] {
        assert_eq!(
            edge.weight_for_clip(a, fraction).to_bits(),
            f64::to_bits(expected)
        );
    }
    edge.envelope.phase.start = Tick(start / 2);
    assert_eq!(edge.weight_for_clip(a, 0.5).to_bits(), 0.5_f64.to_bits());
}

#[test]
fn row_selection_updates_during_a_horizontal_pan() {
    let mut doc = setup(622);
    let (track, _) = add_curve(&mut doc, None, [key(80, 0.)]);
    let mut view = session(1);
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    view.selection.tracks.push(track);
    view.viewport.time_min = real(10);
    check_projection(&mut doc, &view, &mut out);
    assert!(out.interaction.is_row_selected(0));
}

#[test]
fn unit_change_reprojects_the_cage_on_a_new_grouped_axis() {
    let mut doc = setup(623);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, -1.), key(140, 1.)]);
    let (other, _) = add_curve(&mut doc, None, [key(90, 0.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::GroupedByUnit,
    };
    view.retime_cage_enabled = true;
    view.selection.keys = vec![(track, a), (track, b)];
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let old = out.retime_cage_px.unwrap().y_range_px;
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::SetTrackProperties {
            track: other,
            properties: TrackProperties {
                unit: crate::model::UnitTag::Meters,
                ..Default::default()
            },
        }],
    );
    let receipt = doc
        .apply_owned(delta)
        .unwrap()
        .into_inner()
        .unwrap()
        .receipt;
    view.sync_document(&mut doc).unwrap();
    let update =
        update_view_snapshot_with_changes(&mut doc, &view, &mut out, [receipt.change_scope()])
            .unwrap();
    assert!(update.layers.overlay && !update.full_rebuild);
    assert_eq!(out.y_axis_info.effective_mode, YAxisMode::Normalized);
    assert_ne!(old, out.retime_cage_px.unwrap().y_range_px);
    assert_reference(&mut doc, &view, &out);
}

#[test]
fn marquee_uses_graph_survivors_and_merges_sheet_gesture_keys_once() {
    let mut doc = setup(624);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 0.)]);
    let lease = doc
        .begin_lease(
            SessionId(2),
            &[track],
            crate::model::preview::KeyCollisionPolicy::KeepExisting,
        )
        .unwrap();
    doc.update_lease_curve(lease, track, |k| {
        Ok(CurveKey {
            tick: Tick(140),
            ..k.begin
        })
    })
    .unwrap();
    let mut view = session(1);
    view.follow_active_preview = true;
    for (mode, expected) in [
        (
            ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            vec![(track, b)],
        ),
        (
            ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            vec![(track, a), (track, b)],
        ),
        (ViewMode::DopeSheet, vec![(track, a), (track, b)]),
    ] {
        view.viewport.mode = mode;
        view.selection.keys.clear();
        view.handle_input(&mut doc, down((110., 32.), Modifiers::default()))
            .unwrap();
        view.handle_input(&mut doc, motion((170., 275.))).unwrap();
        assert_eq!(view.selection.keys, expected);
        view.handle_input(&mut doc, up((170., 275.))).unwrap();
    }
}

#[test]
fn retained_layer_revisions_row_ranges_and_metadata_contracts() {
    use crate::model::{Clip, ClipLoopMode, Marker, MarkerTrack};
    let mut doc = setup(625);
    let (curve_a, [ka1, ka2]) = add_curve(&mut doc, None, [key(40, 0.5), key(120, 1.5)]);
    let (curve_b, [kb1]) = add_curve(&mut doc, None, [key(80, -0.5)]);
    let clips_t = clip_track(&mut doc);
    let c1 = clip(&mut doc, clips_t, 50, 150);
    let markers_t = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        markers_t,
        Marker::new(range(60, 90), PayloadId(7), "cue".into()),
    )
    .unwrap();

    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    view.retime_cage_enabled = true;
    let mut out = TimelineViewSnapshot::default();
    let fresh = TimelineViewSnapshot::default();
    assert_ne!(
        out.layer_revisions.snapshot_id,
        fresh.layer_revisions.snapshot_id
    );

    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.row_metrics.total_rows, 4);
    assert_eq!(out.visible_rows.len(), 4);
    for (idx, row) in out.visible_rows.iter().enumerate() {
        assert_eq!(row.row_index, idx as u32);
        assert_eq!(
            row.content_y_px,
            idx as f32 * view.viewport.layout.row_height_px
        );
    }
    assert_eq!(out.row_dopesheet_keys(0).len(), 2);
    assert_eq!(out.row_dopesheet_keys(1).len(), 1);
    assert_eq!(out.row_clips(2).len(), 1);
    assert_eq!(out.row_clips(2)[0].clip_id, c1);
    assert_eq!(out.row_clips(2)[0].row_index, 2);
    assert_eq!(out.row_clips(2)[0].range, range(50, 150));
    assert!(!out.row_clips(2)[0].media_segments_truncated);
    assert_eq!(out.row_markers(3).len(), 1);
    assert_eq!(out.row_markers(3)[0].range, range(60, 90));
    assert_eq!(out.graph_keys[0].tick, Tick(40));
    assert_eq!(out.graph_keys[0].value, 0.5);

    // 1) Playhead-only update bumps ONLY playhead, leaving static_content/non_playhead/storage O(1)-intact and 0 B alloc!
    let before_playhead = out.layer_revisions;
    view.playback_mut().seek(real(100));
    let alloc = allocation_counter::measure(|| {
        update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    });
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(out.layer_revisions.playhead, before_playhead.playhead + 1);
    assert_eq!(
        out.layer_revisions.static_content,
        before_playhead.static_content
    );
    assert_eq!(
        out.layer_revisions.non_playhead,
        before_playhead.non_playhead
    );
    assert_eq!(out.layer_revisions.storage, before_playhead.storage);

    // Row selection changes only interaction data.
    let before_row_sel = out.layer_revisions;
    view.selection.tracks.push(curve_b);
    let update = update_view_snapshot_detailed(&mut doc, &view, &mut out).unwrap();
    assert!(update.layers.selection && !update.layers.rows);
    assert!(!update.damage.contains(&Damage::Rows));
    assert!(out.interaction.is_row_selected(1));
    assert_eq!(out.layer_revisions.rows, before_row_sel.rows);
    assert_eq!(
        out.layer_revisions.static_content,
        before_row_sel.static_content
    );
    assert_eq!(out.layer_revisions.storage, before_row_sel.storage);

    // 3) Retime cage projects exact sheet_y_range_px matching the selected key rows!
    view.selection.keys = vec![(curve_a, ka1), (curve_a, ka2)];
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let cage = out.retime_cage_px.expect("active retime cage");
    assert_eq!(
        cage.sheet_y_range_px,
        Some((
            out.visible_rows[0].row_y_px,
            out.visible_rows[0].row_y_px + out.visible_rows[0].height_px
        ))
    );

    // 4) Adding a key to row 0 rebases row 1's slice ranges cleanly!
    let before_rebase = out.layer_revisions;
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track: curve_a,
            key: key(80, 1.0),
        }],
    );
    let receipt = doc
        .apply_owned(delta)
        .unwrap()
        .into_inner()
        .unwrap()
        .receipt;
    view.sync_document(&mut doc).unwrap();
    let update =
        update_view_snapshot_with_changes(&mut doc, &view, &mut out, [receipt.change_scope()])
            .unwrap();
    assert!(update.damage.contains(&Damage::StorageRebased));
    assert_eq!(out.layer_revisions.storage, before_rebase.storage + 1);
    assert_eq!(out.row_dopesheet_keys(0).len(), 3);
    assert_eq!(out.row_dopesheet_keys(1).len(), 1);
    assert_eq!(out.row_dopesheet_keys(1)[0].key_id, kb1);

    // 5) Anti-ABA: clear() strictly increments every revision (never resets to 0).
    let before_clear = out.layer_revisions;
    out.clear();
    assert!(out.layer_revisions.static_content > before_clear.static_content);
    assert!(out.layer_revisions.non_playhead > before_clear.non_playhead);
    assert!(out.layer_revisions.playhead > before_clear.playhead);
    assert!(out.layer_revisions.storage > before_clear.storage);

    // 6) Media segment truncation flag: exact 64 spans -> false, 65 spans -> true.
    let loop_track = clip_track(&mut doc);
    let mut loop_clip = Clip::new(
        range(0, 640),
        Tick::ZERO,
        crate::FrameRate::default(),
        PayloadId(99),
    )
    .unwrap();
    loop_clip.available_range = Some(range(0, 10));
    loop_clip.loop_mode = ClipLoopMode::Loop;
    let c64 = doc.add_clip(loop_track, loop_clip.clone()).unwrap();
    view.viewport.time_min = real(0);
    view.viewport.time_spanned = 700.0;
    view.sync_document(&mut doc).unwrap();
    check_projection(&mut doc, &view, &mut out);
    let vis64 = out.clips.iter().find(|c| c.clip_id == c64).unwrap();
    assert_eq!(vis64.media_segment_len, 64);
    assert!(!vis64.media_segments_truncated);

    doc.remove_clip(loop_track, c64).unwrap();
    loop_clip.duration = Tick(650);
    let c65 = doc.add_clip(loop_track, loop_clip).unwrap();
    view.sync_document(&mut doc).unwrap();
    check_projection(&mut doc, &view, &mut out);
    let vis65 = out.clips.iter().find(|c| c.clip_id == c65).unwrap();
    assert_eq!(vis65.media_segment_len, 64);
    assert!(vis65.media_segments_truncated);
}

#[test]
fn sheet_cage_tracks_layout_and_equal_bounds_selection_changes() {
    let mut doc = setup(625);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    add_curve(&mut doc, Some(group), [key(60, 0.)]);
    let [a, b] = [(); 2].map(|()| {
        let (track, ids) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
        doc.set_track_properties(
            track,
            TrackProperties {
                name: "pose".into(),
                ..Default::default()
            },
        )
        .unwrap();
        ids.map(|id| (track, id))
    });
    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.selection.keys.extend(a);
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    for step in 0..4 {
        let before = out.retime_cage_px.unwrap().sheet_y_range_px.unwrap();
        let rev = out.layer_revisions.overlay;
        let mut receipt = None;
        match step {
            0 => view.collapsed_tracks.push(group),
            1 => {
                let delta = EditDelta::new(
                    &doc,
                    vec![EditOp::MoveTrack {
                        track: b[0].0,
                        parent: None,
                        insert_before: Some(a[0].0),
                    }],
                );
                receipt = Some(
                    doc.apply_owned(delta)
                        .unwrap()
                        .into_inner()
                        .unwrap()
                        .receipt,
                );
                view.sync_document(&mut doc).unwrap();
            }
            2 => view.track_filter.name_query = "pose".into(),
            _ => view.selection.keys = b.to_vec(),
        }
        let update = update_view_snapshot_with_changes(
            &mut doc,
            &view,
            &mut out,
            receipt.iter().map(|r| r.change_scope()),
        )
        .unwrap();
        assert!(!update.full_rebuild && update.layers.overlay);
        assert!(update.damage.contains(&Damage::Overlay));
        assert!(out.layer_revisions.overlay > rev);
        assert_ne!(
            out.retime_cage_px.unwrap().sheet_y_range_px.unwrap(),
            before
        );
        assert_reference(&mut doc, &view, &out);
    }
}

#[test]
fn equal_control_totals_still_rebase_dense_track_ranges() {
    let mut doc = setup(626);
    let [a, b] = [(); 2].map(|()| {
        let keys = core::array::from_fn::<_, 101, _>(|i| {
            let mut point = key(i as i64, 0.);
            point.tangent.interpolation = Interpolation::CubicBezier;
            point
        });
        let (track, ids) = add_curve(&mut doc, None, keys);
        (track, ids[50])
    });
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.canvas_px.0 = 32.;
    view.viewport.time_spanned = 100.;
    view.selection.keys.push(a);
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let storage = out.layer_revisions.storage;
    assert_eq!(out.graph_keys.len(), 0);
    assert_eq!(
        (
            out.interaction.dense_graph_keys.len(),
            out.interaction.tangent_handles.len()
        ),
        (1, 2)
    );
    let control_storage = out.layer_revisions.control_storage;
    view.selection.keys[0] = b;
    let layers = check_projection(&mut doc, &view, &mut out);
    assert!(!layers.curves);
    assert_eq!(out.graph_keys.len(), 0);
    assert_eq!(
        (
            out.interaction.dense_graph_keys.len(),
            out.interaction.tangent_handles.len()
        ),
        (1, 2)
    );
    assert_eq!(out.interaction.dense_graph_keys[0].track_id, b.0);
    assert_eq!(out.layer_revisions.storage, storage);
    assert!(out.layer_revisions.control_storage > control_storage);
    assert!(!out.damage().contains(&Damage::StorageRebased));
}

#[test]
fn zero_sheet_height_invalidates_retained_storage() {
    let mut doc = setup(627);
    add_curve(&mut doc, None, [key(80, 0.)]);
    let mut view = session(1);
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.dopesheet_keys.len(), 1);
    let storage = out.layer_revisions.storage;
    view.viewport.canvas_px.1 = view.viewport.layout.ruler_height_px;
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.dopesheet_keys.len(), 0);
    assert!(out.layer_revisions.storage > storage);
    assert!(out.damage().contains(&Damage::StorageRebased));
}

#[test]
fn thousand_pointer_changes_leave_static_projection_untouched() {
    use crate::model::{Marker, MarkerTrack};
    use crate::{HoverTarget as H, TangentSide};
    let mut doc = setup(820);
    let mut center = key(100, 0.);
    center.tangent.interpolation = Interpolation::CubicBezier;
    center.tangent.out_dt = 25.;
    let (track, [id, _]) = add_curve(&mut doc, None, [center, key(200, 0.)]);
    let lane = clip_track(&mut doc);
    let clip_id = clip(&mut doc, lane, 80, 160);
    let cues = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let marker_id = doc
        .add_marker(
            cues,
            Marker::new(range(140, 160), PayloadId(1), "cue".into()),
        )
        .unwrap();
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let before = out.layer_revisions;
    view.selection.keys.push((track, id));
    view.selection.clips.push(clip_id);
    view.selection.markers.push(marker_id);
    let layers = check_projection(&mut doc, &view, &mut out);
    assert!(layers.selection && !layers.geometry && !layers.curves && !layers.rows);
    assert!(
        out.interaction.is_clip_selected(0)
            && out.interaction.is_marker_selected(0)
            && out.interaction.is_dopesheet_key_selected(0)
            && out.interaction.is_graph_key_selected(0)
    );
    let tangent = out.interaction.tangent_handles[0];
    let points = [
        (
            (100., 40.),
            H::Key {
                track_id: track,
                key_id: id,
            },
        ),
        (
            tangent.handle_px.into(),
            H::TangentHandle {
                track_id: track,
                key_id: id,
                side: TangentSide::Outgoing,
            },
        ),
        (
            (120., 64.),
            H::ClipBody {
                track_id: lane,
                clip_id,
            },
        ),
        (
            (160., 64.),
            H::ClipEdge {
                track_id: lane,
                clip_id,
                is_end: true,
            },
        ),
        (
            (140., 88.),
            H::MarkerEdge {
                track_id: cues,
                marker_id,
                is_end: false,
            },
        ),
        (
            (150., 88.),
            H::Marker {
                track_id: cues,
                marker_id,
            },
        ),
        ((260., 40.), H::Row { track_id: track }),
    ];
    let mut cycle = |i: usize| {
        let (point, target) = points[i % points.len()];
        view.handle_input(&mut doc, motion(point)).unwrap();
        let layers = update_view_snapshot(&mut doc, &view, &mut out).unwrap();
        assert_eq!(out.interaction.hovered, Some(target));
        assert!(
            layers.hover
                && !layers.selection
                && !layers.ruler
                && !layers.geometry
                && !layers.curves
                && !layers.rows
        );
        assert_eq!(
            out.interaction.tangent_handles[0].hovered(),
            matches!(target, H::TangentHandle { .. })
        );
        assert_eq!(out.layer_revisions.static_content, before.static_content);
        assert_eq!(out.layer_revisions.storage, before.storage);
    };
    for i in 0..12 {
        cycle(i);
    }
    let alloc = allocation_counter::measure(|| {
        for i in 0..1000 {
            cycle(i);
        }
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn selected_only_layout_depends_on_matching_tracks() {
    let mut doc = setup(821);
    let (first, [left, right]) = add_curve(&mut doc, None, [key(20, 0.), key(30, 1.)]);
    let (second, [other]) = add_curve(&mut doc, None, [key(50, 0.)]);
    let mut view = session(1);
    view.track_filter.selected_only = true;
    view.selection.keys.push((first, left));
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let before = out.layer_revisions;
    view.selection.keys[0] = (first, right);
    let update = check_projection(&mut doc, &view, &mut out);
    assert!(update.selection && !update.rows);
    assert_eq!(before.static_content, out.layer_revisions.static_content);
    assert_eq!(before.storage, out.layer_revisions.storage);
    view.selection.keys[0] = (second, other);
    assert!(check_projection(&mut doc, &view, &mut out).rows);
    assert_eq!(out.visible_rows[0].track_id, second);
    assert!(out.layer_revisions.static_content > before.static_content);
}

#[test]
fn partial_equal_and_batched_variable_ranges_match_full_projection() {
    let mut doc = setup(822);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    let tracks =
        [(); 5].map(|()| add_curve(&mut doc, None, [key(20, 0.), key(100, 1.), key(200, 0.)]));
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    for change_size in [false, true] {
        let ops = [4, 0, 2].map(|i| {
            let (track, ids) = tracks[i];
            if change_size {
                EditOp::InsertCurveKey {
                    track,
                    key: key(50, 1.),
                }
            } else {
                EditOp::UpdateCurveKey {
                    track,
                    id: ids[1],
                    key: key(100, 1.5),
                }
            }
        });
        let delta = EditDelta::new(&doc, ops.into());
        let receipt = doc
            .apply_owned(delta)
            .unwrap()
            .into_inner()
            .unwrap()
            .receipt;
        view.sync_document(&mut doc).unwrap();
        let storage = out.layer_revisions.storage;
        let update = crate::view::update_view_snapshot_with_changes(
            &mut doc,
            &view,
            &mut out,
            [receipt.change_scope()],
        )
        .unwrap();
        assert!(!update.full_rebuild && update.layers.curves);
        assert_eq!(out.layer_revisions.storage > storage, change_size);
        assert_reference(&mut doc, &view, &out);
    }
}

#[test]
fn dense_hover_and_output_switch_keep_control_indices_separate() {
    use crate::DenseCurveOutput;
    let mut doc = setup(823);
    let points = core::array::from_fn::<_, 201, _>(|i| {
        let mut k = key(i as i64, 0.);
        k.tangent.interpolation = Interpolation::CubicBezier;
        k
    });
    let (track, ids) = add_curve(&mut doc, None, points);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.canvas_px.0 = 64.;
    view.viewport.time_spanned = 200.;
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let y = out.value_axis(&view.viewport).unwrap().value_to_y_f32(0.);
    let initial = out.layer_revisions;
    for i in 0..6 {
        let active = i % 2 == 0;
        let alloc = allocation_counter::measure(|| {
            view.handle_input(&mut doc, motion((32., if active { y } else { y + 30. })))
                .unwrap();
            let layers = update_view_snapshot(&mut doc, &view, &mut out).unwrap();
            assert!(layers.hover && layers.controls && !layers.curves && !layers.geometry);
            assert_eq!(out.graph_keys.len(), 0);
            assert_eq!(
                out.interaction.tangent_handles.len(),
                usize::from(active) * 2
            );
            assert_eq!(out.interaction.dense_graph_keys.len(), usize::from(active));
            if active {
                assert_eq!(out.interaction.dense_graph_keys[0].key_id, ids[100]);
            }
        });
        if i >= 2 {
            assert_eq!(alloc.bytes_total, 0);
        }
        assert_eq!(initial.storage, out.layer_revisions.storage);
        assert_eq!(initial.static_content, out.layer_revisions.static_content);
    }
    view.selection.keys.push((track, ids[100]));
    for output in [
        DenseCurveOutput::Both,
        DenseCurveOutput::Envelope,
        DenseCurveOutput::Polyline,
    ] {
        view.viewport.dense_curve_output = output;
        assert!(check_projection(&mut doc, &view, &mut out).curves);
        assert_eq!(
            out.m4_spans.is_empty(),
            output == DenseCurveOutput::Polyline
        );
        assert_eq!(
            out.m4_strips.is_empty(),
            output == DenseCurveOutput::Envelope
        );
        assert_eq!(out.interaction.tangent_handles.len(), 2);
    }
}

#[test]
fn batched_dense_edits_rebase_points_spans_and_strips_once() {
    use crate::DenseCurveOutput;
    let mut doc = setup(824);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.canvas_px.0 = 32.;
    view.viewport.time_spanned = 100.;
    view.viewport.dense_curve_output = DenseCurveOutput::Both;
    let tracks = [(); 4].map(|()| {
        add_curve(
            &mut doc,
            None,
            core::array::from_fn::<_, 101, _>(|i| key(i as i64, 0.)),
        )
    });
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let storage = out.layer_revisions.storage;
    let ops = [2, 0].map(|i| EditOp::UpdateCurveKey {
        track: tracks[i].0,
        id: tracks[i].1[51],
        key: key(51, 2.),
    });
    let delta = EditDelta::new(&doc, ops.into());
    let receipt = doc
        .apply_owned(delta)
        .unwrap()
        .into_inner()
        .unwrap()
        .receipt;
    view.sync_document(&mut doc).unwrap();
    let update = crate::view::update_view_snapshot_with_changes(
        &mut doc,
        &view,
        &mut out,
        [receipt.change_scope()],
    )
    .unwrap();
    assert!(!update.full_rebuild && update.layers.curves);
    assert_eq!(out.layer_revisions.storage, storage + 1);
    assert_reference(&mut doc, &view, &out);
}

#[test]
fn unsorted_selection_hit_index_is_reusable_and_track_qualified() {
    use crate::interaction::{HandleSide, HitTarget, HitTest};
    let mut doc = setup(825);
    let mut start = key(80, 0.);
    start.tangent.interpolation = Interpolation::CubicBezier;
    start.tangent.out_dt = 20.;
    let (a, [first, _]) = add_curve(&mut doc, None, [start, key(140, 0.)]);
    start.value = 1.;
    let (b, [second, _]) = add_curve(&mut doc, None, [start, key(140, 1.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.selection.keys = vec![(b, second), (a, first)];
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let oracle = HitTest::new(&doc, &view.viewport, view.read_view(), view.overlay_input());
    assert_eq!(out.interaction.tangent_handles.len(), 2);
    for h in &out.interaction.tangent_handles {
        let pos = h.handle_px.into();
        let target = HitTarget::TangentHandle {
            track: h.track_id,
            key: h.key_id,
            side: HandleSide::Out,
        };
        assert_eq!(view.hit_test(&doc, pos), target);
        assert_eq!(
            allocation_counter::measure(|| {
                for _ in 0..32 {
                    assert_eq!(oracle.hit_test(pos), target);
                    assert_eq!(view.hit_test(&doc, pos), target);
                }
            })
            .bytes_total,
            0
        );
    }
}

#[test]
fn dense_linear_selection_excludes_hover_only_key() {
    let mut doc = setup(910);
    let (track, ids) = add_curve(
        &mut doc,
        None,
        core::array::from_fn::<_, 201, _>(|i| key(i as i64, 0.)),
    );
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.canvas_px.0 = 64.;
    view.viewport.time_spanned = 200.;
    view.selection.keys.push((track, ids[150]));
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let y = out.value_axis(&view.viewport).unwrap().value_to_y_f32(0.);
    view.handle_input(&mut doc, motion((16., y))).unwrap();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.graph_keys, []);
    assert_eq!(out.interaction.tangent_handles, []);
    assert_eq!(out.interaction.dense_graph_keys.len(), 2);
    for (j, k) in out.interaction.dense_graph_keys.iter().enumerate() {
        assert_eq!(
            out.interaction.is_dense_graph_key_selected(j),
            k.key_id == ids[150]
        );
    }
}

#[test]
fn large_selection_hover_damages_only_changed_tracks() {
    let mut doc = setup(911);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    let mut tracks = Vec::new();
    for i in 0..10_000 {
        let mut start = key(
            80,
            if i == 0 {
                1.
            } else if i == 1 {
                -1.
            } else {
                0.
            },
        );
        start.tangent.interpolation = Interpolation::CubicBezier;
        start.tangent.out_dt = 20.;
        let (track, [id, _]) = add_curve(&mut doc, None, [start, key(140, start.value)]);
        view.selection.keys.push((track, id));
        tracks.push(track);
    }
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_eq!(out.interaction.tangent_handles.len(), 10_000);
    let storage = out.layer_revisions.control_storage;
    for j in [0, 1, 0, 1] {
        let point = out.interaction.tangent_handles[j].handle_px.into();
        view.handle_input(&mut doc, motion(point)).unwrap();
        let allocation = allocation_counter::measure(|| {
            let layers = update_view_snapshot(&mut doc, &view, &mut out).unwrap();
            assert!(layers.controls && layers.hover && !layers.selection && !layers.curves);
        });
        assert_eq!(storage, out.layer_revisions.control_storage);
        assert!(out.interaction.tangent_handles[j].hovered());
        let damaged = out
            .damage()
            .iter()
            .filter_map(|d| {
                if let Damage::Handles(t) = d {
                    Some(*t)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert!(damaged.contains(&tracks[j]));
        if j == 1 {
            assert_eq!(damaged, [tracks[0], tracks[1]]);
            assert_eq!(allocation.bytes_total, 0);
        }
    }
    assert_reference(&mut doc, &view, &out);
}

#[test]
fn sparse_selection_counts_only_matching_summary_ancestors() {
    let mut doc = setup(912);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let nested = doc.add_track(Some(group), TrackKind::Group).unwrap();
    let mut view = session(1);
    view.collapsed_tracks.push(nested);
    let mut last = None;
    for _ in 0..10_000 {
        let (track, [id]) = add_curve(&mut doc, Some(nested), [key(50, 1.)]);
        last = Some((track, id));
    }
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    view.selection.keys.extend([last.unwrap(); 2]);
    let layers = check_projection(&mut doc, &view, &mut out);
    assert!(layers.selection && !layers.geometry);
    assert_eq!(out.interaction.summary_selections.len(), 2);
    for j in 0..2 {
        let entry = out.interaction.summary_selection(j).unwrap();
        assert!(entry.any_selected && !entry.all_selected);
        assert_eq!(out.summary_keys[j].key_count, 10_000);
    }
}

#[test]
fn coincident_handles_pick_same_key_in_reverse_selection_order() {
    use crate::interaction::{HandleSide, HitTarget, HitTest};
    let mut doc = setup(913);
    let mut a = key(80, 0.);
    a.tangent.interpolation = Interpolation::CubicBezier;
    a.tangent.out_dt = 30.;
    let mut b = key(140, 0.);
    b.tangent.in_dt = -30.;
    let (track, [left, right]) = add_curve(&mut doc, None, [a, b]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.selection.keys = vec![(track, right), (track, left)];
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let handles = &out.interaction.tangent_handles;
    assert_eq!(handles[0].handle_px, handles[1].handle_px);
    let point = handles[0].handle_px.into();
    let standalone = HitTest::new(&doc, &view.viewport, view.read_view(), view.overlay_input());
    let expected = HitTarget::TangentHandle {
        track,
        key: left,
        side: HandleSide::Out,
    };
    assert_eq!(view.hit_test(&doc, point), expected);
    assert_eq!(standalone.hit_test(point), expected);
}

#[test]
fn hover_time_same_target_zero_alloc_and_skips_controls_and_static() {
    let mut doc = setup(914);
    let (_track, _) = add_curve(&mut doc, None, [key(10, 0.), key(390, 1.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    // Warm hover on empty part of row 0.
    view.handle_input(&mut doc, motion((100., 40.))).unwrap();
    let warm = update_view_snapshot_detailed(&mut doc, &view, &mut out).unwrap();
    assert!(warm.layers.hover);
    assert_eq!(
        out.interaction.hover_time,
        Some(crate::HoverTimeCursor {
            tick: Tick(100),
            x_px: 100.0
        })
    );
    let before_rev = out.layer_revisions;
    let alloc = allocation_counter::measure(|| {
        for x in 101..300 {
            let xf = x as f32;
            let res = view.handle_input(&mut doc, motion((xf, 40.))).unwrap();
            assert!(res.needs_redraw);
            let upd = update_view_snapshot_detailed(&mut doc, &view, &mut out).unwrap();
            assert_eq!(
                upd.layers,
                UpdatedLayers {
                    hover: true,
                    ..Default::default()
                }
            );
            assert!(upd.damage.is_empty(), "unexpected damage: {:?}", upd.damage);
            assert_eq!(
                out.layer_revisions.static_content,
                before_rev.static_content
            );
            assert_eq!(out.layer_revisions.storage, before_rev.storage);
            assert_eq!(out.layer_revisions.controls, before_rev.controls);
            assert_eq!(out.layer_revisions.overlay, before_rev.overlay);
            assert_eq!(
                out.interaction.hover_time,
                Some(crate::HoverTimeCursor {
                    tick: Tick(x),
                    x_px: xf
                })
            );
        }
    });
    assert_eq!((alloc.count_total, alloc.bytes_total), (0, 0));
}

#[test]
fn channel_role_unambiguous_and_effective_solo_dimming() {
    use crate::ChannelRole;
    use crate::model::{ChannelGroup, TrackFlags};
    let mut doc = setup(915);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (tx, _) = add_curve(&mut doc, Some(group), [key(20, 0.)]);
    let (ty, _) = add_curve(&mut doc, Some(group), [key(20, 0.)]);
    let (tz, _) = add_curve(&mut doc, Some(group), [key(20, 0.)]);
    let (other, _) = add_curve(&mut doc, None, [key(20, 0.)]);
    doc.add_channel_group(ChannelGroup::Vec3([tx, ty, tz]))
        .unwrap();

    // Ambiguous membership: ty is also ColorB in another group -> returns None.
    let (c0, _) = add_curve(&mut doc, None, [key(20, 0.)]);
    let (c1, _) = add_curve(&mut doc, None, [key(20, 0.)]);
    let (c3, _) = add_curve(&mut doc, None, [key(20, 0.)]);
    doc.add_channel_group(ChannelGroup::ColorRgba([c0, c1, ty, c3]))
        .unwrap();

    // Solo a muted track: under SoloActivation::Effective it must NOT dim peers.
    doc.set_track_properties(
        other,
        TrackProperties {
            flags: TrackFlags::SOLO | TrackFlags::MUTE,
            ..Default::default()
        },
    )
    .unwrap();
    let mut view = session(1);
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let row = |id| {
        out.visible_rows
            .iter()
            .find(|r| r.track_id == id)
            .copied()
            .unwrap()
    };
    assert_eq!(row(tx).channel_role, Some(ChannelRole::AxisX));
    assert_eq!(row(ty).channel_role, None);
    assert_eq!(row(tz).channel_role, Some(ChannelRole::AxisZ));
    assert_eq!(row(c0).channel_role, Some(ChannelRole::ColorR));
    assert!(row(other).inherited_muted && !row(other).solo_dimmed);
    assert!(!row(tx).solo_dimmed);

    // Solo the unmuted parent group: children become solo_eligible, non-solo peers become dimmed.
    doc.set_track_properties(
        group,
        TrackProperties {
            flags: TrackFlags::SOLO,
            ..Default::default()
        },
    )
    .unwrap();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let row = |id| {
        out.visible_rows
            .iter()
            .find(|r| r.track_id == id)
            .copied()
            .unwrap()
    };
    assert!(!row(tx).solo_dimmed);
    assert!(row(c0).solo_dimmed && !row(c0).inherited_muted);
    assert!(row(other).inherited_muted && !row(other).solo_dimmed);

    // Collapsed summary marker reflects group collapsed state.
    view.collapsed_tracks.push(group);
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert!(out.summary_keys.iter().all(|m| m.collapsed));
}

#[test]
fn tangent_mode_ghost_keys_value_snap_drag_feedback_and_ranges() {
    use crate::curve::TangentMode;
    use crate::interaction::{CursorHint, DragFeedbackKind};
    let mut doc = setup(916);
    let mut k0 = key(80, 0.0);
    k0.tangent.interpolation = Interpolation::CubicBezier;
    k0.tangent.tangent_mode = TangentMode::Free;
    k0.tangent.out_dt = 30.0;
    let mut k1 = key(200, 1.0);
    k1.tangent.interpolation = Interpolation::CubicBezier;
    k1.tangent.tangent_mode = TangentMode::Aligned;
    k1.tangent.in_dt = -30.0;
    let (track, [a, _b]) = add_curve(&mut doc, None, [k0, k1]);

    let mut view = session(1);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    view.profile.drag_threshold_px = 0.0;
    view.snap_config.enabled_time = false;
    view.snap_config.enabled_value = true;
    view.snap_config.value_step = 0.5;
    view.snap_config.value_radius_px = 16.0;
    view.set_work_range(Some(range(20, 380)));
    view.set_loop_range(Some(range(50, 250)));
    view.set_loop_enabled(false);
    view.selection.keys.push((track, a));

    view.playback_mut().seek(real(100));
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    assert!(out.work_range_x_px.is_some());
    assert!(out.loop_selection_x_px.is_some());
    assert!(out.loop_range_x_px.is_none());
    assert!(!out.loop_enabled);
    assert_eq!(out.playhead_offscreen(400.0), core::cmp::Ordering::Equal);
    assert_eq!(out.curve_key_lod_alpha(0), 255);
    assert_eq!(out.interaction.tangent_handles.len(), 1);
    assert_eq!(
        out.interaction.tangent_handles[0].tangent_mode,
        TangentMode::Free
    );

    // Drag key in Graph pane: verify ghost_keys, value_snap_guide_px, cursor, and DragFeedback.
    let key_px = out.graph_keys[0].position_px;
    view.handle_input(&mut doc, down((key_px[0], key_px[1]), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((key_px[0] + 40.0, key_px[1] - 18.0)))
        .unwrap();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.interaction.cursor, CursorHint::Grabbing);
    assert_eq!(out.ghost_keys.len(), 1);
    assert_eq!(out.ghost_keys[0].key_id, a);
    assert!(out.ghost_keys[0].sheet_y_px.is_some());
    assert!(out.ghost_keys[0].graph_y_px.is_some());
    assert!(out.value_snap_guide_px.is_some());
    let feedback = view.active_drag_feedback().expect("active drag feedback");
    assert!(matches!(
        feedback.kind,
        DragFeedbackKind::MoveKeys {
            delta_ticks: 40,
            delta_value: Some(_)
        }
    ));

    // Offscreen playhead check.
    view.playback_mut().seek(real(500));
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_eq!(out.playhead_offscreen(400.0), core::cmp::Ordering::Greater);
}

#[test]
fn wave1_audit_regressions_normalized_snap_ghost_aba_collapsed_and_empty_group_solo() {
    use crate::model::TrackFlags;
    // 1. Normalized value_snap_guide_px projects raw value through focus track's range.
    let mut doc = setup(917);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 100.0), key(200, 200.0)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.profile.drag_threshold_px = 0.0;
    view.snap_config.enabled_time = false;
    view.snap_config.enabled_value = true;
    view.snap_config.value_step = 50.0;
    view.snap_config.value_radius_px = 20.0;
    let mut out = TimelineViewSnapshot::default();
    check_projection(&mut doc, &view, &mut out);
    let p_a = out.graph_keys[0].position_px;
    let p_b = out.graph_keys[1].position_px;
    let mid_y = p_a[1].midpoint(p_b[1]);
    let start_y = p_a[1] - 1.0;
    view.handle_input(&mut doc, down((p_a[0], start_y), Modifiers::default()))
        .unwrap();
    assert_eq!(
        view.active_gesture(),
        Some(crate::interaction::GestureKind::MoveKeys)
    );
    view.handle_input(&mut doc, motion((p_a[0] + 10.0, mid_y + 1.0)))
        .unwrap();
    check_projection(&mut doc, &view, &mut out);
    let guide = out
        .value_snap_guide_px
        .expect("normalized value snap guide must be visible");
    assert!((guide.value - 150.0).abs() < 1e-6);
    assert!((guide.y_px - mid_y).abs() < 2.0);
    // Moving back to pure horizontal (dy == 0, dx != 0) must clear value_snap_guide_px.
    view.handle_input(&mut doc, motion((p_a[0] + 20.0, start_y)))
        .unwrap();
    check_projection(&mut doc, &view, &mut out);
    assert!(out.value_snap_guide_px.is_none());
    view.handle_input(&mut doc, escape()).unwrap();

    // 2. Consecutive curve drags without intermediate snapshot update must not reuse old ghost (no ABA).
    view.viewport.mode = ViewMode::DopeSheet;
    view.snap_config.enabled_value = false;
    check_projection(&mut doc, &view, &mut out);
    view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((95., 40.))).unwrap();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.ghost_keys.len(), 1);
    assert_eq!(out.ghost_keys[0].key_id, a);
    // Cancel A and immediately start dragging B without updating snapshot in between.
    view.handle_input(&mut doc, escape()).unwrap();
    view.handle_input(&mut doc, down((200., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((215., 40.))).unwrap();
    check_projection(&mut doc, &view, &mut out);
    assert_eq!(out.ghost_keys.len(), 1);
    assert_eq!(out.ghost_keys[0].key_id, b);
    view.handle_input(&mut doc, escape()).unwrap();

    // 3. Collapsed group summary drag must NOT project ghosts into Graph pane for hidden child curves.
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (_child, _) = add_curve(&mut doc, Some(group), [key(120, 50.0)]);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Normalized,
    };
    view.collapsed_tracks.push(group);
    check_projection(&mut doc, &view, &mut out);
    let summary_y = out
        .summary_keys
        .iter()
        .find(|s| s.group_track_id == group)
        .unwrap()
        .row_y_px;
    view.handle_input(&mut doc, down((120., summary_y), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((135., summary_y)))
        .unwrap();
    check_projection(&mut doc, &view, &mut out);
    assert!(out.ghost_keys.iter().all(|g| g.graph_y_px.is_none()));
    view.handle_input(&mut doc, escape()).unwrap();

    // 4. Empty or all-muted soloed Group must NOT dim sibling playable tracks.
    let empty_solo_group = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        empty_solo_group,
        TrackProperties {
            flags: TrackFlags::SOLO,
            ..Default::default()
        },
    )
    .unwrap();
    check_projection(&mut doc, &view, &mut out);
    let track_row = out
        .visible_rows
        .iter()
        .find(|r| r.track_id == track)
        .unwrap();
    assert!(!track_row.solo_dimmed);
}
