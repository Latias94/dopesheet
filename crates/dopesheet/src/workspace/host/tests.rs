use super::*;
use crate::model::{CurveKey, CurveTrack, Marker, MarkerTrack, TrackKind, TrackProperties};
use crate::transaction::EditOp;
use crate::view::ProjectionDamage as Damage;
use crate::{PayloadId, Tick, TickRange};

fn fixture() -> (MultiViewHost, SessionId, TrackId, crate::KeyId) {
    let mut doc = TimelineDoc::new(DocId(601));
    let mut curve = CurveTrack::default();
    let key = curve
        .insert_key(CurveKey::new(
            Tick(50),
            1.,
            crate::curve::KeyTangent::default(),
        ))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let pane = host
        .create_pane_with_profile(
            Viewport2D {
                time_spanned: 400.,
                canvas_px: (400., 280.),
                ..Default::default()
            },
            InteractionProfile::default(),
        )
        .unwrap();
    (host, pane, track, key)
}

fn rename(host: &mut MultiViewHost, track: TrackId, name: &str) {
    let delta = EditDelta::new(
        host.doc(),
        alloc::vec![EditOp::SetTrackProperties {
            track,
            properties: TrackProperties {
                name: name.into(),
                ..Default::default()
            }
        }],
    );
    host.apply_edit(&delta, "Rename").unwrap().unwrap();
}

#[test]
fn pane_cursors_retain_unaffected_layers_and_detect_gaps() {
    let (mut host, pane, track, key) = fixture();
    host.set_publication_log_capacity(2);
    let slow = host.create_pane(Viewport2D::default()).unwrap();
    let (all_layers, _) = host.update_snapshot(slow).unwrap();
    let initial = host.update_snapshot(pane).unwrap().1.identity.unwrap();
    rename(&mut host, track, "first");
    assert_eq!(host.pane(pane).unwrap().snapshot.identity, Some(initial));
    assert!(matches!(
        host.pending_changes(pane),
        PendingPaneChanges::Incremental(changes) if changes.len() == 1
    ));
    let (layers, out) = host.update_snapshot(pane).unwrap();
    assert_eq!(
        layers,
        UpdatedLayers {
            rows: true,
            ..Default::default()
        }
    );
    assert_eq!(out.damage(), [Damage::Rows]);
    assert!(matches!(
        host.pending_changes(pane),
        PendingPaneChanges::UpToDate
    ));
    let delta = EditDelta::new(
        host.doc(),
        alloc::vec![EditOp::UpdateCurveKey {
            track,
            id: key,
            key: CurveKey::new(Tick(100), 2., crate::curve::KeyTangent::default())
        }],
    );
    host.apply_edit(&delta, "Edit").unwrap();
    assert!(matches!(
        host.pending_changes(slow),
        PendingPaneChanges::Incremental(changes) if changes.len() == 2
    ));
    let (layers, out) = host.update_snapshot(pane).unwrap();
    assert!(layers.geometry && !layers.ruler && !layers.curves);
    assert_eq!(out.dopesheet_keys[0].tick, Tick(100));
    assert_eq!(out.damage(), [Damage::Rows, Damage::Track(track)]);
    host.undo().unwrap();
    assert_eq!(host.pending_changes(slow), PendingPaneChanges::FullRebuild);
    let overflow = allocation_counter::measure(|| {
        let (layers, snapshot) = host.update_snapshot(slow).unwrap();
        assert_eq!(layers, all_layers);
        assert_eq!(snapshot.damage(), [Damage::FullRebuild]);
        assert_eq!(snapshot.dopesheet_keys[0].tick, Tick(50));
    });
    assert_eq!(overflow.bytes_total, 0);
    host.redo().unwrap();
    assert!(matches!(
        host.pending_changes(pane),
        PendingPaneChanges::Incremental(changes) if changes.len() == 2
    ));
    let alloc = allocation_counter::measure(|| {
        let (layers, out) = host.update_snapshot(pane).unwrap();
        assert!(layers.geometry && !layers.ruler);
        assert_eq!(out.dopesheet_keys[0].tick, Tick(100));
    });
    assert_eq!(alloc.bytes_total, 0);
    host.doc_mut().add_track(None, TrackKind::Group).unwrap();
    host.reconcile_external_doc_edit().unwrap();
    assert_eq!(host.pending_changes(pane), PendingPaneChanges::FullRebuild);
    host.update_snapshot(pane).unwrap();
    host.reload_doc(host.doc().clone()).unwrap();
    assert_eq!(host.pending_changes(pane), PendingPaneChanges::FullRebuild);
}

#[test]
fn shared_playhead_preserves_laps_and_steps_independent_sources_once() {
    use crate::interaction::{Modifiers, TimelineKey};
    let (mut host, a, _, _) = fixture();
    let b = host.create_pane(Viewport2D::default()).unwrap();
    let c = host.create_pane(Viewport2D::default()).unwrap();
    for (id, group) in [(a, 1), (b, 1), (c, 2)] {
        host.set_clock_binding(
            id,
            crate::ClockBinding::Group(crate::ClockGroupId(u64::from(group))),
        )
        .unwrap();
        host.set_pane_link(
            id,
            Some(LinkGroupId::from_raw(group, 1)),
            PaneLinkPolicy::PLAYHEAD,
        )
        .unwrap();
    }
    let range = TickRange::try_new(Tick(10), Tick(100)).unwrap();
    let mut editor = host.editor(a).unwrap();
    editor.set_loop_range(Some(range));
    editor.seek(Tick(100).into());
    editor
        .dispatch_input(TimelineInput::KeyDown {
            key: TimelineKey::Space,
            modifiers: Modifiers::default(),
        })
        .unwrap();
    assert_eq!(host.playback().state(), PlayState::Paused);
    let dt = 225. / host.doc().timebase().ticks_per_second as f64;
    let interval = host.step_playback(dt).unwrap();
    assert_eq!(interval.start, Tick(100).into());
    assert_eq!(interval.delta, Tick(225).into());
    assert_eq!(interval.loop_window, Some(range));
    for id in [a, b] {
        assert_eq!(
            host.panes[&id].session.playback().playhead(),
            Tick(25).into()
        );
        assert_eq!(host.panes[&id].playback_interval(), Some(interval));
    }
    assert_eq!(
        host.panes[&b].session.playback().state(),
        PlayState::Playing
    );
    host.editor(b).unwrap().play();
    host.editor(c).unwrap().play();
    let interval = host.step_playback(dt).unwrap();
    assert_eq!(interval.start, Tick(25).into());
    assert_eq!(
        host.panes[&b].session.playback().playhead(),
        Tick(50).into()
    );
    assert_eq!(host.panes[&b].playback_interval(), Some(interval));
    assert_eq!(
        host.panes[&c].playback_interval().unwrap().delta,
        Tick(225).into()
    );
    assert_eq!(
        host.panes[&c].session.playback().playhead(),
        Tick(225).into()
    );
}

