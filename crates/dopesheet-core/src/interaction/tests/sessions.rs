use proptest::prelude::*;

use crate::eval::TraversalMode;
use crate::model::preview::KeyCollisionPolicy;
use crate::model::{Marker, MarkerTrack, TrackFlags, TrackProperties};
use crate::transaction::{
    EditDelta, EditOp, HistoryStack, apply_delta, delta_from_commit_proposal,
};
use crate::view::{RetimeCageBounds, ViewMode, ViewOverlayInput, YAxisMode};

use super::super::{CageHandle, ClipEdge, HandleSide, HitTarget, HitTest, SelectionSet};
use super::projection::begin_immediate as begin;
use super::*;

fn lock(doc: &mut TimelineDoc, track: TrackId) {
    doc.set_track_properties(
        track,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..TrackProperties::default()
        },
    )
    .unwrap();
}

#[test]
fn filtered_snapshot_hit_and_marquee_share_the_same_rows_without_allocating() {
    use crate::view::{TimelineViewSnapshot, TrackFilter, build_view_snapshot};

    let mut doc = setup(80);
    let [_, (second, _), _, (fourth, [fourth_key])] = ["Other A", "SHOW B", "Other C", "Show D"]
        .map(|name| {
            let (track, ids) = add_curve(&mut doc, None, [key(100, 1.0)]);
            doc.set_track_properties(
                track,
                TrackProperties {
                    name: name.into(),
                    ..TrackProperties::default()
                },
            )
            .unwrap();
            (track, ids)
        });
    let mut view = session(1);
    *view.track_filter = TrackFilter {
        name_query: "sHoW".into(),
        animated_only: true,
        selected_only: true,
        ..TrackFilter::default()
    };
    view.selection.tracks.extend([second, fourth]);
    let mut snapshot = TimelineViewSnapshot::default();
    let rebuild =
        |doc: &mut TimelineDoc, view: &TimelineSession, snapshot: &mut TimelineViewSnapshot| {
            build_view_snapshot(
                doc,
                view.read_view(),
                &view.viewport,
                &view.overlay_input(),
                snapshot,
            )
            .unwrap();
        };
    rebuild(&mut doc, &view, &mut snapshot);
    let allocs = allocation_counter::measure(|| {
        for _ in 0..8 {
            rebuild(&mut doc, &view, &mut snapshot);
        }
    });
    assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
    assert_eq!(
        snapshot
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>(),
        [second, fourth]
    );
    let marker = snapshot.dopesheet_keys[1];
    let y = marker.row_y_px;
    assert!(
        matches!(view.hit_test_point(&doc, (marker.x_px, y)).unwrap(), HitTarget::Key { track, keys } if track == fourth && keys.primary == fourth_key)
    );
    view.handle_input(&mut doc, down((80.0, y - 4.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((120.0, y + 4.0)))
        .unwrap();
    rebuild(&mut doc, &view, &mut snapshot);
    assert_eq!(snapshot.visible_rows[1].track_id, fourth);
    view.handle_input(&mut doc, up((125.0, y + 4.0))).unwrap();
    assert_eq!(view.selection.keys, [(fourth, fourth_key)]);
}

#[test]
fn cancel_leaves_committed_bytes_and_history_unchanged() {
    let mut doc = setup(10);
    let original = key(100, 1.0);
    let (track, [id]) = add_curve(&mut doc, None, [original]);
    let (head, revision) = (doc.history_head(), doc.publish_rev());
    #[cfg(feature = "serde")]
    let canonical_bytes = |doc: &TimelineDoc| {
        let mut archive = crate::model::dto::TimelineDocDto::from(doc);
        archive.preview_seq = 0;
        serde_json::to_vec(&archive).unwrap()
    };
    #[cfg(feature = "serde")]
    let bytes = canonical_bytes(&doc);
    let mut view = session(1);
    for cancel in [escape(), TimelineInput::WindowBlur] {
        let lease = begin(&mut view, &mut doc, (100.0, 40.0));
        view.handle_input(&mut doc, motion((150.0, 40.0))).unwrap();
        assert_eq!(times(&doc, track, ReadView::ActivePreview), [Tick(150)]);
        let sequence = doc.preview_seq();
        let outcome = view.handle_input(&mut doc, cancel).unwrap();
        assert_eq!(outcome.lease_event, Some(LeaseEvent::Cancelled(lease)));
        assert!(outcome.commit_proposal().is_none());
        assert_eq!(view.read_view(), ReadView::Committed);
        assert_eq!(doc.preview().active_lease(), None);
        assert!(doc.preview_seq() > sequence);
        assert_eq!(doc.curve_track(track).unwrap().key(id), Some(original));
        assert_eq!((doc.history_head(), doc.publish_rev()), (head, revision));
        #[cfg(feature = "serde")]
        assert_eq!(canonical_bytes(&doc), bytes);
    }
}

#[test]
fn controlled_collision_remaps_only_the_affected_track_after_apply() {
    let mut doc = setup(11);
    let (track, [moving, stationary]) = add_curve(&mut doc, None, [key(100, 1.0), key(140, 2.0)]);
    let (other, [same_id]) = add_curve(&mut doc, None, [key(260, 0.0)]);
    assert_eq!(moving, same_id);
    let mut view = session(1);
    view.key_collision_policy = KeyCollisionPolicy::KeepExisting;
    view.selection.keys = vec![(track, moving), (other, same_id)];
    let lease = begin(&mut view, &mut doc, (100.0, 40.0));
    let head = doc.history_head();
    let outcome = view.handle_input(&mut doc, up((140.0, 40.0))).unwrap();
    assert_eq!(outcome.lease_event, Some(LeaseEvent::ProposedCommit(lease)));
    assert_eq!(doc.history_head(), head);
    assert_eq!(view.selection.keys, [(track, moving), (other, same_id)]);
    let proposal = outcome.commit_proposal().unwrap();
    let delta = delta_from_commit_proposal(&doc, proposal).unwrap();
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    view.accept_commit(&doc, proposal, &applied.receipt)
        .unwrap();
    assert_eq!(view.selection.keys, [(track, stationary), (other, same_id)]);
    assert!(apply_delta(&mut doc, &delta).is_err());
}

#[test]
fn uncontrolled_drag_records_one_edit_and_a_click_records_none() {
    let mut doc = setup(12);
    let (track, [id]) = add_curve(&mut doc, None, [key(100, 1.0)]);
    let mut history = HistoryStack::default();
    let mut view = session(1);
    begin(&mut view, &mut doc, (100.0, 40.0));
    view.handle_input_uncontrolled(&mut doc, &mut history, up((100.0, 40.0)))
        .unwrap();
    assert_eq!(history.undo_label(), None);
    begin(&mut view, &mut doc, (100.0, 40.0));
    view.handle_input(&mut doc, motion((118.0, 40.0))).unwrap();
    assert!(
        view.commit_and_apply_uncontrolled(&mut doc, &mut history)
            .unwrap()
            .is_some()
    );
    assert_eq!(doc.curve_track(track).unwrap().dense_to_key(), &[id]);
    assert_eq!(times(&doc, track, ReadView::Committed), [Tick(118)]);
    assert!(history.undo(&mut doc).unwrap().is_some());
    assert_eq!(times(&doc, track, ReadView::Committed), [Tick(100)]);
    assert!(history.undo(&mut doc).unwrap().is_none());
}

#[test]
fn scrubbing_produces_only_seeks_and_leaves_the_shared_document_alone() {
    let mut doc = setup(13);
    let (track, [_]) = add_curve(&mut doc, None, [key(100, 1.0)]);
    let mut first = session(1);
    let mut second = session(2);
    let mut history = HistoryStack::default();
    let head = doc.history_head();
    for input in [
        down((50.0, 10.0), Modifiers::default()),
        motion((130.0, 40.0)),
        up((160.0, 40.0)),
    ] {
        let outcome = first
            .handle_input_uncontrolled(&mut doc, &mut history, input)
            .unwrap();
        assert_eq!(outcome.playback_interval.unwrap().mode, TraversalMode::Seek);
    }
    assert_eq!(first.playback().playhead(), real(160));
    assert_eq!(second.playback().playhead(), real(-100));
    assert_eq!(second.sync_document(&mut doc).unwrap(), None);
    assert_eq!(doc.history_head(), head);
    assert_eq!(doc.preview().active_lease(), None);
    assert_eq!(times(&doc, track, ReadView::Committed), [Tick(100)]);
    assert!(history.undo_label().is_none());
}

#[test]
fn marquee_and_summary_drag_exclude_locked_descendants() {
    let mut doc = setup(14);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (open, [open_key]) = add_curve(&mut doc, Some(group), [key(100, 1.0)]);
    let locked_group = doc.add_track(Some(group), TrackKind::Group).unwrap();
    let (blocked, [_]) = add_curve(&mut doc, Some(locked_group), [key(100, 2.0)]);
    lock(&mut doc, locked_group);
    let clip_row = clip_track(&mut doc);
    let clip_id = clip(&mut doc, clip_row, 90, 120);
    let locked_row = clip_track(&mut doc);
    clip(&mut doc, locked_row, 90, 120);
    lock(&mut doc, locked_row);
    let mut view = session(1);
    view.handle_input(&mut doc, down((60.0, 55.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((130.0, 180.0))).unwrap();
    assert!(view.overlay_input().selection_rect.is_some());
    assert_eq!(view.selection.keys, [(open, open_key)]);
    assert_eq!(view.selection.clips, [clip_id]);
    view.handle_input(&mut doc, up((130.0, 180.0))).unwrap();
    assert!(view.overlay_input().selection_rect.is_none());
    view.collapsed_tracks.push(group);
    assert_eq!(
        view.hit_test(&doc, (100.0, 40.0)),
        HitTarget::SummaryKey {
            group_track: group,
            tick: Tick(100)
        }
    );
    begin(&mut view, &mut doc, (100.0, 40.0));
    view.handle_input(&mut doc, motion((130.0, 40.0))).unwrap();
    assert_eq!(times(&doc, open, view.read_view()), [Tick(130)]);
    assert_eq!(times(&doc, blocked, view.read_view()), [Tick(100)]);
}

#[test]
fn pruning_generations_does_not_select_a_reused_slot() {
    let mut doc = setup(15);
    let (track, [old]) = add_curve(&mut doc, None, [key(100, 1.0)]);
    let mut selection = SelectionSet {
        tracks: vec![track],
        keys: vec![(track, old)],
        ..SelectionSet::default()
    };
    let fresh = doc
        .edit_curve_track(track, |curve| {
            curve.remove_key(old)?;
            curve.insert_key(key(200, 2.0))
        })
        .unwrap();
    assert_eq!(old.index(), fresh.index());
    assert_ne!(old, fresh);
    selection.prune_stale(&doc);
    assert_eq!(selection.keys.len(), 0);
    assert_eq!(selection.tracks, [track]);
    doc.remove_track(track).unwrap();
    selection.prune_stale(&doc);
    assert_eq!(selection.tracks.len(), 0);
}

#[test]
fn hit_priority_across_panes_and_folded_rows() {
    let mut doc = setup(16);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let first = CurveKey {
        tangent: KeyTangent {
            interpolation: Interpolation::CubicBezier,
            out_dt: 4.0,
            ..KeyTangent::default()
        },
        ..key(100, 0.0)
    };
    let (track, [key_id, _]) = add_curve(&mut doc, Some(group), [first, key(160, 1.0)]);
    let clip_row = clip_track(&mut doc);
    let clip_id = clip(&mut doc, clip_row, 220, 270);
    let marker_row = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let marker = doc
        .add_marker(
            marker_row,
            Marker::new(range(220, 220), PayloadId(0), "cue".into()),
        )
        .unwrap();
    let view = viewport();
    let mut overlay = ViewOverlayInput {
        playhead: real(-100),
        selected_keys: &[(track, key_id)],
        ..ViewOverlayInput::default()
    };
    let hit = |view, overlay, point| {
        HitTest::new(&doc, view, ReadView::Committed, overlay).hit_test(point)
    };
    assert!(
        matches!(hit(&view, overlay, (100.0, 64.0)), HitTarget::Key { keys, .. } if keys.primary == key_id)
    );
    assert_eq!(
        hit(&view, overlay, (222.0, 88.0)),
        HitTarget::ClipEdge {
            track: clip_row,
            clip: clip_id,
            edge: ClipEdge::Start
        }
    );
    assert_eq!(
        hit(&view, overlay, (235.0, 88.0)),
        HitTarget::ClipBody {
            track: clip_row,
            clip: clip_id
        }
    );
    assert_eq!(
        hit(&view, overlay, (220.0, 112.0)),
        HitTarget::Marker {
            track: marker_row,
            marker
        }
    );
    let collapsed = [group];
    overlay.collapsed_tracks = &collapsed;
    assert_eq!(
        hit(&view, overlay, (100.0, 40.0)),
        HitTarget::SummaryKey {
            group_track: group,
            tick: Tick(100)
        }
    );
    assert_eq!(
        hit(&view, overlay, (100.0, 64.0)),
        HitTarget::TrackRow { track: clip_row }
    );
    overlay.collapsed_tracks = &[];
    for mode in [
        ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ViewMode::Split {
            split_ratio: 0.5,
            y_mode: YAxisMode::Raw,
        },
    ] {
        let view = Viewport2D { mode, ..view };
        let hit = |overlay, pointer| {
            HitTest::new(&doc, &view, ReadView::Committed, overlay).hit_test(pointer)
        };
        let (top, bottom) = view.pane_y_ranges().graph.unwrap();
        let point = (104.0, f32::midpoint(top, bottom));
        assert_eq!(
            hit(overlay, point),
            HitTarget::TangentHandle {
                track,
                key: key_id,
                side: HandleSide::Out
            }
        );
        overlay.retime_cage = Some(RetimeCageBounds {
            min_tick: Tick(104),
            max_tick: Tick(150),
            min_val: Some(-1.0),
            max_val: Some(1.0),
            pivot_tick: Tick(125),
        });
        assert_eq!(
            hit(overlay, point),
            HitTarget::RetimeCageHandle(CageHandle::Left)
        );
        overlay.playhead = real(104);
        assert_eq!(
            hit(overlay, point),
            HitTarget::RetimeCageHandle(CageHandle::Left)
        );
        let mut global_oracle = HitTest::new(&doc, &view, ReadView::Committed, overlay);
        global_oracle.playhead_hit_mode = crate::interaction::PlayheadHitMode::GlobalPriority;
        assert_eq!(global_oracle.hit_test(point), HitTarget::Playhead);
        overlay.retime_cage = None;
        overlay.playhead = real(-100);
        if matches!(mode, ViewMode::Split { .. }) {
            assert!(
                matches!(hit(overlay, (100.0, 64.0)), HitTarget::Key { keys, .. } if keys.primary == key_id)
            );
        }
    }
    assert_eq!(hit(&view, overlay, (60.0, 5.0)), HitTarget::Ruler);
    assert_eq!(hit(&view, overlay, (-1.0, 5.0)), HitTarget::Empty);
}

#[test]
fn tangent_drag_preserves_mode_and_locks_the_normalized_axis() {
    for mode in [
        TangentMode::Free,
        TangentMode::Aligned,
        TangentMode::Vector,
        TangentMode::AutoClamped,
    ] {
        let mut doc = setup(17);
        let tangent = KeyTangent {
            in_dt: -10.0,
            in_dv: -0.5,
            out_dt: 10.0,
            out_dv: 0.5,
            tangent_mode: mode,
            interpolation: Interpolation::CubicBezier,
            flags: crate::curve::TangentFlags::WEIGHTED,
        };
        let (track, [_, id, _]) = add_curve(
            &mut doc,
            None,
            [
                key(60, 0.0),
                CurveKey::new(Tick(100), 2.0, tangent),
                key(140, 4.0),
            ],
        );
        let mut view = session(1);
        view.viewport.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        };
        view.selection.keys.push((track, id));
        let start = (110.0, 122.5);
        begin(&mut view, &mut doc, start);
        assert_eq!(view.overlay_input().extremum_lock, Some((0.0, 4.0)));
        view.handle_input(&mut doc, motion((120.0, 100.0))).unwrap();
        let edited = preview_keys(&doc, track, view.read_view())[1].1.tangent;
        let expected_mode = match mode {
            TangentMode::Free => TangentMode::Free,
            TangentMode::Aligned
            | TangentMode::Vector
            | TangentMode::Auto
            | TangentMode::AutoClamped => TangentMode::Aligned,
        };
        assert_eq!(edited.tangent_mode, expected_mode);
        assert_eq!(edited.out_dt.to_bits(), 20.0_f64.to_bits());
        match expected_mode {
            TangentMode::Free => assert_eq!(edited.in_dv.to_bits(), tangent.in_dv.to_bits()),
            TangentMode::Aligned => assert_eq!(
                (edited.in_dv / edited.in_dt).to_bits(),
                (edited.out_dv / edited.out_dt).to_bits()
            ),
            _ => unreachable!(),
        }
        assert_eq!(view.overlay_input().extremum_lock, Some((0.0, 4.0)));
        view.handle_input(&mut doc, escape()).unwrap();
        assert_eq!(view.overlay_input().extremum_lock, None);
        assert_eq!(
            doc.curve_track(track).unwrap().key(id).unwrap().tangent,
            tangent
        );
    }
}

#[test]
fn warmed_live_key_drag_and_overlay_borrow_allocate_nothing() {
    let mut doc = setup(18);
    let (track, [id, _]) = add_curve(&mut doc, None, [key(100, 1.0), key(180, 2.0)]);
    let mut view = session(1);
    view.snap_config.enabled_time = true;
    begin(&mut view, &mut doc, (100.0, 40.0));
    view.handle_input(&mut doc, motion((140.0, 40.0))).unwrap();
    let allocations = allocation_counter::measure(|| {
        for index in 0..40 {
            let x = if index % 2 == 0 { 180.0 } else { 155.0 };
            let outcome = view.handle_input(&mut doc, motion((x, 40.0))).unwrap();
            assert!(matches!(outcome.lease_event, Some(LeaseEvent::Updated(_))));
            let overlay = core::hint::black_box(view.overlay_input());
            assert_eq!(overlay.selected_keys, &[(track, id)]);
        }
    });
    assert_eq!(allocations.bytes_total, 0);
    assert_eq!(allocations.count_total, 0);
}

proptest! {
    #[test]
    fn another_views_edit_or_undo_invalidates_the_old_lease(undo in any::<bool>(), dx in 10_i64..140) {
        let mut doc = setup(19);
        let original = key(100, -1.0);
        let host_key = key(106, 7.0);
        let (track, [id]) = add_curve(&mut doc, None, [original]);
        let mut a = session(1);
        let mut b = session(2);
        let mut history = HistoryStack::default();
        let external = EditDelta::new(&doc, vec![EditOp::UpdateCurveKey { track, id, key: host_key }]);
        if undo { history.record(apply_delta(&mut doc, &external).unwrap().into_inner().unwrap(), "Host edit").unwrap(); }
        let x = if undo { 106 } else { 100 };
        let old = begin(&mut a, &mut doc, (x as f32, 40.0));
        a.handle_input(&mut doc, motion(((x + dx) as f32, 40.0))).unwrap();
        b.follow_active_preview = true;
        prop_assert_eq!(times(&doc, track, b.read_view()), [Tick(x + dx)]);
        prop_assert_eq!(times(&doc, track, ReadView::Committed), [Tick(x)]);
        prop_assert!(b.selection.keys.is_empty());
        if undo { history.undo(&mut doc).unwrap(); } else { apply_delta(&mut doc, &external).unwrap().into_inner().unwrap(); }
        let expected = if undo { original } else { host_key };
        let current = begin(&mut b, &mut doc, (expected.tick.0 as f32, 40.0));
        let stamp = (doc.history_head(), doc.publish_rev(), doc.preview_seq());
        let outcome = a.handle_input(&mut doc, TimelineInput::WindowBlur).unwrap();
        prop_assert_eq!(outcome.lease_event, Some(LeaseEvent::Cancelled(old)));
        prop_assert_eq!(doc.preview().active_lease(), Some(current));
        prop_assert_eq!(doc.curve_track(track).unwrap().key(id), Some(expected));
        prop_assert_eq!((doc.history_head(), doc.publish_rev(), doc.preview_seq()), stamp);
        prop_assert!(a.handle_input(&mut doc, up((290.0, 40.0))).unwrap().commit_proposal().is_none());
    }

    #[test]
    fn cage_through_zero_and_reflection_preserve_gesture_keys(base in i64::MIN..i64::MAX - 500, partial in any::<bool>()) {
        let mut doc = setup(20);
        let mut first = key(base + 140, 0.0);
        first.pre_value = Some(-1.0);
        let second = CurveKey { tangent: KeyTangent { in_dt: -10.0, in_dv: 1.5, ..KeyTangent::default() }, ..key(base + 200, 2.0) };
        let (track, [a, b]) = add_curve(&mut doc, None, [first, second]);
        if partial { doc.edit_curve_track(track, |curve| curve.insert_key(key(base + 290, 3.0))).unwrap(); }
        let mut view = session(1);
        view.viewport.time_min = real(base);
        view.playback_mut().seek(real(base));
        view.retime_cage_enabled = true;
        view.selection.keys = vec![(track, a), (track, b)];
        let lease = begin(&mut view, &mut doc, (200.0, 40.0));
        view.handle_input(&mut doc, motion((140.0, 40.0))).unwrap();
        let keys = preview_keys(&doc, track, view.read_view());
        prop_assert_eq!((keys[0].0, keys[1].0), (a, b));
        prop_assert_eq!(keys[0].1.tick, keys[1].1.tick);
        prop_assert_eq!(times(&doc, track, ReadView::ActivePreview).len(), 1 + usize::from(partial));
        let oracle = HitTest::new(&doc, &view.viewport, ReadView::ActivePreview, ViewOverlayInput { playhead: real(base), ..ViewOverlayInput::default() });
        let HitTarget::Key { keys, .. } = oracle.hit_test((140.0, 40.0)) else { panic!("expected a key stack") };
        prop_assert_eq!(keys.companion_count, 1);
        let mut stack = [a; 2];
        prop_assert_eq!(oracle.write_key_stack(track, keys, &mut stack), 2);
        stack.sort_unstable();
        prop_assert_eq!(stack, [a, b]);
        view.handle_input(&mut doc, motion((80.0, 40.0))).unwrap();
        let keys = preview_keys(&doc, track, view.read_view());
        prop_assert_eq!((keys[0].0, keys[1].0), (a, b));
        prop_assert_eq!(keys[1].1.tick, Tick(base + 80));
        prop_assert_eq!(keys[1].1.tangent.out_dt.to_bits(), 10.0_f64.to_bits());
        prop_assert_eq!(keys[1].1.tangent.out_dv.to_bits(), 1.5_f64.to_bits());
        prop_assert_eq!(keys[1].1.tangent.interpolation, first.tangent.interpolation);
        view.handle_input(&mut doc, motion((200.0, 40.0))).unwrap();
        let keys = preview_keys(&doc, track, view.read_view());
        prop_assert_eq!(&keys[..2], &[(a, first), (b, second)]);
        prop_assert_eq!(view.handle_input(&mut doc, escape()).unwrap().lease_event, Some(LeaseEvent::Cancelled(lease)));
    }
}

#[test]
fn warmed_shift_marquee_with_non_empty_baseline_allocates_zero_bytes() {
    let mut doc = setup(31);
    let (track, [a, _b, _c]) = add_curve(
        &mut doc,
        None,
        [key(100, 0.0), key(200, 1.0), key(300, 2.0)],
    );
    let mut view = session(1);
    view.selection.keys.reserve(8);
    view.selection.keys.push((track, a));
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (150.0, 32.0),
            modifiers: shift,
        },
    )
    .unwrap();
    // Warm marquee past threshold and pre-size selection buffer.
    for x in [160.0_f32, 260.0, 340.0] {
        view.handle_input(
            &mut doc,
            TimelineInput::PointerMove {
                pointer_px: (x, 48.0),
                modifiers: shift,
            },
        )
        .unwrap();
    }
    let allocs = allocation_counter::measure(|| {
        for x in [310.0_f32, 240.0, 180.0, 250.0, 330.0] {
            view.handle_input(
                &mut doc,
                TimelineInput::PointerMove {
                    pointer_px: (x, 48.0),
                    modifiers: shift,
                },
            )
            .unwrap();
        }
    });
    assert_eq!(allocs.count_total, 0);
    assert_eq!(allocs.bytes_total, 0);
}

#[test]
fn expanded_group_row_hits_visible_summary_key_and_falls_back_to_row() {
    use crate::view::{TimelineViewSnapshot, build_view_snapshot};

    let mut doc = TimelineDoc::new(DocId(42));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    add_curve(&mut doc, Some(group), [key(10, 5.0)]);
    let view = session(2);
    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &view.viewport,
        &view.overlay_input(),
        &mut snapshot,
    )
    .unwrap();
    let marker = snapshot
        .summary_keys
        .iter()
        .find(|m| m.group_track_id == group && m.tick == Tick(10))
        .expect("expanded group row must emit summary key marker");

    let tester = HitTest::new(
        &doc,
        &view.viewport,
        ReadView::Committed,
        view.overlay_input(),
    );
    assert_eq!(
        tester.hit_test((marker.x_px, marker.row_y_px)),
        HitTarget::SummaryKey {
            group_track: group,
            tick: Tick(10),
        }
    );
    assert_eq!(
        tester.hit_test((marker.x_px + 80.0, marker.row_y_px)),
        HitTarget::TrackRow { track: group }
    );
}

