use super::*;
use crate::interaction::ArrowStepMode;
use crate::model::{Clip, ClipTrack, Marker, MarkerTrack};
use crate::time::ruler::RulerMode;
use crate::{
    CaptureEffect, ClipFieldEdit, ClipId, CoalesceKey, CommitKind, EditCapabilities as Caps,
    FrameRate, KeyFieldEdit, KeyMap, LinkGroupId, MarkerFieldEdit, MarkerId, PaneLinkPolicy,
    PayloadId, ProjectionDamage, RowHeightPolicy, TrackKindHeights,
};

fn rows() -> (MultiViewHost, SessionId, SessionId, TrackId) {
    let (mut doc, track, _) = fixture();
    for _ in 0..40 {
        doc.add_track(None, TrackKind::Group).unwrap();
    }
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let a = host.create_pane(viewport()).unwrap();
    let b = host.create_pane(viewport()).unwrap();
    for id in [a, b] {
        host.set_pane_link(
            id,
            Some(LinkGroupId::from_raw(1, 1)),
            PaneLinkPolicy::TIME_WINDOW | PaneLinkPolicy::GRAPH_Y,
        )
        .unwrap();
    }
    (host, a, b, track)
}

#[test]
fn graph_headers_borrow_the_snapshot_and_scroll_only_damages_rows() {
    let (mut host, a, _, track) = rows();
    host.set_view_mode(
        a,
        ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
    )
    .unwrap();
    host.rebuild_snapshot(a).unwrap();
    host.execute_outliner_command(
        a,
        OutlinerCommand::SelectTrack {
            track,
            intent: SelectionIntent::Replace,
        },
    )
    .unwrap();
    let (layers, snapshot) = host.update_snapshot(a).unwrap();
    assert!(
        layers.selection
            && !layers.rows
            && !layers.curves
            && snapshot.interaction.is_row_selected(0)
    );
    let mut revision = snapshot.layer_revisions.rows;
    for offset in [35., -35.] {
        assert!(host.scroll_tracks(a, offset).unwrap());
        let (layers, snapshot) = host.update_snapshot(a).unwrap();
        assert_eq!(
            layers,
            UpdatedLayers {
                rows: true,
                selection: true,
                ..Default::default()
            }
        );
        assert!(snapshot.damage().contains(&ProjectionDamage::Rows));
        let pane = host.pane(a).unwrap();
        let snapshot = pane.snapshot();
        assert!(core::ptr::eq(
            host.header_rows(a).unwrap(),
            snapshot.visible_rows.as_slice()
        ));
        assert_eq!(host.header_row_metrics(a).unwrap(), snapshot.row_metrics);
        assert_eq!(
            host.header_rows_revision(a).unwrap(),
            snapshot.layer_revisions.rows
        );
        assert!(pane.header_rows_revision() > revision);
        revision = pane.header_rows_revision();
    }
    let alloc = allocation_counter::measure(|| {
        for _ in 0..20 {
            for offset in [35., -35.] {
                host.scroll_tracks(a, offset).unwrap();
                assert!(host.update_snapshot(a).unwrap().0.rows);
                assert_ne!(host.header_rows(a).unwrap(), []);
            }
        }
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn viewport_candidates_are_atomic_and_links_follow_successful_edits() {
    let (mut host, a, b, _) = rows();
    for invalid in [
        ViewMode::Split {
            split_ratio: 0.01,
            y_mode: YAxisMode::Raw,
        },
        ViewMode::Split {
            split_ratio: f32::NAN,
            y_mode: YAxisMode::Raw,
        },
    ] {
        assert!(
            host.mutate_viewport(a, |v| {
                v.time_spanned = 72.;
                v.mode = invalid;
            })
            .is_err()
        );
    }
    assert!(
        host.editor(a)
            .unwrap()
            .mutate_viewport(|v| v.value_min = f64::NAN)
            .is_err()
    );
    for id in [a, b] {
        assert_eq!(host.pane(id).unwrap().session().viewport, viewport());
    }
    assert!(
        host.mutate_viewport(a, |v| {
            v.time_spanned = 200.;
            v.value_max = 5.;
            v.scroll_y_px = 1e6;
        })
        .unwrap()
    );
    let peer = host.pane(b).unwrap().session().viewport;
    assert_eq!(
        (peer.time_spanned, peer.value_max, peer.scroll_y_px),
        (200., 5., 0.)
    );
    assert_eq!(
        host.pane(a).unwrap().session().viewport.scroll_y_px,
        host.pane_query(a).unwrap().row_metrics().max_scroll_y_px
    );
    assert!(!host.mutate_viewport(a, |_| {}).unwrap());
    let ruler = RulerMode::Smpte { drop_frame: true };
    assert!(host.set_ruler_mode(a, ruler).unwrap());
    assert_eq!(
        host.pane(a).unwrap().session().viewport.ruler_mode,
        ruler.resolve_for_timebase(host.doc().timebase())
    );
}

#[test]
fn anchored_heights_preserve_the_row_and_sync_pending_link_fields() {
    let (mut host, a, b, track) = rows();
    let anchor = 95.;
    let row = |host: &MultiViewHost| {
        let query = host.pane_query(a).unwrap();
        let axis = query.row_axis();
        let index = axis.row_at_canvas_y(anchor, query.row_count()).unwrap();
        let (top, bottom) = axis.screen_bounds(index);
        (index, (f64::from(anchor) - top) / (bottom - top))
    };
    let before = row(&host);
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .viewport
        .time_spanned = 310.;
    host.set_row_height_policy(
        a,
        RowHeightPolicy::ByKind(TrackKindHeights::uniform(50.)),
        Some(anchor),
    )
    .unwrap();
    assert_eq!(host.pane(b).unwrap().session().viewport.time_spanned, 310.);
    assert_eq!(row(&host).0, before.0);
    assert!((row(&host).1 - before.1).abs() < 1e-5);
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .viewport
        .time_spanned = 320.;
    host.editor(a)
        .unwrap()
        .set_track_row_height(track, Some(80.), Some(anchor))
        .unwrap();
    assert_eq!(host.pane(b).unwrap().session().viewport.time_spanned, 320.);
    assert_eq!(row(&host).0, before.0);
    assert!((row(&host).1 - before.1).abs() < 1e-5);
    let valid = host.pane(a).unwrap().session().viewport;
    assert!(
        host.set_track_row_height(a, track, Some(-1.), Some(anchor))
            .is_err()
    );
    assert!(
        host.set_track_row_height(a, track, None, Some(f32::NAN))
            .is_err()
    );
    assert!(
        host.set_row_height_policy(
            a,
            RowHeightPolicy::ByKind(TrackKindHeights::uniform(0.)),
            Some(anchor)
        )
        .is_err()
    );
    assert_eq!(host.pane(a).unwrap().session().viewport, valid);
    assert_eq!(
        host.pane(a).unwrap().session().row_height_override(track),
        Some(80.)
    );
    assert!(host.set_track_row_height(a, track, None, None).unwrap());
}

#[test]
fn disabling_a_live_cage_releases_capture_and_preserves_committed_keys() {
    let (doc, track, keys) = fixture();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut()
        .selection
        .keys
        .extend(keys.map(|key| (track, key)));
    ws.set_retime_cage_enabled(true).unwrap();
    let cage = ws.rebuild_snapshot().unwrap().retime_cage_px.unwrap();
    let y = cage.sheet_y_range_px.unwrap().0 + 5.;
    ws.dispatch_input(TimelineInput::PointerDown {
        button: PointerButton::Primary,
        pointer_px: (cage.x1, y),
        modifiers: Modifiers::default(),
    })
    .unwrap();
    ws.dispatch_input(TimelineInput::PointerMove {
        pointer_px: (cage.x1 + 30., y),
        modifiers: Modifiers::default(),
    })
    .unwrap();
    assert_eq!(ws.active_gesture(), Some(GestureKind::RetimeCage));
    assert!(
        ws.set_view_mode(ViewMode::Split {
            split_ratio: 2.,
            y_mode: YAxisMode::Raw
        })
        .is_err()
    );
    assert_eq!(ws.active_gesture(), Some(GestureKind::RetimeCage));
    assert!(ws.editor().set_retime_cage_enabled(false).unwrap());
    assert_eq!(
        ws.take_pending_capture_release(),
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert!(ws.active_gesture().is_none() && ws.doc().active_preview_stamp().is_none());
    assert!(ws.update_snapshot().unwrap().1.retime_cage_px.is_none());
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(keys[2])
            .unwrap()
            .tick,
        Tick(120)
    );
    assert!(!ws.can_undo());
}

pub(super) fn mixed() -> (DopesheetWorkspace, TrackId, KeyId, ClipId, MarkerId) {
    let (mut doc, track, keys) = fixture();
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let clip = doc
        .add_clip(
            clips,
            Clip::new(
                TickRange::try_new(Tick(10), Tick(300)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let marker = doc
        .add_marker(
            markers,
            Marker::new(
                TickRange::try_new(Tick(20), Tick::ZERO).unwrap(),
                PayloadId(2),
                "cue".into(),
            ),
        )
        .unwrap();
    (
        DopesheetWorkspace::from_doc(doc, viewport()).unwrap(),
        track,
        keys[0],
        clip,
        marker,
    )
}

fn shortcut(key: TimelineKey) -> TimelineInput {
    let alt = matches!(key, TimelineKey::Left | TimelineKey::Right);
    TimelineInput::KeyDown {
        key,
        modifiers: Modifiers {
            alt,
            ctrl: !alt && key != TimelineKey::KeyK,
            ..Default::default()
        },
    }
}

#[test]
fn clipboard_and_commands_publish_once_and_nudges_have_distinct_undo_steps() {
    use TimelineKey as K;
    let (mut ws, track, key, clip, _) = mixed();
    ws.session_mut().profile.arrow_step_mode = ArrowStepMode::Tick(Tick(2));
    ws.session_mut().selection.keys.push((track, key));
    ws.editor().seek(Tick(200).into());
    let copied = ws.dispatch_input(shortcut(K::KeyC)).unwrap();
    assert!(copied.consumed && copied.pending_action.is_none() && copied.committed.is_none());
    assert_eq!(ws.editor().clipboard().unwrap().anchor_tick, Tick(90));
    for (index, (key, kind, label)) in [
        (K::KeyV, CommitKind::Inserted, "Paste keys"),
        (K::KeyD, CommitKind::Inserted, "Duplicate keys"),
        (K::Right, CommitKind::Moved, "Nudge selection"),
        (K::Left, CommitKind::Moved, "Nudge selection"),
        #[cfg(feature = "nle")]
        (K::KeyK, CommitKind::Edited, "Split clips"),
    ]
    .into_iter()
    .enumerate()
    {
        if key == K::KeyK {
            assert!(ws.dispatch_input(shortcut(K::KeyA)).unwrap().consumed);
            assert!(ws.session().selection.clips.contains(&clip));
            assert_eq!(ws.session().selection.keys.len(), 5);
        }
        let out = ws.dispatch_input(shortcut(key)).unwrap();
        assert!(
            out.consumed
                && out.pending_action.is_none()
                && out.needs_redraw
                && out.changes.document_changed
        );
        assert_eq!(out.committed.as_ref(), ws.last_commit());
        let summary = out.committed.unwrap();
        assert_eq!((summary.kind, summary.label.as_str()), (kind, label));
        assert_eq!(ws.history().undo_len(), index + 1);
        if key == K::KeyV {
            assert!(out.changes.selection_changed);
            assert!(
                ws.doc()
                    .curve_track(track)
                    .unwrap()
                    .times()
                    .contains(&Tick(200))
            );
        }
    }
    #[cfg(feature = "nle")]
    assert_eq!(ws.doc().clip(clip).unwrap().duration, Tick(190));
    ws.editor().set_clipboard(None);
    assert!(ws.clipboard().is_none());
}

#[test]
fn shared_clipboard_rechecks_capabilities_for_delayed_actions_and_respects_key_maps() {
    use TimelineKey as K;
    let (mut host, [a, b, _], _, _) = host_fixture();
    host.execute_command(a, TimelineCommand::CopySelection)
        .unwrap();
    assert_eq!(
        host.editor(b).unwrap().clipboard().unwrap().anchor_tick,
        Tick(90)
    );
    host.editor(b).unwrap().seek(Tick(240).into());
    for (key, allowed) in [
        (K::KeyC, Caps::KEY_EDIT),
        (K::KeyV, Caps::KEY_EDIT),
        (K::KeyV, Caps::CLIPBOARD),
    ] {
        let mut delayed = host.handle_input(b, shortcut(key)).unwrap();
        assert!(delayed.pending_action.is_some());
        let caps = host.pane(b).unwrap().session().edit_capabilities();
        host.set_edit_capabilities(b, allowed).unwrap();
        assert!(matches!(
            host.apply_input_outcome(b, &mut delayed),
            Err(CoreError::EditRejected(_))
        ));
        assert!(delayed.pending_action.is_some());
        host.reject_pending().unwrap();
        for denied in [key, K::KeyD, K::KeyK, K::KeyA] {
            let out = host.dispatch_input(b, shortcut(denied)).unwrap();
            assert!(!out.consumed && out.committed.is_none());
        }
        host.set_edit_capabilities(b, caps).unwrap();
    }
    host.editor(b)
        .unwrap()
        .set_key_map(KeyMap::empty())
        .unwrap();
    assert!(!host.dispatch_input(b, shortcut(K::KeyV)).unwrap().consumed);
    assert!(!host.can_undo());
    let out = host
        .execute_command(b, TimelineCommand::PasteAtPlayhead)
        .unwrap();
    assert_eq!(out.committed.unwrap().kind, CommitKind::Inserted);
    assert_eq!(host.history().undo_len(), 1);
    assert_ne!(
        host.pane(a).unwrap().session().selection.keys,
        host.pane(b).unwrap().session().selection.keys
    );
}

#[test]
fn property_scrubs_keep_every_publication_but_restore_each_initial_value_in_one_undo() {
    let (mut ws, track, key, clip, marker) = mixed();
    let coalesce = Some(CoalesceKey(47));
    let start = ws.doc().publish_rev();
    let old_color = ws.doc().marker(marker).unwrap().color_token;
    for i in 1..=100 {
        let receipt = ws
            .apply_key_field_edit(track, key, KeyFieldEdit::Value(f64::from(i)), coalesce)
            .unwrap()
            .unwrap();
        let commit = ws.last_commit().unwrap();
        assert_eq!(commit.stamp, receipt.after_stamp);
        assert_eq!(commit.label, "Edit key field");
        assert_eq!(commit.counts.keys, 1);
    }
    assert_eq!(ws.history().undo_len(), 1);
    ws.break_history_coalescing();
    for i in 1..=100 {
        let receipt = ws
            .editor()
            .apply_clip_field_edit(clip, ClipFieldEdit::Start(Tick(10 + i)), coalesce)
            .unwrap()
            .unwrap();
        let commit = ws.last_commit().unwrap();
        assert_eq!(commit.stamp, receipt.after_stamp);
        assert_eq!(commit.label, "Edit clip field");
        assert_eq!(commit.counts.clips, 1);
    }
    assert_eq!(ws.history().undo_len(), 2);
    ws.editor().break_history_coalescing();
    for i in 1..=100 {
        let receipt = ws
            .apply_marker_field_edit(marker, MarkerFieldEdit::ColorToken(old_color ^ i), coalesce)
            .unwrap()
            .unwrap();
        let commit = ws.last_commit().unwrap();
        assert_eq!(commit.stamp, receipt.after_stamp);
        assert_eq!(commit.label, "Edit marker field");
        assert_eq!(commit.counts.markers, 1);
    }
    assert_eq!(ws.doc().publish_rev(), start + 300);
    assert_eq!(ws.history().undo_len(), 3);
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().marker(marker).unwrap().color_token, old_color);
    assert_eq!(ws.doc().clip(clip).unwrap().start, Tick(110));
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().clip(clip).unwrap().start, Tick(10));
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(key).unwrap().value,
        100.
    );
    ws.undo().unwrap().unwrap();
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(key).unwrap().value,
        0.
    );
    assert!(!ws.can_undo());
    for _ in 0..3 {
        ws.redo().unwrap().unwrap();
    }
    assert_eq!(
        ws.doc().marker(marker).unwrap().color_token,
        old_color ^ 0x64
    );
    assert_eq!(ws.doc().clip(clip).unwrap().start, Tick(110));
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(key).unwrap().value,
        100.
    );
}

#[test]
fn property_permissions_are_checked_even_for_no_change_or_invalid_input() {
    let (mut ws, track, key, clip, marker) = mixed();
    let stamp = ws.stamp();
    for allowed in [Caps::HISTORY, Caps::read_only()] {
        ws.set_edit_capabilities(allowed).unwrap();
        for result in [
            ws.apply_key_field_edit(track, key, KeyFieldEdit::Value(0.), None),
            ws.apply_key_field_edit(track, key, KeyFieldEdit::OutDv(f64::NAN), None),
            ws.apply_clip_field_edit(clip, ClipFieldEdit::Duration(Tick(-1)), None),
            ws.editor()
                .apply_marker_field_edit(marker, MarkerFieldEdit::Label("new".into()), None),
        ] {
            assert!(matches!(result, Err(CoreError::EditRejected(_))));
        }
    }
    ws.set_edit_capabilities(Caps::HISTORY | Caps::KEY_EDIT)
        .unwrap();
    assert!(matches!(
        ws.apply_key_field_edit(track, key, KeyFieldEdit::InDv(1.), None),
        Err(CoreError::EditRejected(_))
    ));
    assert_eq!(ws.stamp(), stamp);
    assert!(ws.last_commit().is_none());
    let coalesce = Some(CoalesceKey(1));
    let first = crate::plan_key_field_edit(ws.doc(), track, key, KeyFieldEdit::Value(8.))
        .unwrap()
        .into_inner()
        .unwrap();
    ws.apply_edit_coalesced(&first, "Drag", coalesce).unwrap();
    let second = crate::plan_key_field_edit(ws.doc(), track, key, KeyFieldEdit::Value(9.)).unwrap();
    ws.editor()
        .apply_outcome_coalesced(second, "Drag", coalesce)
        .unwrap();
    assert_eq!(ws.history().undo_len(), 1);
}

#[test]
fn external_preview_changes_cancel_stale_gestures_without_resetting_history() {
    let (mut host, [a, b, c], track, [key, ..]) = host_fixture();
    host.apply_key_field_edit(a, track, key, KeyFieldEdit::Value(1.), None)
        .unwrap();
    let stamp = host.stamp();
    for id in [a, b, c] {
        host.update_snapshot(id).unwrap();
    }
    host.handle_input(b, down(280.)).unwrap();
    let foreign = host
        .doc_mut()
        .begin_local_lease(
            SessionId(999),
            &[(track, vec![key])],
            crate::model::preview::LocalEditIntent::default(),
        )
        .unwrap();
    host.reconcile_external_doc_edit().unwrap();
    assert!(host.doc().validate_lease(foreign).is_err());
    for id in [a, b, c] {
        let pane = host.pane(id).unwrap();
        assert!(pane.session().active_gesture().is_none());
        assert!(pane.snapshot().identity.is_none());
        host.update_snapshot(id).unwrap();
    }
    assert_eq!(
        host.take_pending_capture_release(b),
        CaptureEffect::Release(PointerButton::Primary)
    );
    for cancel in [false, true] {
        host.dispatch_input(a, down(90.)).unwrap();
        host.dispatch_input(a, motion(95.)).unwrap();
        let (lease, seq) = host.doc().active_preview_stamp().unwrap();
        host.reconcile_external_doc_edit().unwrap();
        assert_eq!(host.doc().active_preview_stamp(), Some((lease, seq)));
        if cancel {
            host.doc_mut().cancel_lease(lease).unwrap();
        } else {
            host.doc_mut()
                .update_local_lease(lease, |_, point| Ok(point.begin))
                .unwrap();
        }
        host.reconcile_external_doc_edit().unwrap();
        assert!(host.doc().active_preview_stamp().is_none());
        assert!(host.pane(a).unwrap().session().active_gesture().is_none());
        assert_eq!(
            host.take_pending_capture_release(a),
            CaptureEffect::Release(PointerButton::Primary)
        );
        assert_eq!(host.stamp(), stamp);
        assert_eq!(host.history().undo_len(), 1);
    }
    host.undo().unwrap().unwrap();
    assert_eq!(
        host.doc()
            .curve_track(track)
            .unwrap()
            .key(key)
            .unwrap()
            .value,
        0.
    );
}

#[test]
fn controlled_marker_only_drag_and_trim_publish() {
    for (x, start, duration) in [(90., 70, 60), (60., 70, 50), (120., 60, 70)] {
        let mut doc = TimelineDoc::new(DocId(1001));
        let t = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        let marker = doc
            .add_marker(
                t,
                Marker::new(
                    TickRange::try_new(Tick(60), Tick(60)).unwrap(),
                    PayloadId(1),
                    "cue".into(),
                ),
            )
            .unwrap();
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let id = host.create_pane(viewport()).unwrap();
        host.pane_mut(id)
            .unwrap()
            .session_mut()
            .snap_config
            .enabled_time = false;
        host.set_edit_capabilities(id, Caps::review_markers_only())
            .unwrap();
        host.handle_input(id, down(x)).unwrap();
        host.handle_input(id, motion(x + 10.)).unwrap();
        let mut out = host.handle_input(id, up(x + 10.)).unwrap();
        assert!(
            host.pending_transaction()
                .unwrap()
                .preview_stamp()
                .is_some()
        );
        host.apply_input_outcome(id, &mut out).unwrap().unwrap();
        assert_eq!(
            host.doc().marker(marker).unwrap().range,
            TickRange::try_new(Tick(start), Tick(duration)).unwrap()
        );
    }
}

#[test]
fn delayed_clipboard_is_bound_to_pane_publication_and_paste_options() {
    use TimelineKey as K;
    let (mut host, [a, b, _], t, _) = host_fixture();
    let mut duplicate = host.handle_input(a, shortcut(K::KeyD)).unwrap();
    host.set_edit_capabilities(a, Caps::KEY_EDIT).unwrap();
    assert!(host.apply_input_outcome(a, &mut duplicate).is_err());
    host.set_edit_capabilities(a, Caps::full()).unwrap();
    host.dispatch_input(a, shortcut(K::KeyC)).unwrap();
    host.editor(a).unwrap().seek(Tick(250).into());
    let mut paste = host.handle_input(a, shortcut(K::KeyV)).unwrap();
    assert!(host.apply_input_outcome(b, &mut paste).is_err());
    let saved = host.clipboard().cloned();
    host.set_clipboard(None);
    host.editor(a).unwrap().seek(Tick(300).into());
    host.pane_mut(a).unwrap().session_mut().selection.clear();
    host.apply_input_outcome(a, &mut paste).unwrap().unwrap();
    assert!(!paste.changes.selection_changed);
    assert_eq!(
        host.doc().curve_track(t).unwrap().times().last(),
        Some(&Tick(250))
    );
    host.set_clipboard(saved);
    host.editor(b).unwrap().seek(Tick(100).into());
    let mut collision = host.handle_input(b, shortcut(K::KeyV)).unwrap();
    host.pane_mut(b).unwrap().session_mut().key_collision_policy = KeyCollisionPolicy::Reject;
    assert!(
        host.apply_input_outcome(b, &mut collision)
            .unwrap()
            .is_none()
    );
    host.editor(b).unwrap().seek(Tick(350).into());
    let mut copy = host.handle_input(b, shortcut(K::KeyC)).unwrap();
    let mut paste = host.handle_input(b, shortcut(K::KeyV)).unwrap();
    assert!(host.apply_input_outcome(a, &mut copy).is_err());
    host.reload_doc(host.doc().clone()).unwrap();
    for out in [&mut copy, &mut paste] {
        assert!(host.apply_input_outcome(b, out).is_err());
        assert!(out.has_pending_action());
    }
}

#[test]
fn empty_copy_preserves_clipboard_and_profile_clears_owned_overrides() {
    let (mut ws, t, key, clip, marker) = mixed();
    ws.session_mut().selection.keys.push((t, key));
    ws.execute_command(TimelineCommand::CopySelection).unwrap();
    let mut delayed = ws.handle_input(shortcut(TimelineKey::KeyC)).unwrap();
    ws.session_mut().selection.clear();
    ws.session_mut().selection.clips.push(clip);
    ws.session_mut().selection.markers.push(marker);
    assert!(
        !ws.execute_command(TimelineCommand::CopySelection)
            .unwrap()
            .consumed
    );
    ws.apply_input_outcome(&mut delayed).unwrap();
    assert_eq!(ws.clipboard().unwrap().anchor_tick, Tick(90));
    let mut prefs = ws.session().preferences();
    prefs
        .profile
        .snap_policy
        .value_snap_per_unit
        .push((crate::model::UnitTag::Custom(1), 0.25));
    let (host, id) = ws.parts_mut();
    let (doc, pane) = host.sync_pane(id).unwrap();
    pane.session_mut().apply_preferences(doc, prefs).unwrap();
    assert_eq!(ws.session().snap_policy().value_snap_per_unit.len(), 1);
    ws.set_interaction_profile(InteractionProfile::default());
    assert_eq!(ws.session().snap_policy().value_snap_per_unit, []);
}

#[test]
fn empty_history_jump_and_disconnected_tick_reconcile_foreign_live_state() {
    let (mut host, [a, ..], track, _) = host_fixture();
    let jump = host.history().jump_stamp().unwrap();
    host.handle_input(a, down(90.)).unwrap();
    host.handle_input(a, motion(95.)).unwrap();
    let live = host.doc().preview().active_lease().unwrap();
    host.doc_mut()
        .update_local_lease(live, |_, k| {
            Ok(CurveKey {
                tick: Tick(170),
                ..k.begin
            })
        })
        .unwrap();
    assert!(host.jump_history_stamped(jump, 0).unwrap().is_none());
    assert!(host.doc().validate_lease(live).is_err());
    assert!(
        host.dispatch_input(a, up(170.))
            .unwrap()
            .committed
            .is_none()
    );
    assert!(!host.can_undo());
    host.doc_mut().add_track(None, TrackKind::Group).unwrap();
    let foreign = lease(host.doc_mut(), track);
    let out = host
        .handle_input(a, TimelineInput::TickDt(TickReal::ZERO))
        .unwrap();
    assert!(out.changes.document_changed && out.changes.preview_changed);
    assert!(host.doc().validate_lease(foreign).is_err());
}