#[test]
fn pane_transport_respects_capabilities_and_group_boundaries() {
    let (mut host, a, _, _) = fixture();
    let b = host.create_pane(Viewport2D::default()).unwrap();
    let c = host.create_pane(Viewport2D::default()).unwrap();
    for (id, group) in [(a, 1), (b, 1), (c, 2)] {
        host.set_clock_binding(id, crate::ClockBinding::Independent)
            .unwrap();
        host.set_pane_link(
            id,
            Some(LinkGroupId::from_raw(group, 1)),
            PaneLinkPolicy::PLAYHEAD,
        )
        .unwrap();
    }
    let range = TickRange::try_new(Tick(0), Tick(100)).unwrap();
    let mut editor = host.editor(a).unwrap();
    editor.play();
    editor.set_loop_range(Some(range));
    editor.set_loop_enabled(false);
    assert_eq!(editor.playback().loop_mode().range(), None);
    editor.toggle_loop(None);
    editor.seek(Tick(20).into());
    let saved = editor.playback();
    assert_eq!(saved.loop_mode().range(), Some(range));
    assert_eq!(
        host.panes[&b].session.playback().playhead(),
        Tick(20).into()
    );
    assert!(!host.panes[&b].session.loop_enabled());
    host.set_edit_capabilities(a, EditCapabilities::SELECTION)
        .unwrap();
    let mut editor = host.editor(a).unwrap();
    editor.pause();
    editor.toggle_playback();
    editor.stop().unwrap();
    editor.set_loop_enabled(false);
    editor.set_loop_range(None);
    editor.set_playback(PlaybackController::default());
    assert_eq!(editor.seek(Tick(75).into()).delta, TickReal::ZERO);
    assert_eq!(editor.playback(), saved);
    host.set_edit_capabilities(a, EditCapabilities::TRANSPORT)
        .unwrap();
    host.editor(a).unwrap().stop().unwrap();
    assert_eq!(host.panes[&a].session.playback().state(), PlayState::Paused);
    assert_eq!(host.panes[&b].session.playback().playhead(), Tick(0).into());
    assert_eq!(
        *host.panes[&c].session.playback(),
        PlaybackController::default()
    );
    assert_eq!(host.playback(), PlaybackController::default());
}

#[test]
fn selection_delivery_preserves_pending_time_in_intersecting_links() {
    use PaneLinkPolicy as Link;
    let (mut host, a, track, _) = fixture();
    let b = host.create_pane(Viewport2D::default()).unwrap();
    let c = host.create_pane(Viewport2D::default()).unwrap();
    let group = Some(LinkGroupId::from_raw(1, 1));
    host.set_pane_link(a, group, Link::SELECTION).unwrap();
    host.set_pane_link(b, group, Link::SELECTION | Link::TIME_WINDOW)
        .unwrap();
    host.set_pane_link(c, group, Link::TIME_WINDOW).unwrap();
    host.sync_links(b).unwrap();
    host.pane_mut(b).unwrap().session.viewport.time_min = Tick(88).into();
    host.pane_mut(a)
        .unwrap()
        .session
        .selection
        .tracks
        .push(track);
    host.editor(a).unwrap().sync_links().unwrap();
    assert_eq!(host.panes[&b].session.selection.tracks, [track]);
    let received = host.panes[&a].last_link();
    host.sync_links(b).unwrap();
    assert_eq!(host.panes[&a].last_link(), received);
    assert_eq!(host.panes[&c].session.viewport.time_min, Tick(88).into());
}