#[test]
fn left_boundary_dual_valued_knot_matches_normalized_render_and_hit_test() {
    use crate::view::{TimelineViewSnapshot, build_view_snapshot};

    let mut doc = TimelineDoc::new(DocId(43));
    let mut k10 = key(10, 0.0);
    k10.pre_value = Some(-100.0);
    let (track, [_, key_at_10, _]) = add_curve(&mut doc, None, [key(0, 0.0), k10, key(20, 1.0)]);

    let mut view = session(3);
    view.viewport.time_min = Tick(10).into();
    view.viewport.time_spanned = 10.0;
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };

    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &view.viewport,
        &view.overlay_input(),
        &mut snapshot,
    )
    .unwrap();
    let drawn = snapshot
        .graph_keys
        .iter()
        .find(|k| k.track_id == track && k.key_id == key_at_10)
        .expect("dual-valued left-boundary key must be drawn in graph snapshot");

    let hit = view.hit_test(&doc, (drawn.position_px[0], drawn.position_px[1]));
    match hit {
        HitTarget::Key {
            track: hit_track,
            keys,
        } => {
            assert_eq!(hit_track, track);
            assert_eq!(keys.primary, key_at_10);
        }
        other => panic!("expected hit on drawn key at left boundary, got {other:?}"),
    }
}

