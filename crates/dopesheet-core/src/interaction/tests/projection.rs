use super::*;
use crate::model::{DocumentRevisions, TrackFlags, TrackProperties};
use crate::transaction::{EditDelta, EditOp, HistoryStack, apply_delta};
use crate::view::{
    TimelineViewSnapshot, TrackFilter, UpdatedLayers, ViewMode, YAxisMode, build_view_snapshot,
    project_track_rows, update_view_snapshot,
};

fn check_projection(
    doc: &mut TimelineDoc,
    view: &TimelineSession,
    snapshot: &mut TimelineViewSnapshot,
) -> UpdatedLayers {
    let layers = update_view_snapshot(doc, view, snapshot).unwrap();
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
    assert_eq!(snapshot.dopesheet_keys, reference.dopesheet_keys);
    assert_eq!(snapshot.summary_keys, reference.summary_keys);
    assert_eq!(snapshot.density_spans, reference.density_spans);
    assert_eq!(snapshot.curve_segments, reference.curve_segments);
    assert_eq!(snapshot.polyline_points, reference.polyline_points);
    assert_eq!(snapshot.m4_strips, reference.m4_strips);
    assert_eq!(snapshot.m4_points, reference.m4_points);
    assert_eq!(snapshot.graph_keys, reference.graph_keys);
    assert_eq!(snapshot.tangent_handles, reference.tangent_handles);
    assert_eq!(snapshot.clips, reference.clips);
    assert_eq!(snapshot.clip_media_segments, reference.clip_media_segments);
    assert_eq!(snapshot.crossfades, reference.crossfades);
    assert_eq!(snapshot.markers, reference.markers);
    assert_eq!(snapshot.y_axis_info, reference.y_axis_info);
    assert_eq!(snapshot.playhead_x_px, reference.playhead_x_px);
    assert_eq!(snapshot.loop_range_x_px, reference.loop_range_x_px);
    assert_eq!(snapshot.snap_guides_px, reference.snap_guides_px);
    assert_eq!(snapshot.selection_rect, reference.selection_rect);
    assert_eq!(snapshot.retime_cage_px, reference.retime_cage_px);
    assert_eq!(snapshot.ripple_ghosts_px, reference.ripple_ghosts_px);
    layers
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
    assert!(check_projection(&mut doc, &view, &mut snapshot).geometry);
    view.retime_cage_enabled = true;
    view.selection.keys.push((track, b));
    check_projection(&mut doc, &view, &mut snapshot);
    assert!(snapshot.retime_cage_px.is_some());
    view.selection.keys.pop();
    check_projection(&mut doc, &view, &mut snapshot);
    assert!(snapshot.retime_cage_px.is_none());
    view.selection.keys[0] = (track, b);
    assert!(check_projection(&mut doc, &view, &mut snapshot).geometry);
    assert!(view.revisions().selection > first.selection);
    view.viewport.scroll_y_px = 9.;
    assert!(check_projection(&mut doc, &view, &mut snapshot).rows);
    view.viewport.pan_x(17.).unwrap();
    assert!(check_projection(&mut doc, &view, &mut snapshot).ruler);
    view.track_filter.name_query = "xxx".into();
    check_projection(&mut doc, &view, &mut snapshot);
    view.track_filter.name_query.clear();
    view.viewport = viewport();
    view.playback.set_loop_range(Some(range(20, 360)));
    assert!(check_projection(&mut doc, &view, &mut snapshot).overlay);
    view.handle_input(&mut doc, motion((80., 40.))).unwrap();
    assert!(check_projection(&mut doc, &view, &mut snapshot).overlay);
    let lease = begin(&mut view, &mut doc, (80., 40.));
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
    assert!(out.nle_plan.is_some() && !out.changes.document_changed);
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap()
        .unwrap();
    assert!(out.changes.document_changed);
    assert!(!out.changes.preview_changed);
    check_projection(&mut doc, &view, &mut snapshot);
    let lease = begin(&mut view, &mut doc, (100., 40.));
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
    view.playback.play();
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
                8 => view.playback.set_loop_range(Some(range(50, 150))),
                _ => view.playback.playhead = real(view.playback.playhead.floor_tick().0 + 3),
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