#[test]
fn linked_row_changes_and_reload_clamp_outliner_scroll() {
    let mut doc = TimelineDoc::new(DocId(99));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    for _ in 0..30 {
        doc.add_track(Some(group), TrackKind::Group).unwrap();
    }
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let viewport = Viewport2D {
        canvas_px: (400., 120.),
        ..Default::default()
    };
    let [a, b] = core::array::from_fn(|_| host.create_pane(viewport).unwrap());
    for id in [a, b] {
        host.set_pane_link(id, Some(LinkGroupId::from_raw(1, 1)), PaneLinkPolicy::all())
            .unwrap();
    }
    let scroll = |host: &mut MultiViewHost| {
        assert!(host.scroll_tracks(b, 500.).unwrap());
        assert!(host.panes[&b].session.viewport.scroll_y_px > 0.);
    };
    scroll(&mut host);
    host.toggle_collapsed(a, group).unwrap();
    assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
    host.toggle_collapsed(a, group).unwrap();
    scroll(&mut host);
    host.set_track_filter(
        a,
        TrackFilter {
            name_query: "missing".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
    let tracks = host.doc().tracks().map(|(id, _)| id).collect();
    host.pane_mut(a).unwrap().session.selection.tracks = tracks;
    host.set_track_filter(
        a,
        TrackFilter {
            selected_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    scroll(&mut host);
    host.pane_mut(a).unwrap().session.selection.clear();
    host.sync_links(a).unwrap();
    assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
    host.set_track_filter(a, TrackFilter::default()).unwrap();
    scroll(&mut host);
    host.reload_doc(TimelineDoc::new(DocId(100))).unwrap();
    assert_eq!(host.panes[&b].session.viewport.scroll_y_px, 0.);
}

#[test]
fn graph_headers_clear_on_reload_reconciliation_and_failed_projection() {
    let (mut host, a, _, _) = fixture();
    host.pane_mut(a).unwrap().session.viewport.mode = crate::view::ViewMode::GraphEditor {
        y_mode: crate::view::YAxisMode::Raw,
    };
    for action in 0..3 {
        host.update_snapshot(a).unwrap();
        let capacity = host.panes[&a].snapshot.visible_rows.capacity();
        assert_ne!(host.panes[&a].header_rows(), []);
        match action {
            0 => host.reload_doc(host.doc().clone()).unwrap(),
            1 => {
                host.doc_mut().add_track(None, TrackKind::Group).unwrap();
                host.reconcile_external_doc_edit().unwrap();
            }
            _ => {
                host.pane_mut(a).unwrap().session.viewport.time_spanned = 0.;
                assert!(host.update_snapshot(a).is_err());
            }
        }
        let pane = &host.panes[&a];
        assert!(pane.snapshot.identity.is_none() && pane.snapshot.visible_rows.is_empty());
        assert_eq!(pane.snapshot.visible_rows.capacity(), capacity);
        assert_eq!(pane.header_row_metrics(), RowMetrics::default());
    }
}

#[test]
fn linked_panes_accept_only_shared_fields_without_echo() {
    let (mut host, origin, track, key) = fixture();
    let target = host.create_pane(Viewport2D::default()).unwrap();
    let group = Some(LinkGroupId::from_raw(3, 1));
    host.set_pane_link(origin, group, PaneLinkPolicy::all())
        .unwrap();
    host.set_pane_link(
        target,
        group,
        PaneLinkPolicy::TIME_WINDOW | PaneLinkPolicy::SELECTION | PaneLinkPolicy::PLAYHEAD,
    )
    .unwrap();
    let source = host.pane_mut(origin).unwrap().session_mut();
    source.selection.keys.push((track, key));
    source.viewport.time_min = Tick(14).into();
    source.viewport.value_max = 36.;
    source.playback_mut().seek(Tick(90).into());
    host.sync_links(origin).unwrap();
    let target_pane = host.pane(target).unwrap();
    let stamp = target_pane.last_link().unwrap();
    assert_eq!(stamp.0, origin);
    assert_eq!(target_pane.session.viewport.time_min, Tick(14).into());
    assert_ne!(target_pane.session.viewport.value_max, 36.);
    assert_eq!(target_pane.session.playback().playhead(), Tick(90).into());
    assert_eq!(target_pane.session.selection.keys, [(track, key)]);
    host.sync_links(target).unwrap();
    assert_eq!(host.pane(origin).unwrap().last_link(), Some(stamp));

    host.execute_command(origin, TimelineCommand::TogglePlayback)
        .unwrap();
    host.step_playback(0.125).unwrap();
    let advanced = host.pane(origin).unwrap().session.playback().playhead();
    assert!(advanced > Tick(90).into());
    let peer = host.pane(target).unwrap();
    assert_eq!(peer.session.playback().playhead(), advanced);
    assert_eq!(peer.session.playback().state(), PlayState::Playing);
    let next_stamp = peer.last_link().unwrap();
    assert_eq!(next_stamp.0, origin);
    // A shared clock step is not a link event.
    assert_eq!(next_stamp, stamp);
    host.sync_links(target).unwrap();
    assert_eq!(host.pane(origin).unwrap().last_link(), Some(next_stamp));
}

#[test]
fn reviewer_can_publish_markers_but_cannot_edit_keys_clips_or_history() {
    let (mut host, pane, track, key) = fixture();
    let row = host
        .doc_mut()
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    host.reconcile_external_doc_edit().unwrap();
    host.set_edit_capabilities(pane, EditCapabilities::review_markers_only())
        .unwrap();
    let marker = Marker::new(
        TickRange::try_new(Tick(30), Tick(0)).unwrap(),
        PayloadId(1),
        "cue".into(),
    );
    let add = EditDelta::new(
        host.doc(),
        alloc::vec![EditOp::AddMarker { track: row, marker }],
    );
    host.apply_edit_from(Some(pane), &add, "Review")
        .unwrap()
        .unwrap();
    for op in [
        EditOp::RemoveCurveKey { track, id: key },
        EditOp::RemoveClip {
            track,
            id: crate::ClipId::from_raw(0, 1),
        },
    ] {
        let delta = EditDelta::new(host.doc(), alloc::vec![op]);
        assert!(matches!(
            host.apply_edit_from(Some(pane), &delta, "Denied"),
            Err(CoreError::EditRejected(_))
        ));
    }
    assert!(host.copy_selection_from(pane).is_err());
    assert!(host.editor(pane).unwrap().undo().is_err());
    assert_eq!(host.history().undo_len(), 1);
}

#[test]
fn edge_pan_paused_reverse_external() {
    let mut doc = TimelineDoc::new(DocId(8310));
    let mut curve = CurveTrack::default();
    let _k = curve
        .insert_key(CurveKey::new(
            Tick(100),
            1.0,
            crate::curve::KeyTangent::default(),
        ))
        .unwrap();
    let _track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let vp = Viewport2D {
        time_spanned: 400.0,
        canvas_px: (400.0, 280.0),
        ..Default::default()
    };
    let profile = InteractionProfile {
        drag_threshold_px: 0.0,
        ..Default::default()
    };
    let paused = host.create_pane_with_profile(vp, profile).unwrap();
    let reversed = host.create_pane_with_profile(vp, profile).unwrap();
    let external = host.create_pane_with_profile(vp, profile).unwrap();

    host.set_clock_binding(reversed, crate::ClockBinding::Independent)
        .unwrap();
    host.set_speed(reversed, -1.0).unwrap();
    host.seek(reversed, TickReal::from_tick(Tick(300))).unwrap();
    host.play(reversed).unwrap();

    host.set_clock_binding(external, crate::ClockBinding::External)
        .unwrap();
    host.set_edit_capabilities(
        external,
        EditCapabilities::SELECTION | EditCapabilities::KEY_EDIT,
    )
    .unwrap();

    // Begin marquee drags near the right edge on all three panes simultaneously (paused, reverse, External).
    for id in [paused, reversed, external] {
        host.dispatch_input(
            id,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (200.0, 120.0),
                modifiers: crate::Modifiers::default(),
            },
        )
        .unwrap();
        let out = host
            .dispatch_input(
                id,
                TimelineInput::PointerMove {
                    pointer_px: (395.0, 120.0),
                    modifiers: crate::Modifiers::default(),
                },
            )
            .unwrap();
        assert_eq!(out.repaint_hint, crate::RepaintHint::Continuous);
        assert!(out.needs_tick);
    }

    let mut intervals = Vec::new();
    let frame = host.advance_frame_into(0.1, &mut intervals).unwrap();
    assert!(frame.needs_redraw);
    assert!(frame.needs_tick);
    assert_eq!(frame.repaint_hint, crate::RepaintHint::Continuous);
    // External pane contributed no playback interval, while paused + reversed did.
    assert_eq!(intervals.len(), 2);
    // Reversed pane moved playhead backward.
    assert!(host.pane_playback(reversed).unwrap().playhead() < TickReal::from_tick(Tick(300)));
    // ALL THREE panes (paused, reverse, External without TRANSPORT) auto-panned right!
    for id in [paused, reversed, external] {
        assert!(
            host.pane(id).unwrap().session().viewport.time_min > TickReal::ZERO,
            "pane {id:?} failed to edge auto-pan"
        );
    }
}

#[test]
fn shared_clock_two_animating_panes() {
    let mut doc = TimelineDoc::new(DocId(8311));
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(
            Tick(20),
            0.0,
            crate::curve::KeyTangent::default(),
        ))
        .unwrap();
    curve
        .insert_key(CurveKey::new(
            Tick(220),
            1.0,
            crate::curve::KeyTangent::default(),
        ))
        .unwrap();
    doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let vp = Viewport2D {
        time_spanned: 400.0,
        canvas_px: (400.0, 280.0),
        ..Default::default()
    };
    let p1 = host.create_pane(vp).unwrap();
    let p2 = host.create_pane(vp).unwrap();

    // Shared clock plays at 1x while BOTH panes trigger independent FrameAll animations.
    host.play(p1).unwrap();
    host.execute_command(p1, TimelineCommand::FrameAll).unwrap();
    host.execute_command(p2, TimelineCommand::FrameAll).unwrap();
    assert!(host.pane(p1).unwrap().session().is_viewport_animating());
    assert!(host.pane(p2).unwrap().session().is_viewport_animating());

    let mut intervals = Vec::with_capacity(4);
    let dt = 0.05;
    let frame = host.advance_frame_into(dt, &mut intervals).unwrap();
    assert!(frame.needs_redraw && frame.needs_tick);
    // Shared clock stepped ONCE (exact 0.05s = 35_280_000 flicks, NOT double-stepped!).
    let expected_ticks = TickReal::try_from_f64(dt * crate::FLICKS_PER_SECOND as f64).unwrap();
    assert_eq!(host.playback().playhead(), expected_ticks);
    assert_eq!(host.pane_playback(p1).unwrap().playhead(), expected_ticks);
    assert_eq!(host.pane_playback(p2).unwrap().playhead(), expected_ticks);
    // Both panes stepped their animations independently.
    assert!(host.pane(p1).unwrap().session().viewport.time_spanned < 400.0);
    assert!(host.pane(p2).unwrap().session().viewport.time_spanned < 400.0);

    // Link TIME_WINDOW: when p1 animates and propagates to p2, p2's conflicting animator is interrupted!
    host.pause(p1).unwrap();
    let group = LinkGroupId::from_raw(1, 1);
    host.set_pane_link(p1, Some(group), PaneLinkPolicy::TIME_WINDOW)
        .unwrap();
    host.set_pane_link(p2, Some(group), PaneLinkPolicy::TIME_WINDOW)
        .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::Wheel {
            delta_x: 0.0,
            delta_y: 40.0,
            pointer_px: (100.0, 40.0),
            modifiers: crate::Modifiers {
                ctrl: true,
                ..Default::default()
            },
            granularity: crate::WheelGranularity::Line,
        },
    )
    .unwrap();
    // Give p2 an opposing target right after p1: newest user input on p2 immediately interrupts p1!
    host.dispatch_input(
        p2,
        TimelineInput::Wheel {
            delta_x: 0.0,
            delta_y: -40.0,
            pointer_px: (300.0, 40.0),
            modifiers: crate::Modifiers {
                ctrl: true,
                ..Default::default()
            },
            granularity: crate::WheelGranularity::Line,
        },
    )
    .unwrap();
    assert!(!host.pane(p1).unwrap().session().is_viewport_x_animating());
    assert!(host.pane(p2).unwrap().session().is_viewport_x_animating());

    host.advance_frame_into(0.016, &mut intervals).unwrap();
    assert_eq!(
        host.pane(p1).unwrap().session().viewport.time_spanned,
        host.pane(p2).unwrap().session().viewport.time_spanned
    );

    // Settle p2 and verify Idle repaint hint (0% idle CPU).
    for _ in 0..120 {
        let f = host.advance_frame_into(0.016, &mut intervals).unwrap();
        if !f.needs_tick {
            assert_eq!(f.repaint_hint, crate::RepaintHint::Idle);
            break;
        }
    }
    assert!(!host.pane(p2).unwrap().session().is_viewport_animating());
    assert_eq!(
        host.advance_frame_into(0.016, &mut intervals)
            .unwrap()
            .repaint_hint,
        crate::RepaintHint::Idle
    );
}

#[test]
fn advance_frame_preserves_cross_pane_capture_release_scrub_and_zero_alloc_sync() {
    let (mut host, p1, track, key) = fixture();
    let vp = host.pane(p1).unwrap().session().viewport;
    let p2 = host.create_pane(vp).unwrap();
    let group = LinkGroupId::from_raw(9, 1);
    host.set_pane_link(
        p1,
        Some(group),
        PaneLinkPolicy::TIME_WINDOW | PaneLinkPolicy::SELECTION,
    )
    .unwrap();
    host.set_pane_link(
        p2,
        Some(group),
        PaneLinkPolicy::TIME_WINDOW | PaneLinkPolicy::SELECTION,
    )
    .unwrap();

    // 1. Cross-pane publication cancels p1's drag and queues Release; advance_frame_into must NOT swallow it!
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (50.0, 40.0),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (70.0, 40.0),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    rename(&mut host, track, "cross-pane-cancel");
    let mut intervals = Vec::with_capacity(4);
    host.advance_frame_into(0.016, &mut intervals).unwrap();
    assert_eq!(
        host.take_pending_capture_release(p1),
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert_eq!(
        host.take_pending_capture_release(p1),
        CaptureEffect::NoChange
    );

    // 2. Paused ruler Scrub edge auto-pan records synthetic interval AND mirrors seek revision to shared peer!
    let seek_rev_before = host.transport_revisions(p2).unwrap().seek;
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (200.0, 10.0),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (396.0, 10.0),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    let frame = host.advance_frame_into(0.1, &mut intervals).unwrap();
    assert!(frame.playback_interval.delta != TickReal::ZERO);
    assert!(
        intervals
            .iter()
            .any(|e| e.session_id == p1 && e.interval.delta != TickReal::ZERO)
    );
    assert!(host.transport_revisions(p2).unwrap().seek > seek_rev_before);
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (396.0, 10.0),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();

    // 3. Shared-clock follow suspension automatically clears across peer pause->play with ZERO idle frames!
    host.pane_mut(p1).unwrap().session_mut().follow_mode = crate::PlayheadFollowMode::Continuous;
    host.play(p1).unwrap();
    host.pane_mut(p1)
        .unwrap()
        .session_mut()
        .suspend_follow_if_playing();
    assert!(host.pane(p1).unwrap().session().is_follow_suspended());
    host.pause(p2).unwrap();
    host.play(p2).unwrap();
    assert!(!host.pane(p1).unwrap().session().is_follow_suspended());
    host.pause(p2).unwrap();

    // 4. Warmed advance_frame() allocates 0 B on the Rust heap!
    let _ = host.advance_frame(0.016).unwrap();
    let _ = host
        .pane_mut(p1)
        .unwrap()
        .session_mut()
        .selection
        .select_key(track, key, crate::interaction::SelectionIntent::Replace);
    host.sync_links(p1).unwrap();
    let alloc = allocation_counter::measure(|| {
        let _ = host.advance_frame(0.016).unwrap();
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn wave4_linked_loop_disable_reenable_and_external_clip_fade_freeze() {
    use crate::model::{Clip, ClipTrack};
    use crate::view::ViewMode;
    use crate::{ClockBinding, ClockGroupId, DocId, PayloadId, TickRange};

    let mut doc = TimelineDoc::new(DocId(404));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(100), Tick(160)).unwrap(),
        Tick(0),
        crate::FrameRate::default(),
        PayloadId(1),
    )
    .unwrap();
    clip.fades.incoming = Some(crate::FadeEnvelope {
        start: Tick(-40),
        duration: Tick(120),
        curve: crate::FadeCurve::SmoothStep,
    });
    let clip_id = doc.add_clip(track, clip).unwrap();

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let vp = Viewport2D {
        mode: ViewMode::DopeSheet,
        time_spanned: 400.0,
        canvas_px: (400.0, 280.0),
        layout: crate::view::RowLayoutConfig {
            ruler_height_px: 24.0,
            ..crate::view::RowLayoutConfig::default()
        },
        ..Viewport2D::default()
    };
    let p1 = host.create_pane(vp).unwrap();
    let p2 = host.create_pane(vp).unwrap();
    let p3 = host.create_pane(vp).unwrap();
    let p4 = host.create_pane(vp).unwrap();
    host.set_clock_binding(p3, ClockBinding::Group(ClockGroupId(7)))
        .unwrap();
    host.set_clock_binding(p4, ClockBinding::Group(ClockGroupId(7)))
        .unwrap();

    // 1. Shared clock: Pane 1 sets loop range, disables looping; Pane 2 re-enables and restores exact range.
    let range = TickRange::try_new(Tick(40), Tick(120)).unwrap();
    host.set_loop_range(p1, Some(range)).unwrap();
    assert_eq!(host.pane(p2).unwrap().session().loop_range(), Some(range));
    host.set_loop_enabled(p1, false).unwrap();
    assert!(!host.pane(p2).unwrap().session().loop_enabled());
    assert_eq!(
        host.pane(p2).unwrap().session().loop_selection(),
        Some(range)
    );
    host.set_loop_enabled(p2, true).unwrap();
    assert!(host.pane(p1).unwrap().session().loop_enabled());
    assert_eq!(host.pane(p1).unwrap().session().loop_range(), Some(range));

    // Same for Group clock (p3 <-> p4).
    let g_range = TickRange::try_new(Tick(80), Tick(90)).unwrap();
    host.set_loop_range(p3, Some(g_range)).unwrap();
    host.set_loop_enabled(p3, false).unwrap();
    assert!(!host.pane(p4).unwrap().session().loop_enabled());
    host.set_loop_enabled(p4, true).unwrap();
    assert_eq!(host.pane(p3).unwrap().session().loop_range(), Some(g_range));

    // 2. Ruler LoopRange drag mirrors to shared peer ONLY on PointerUp (not mid-drag).
    let ribbon_y = vp.layout.loop_bar_height_px() * 0.5;
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (100.0, ribbon_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (120.0, ribbon_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(host.pane(p2).unwrap().session().loop_range(), Some(range));
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (120.0, ribbon_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    let shifted = TickRange::try_new(Tick(60), Tick(120)).unwrap();
    assert_eq!(host.pane(p2).unwrap().session().loop_range(), Some(shifted));

    // 3. CommitPolicy::External freezes ClipFade preview in AwaitingCommitDecision across peer panes
    // until accept/reject; WindowBlur preserves frozen preview while cancel_gesture clears pending.
    host.set_commit_policy(crate::CommitPolicy::External);
    let handle_y = host.update_snapshot(p1).unwrap().1.clips[0].row_y + 2.0;

    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (180.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (205.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    // Active pane p1 sees live ClipFade; under `nle`, peer pane p2 also sees it via doc lease!
    assert_eq!(
        host.update_snapshot(p1).unwrap().1.clips[0]
            .fade_in
            .unwrap()
            .envelope
            .duration,
        Tick(145)
    );
    #[cfg(feature = "nle")]
    assert_eq!(
        host.update_snapshot(p2).unwrap().1.clips[0]
            .fade_in
            .unwrap()
            .envelope
            .duration,
        Tick(145)
    );
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (205.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_some());
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());
    // WindowBlur while awaiting external commit approval preserves frozen preview and pending tx.
    host.dispatch_input(p1, TimelineInput::WindowBlur).unwrap();
    assert!(host.pending_transaction().is_some());
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());
    assert_eq!(
        host.update_snapshot(p1).unwrap().1.clips[0]
            .fade_in
            .unwrap()
            .envelope
            .duration,
        Tick(145)
    );
    // Explicit cancel_gesture invalidates pending transaction so accept_pending cannot publish it.
    host.cancel_gesture(p1).unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(!host.pane(p1).unwrap().session().is_awaiting_commit());
    assert_eq!(
        host.doc()
            .clip(clip_id)
            .unwrap()
            .fades
            .incoming
            .unwrap()
            .duration,
        Tick(120)
    );
    // Drag again, release, and Reject reverts cleanly.
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (180.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (205.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (205.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.reject_pending().unwrap();
    assert!(!host.pane(p1).unwrap().session().is_awaiting_commit());
    // Drag again and Accept commits atomically with phase preserved.
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (180.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (205.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (205.0, handle_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.accept_pending().unwrap();
    let committed = host.doc().clip(clip_id).unwrap().fades.incoming.unwrap();
    assert_eq!(committed.start, Tick(-40));
    assert_eq!(committed.duration, Tick(145));

    // 4. Concurrent peer loop update cancels p1's active LoopRange drag instead of being overwritten.
    let before_concurrent = host.pane(p1).unwrap().session().loop_range().unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (before_concurrent.start().0 as f32 + 20.0, ribbon_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (before_concurrent.start().0 as f32 + 50.0, ribbon_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    let peer_override = TickRange::try_new(Tick(10), Tick(50)).unwrap();
    host.set_loop_range(p2, Some(peer_override)).unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (before_concurrent.start().0 as f32 + 50.0, ribbon_y),
            modifiers: crate::Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(
        host.pane(p1).unwrap().session().loop_range(),
        Some(peer_override)
    );
    assert_eq!(
        host.pane(p2).unwrap().session().loop_range(),
        Some(peer_override)
    );
}

#[cfg(feature = "nle")]
#[test]
fn external_commit_policy_freezes_and_rolls_back_nle_clip_drags() {
    use crate::interaction::{EditToolMode, Modifiers, TimelineKey};
    use crate::model::{Clip, ClipTrack};
    use crate::time::FrameRate;

    let mut doc = TimelineDoc::new(DocId(7801));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut c1 = Clip::new(
        TickRange::try_new(Tick(100), Tick(100)).unwrap(),
        Tick(50),
        FrameRate::default(),
        PayloadId(1),
    )
    .unwrap();
    c1.available_range = Some(TickRange::try_new(Tick(0), Tick(300)).unwrap());
    let c1_id = doc.add_clip(track, c1).unwrap();

    let mut c2 = Clip::new(
        TickRange::try_new(Tick(250), Tick(100)).unwrap(),
        Tick(50),
        FrameRate::default(),
        PayloadId(2),
    )
    .unwrap();
    c2.available_range = Some(TickRange::try_new(Tick(0), Tick(300)).unwrap());
    let c2_id = doc.add_clip(track, c2).unwrap();

    let mut c3 = Clip::new(
        TickRange::try_new(Tick(400), Tick(100)).unwrap(),
        Tick(50),
        FrameRate::default(),
        PayloadId(3),
    )
    .unwrap();
    c3.available_range = Some(TickRange::try_new(Tick(0), Tick(300)).unwrap());
    let c3_id = doc.add_clip(track, c3).unwrap();

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    host.set_commit_policy(CommitPolicy::External);
    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 600.0,
        canvas_px: (600.0, 220.0),
        ..Default::default()
    };
    let p1 = host.create_pane(vp).unwrap();
    let p2 = host.create_pane(vp).unwrap();
    for id in [p1, p2] {
        let s = host.pane_mut(id).unwrap().session_mut();
        s.snap_config.enabled_time = false;
        s.profile.drag_threshold_px = 0.0;
        s.ripple_options.preview = crate::nle::RipplePreviewMode::LiveReflow;
    }
    let mods = Modifiers::default();

    // Helper: fetch center y of track clips.
    let clip_y = host.update_snapshot(p1).unwrap().1.clips[0].row_y + 4.0;

    // 1. Trim tail of c1: freeze on release, survive WindowBlur, roll back on Escape, then Accept.
    host.set_tool_mode(p1, EditToolMode::Trim).unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (200.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (220.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert_eq!(
        host.pane(p1).unwrap().session().active_gesture(),
        Some(GestureKind::Trim)
    );
    assert!(
        host.pane(p1)
            .unwrap()
            .session()
            .clip_media_bounds()
            .is_some()
    );
    // Release under External policy freezes preview without committing doc.
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (220.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_some());
    assert_eq!(
        host.pending_transaction().unwrap().kind(),
        CommitKind::Trimmed
    );
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());
    assert!(
        host.pane(p1)
            .unwrap()
            .session()
            .clip_media_bounds()
            .is_some()
    );
    assert_eq!(host.doc().clip(c1_id).unwrap().duration, Tick(100));
    // LiveReflow preview stays visible on both active pane and peer pane during freeze!
    assert_eq!(
        host.update_snapshot(p1).unwrap().1.clips[0]
            .range
            .duration(),
        Tick(120)
    );
    assert_eq!(
        host.update_snapshot(p2).unwrap().1.clips[0]
            .range
            .duration(),
        Tick(120)
    );

    // WindowBlur preserves frozen preview.
    host.dispatch_input(p1, TimelineInput::WindowBlur).unwrap();
    assert!(host.pending_transaction().is_some());
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());

    // Escape from initiating pane rolls back cleanly.
    host.dispatch_input(
        p1,
        TimelineInput::KeyDown {
            key: TimelineKey::Escape,
            modifiers: mods,
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(!host.pane(p1).unwrap().session().is_awaiting_commit());
    assert!(
        host.pane(p1)
            .unwrap()
            .session()
            .clip_media_bounds()
            .is_none()
    );
    assert_eq!(
        host.update_snapshot(p1).unwrap().1.clips[0]
            .range
            .duration(),
        Tick(100)
    );
    assert_eq!(
        host.update_snapshot(p2).unwrap().1.clips[0]
            .range
            .duration(),
        Tick(100)
    );

    // Repeat Trim and Accept.
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (200.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (220.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (220.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.accept_pending().unwrap().unwrap();
    assert!(!host.pane(p1).unwrap().session().is_awaiting_commit());
    assert!(
        host.pane(p1)
            .unwrap()
            .session()
            .clip_media_bounds()
            .is_none()
    );
    assert_eq!(host.doc().clip(c1_id).unwrap().duration, Tick(120));

    // 2. Slip c1: freeze, preserve clip_media_bounds, Reject rolls back, Accept commits.
    host.set_tool_mode(p1, EditToolMode::Slip).unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (150.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (170.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert_eq!(
        host.pane(p1).unwrap().session().active_gesture(),
        Some(GestureKind::Slip)
    );
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (170.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_some());
    assert_eq!(host.pending_transaction().unwrap().label(), "Slip clip");
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());
    assert!(
        host.pane(p1)
            .unwrap()
            .session()
            .clip_media_bounds()
            .is_some()
    );
    assert_eq!(host.doc().clip(c1_id).unwrap().source_in, Tick(50));
    host.reject_pending().unwrap();
    assert!(!host.pane(p1).unwrap().session().is_awaiting_commit());
    assert_eq!(host.doc().clip(c1_id).unwrap().source_in, Tick(50));

    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (150.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (170.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (170.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.accept_pending().unwrap().unwrap();
    assert_ne!(host.doc().clip(c1_id).unwrap().source_in, Tick(50));

    // 3. Slide c2 between c1 and c3: freeze, Reject, then Accept.
    host.set_tool_mode(p1, EditToolMode::Slide).unwrap();
    let c2_start_before = host.doc().clip(c2_id).unwrap().start;
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (300.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (315.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert_eq!(
        host.pane(p1).unwrap().session().active_gesture(),
        Some(GestureKind::Slide)
    );
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (315.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_some());
    assert_eq!(host.pending_transaction().unwrap().label(), "Slide clip");
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());
    assert_eq!(host.doc().clip(c2_id).unwrap().start, c2_start_before);
    assert_eq!(
        host.update_snapshot(p1).unwrap().1.clips[1].range.start(),
        Tick(265)
    );
    host.reject_pending().unwrap();
    assert_eq!(
        host.update_snapshot(p1).unwrap().1.clips[1].range.start(),
        c2_start_before
    );

    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (300.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (315.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (315.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.accept_pending().unwrap().unwrap();
    assert_eq!(host.doc().clip(c2_id).unwrap().start, Tick(265));

    // 4. Ripple c2: freeze, Reject, then Accept shifts both c2 and c3.
    host.set_tool_mode(p1, EditToolMode::Ripple).unwrap();
    let c3_start_before = host.doc().clip(c3_id).unwrap().start;
    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (300.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (325.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert_eq!(
        host.pane(p1).unwrap().session().active_gesture(),
        Some(GestureKind::Ripple)
    );
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (325.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_some());
    assert_eq!(
        host.pending_transaction().unwrap().kind(),
        CommitKind::Rippled
    );
    assert!(host.pane(p1).unwrap().session().is_awaiting_commit());
    assert_eq!(host.doc().clip(c3_id).unwrap().start, c3_start_before);
    host.reject_pending().unwrap();
    assert_eq!(host.doc().clip(c3_id).unwrap().start, c3_start_before);

    host.dispatch_input(
        p1,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (300.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerMove {
            pointer_px: (325.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.dispatch_input(
        p1,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (325.0, clip_y),
            modifiers: mods,
        },
    )
    .unwrap();
    host.accept_pending().unwrap().unwrap();
    assert_eq!(
        host.doc().clip(c3_id).unwrap().start,
        Tick(c3_start_before.0 + 25)
    );
}

#[test]
fn external_commit_policy_freezes_and_rolls_back_curve_sculpt_and_wave2_forwards() {
    use crate::DopesheetWorkspace;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{CurveSculptMode, EditToolMode, Modifiers, TimelineKey};
    use crate::view::{CurveIsolationMode, ViewMode, YAxisMode};

    let mut doc = TimelineDoc::new(DocId(7802));
    let mut curve = CurveTrack::default();
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let k0 = curve
        .insert_key(CurveKey::new(Tick(0), 0.0, linear))
        .unwrap();
    let k1 = curve
        .insert_key(CurveKey::new(Tick(100), 2.0, linear))
        .unwrap();
    let k2 = curve
        .insert_key(CurveKey::new(Tick(200), 10.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 300.0,
        value_min: -5.0,
        value_max: 15.0,
        canvas_px: (400.0, 260.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ..Default::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, vp).unwrap();
    ws.set_commit_policy(CommitPolicy::External);

    // 1. Capture ghost reference curve before editing + toggle/pin/isolation/tool/context_range forwards.
    assert_eq!(ws.capture_ghost_curves(&[track]).unwrap(), 1);
    assert!(!ws.toggle_ghost_curves());
    assert!(ws.toggle_ghost_curves());
    assert!(ws.toggle_pin_curve(track));
    ws.set_curve_isolation(CurveIsolationMode::DimUnpinned);
    assert_eq!(
        ws.session().curve_isolation,
        CurveIsolationMode::DimUnpinned
    );
    ws.clear_pinned_curves();
    assert!(ws.session().pinned_curves.is_empty());
    ws.set_tool_mode(EditToolMode::Slip);
    assert_eq!(ws.tool_mode(), EditToolMode::Slip);
    let ctx = TickRange::try_new(Tick(20), Tick(180)).unwrap();
    ws.set_context_range(Some(ctx));
    assert_eq!(ws.context_range(), Some(ctx));
    ws.set_context_range(None);
    assert_eq!(ws.context_range(), None);

    // 2. CurveSculpt under CommitPolicy::External: begin -> update -> commit freezes live preview.
    ws.begin_curve_sculpt(&[(track, k1)], CurveSculptMode::BreakdownSelection)
        .unwrap();
    assert_eq!(ws.active_gesture(), Some(GestureKind::CurveSculpt));
    assert!(ws.update_curve_sculpt(0.5).unwrap());
    // Committed doc still has original value 2.0, while preview shows sculpted midpoint 5.0.
    assert!((ws.doc().curve_track(track).unwrap().key(k1).unwrap().value - 2.0).abs() < 1e-9);
    let snap_live = ws.update_snapshot().unwrap().1;
    let live_k1 = snap_live
        .graph_keys
        .iter()
        .find(|k| k.key_id == k1)
        .unwrap()
        .value;
    assert!((live_k1 - 5.0).abs() < 1e-6);

    // commit_curve_sculpt stages PendingTransaction without committing under External policy.
    assert!(ws.commit_curve_sculpt().unwrap().is_none());
    assert!(ws.pending_transaction().is_some());
    assert_eq!(ws.pending_transaction().unwrap().label(), "Curve sculpt");
    assert!(ws.session().is_awaiting_commit());
    assert!((ws.doc().curve_track(track).unwrap().key(k1).unwrap().value - 2.0).abs() < 1e-9);
    // Preview stays frozen while awaiting approval!
    let snap_frozen = ws.update_snapshot().unwrap().1;
    let frozen_k1 = snap_frozen
        .graph_keys
        .iter()
        .find(|k| k.key_id == k1)
        .unwrap()
        .value;
    assert!((frozen_k1 - 5.0).abs() < 1e-6);

    // Escape rejects pending CurveSculpt and restores preview back to 2.0.
    ws.dispatch_input(TimelineInput::KeyDown {
        key: TimelineKey::Escape,
        modifiers: Modifiers::default(),
    })
    .unwrap();
    assert!(ws.pending_transaction().is_none());
    assert!(!ws.session().is_awaiting_commit());
    assert!(ws.active_gesture().is_none());
    let snap_rolled = ws.update_snapshot().unwrap().1;
    let rolled_k1 = snap_rolled
        .graph_keys
        .iter()
        .find(|k| k.key_id == k1)
        .unwrap()
        .value;
    assert!((rolled_k1 - 2.0).abs() < 1e-6);

    // Begin again, cancel_curve_sculpt while frozen also cleans up pending transaction.
    ws.begin_curve_sculpt(&[(track, k1)], CurveSculptMode::BreakdownSelection)
        .unwrap();
    assert!(ws.update_curve_sculpt(0.8).unwrap());
    assert!(ws.commit_curve_sculpt().unwrap().is_none());
    assert!(ws.pending_transaction().is_some());
    assert!(ws.cancel_curve_sculpt().unwrap());
    assert!(ws.pending_transaction().is_none());
    assert!(!ws.session().is_awaiting_commit());

    // Begin again and accept_pending commits atomically with Undo support.
    ws.begin_curve_sculpt(&[(track, k1)], CurveSculptMode::BreakdownSelection)
        .unwrap();
    assert!(ws.update_curve_sculpt(0.5).unwrap());
    assert!(ws.commit_active_gesture().unwrap().is_none());
    assert!(ws.pending_transaction().is_some());
    ws.accept_pending().unwrap().unwrap();
    assert!(!ws.session().is_awaiting_commit());
    assert!((ws.doc().curve_track(track).unwrap().key(k1).unwrap().value - 5.0).abs() < 1e-6);

    // 3. restore_ghost_curve stages under External policy, and accepting restores original value 2.0.
    assert!(ws.restore_ghost_curve(track).unwrap().is_none());
    assert_eq!(
        ws.pending_transaction().unwrap().label(),
        "Restore ghost curve"
    );
    ws.accept_pending().unwrap().unwrap();
    assert!((ws.doc().curve_track(track).unwrap().key(k1).unwrap().value - 2.0).abs() < 1e-6);
    ws.clear_ghost_curves();
    assert!(ws.session().ghost_curves().is_empty());
    let _ = (k0, k2);
}

#[test]
fn wave3_audit_host_sculpt_breakdown_lease_matching_view_mode_and_no_change_cleanup() {
    use crate::DopesheetWorkspace;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{CurveSculptMode, Modifiers};
    use crate::view::{CurveIsolationMode, ViewMode, YAxisMode};
    use alloc::vec;

    let mut doc = TimelineDoc::new(DocId(7810));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(Tick(0), 0.0, linear))
        .unwrap();
    let k1 = curve
        .insert_key(CurveKey::new(Tick(100), 2.0, linear))
        .unwrap();
    let k2 = curve
        .insert_key(CurveKey::new(Tick(200), 10.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(crate::model::ClipTrack::default()))
        .unwrap();
    let _clip = doc
        .add_clip(
            clip_track,
            crate::model::Clip::new(
                TickRange::try_new(Tick(20), Tick(160)).unwrap(),
                Tick::ZERO,
                crate::time::FrameRate::default(),
                crate::PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    // Add extra curve tracks to verify SoloPinned scroll clamping.
    for _ in 0..8 {
        doc.add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
    }

    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 300.0,
        value_min: -5.0,
        value_max: 15.0,
        canvas_px: (400.0, 220.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ..Default::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, vp).unwrap();
    ws.set_commit_policy(CommitPolicy::External);

    // 1. Fresh non-zero gesture_token for CurveSculpt & Breakdown, and uncaptured Primary
    // PointerUp does NOT commit or disturb CurveSculpt!
    let lease1 = ws
        .begin_curve_sculpt(&[(track, k1)], CurveSculptMode::BreakdownSelection)
        .unwrap();
    let token1 = ws.session().active_gesture_token();
    assert_ne!(token1, 0);
    assert_eq!(ws.captured_button(), None);
    assert!(ws.update_curve_sculpt(0.5).unwrap());

    // Unrelated Primary PointerUp MUST NOT commit or cancel uncaptured CurveSculpt.
    let up_out = ws
        .dispatch_input(TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (150.0, 100.0),
            modifiers: Modifiers::default(),
        })
        .unwrap();
    assert!(up_out.committed.is_none());
    assert_eq!(ws.active_gesture(), Some(GestureKind::CurveSculpt));
    assert!(ws.pending_transaction().is_none());
    assert!((ws.doc().curve_track(track).unwrap().key(k1).unwrap().value - 2.0).abs() < 1e-9);
    ws.cancel_curve_sculpt().unwrap();

    // Begin sculpt #2: fresh distinct non-zero token and lease!
    let lease2 = ws
        .begin_curve_sculpt(&[(track, k1)], CurveSculptMode::BreakdownSelection)
        .unwrap();
    let token2 = ws.session().active_gesture_token();
    assert_ne!(token2, 0);
    assert_ne!(token2, token1);
    assert_ne!(lease2, lease1);
    assert!(ws.update_curve_sculpt(0.5).unwrap());

    // Freeze sculpt #2 under CommitPolicy::External.
    assert!(ws.commit_curve_sculpt().unwrap().is_none());
    assert!(ws.session().is_awaiting_commit());
    assert!(ws.pending_transaction().is_some());

    // 2. Reject update_curve_sculpt while is_awaiting_commit() without disturbing PreviewStamp.
    let stamp_before = ws.doc().active_preview_stamp();
    assert!(matches!(
        ws.update_curve_sculpt(0.9),
        Err(CoreError::EditRejected("gesture awaiting commit"))
    ));
    assert_eq!(ws.doc().active_preview_stamp(), stamp_before);

    // 3. Strict lease identity matching: an InputOutcome with stale lease1 MUST be rejected
    // immediately even when proposal_id matches token2!
    let mut mismatched = InputOutcome {
        lease_event: Some(LeaseEvent::ProposedCommit(lease1)),
        proposal_id: token2,
        ..Default::default()
    };
    assert!(matches!(
        ws.apply_input_outcome(&mut mismatched),
        Err(CoreError::EditRejected("gesture lease mismatch"))
    ));
    assert!(ws.pending_transaction().is_some());

    // 4. set_view_mode during frozen External gesture clears stale PendingTransaction!
    assert!(ws.set_view_mode(ViewMode::DopeSheet).unwrap());
    assert!(ws.pending_transaction().is_none());
    assert!(!ws.session().is_awaiting_commit());
    assert!(ws.doc().active_preview_stamp().is_none());

    // 5. Breakdown scrub also allocates fresh token & rejects updates while awaiting commit.
    let bd_lease = ws.begin_breakdown_scrub(&[track], Tick(50), None).unwrap();
    let bd_token = ws.session().active_gesture_token();
    assert_ne!(bd_token, 0);
    assert_ne!(bd_token, token2);
    let _ = bd_lease;
    assert!(ws.update_breakdown_scrub(0.4).unwrap());
    assert!(ws.commit_active_gesture().unwrap().is_none());
    assert!(ws.session().is_awaiting_commit());
    assert!(ws.pending_transaction().is_some());
    assert!(matches!(
        ws.update_breakdown_scrub(0.8),
        Err(CoreError::EditRejected("gesture awaiting commit"))
    ));
    ws.reject_pending().unwrap();
    assert!(!ws.session().is_awaiting_commit());
    assert!(ws.doc().active_preview_stamp().is_none());

    // 6. set_tool_mode clears stale razor_preview when leaving EditToolMode::Razor.
    #[cfg(feature = "nle")]
    {
        use crate::interaction::EditToolMode;
        ws.set_tool_mode(EditToolMode::Razor);
        let snap = ws.rebuild_snapshot().unwrap();
        let clip_rect = snap.clips[0];
        ws.dispatch_input(TimelineInput::PointerMove {
            pointer_px: (
                f32::midpoint(clip_rect.x0, clip_rect.x1),
                clip_rect.row_y + 4.0,
            ),
            modifiers: Modifiers::default(),
        })
        .unwrap();
        assert!(ws.session().razor_preview().is_some());
        ws.set_tool_mode(EditToolMode::Select);
        assert!(ws.session().razor_preview().is_none());
    }

    // 7. toggle_pin_curve / set_curve_isolation(SoloPinned) reconciles viewport scroll.
    ws.set_view_mode(ViewMode::DopeSheet).unwrap();
    ws.scroll_tracks(500.0).unwrap();
    let scrolled_before = ws.session().viewport.scroll_y_px;
    assert!(scrolled_before > 0.0);
    assert!(ws.toggle_pin_curve(track));
    ws.set_curve_isolation(CurveIsolationMode::SoloPinned);
    assert!(ws.session().viewport.scroll_y_px < scrolled_before);
    ws.set_curve_isolation(CurveIsolationMode::Off);
    ws.clear_pinned_curves();

    // 8. apply_prepared_from works under both External and Immediate policies, and accept_pending
    // NoChange cleans up frozen gesture & lease.
    let no_op_delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::UpdateCurveKey {
            track,
            id: k1,
            key: CurveKey::new(Tick(100), 2.0, linear),
        }],
    );
    // Stage a real value change via apply_prepared_from under External policy.
    let mut real_delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::UpdateCurveKey {
            track,
            id: k1,
            key: CurveKey::new(Tick(100), 6.0, linear),
        }],
    );
    let prepared = crate::PreparedEdit::prepare_pending(ws.doc(), &mut real_delta)
        .unwrap()
        .into_inner()
        .unwrap();
    assert!(
        ws.apply_prepared(prepared, CommitKind::Edited, "Prepared edit")
            .unwrap()
            .is_none()
    );
    assert_eq!(ws.pending_transaction().unwrap().label(), "Prepared edit");
    ws.accept_pending().unwrap().unwrap();
    assert!((ws.doc().curve_track(track).unwrap().key(k1).unwrap().value - 6.0).abs() < 1e-9);

    // Stage a no-op delta while pane is awaiting commit on a frozen gesture -> accept_pending
    // returns Ok(None) AND clears awaiting_commit + lease!
    let _ = no_op_delta;
    let clip_id = ws.doc().clip_track(clip_track).unwrap().clips()[0];
    let no_op_fade = EditDelta::new(
        ws.doc(),
        vec![EditOp::SetClipFades {
            clip: clip_id,
            fades: ws.doc().clip(clip_id).unwrap().fades,
        }],
    );
    // Enter awaiting_commit with a CurveSculpt lease, then verify accept_pending on a no-op
    // delta staged on the same origin clears awaiting_commit and cancels any lease.
    ws.set_commit_policy(CommitPolicy::External);
    ws.begin_curve_sculpt(&[(track, k1)], CurveSculptMode::BreakdownSelection)
        .unwrap();
    ws.update_curve_sculpt(0.5).unwrap();
    ws.session_mut().enter_awaiting_commit();
    assert!(ws.apply_edit(&no_op_fade, "No-op fade").unwrap().is_none());
    assert!(ws.pending_transaction().is_some());
    assert!(ws.accept_pending().unwrap().is_none());
    assert!(!ws.session().is_awaiting_commit());
    assert!(ws.doc().active_preview_stamp().is_none());
    let _ = (k0, k2);
}

#[test]
fn reject_pending_syncs_restored_selection_to_linked_panes() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::{LinkGroupId, PaneLinkPolicy};
    use alloc::vec;

    let mut doc = TimelineDoc::new(DocId(7811));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(Tick(100), 1.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 300.0,
        canvas_px: (400.0, 200.0),
        ..Default::default()
    };
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    host.set_commit_policy(CommitPolicy::External);
    let a = host.create_pane(vp).unwrap();
    let b = host.create_pane(vp).unwrap();
    let group = LinkGroupId::from_raw(77, 1);
    host.set_pane_link(a, Some(group), PaneLinkPolicy::SELECTION)
        .unwrap();
    host.set_pane_link(b, Some(group), PaneLinkPolicy::SELECTION)
        .unwrap();

    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((track, k0));
    host.sync_links(a).unwrap();
    assert_eq!(
        host.pane(b).unwrap().session().selection.keys,
        vec![(track, k0)]
    );

    // Stage a pending edit via apply_prepared_from under External & verify normal flow.
    let mut delta = EditDelta::new(
        host.doc(),
        vec![EditOp::UpdateCurveKey {
            track,
            id: k0,
            key: CurveKey::new(Tick(100), 3.0, linear),
        }],
    );
    let prepared = crate::PreparedEdit::prepare_pending(host.doc(), &mut delta)
        .unwrap()
        .into_inner()
        .unwrap();
    assert!(
        host.apply_prepared_from(Some(a), prepared, CommitKind::Edited, "Set val")
            .unwrap()
            .is_none()
    );
    host.reject_pending().unwrap();
    assert_eq!(
        host.pane(b).unwrap().session().selection.keys,
        vec![(track, k0)]
    );
}