#[test]
fn multi_track_normalized_drag_locks_and_scales_each_track_independently_zero_alloc() {
    use crate::eval::evaluate_curve_at_view;
    use crate::view::{TimelineViewSnapshot, build_view_snapshot};

    let mut doc = TimelineDoc::new(DocId(44));
    let (track_a, [_, a_mid, _]) =
        add_curve(&mut doc, None, [key(10, 0.0), key(50, 0.5), key(90, 1.0)]);
    let (track_b, [_, b_mid, _]) = add_curve(
        &mut doc,
        None,
        [key(10, 100.0), key(50, 150.0), key(90, 200.0)],
    );

    let mut view = session(4);
    view.viewport.time_min = Tick::ZERO.into();
    view.viewport.time_spanned = 100.0;
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.snap_config.enabled_time = false;
    view.snap_config.enabled_value = false;

    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &view.viewport,
        &view.overlay_input(),
        &mut snapshot,
    )
    .unwrap();
    let drawn_a = snapshot
        .graph_keys
        .iter()
        .find(|k| k.track_id == track_a && k.key_id == a_mid)
        .expect("track_a middle key")
        .position_px;

    // Select both middle keys, then start a vertical drag from track_a in the Graph Editor.
    view.selection.keys.push((track_a, a_mid));
    view.selection.keys.push((track_b, b_mid));
    let (top, bottom) = view.viewport.pane_y_ranges().graph.unwrap();
    let graph_height = bottom - top;

    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (drawn_a[0], drawn_a[1]),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();

    // Move upward by 25% of graph height (+0.5 normalized display units => +0.25 on [0,1], +25.0 on [100,200]).
    let dy_px = graph_height * 0.25;
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (drawn_a[0], drawn_a[1] - dy_px),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    build_view_snapshot(
        &mut doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut snapshot,
    )
    .unwrap();

    let range_a = snapshot
        .y_axis_info
        .normalization_ranges
        .iter()
        .find(|r| r.track_id == track_a)
        .unwrap();
    let range_b = snapshot
        .y_axis_info
        .normalization_ranges
        .iter()
        .find(|r| r.track_id == track_b)
        .unwrap();
    assert!((range_a.min - 0.0).abs() < 1e-9 && (range_a.max - 1.0).abs() < 1e-9);
    assert!((range_b.min - 100.0).abs() < 1e-9 && (range_b.max - 200.0).abs() < 1e-9);

    let val_a =
        evaluate_curve_at_view(&doc, track_a, view.read_view(), Tick(50).into(), None).unwrap();
    let val_b =
        evaluate_curve_at_view(&doc, track_b, view.read_view(), Tick(50).into(), None).unwrap();
    assert!(
        (val_a - 0.75).abs() < 1e-3,
        "expected track_a ~ 0.75, got {val_a}"
    );
    assert!(
        (val_b - 175.0).abs() < 1e-1,
        "expected track_b ~ 175.0, got {val_b}"
    );

    // Warmed steady-state normalized drag + snapshot rebuild must allocate 0 bytes.
    let allocs = allocation_counter::measure(|| {
        for step in 1..=5 {
            let y = drawn_a[1] - dy_px * (0.5 + 0.1 * step as f32);
            view.handle_input(
                &mut doc,
                TimelineInput::PointerMove {
                    pointer_px: (drawn_a[0], y),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
            build_view_snapshot(
                &mut doc,
                view.read_view(),
                &view.viewport,
                &view.overlay_input(),
                &mut snapshot,
            )
            .unwrap();
        }
    });
    assert_eq!(allocs.count_total, 0);
    assert_eq!(allocs.bytes_total, 0);
}

#[test]
fn reflection_uses_the_previous_selected_knot_across_a_constant_gap() {
    let mut doc = setup(601);
    let mut middle = key(120, 9.);
    middle.tangent.interpolation = Interpolation::Constant;
    let (track, [a, _, c]) = add_curve(&mut doc, None, [key(100, 1.), middle, key(140, 3.)]);
    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.selection.keys = vec![(track, a), (track, c)];
    begin(&mut view, &mut doc, (140., 40.));
    view.handle_input(&mut doc, motion((60., 40.))).unwrap();
    let keys = preview_keys(&doc, track, view.read_view());
    assert_eq!(keys[1].1, middle);
    let reflected = keys[2].1;
    assert_eq!(reflected.tick, Tick(60));
    assert_eq!(reflected.value.to_bits(), 3.0_f64.to_bits());
    assert_eq!(reflected.tangent.interpolation, Interpolation::Linear);
}

#[test]
fn delayed_history_command_rejects_a_new_publication() {
    use crate::interaction::TimelineCommand;
    let mut doc = setup(602);
    let mut view = session(1);
    let mut history = HistoryStack::default();
    let requested_at = doc.stamp();
    let mut outcome = view
        .execute_command(&mut doc, TimelineCommand::Undo)
        .unwrap();
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    history
        .record(doc.apply_owned(delta).unwrap().into_inner().unwrap(), "add")
        .unwrap();
    let stamp = doc.stamp();
    assert!(
        view.apply_input_outcome(&mut doc, &mut history, &mut outcome)
            .is_err()
    );
    assert_eq!(doc.stamp(), stamp);
    assert_eq!(history.undo_len(), 1);
    assert_eq!(
        outcome.history_command(),
        Some((crate::HistoryCommand::Undo, requested_at))
    );
}

#[test]
fn curve_permissions_follow_identity_and_tangent_bits_for_all_replacements() {
    use crate::interaction::EditCapabilities as Caps;
    let mut doc = setup(603);
    let original = key(80, 1.);
    let (track, [id]) = add_curve(&mut doc, None, [original]);
    let mut signed = original;
    signed.tangent.out_dv = -0.;
    let range = |keys| EditOp::ReplaceCurveRange {
        track,
        min_tick: Tick(0),
        max_tick: Tick(100),
        keys,
    };
    let allows = |caps: Caps, op| caps.allows_delta(&doc, &EditDelta::new(&doc, vec![op]));
    for op in [
        EditOp::UpdateCurveKey {
            track,
            id,
            key: signed,
        },
        EditOp::SetCurveTrackKeys {
            track,
            keys: vec![(id, signed)],
        },
        range(vec![(Some(id), signed)]),
    ] {
        assert!(!allows(Caps::KEY_EDIT, op.clone()));
        assert!(allows(Caps::TANGENT_EDIT, op));
    }
    for op in [
        EditOp::SetCurveTrackKeys {
            track,
            keys: vec![],
        },
        range(vec![]),
        range(vec![(None, original)]),
        range(vec![(Some(id), key(81, 1.))]),
    ] {
        assert!(allows(Caps::KEY_EDIT, op.clone()));
        assert!(!allows(Caps::TANGENT_EDIT, op));
    }
    signed.value = 2.;
    let mixed = range(vec![(Some(id), signed)]);
    assert!(!allows(Caps::KEY_EDIT, mixed.clone()));
    assert!(!allows(Caps::TANGENT_EDIT, mixed.clone()));
    assert!(allows(Caps::KEY_EDIT | Caps::TANGENT_EDIT, mixed));
}

#[test]
fn key_only_sessions_reject_tangent_scaling_on_every_commit_path() {
    use crate::interaction::EditCapabilities as Caps;
    for path in 0..3 {
        let mut doc = setup(604);
        let mut left = key(100, 1.);
        left.tangent.out_dt = 5.;
        let (track, [a, b]) = add_curve(&mut doc, None, [left, key(140, 2.)]);
        let mut view = session(1);
        view.set_edit_capabilities(&mut doc, Caps::SELECTION | Caps::KEY_EDIT)
            .unwrap();
        view.retime_cage_enabled = true;
        view.selection.keys = vec![(track, a), (track, b)];
        let mut history = HistoryStack::default();
        let stamp = doc.stamp();
        begin(&mut view, &mut doc, (140., 40.));
        view.handle_input(&mut doc, motion((180., 40.))).unwrap();
        let release = up((180., 40.));
        match path {
            0 => {
                let mut outcome = view.handle_input(&mut doc, release).unwrap();
                assert!(
                    view.apply_input_outcome(&mut doc, &mut history, &mut outcome)
                        .is_err()
                );
            }
            1 => assert!(
                view.handle_input_uncontrolled(&mut doc, &mut history, release)
                    .is_err()
            ),
            _ => assert!(
                view.commit_and_apply_uncontrolled(&mut doc, &mut history)
                    .is_err()
            ),
        }
        assert_eq!(doc.stamp(), stamp);
        assert_eq!(doc.preview().active_lease(), None);
        assert_eq!(view.captured_button(), None);
        assert_eq!(history.undo_len(), 0);
    }
}

#[test]
fn pending_drag_cancels_when_a_peer_updates_or_releases_preview() {
    for cancel in [false, true] {
        let mut doc = setup(605);
        let (track, _) = add_curve(&mut doc, None, [key(80, 1.)]);
        let lease = doc
            .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
            .unwrap();
        let mut view = session(1);
        view.follow_active_preview = true;
        view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
            .unwrap();
        assert_eq!(view.captured_button(), Some(PointerButton::Primary));
        if cancel {
            doc.cancel_lease(lease).unwrap();
        } else {
            doc.update_lease_curve(lease, track, |k| {
                Ok(CurveKey {
                    tick: Tick(85),
                    ..k.begin
                })
            })
            .unwrap();
        }
        let peer = doc.active_preview_stamp();
        view.handle_input(&mut doc, motion((115., 40.))).unwrap();
        assert_eq!(view.captured_button(), None);
        assert_eq!(doc.active_preview_stamp(), peer);
    }
}

#[test]
fn failed_warp_release_cancels_the_pointer_and_lease() {
    use crate::view::{TimelineViewSnapshot, update_view_snapshot};
    let mut doc = setup(606);
    let (track, _) = add_curve(&mut doc, None, [key(0, 0.), key(80, 1.), key(160, 0.)]);
    let lane = clip_track(&mut doc);
    let mut media = Clip::new(range(0, 160), Tick(0), FrameRate::default(), PayloadId(1)).unwrap();
    media.time_warp = crate::model::ClipTimeWarp::Curve(crate::ScalarCurveRef(track));
    media.available_range = Some(range(0, 2));
    doc.add_clip(lane, media).unwrap();
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let [x, y] = out.graph_keys[1].position_px;
    begin(&mut view, &mut doc, (x, y));
    let mut history = HistoryStack::default();
    let stamp = doc.stamp();
    // Live warp-curve drag rejects out-of-bounds overshoot immediately during drag, keeping
    // preview valid and leaving committed document unchanged on release.
    view.handle_input(&mut doc, motion((x, 30.))).unwrap();
    view.handle_input_uncontrolled(&mut doc, &mut history, up((x, 30.)))
        .unwrap();
    assert_eq!(view.captured_button(), None);
    assert_eq!(doc.active_preview_stamp(), None);
    assert_eq!(doc.stamp(), stamp);

    // Also verify a release-time commit failure (e.g. stale history head) cancels capture & lease.
    let mut stale_history = HistoryStack::default();
    let mut other_doc = setup(607);
    let _ = add_curve(&mut other_doc, None, [key(0, 0.)]);
    let applied = other_doc
        .apply_owned(EditDelta::new(
            &other_doc,
            vec![EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Group,
            }],
        ))
        .unwrap()
        .into_inner()
        .unwrap();
    stale_history.record(applied, "Advance head").unwrap();
    begin(&mut view, &mut doc, (x, y));
    view.handle_input(&mut doc, motion((x, y + 4.))).unwrap();
    assert!(
        view.handle_input_uncontrolled(&mut doc, &mut stale_history, up((x, y + 4.)))
            .is_err()
    );
    assert_eq!(view.captured_button(), None);
    assert_eq!(doc.active_preview_stamp(), None);
    assert_eq!(doc.stamp(), stamp);
}

#[test]
fn same_position_release_reapplies_fine_drag_modifiers() {
    let mut doc = setup(607);
    let (track, _) = add_curve(&mut doc, None, [key(80, 1.)]);
    let mut view = session(1);
    view.profile.fine_drag = crate::interaction::DragModifier::Ctrl;
    view.profile.fine_drag_scale = 0.5;
    begin(&mut view, &mut doc, (80., 40.));
    view.handle_input(&mut doc, motion((120., 40.))).unwrap();
    let release = TimelineInput::PointerUp {
        button: PointerButton::Primary,
        pointer_px: (120., 40.),
        modifiers: Modifiers {
            ctrl: true,
            ..Default::default()
        },
    };
    view.handle_input_uncontrolled(&mut doc, &mut HistoryStack::default(), release)
        .unwrap();
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(100)]);
}
