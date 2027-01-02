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

#[test]
fn host_compound_edit_lifecycle_across_all_policy_combinations() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::ChannelGroup;
    use crate::studio::InspectorModel;
    use crate::view::{ViewMode, YAxisMode};

    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };

    let make_host = |commit_policy: CommitPolicy, history_policy: HistoryPolicy| {
        let mut doc = TimelineDoc::new(DocId(8401));
        let initial = [0.2_f64, 0.4, 0.6, 1.0];
        let mut tracks = [TrackId::from_raw(0, 0); 4];
        let mut keys = [crate::KeyId::from_raw(0, 0); 4];
        for i in 0..4 {
            let mut curve = CurveTrack::default();
            keys[i] = curve
                .insert_key(CurveKey::new(Tick(100), initial[i], linear))
                .unwrap();
            tracks[i] = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        }
        doc.add_channel_group(ChannelGroup::ColorRgba(tracks))
            .unwrap();

        let mut host = MultiViewHost::from_doc(doc).unwrap();
        host.set_commit_policy(commit_policy);
        host.set_history_policy(history_policy);

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 300.0,
            value_min: -1.0,
            value_max: 2.0,
            canvas_px: (400.0, 240.0),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Default::default()
        };
        let pane_a = host.create_pane(vp).unwrap();
        let pane_b = host.create_pane(vp).unwrap();
        host.pane_mut(pane_a)
            .unwrap()
            .session_mut()
            .selection
            .keys
            .push((tracks[0], keys[0]));
        (host, pane_a, pane_b, tracks, keys, initial)
    };

    let assert_doc_values = |host: &MultiViewHost,
                             tracks: &[TrackId; 4],
                             keys: &[crate::KeyId; 4],
                             expected: [f64; 4]| {
        for i in 0..4 {
            let actual = host
                .doc()
                .curve_track(tracks[i])
                .unwrap()
                .key(keys[i])
                .unwrap()
                .value;
            assert!(
                (actual - expected[i]).abs() < 1e-9,
                "doc channel {i}: expected {}, got {actual}",
                expected[i]
            );
        }
    };

    let assert_pane_snapshot_values = |host: &mut MultiViewHost,
                                       pane: SessionId,
                                       tracks: &[TrackId; 4],
                                       keys: &[crate::KeyId; 4],
                                       expected: [f64; 4]| {
        let (_, snap) = host.update_snapshot(pane).unwrap();
        for i in 0..4 {
            let actual = snap
                .graph_keys
                .iter()
                .find(|k| k.track_id == tracks[i] && k.key_id == keys[i])
                .expect("graph key present in pane snapshot")
                .value;
            assert!(
                (actual - expected[i]).abs() < 1e-6,
                "pane {pane:?} channel {i}: expected {}, got {actual}",
                expected[i]
            );
        }
    };

    let policies = [
        (
            CommitPolicy::Immediate,
            HistoryPolicy::Internal(crate::HistoryLimits::default()),
        ),
        (CommitPolicy::Immediate, HistoryPolicy::External),
        (
            CommitPolicy::External,
            HistoryPolicy::Internal(crate::HistoryLimits::default()),
        ),
        (CommitPolicy::External, HistoryPolicy::External),
    ];

    for (commit_policy, history_policy) in policies {
        let (mut host, pane_a, pane_b, tracks, keys, initial) =
            make_host(commit_policy, history_policy);

        // Warm both pane snapshots.
        assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, initial);
        assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, initial);

        let selection = host.pane(pane_a).unwrap().session().selection.clone();
        let snap = InspectorModel::inspect_compound(host.doc(), &selection, Tick(100))
            .expect("RGBA compound snapshot");
        host.begin_compound_edit(pane_a, &snap).unwrap();
        assert!(host.active_compound_edit().is_some());

        // Frame 1 live preview update (RGB dirty, alpha untouched).
        let frame1 = [0.9, 0.2, 0.1, 1.0];
        assert!(host.update_compound_edit(pane_a, &frame1, 0b0111).unwrap());
        assert_doc_values(&host, &tracks, &keys, initial);
        assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, frame1);
        assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, frame1);

        // Frame 2 live preview update: survives repeated snapshot rebuilds in both panes.
        let frame2 = [0.8, 0.3, 0.2, 1.0];
        assert!(host.update_compound_edit(pane_a, &frame2, 0b0111).unwrap());
        assert_doc_values(&host, &tracks, &keys, initial);
        assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, frame2);
        assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, frame2);
        assert!(host.active_compound_edit().is_some());
        assert!(host.doc().active_preview_stamp().is_some());

        // Commit compound edit.
        let commit_receipt = host.commit_compound_edit(pane_a, "Edit RGBA").unwrap();
        match commit_policy {
            CommitPolicy::Immediate => {
                assert!(commit_receipt.is_some());
                assert!(host.pending_transaction().is_none());
                assert!(host.active_compound_edit().is_none());
                assert!(host.doc().active_preview_stamp().is_none());
                assert_doc_values(&host, &tracks, &keys, frame2);
                assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, frame2);
                assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, frame2);

                match history_policy {
                    HistoryPolicy::Internal(_) => {
                        assert_eq!(host.history().undo_len(), 1);
                        assert_eq!(host.undo_label(), Some("Edit RGBA"));
                        host.undo().unwrap().unwrap();
                        assert_doc_values(&host, &tracks, &keys, initial);
                        host.redo().unwrap().unwrap();
                        assert_doc_values(&host, &tracks, &keys, frame2);
                    }
                    HistoryPolicy::External => {
                        assert_eq!(host.pending_undo_count(), 1);
                        let record = host.take_undo_record().expect("1 external undo record");
                        assert_eq!(host.pending_undo_count(), 0);
                        let undone = host.try_replay_undo(record).unwrap();
                        assert_doc_values(&host, &tracks, &keys, initial);
                        let redo_record = undone.undo.expect("external redo inverse");
                        host.try_replay_undo(redo_record).unwrap();
                        assert_doc_values(&host, &tracks, &keys, frame2);
                    }
                }
            }
            CommitPolicy::External => {
                assert!(commit_receipt.is_none());
                assert_eq!(
                    host.pending_transaction().map(PendingTransaction::label),
                    Some("Edit RGBA")
                );
                assert_doc_values(&host, &tracks, &keys, initial);
                // Frozen preview stays alive across snapshot rebuilds in BOTH panes until approval!
                assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, frame2);
                assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, frame2);
                assert!(matches!(
                    host.update_compound_edit(pane_a, &[0.5, 0.5, 0.5, 1.0], 0b0111),
                    Err(CoreError::EditRejected(_))
                ));

                // Accept publishes atomically with 1 Undo record and releases lease.
                let published = host.accept_pending().unwrap().unwrap();
                assert!(host.pending_transaction().is_none());
                assert!(host.active_compound_edit().is_none());
                assert!(host.doc().active_preview_stamp().is_none());
                assert_doc_values(&host, &tracks, &keys, frame2);
                assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, frame2);
                assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, frame2);

                match history_policy {
                    HistoryPolicy::Internal(_) => {
                        assert!(published.undo.is_none());
                        assert_eq!(host.history().undo_len(), 1);
                        assert_eq!(host.undo_label(), Some("Edit RGBA"));
                        // Under CommitPolicy::External, host.undo() stages a pending history jump.
                        assert!(host.undo().unwrap().is_none());
                        host.accept_pending().unwrap().unwrap();
                        assert_doc_values(&host, &tracks, &keys, initial);
                    }
                    HistoryPolicy::External => {
                        let record = published
                            .undo
                            .expect("external undo record from accept_pending");
                        assert_eq!(host.pending_undo_count(), 0);
                        host.try_replay_undo(record).unwrap();
                        assert_doc_values(&host, &tracks, &keys, initial);
                    }
                }

                // Now verify reject_pending restores Begin state cleanly across both panes!
                let selection = host.pane(pane_a).unwrap().session().selection.clone();
                let snap2 = InspectorModel::inspect_compound(host.doc(), &selection, Tick(100))
                    .expect("RGBA compound snapshot after undo");
                host.begin_compound_edit(pane_a, &snap2).unwrap();
                let rejected_vals = [0.1, 0.9, 0.5, 1.0];
                assert!(
                    host.update_compound_edit(pane_a, &rejected_vals, 0b0111)
                        .unwrap()
                );
                assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, rejected_vals);
                assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, rejected_vals);
                assert!(
                    host.commit_compound_edit(pane_a, "Reject RGBA")
                        .unwrap()
                        .is_none()
                );
                assert!(host.pending_transaction().is_some());
                host.reject_pending().unwrap();
                assert!(host.pending_transaction().is_none());
                assert!(host.active_compound_edit().is_none());
                assert!(host.doc().active_preview_stamp().is_none());
                assert_doc_values(&host, &tracks, &keys, initial);
                assert_pane_snapshot_values(&mut host, pane_a, &tracks, &keys, initial);
                assert_pane_snapshot_values(&mut host, pane_b, &tracks, &keys, initial);
            }
        }
    }
}

#[test]
fn host_compound_edit_mixed_existing_and_missing_channel_insertion() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::ChannelGroup;
    use crate::studio::InspectorModel;
    use crate::view::{ViewMode, YAxisMode};

    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };

    for commit_policy in [CommitPolicy::Immediate, CommitPolicy::External] {
        let mut doc = TimelineDoc::new(DocId(8402));
        let mut curve_x = CurveTrack::default();
        let kx = curve_x
            .insert_key(CurveKey::new(Tick(100), 1.0, linear))
            .unwrap();
        let track_x = doc.add_track(None, TrackKind::Curve(curve_x)).unwrap();

        let mut curve_y = CurveTrack::default();
        curve_y
            .insert_key(CurveKey::new(Tick(0), 2.0, linear))
            .unwrap();
        let track_y = doc.add_track(None, TrackKind::Curve(curve_y)).unwrap();

        doc.add_channel_group(ChannelGroup::Vec2([track_x, track_y]))
            .unwrap();

        let mut host = MultiViewHost::from_doc(doc).unwrap();
        host.set_commit_policy(commit_policy);
        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 300.0,
            value_min: -2.0,
            value_max: 12.0,
            canvas_px: (400.0, 240.0),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Default::default()
        };
        let pane_a = host.create_pane(vp).unwrap();
        let pane_b = host.create_pane(vp).unwrap();
        host.pane_mut(pane_a)
            .unwrap()
            .session_mut()
            .selection
            .keys
            .push((track_x, kx));

        // First test reject path under External policy: preview lease on track_x is cleaned up and
        // no key is inserted on track_y.
        if commit_policy == CommitPolicy::External {
            let sel = host.pane(pane_a).unwrap().session().selection.clone();
            let snap = InspectorModel::inspect_compound(host.doc(), &sel, Tick(100)).unwrap();
            host.begin_compound_edit(pane_a, &snap).unwrap();
            assert!(
                host.update_compound_edit(pane_a, &[5.0, 9.0], 0b11)
                    .unwrap()
            );
            // Existing key on track_x previews live in both panes!
            for pane in [pane_a, pane_b] {
                let (_, view) = host.update_snapshot(pane).unwrap();
                let preview_x = view
                    .graph_keys
                    .iter()
                    .find(|k| k.track_id == track_x && k.key_id == kx)
                    .unwrap()
                    .value;
                assert!((preview_x - 5.0).abs() < 1e-6);
            }
            assert!(
                host.commit_compound_edit(pane_a, "Reject Mixed Vec2")
                    .unwrap()
                    .is_none()
            );
            host.reject_pending().unwrap();
            assert!(host.active_compound_edit().is_none());
            assert!(host.doc().active_preview_stamp().is_none());
            assert!(
                (host
                    .doc()
                    .curve_track(track_x)
                    .unwrap()
                    .key(kx)
                    .unwrap()
                    .value
                    - 1.0)
                    .abs()
                    < 1e-9
            );
            assert_eq!(host.doc().curve_track(track_y).unwrap().times(), &[Tick(0)]);
        }

        // Now test full commit + single-step Undo.
        let sel = host.pane(pane_a).unwrap().session().selection.clone();
        let snap = InspectorModel::inspect_compound(host.doc(), &sel, Tick(100)).unwrap();
        host.begin_compound_edit(pane_a, &snap).unwrap();
        assert!(
            host.update_compound_edit(pane_a, &[5.0, 9.0], 0b11)
                .unwrap()
        );
        let receipt = host
            .commit_compound_edit(pane_a, "Edit Mixed Vec2")
            .unwrap();
        if commit_policy == CommitPolicy::External {
            assert!(receipt.is_none());
            host.accept_pending().unwrap().unwrap();
        } else {
            assert!(receipt.is_some());
        }

        // Lease cleaned up, existing track_x updated to 5.0, missing track_y inserted at Tick(100) = 9.0.
        assert!(host.active_compound_edit().is_none());
        assert!(host.doc().active_preview_stamp().is_none());
        assert!(
            (host
                .doc()
                .curve_track(track_x)
                .unwrap()
                .key(kx)
                .unwrap()
                .value
                - 5.0)
                .abs()
                < 1e-9
        );
        let cy = host.doc().curve_track(track_y).unwrap();
        assert_eq!(cy.times(), &[Tick(0), Tick(100)]);
        assert!((cy.values()[1] - 9.0).abs() < 1e-9);

        // Single Undo step rolls back BOTH channels atomically.
        assert_eq!(host.history().undo_len(), 1);
        let undo_res = host.undo().unwrap();
        if commit_policy == CommitPolicy::External {
            assert!(undo_res.is_none());
            host.accept_pending().unwrap().unwrap();
        } else {
            assert!(undo_res.is_some());
        }
        assert!(
            (host
                .doc()
                .curve_track(track_x)
                .unwrap()
                .key(kx)
                .unwrap()
                .value
                - 1.0)
                .abs()
                < 1e-9
        );
        assert_eq!(host.doc().curve_track(track_y).unwrap().times(), &[Tick(0)]);
    }
}

#[test]
fn host_readonly_pane_rejects_compound_edit_and_stamped_history_jump() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::ChannelGroup;
    use crate::studio::InspectorModel;

    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut doc = TimelineDoc::new(DocId(8403));
    let mut cx = CurveTrack::default();
    let kx = cx.insert_key(CurveKey::new(Tick(50), 1.0, linear)).unwrap();
    let tx = doc.add_track(None, TrackKind::Curve(cx)).unwrap();
    let mut cy = CurveTrack::default();
    let _ky = cy.insert_key(CurveKey::new(Tick(50), 2.0, linear)).unwrap();
    let ty = doc.add_track(None, TrackKind::Curve(cy)).unwrap();
    doc.add_channel_group(ChannelGroup::Vec2([tx, ty])).unwrap();

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let vp = Viewport2D {
        time_spanned: 200.0,
        canvas_px: (400.0, 200.0),
        ..Default::default()
    };
    let edit_pane = host.create_pane(vp).unwrap();
    let ro_pane = host.create_pane(vp).unwrap();
    host.set_edit_capabilities(ro_pane, EditCapabilities::SELECTION)
        .unwrap();

    host.pane_mut(ro_pane)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((tx, kx));
    let sel = host.pane(ro_pane).unwrap().session().selection.clone();
    let snap = InspectorModel::inspect_compound(host.doc(), &sel, Tick(50)).unwrap();

    // Read-only pane must be rejected on begin_compound_edit with no leaked lease.
    assert!(matches!(
        host.begin_compound_edit(ro_pane, &snap),
        Err(CoreError::EditRejected("missing edit capability"))
    ));
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());

    // Commit one valid edit from edit_pane so history has a stamped jump target.
    host.begin_compound_edit(edit_pane, &snap).unwrap();
    host.update_compound_edit(edit_pane, &[3.0, 4.0], 0b11)
        .unwrap();
    host.commit_compound_edit(edit_pane, "Edit Vec2")
        .unwrap()
        .unwrap();
    assert_eq!(host.history().undo_len(), 1);
    let jump_stamp = host.history().jump_stamp().expect("bound history stamp");

    // Read-only pane must be rejected on jump_history_stamped_from without mutating history/doc.
    assert!(matches!(
        host.jump_history_stamped_from(ro_pane, jump_stamp, 0),
        Err(CoreError::EditRejected("missing edit capability"))
    ));
    assert_eq!(host.history().current_position(), 1);
    assert!((host.doc().curve_track(tx).unwrap().key(kx).unwrap().value - 3.0).abs() < 1e-9);

    // Editable pane with HISTORY capability succeeds on the exact same stamped jump.
    host.jump_history_stamped_from(edit_pane, jump_stamp, 0)
        .unwrap()
        .unwrap();
    assert_eq!(host.history().current_position(), 0);
    assert!((host.doc().curve_track(tx).unwrap().key(kx).unwrap().value - 1.0).abs() < 1e-9);
}

#[test]
fn s4_p1_1_advance_view_observes_edge_auto_pan_preview_and_syncs_links() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{Modifiers, PointerButton};
    use crate::model::{CurveKey, CurveTrack, TrackKind};
    use crate::{LinkGroupId, PaneLinkPolicy};

    let mut doc = TimelineDoc::new(DocId(8101));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(Tick(100), 0.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 200.0,
        canvas_px: (200.0, 200.0),
        ..Default::default()
    };
    let mut host = MultiViewHost::from_doc(doc.clone()).unwrap();
    let a = host.create_pane(vp).unwrap();
    let b = host.create_pane(vp).unwrap();
    let group = LinkGroupId::from_raw(1, 0);
    host.set_pane_link(a, Some(group), PaneLinkPolicy::TIME_WINDOW)
        .unwrap();
    host.set_pane_link(b, Some(group), PaneLinkPolicy::TIME_WINDOW)
        .unwrap();
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .snap_config
        .enabled_time = false;
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .profile
        .drag_threshold_px = 0.0;

    let snap = host.rebuild_snapshot(a).unwrap();
    let key_px = (snap.dopesheet_keys[0].x_px, snap.dopesheet_keys[0].row_y_px);
    host.dispatch_input(
        a,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: key_px,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    // Move pointer into the right edge-auto-pan hot zone.
    host.dispatch_input(
        a,
        TimelineInput::PointerMove {
            pointer_px: (198.0, key_px.1),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    let stamp_before = host.doc().active_preview_stamp().unwrap();
    let min_before = host.pane(a).unwrap().session().viewport.time_min;

    // Advance view via host.advance_view -> must observe preview mutation AND sync linked pane b.
    let out = host.advance_view(a, 0.25).unwrap();
    assert!(out.changes.viewport_changed);
    let stamp_after = host.doc().active_preview_stamp().unwrap();
    assert!(stamp_after.1 > stamp_before.1);
    let min_after = host.pane(a).unwrap().session().viewport.time_min;
    assert!(min_after > min_before);
    assert_eq!(host.pane(b).unwrap().session().viewport.time_min, min_after);

    // Next frame reconcile + snapshot must NOT silently cancel the active drag!
    host.reconcile_external_doc_edit().unwrap();
    assert_eq!(
        host.pane(a).unwrap().session().active_gesture(),
        Some(GestureKind::MoveKeys)
    );
    assert_eq!(host.doc().active_preview_stamp(), Some(stamp_after));
    host.update_snapshot(a).unwrap();
    assert_eq!(
        host.pane(a).unwrap().session().active_gesture(),
        Some(GestureKind::MoveKeys)
    );

    // Also verify DopesheetWorkspace::advance_view delegates cleanly and keeps drag alive.
    let mut ws = crate::DopesheetWorkspace::from_doc(doc, vp).unwrap();
    ws.session_mut().snap_config.enabled_time = false;
    ws.session_mut().profile.drag_threshold_px = 0.0;
    let snap = ws.rebuild_snapshot().unwrap();
    let key_px = (snap.dopesheet_keys[0].x_px, snap.dopesheet_keys[0].row_y_px);
    ws.dispatch_input(TimelineInput::PointerDown {
        button: PointerButton::Primary,
        pointer_px: key_px,
        modifiers: Modifiers::default(),
    })
    .unwrap();
    ws.dispatch_input(TimelineInput::PointerMove {
        pointer_px: (198.0, key_px.1),
        modifiers: Modifiers::default(),
    })
    .unwrap();
    ws.advance_view(0.25).unwrap();
    ws.reconcile_external_doc_edit().unwrap();
    assert_eq!(ws.active_gesture(), Some(GestureKind::MoveKeys));
    assert!(ws.doc().active_preview_stamp().is_some());
    let _ = (track, k0);
}

#[test]
fn s4_p1_2_reload_doc_clears_pending_compound_and_transient_state() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::{CurveKey, CurveTrack, TrackKind};
    use crate::transaction::EditOp;
    use alloc::vec;

    let mut doc = TimelineDoc::new(DocId(8102));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(Tick(50), 1.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let mut ws = crate::DopesheetWorkspace::from_doc(doc.clone(), Viewport2D::default()).unwrap();
    ws.set_commit_policy(CommitPolicy::External);

    // Stage a pending external transaction before reload_doc.
    let delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::UpdateCurveKey {
            track,
            id: k0,
            key: CurveKey::new(Tick(50), 9.0, linear),
        }],
    );
    assert!(
        ws.apply_edit(&delta, "Pending before reload")
            .unwrap()
            .is_none()
    );
    assert!(ws.pending_transaction().is_some());

    // reload_doc MUST clear pending_transaction so the host is never wedged!
    ws.reload_doc(doc).unwrap();
    assert!(ws.pending_transaction().is_none());
    assert!(ws.active_compound_edit().is_none());
    assert!(ws.last_commit().is_none());

    // A new edit on the reloaded doc can immediately stage & accept.
    let next_track = ws.doc().tracks().next().unwrap().0;
    let next_key = ws.doc().curve_track(next_track).unwrap().dense_to_key()[0];
    let next_delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::UpdateCurveKey {
            track: next_track,
            id: next_key,
            key: CurveKey::new(Tick(50), 5.0, linear),
        }],
    );
    assert!(
        ws.apply_edit(&next_delta, "Fresh edit after reload")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        ws.pending_transaction().unwrap().label(),
        "Fresh edit after reload"
    );
    ws.accept_pending().unwrap().unwrap();
    assert!(
        (ws.doc()
            .curve_track(next_track)
            .unwrap()
            .key(next_key)
            .unwrap()
            .value
            - 5.0)
            .abs()
            < 1e-9
    );
}

#[test]
fn s4_p1_3_stage_lease_and_close_pane_never_wedge_pending() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{Modifiers, PointerButton};
    use crate::model::{ChannelGroup, CurveKey, CurveTrack, TrackKind};
    use crate::studio::InspectorModel;
    use crate::transaction::EditOp;
    use crate::view::{ViewMode, YAxisMode};
    use alloc::vec;

    let mut doc = TimelineDoc::new(DocId(8103));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut cx = CurveTrack::default();
    let kx = cx
        .insert_key(CurveKey::new(Tick(100), 1.0, linear))
        .unwrap();
    let _kx2 = cx
        .insert_key(CurveKey::new(Tick(160), 3.0, linear))
        .unwrap();
    let tx = doc.add_track(None, TrackKind::Curve(cx)).unwrap();
    let mut cy = CurveTrack::default();
    let _ky = cy
        .insert_key(CurveKey::new(Tick(100), 2.0, linear))
        .unwrap();
    let ty = doc.add_track(None, TrackKind::Curve(cy)).unwrap();
    doc.add_channel_group(ChannelGroup::Vec2([tx, ty])).unwrap();

    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 200.0,
        canvas_px: (200.0, 200.0),
        ..Default::default()
    };
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    host.set_commit_policy(CommitPolicy::External);
    let a = host.create_pane(vp).unwrap();
    let b = host.create_pane(vp).unwrap();
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .snap_config
        .enabled_time = false;
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .profile
        .drag_threshold_px = 0.0;

    let stage_drag = |host: &mut MultiViewHost, pane: SessionId| {
        let snap = host.rebuild_snapshot(pane).unwrap();
        let key_px = (snap.dopesheet_keys[0].x_px, snap.dopesheet_keys[0].row_y_px);
        host.dispatch_input(
            pane,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: key_px,
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
        host.dispatch_input(
            pane,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (key_px.0 + 15.0, key_px.1),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
        assert!(host.pending_transaction().is_some());
        assert!(host.pane(pane).unwrap().session().is_awaiting_commit());
    };

    // 1. stage_lease cleared on cancel_gesture
    stage_drag(&mut host, a);
    host.cancel_gesture(a).unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(host.doc().active_preview_stamp().is_none());

    // 2. stage_lease cleared on set_edit_policy(ReadOnly)
    stage_drag(&mut host, a);
    host.set_edit_policy(a, EditPolicy::ReadOnly).unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    host.set_edit_policy(a, EditPolicy::Editable).unwrap();

    // 3. stage_lease cleared on mutate_viewport view-mode switch
    stage_drag(&mut host, a);
    host.mutate_viewport(a, |v| {
        v.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        }
    })
    .unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    host.set_view_mode(a, ViewMode::DopeSheet).unwrap();

    // 4. Breakdown (stage_lease) cleared on set_edit_policy(ReadOnly)
    host.begin_breakdown_scrub(a, &[tx], Tick(120), None)
        .unwrap();
    host.update_breakdown_scrub(a, 0.5).unwrap();
    assert!(host.commit_active_gesture(a).unwrap().is_none());
    assert!(host.pending_transaction().is_some());
    host.set_edit_policy(a, EditPolicy::ReadOnly).unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    host.set_edit_policy(a, EditPolicy::Editable).unwrap();

    // 5. close_pane clears frozen CompoundEditSession + pending_transaction!
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((tx, kx));
    let sel = host.pane(a).unwrap().session().selection.clone();
    let snap = InspectorModel::inspect_compound(host.doc(), &sel, Tick(100)).unwrap();
    host.begin_compound_edit(a, &snap).unwrap();
    host.update_compound_edit(a, &[4.0, 5.0], 0b11).unwrap();
    assert!(
        host.commit_compound_edit(a, "Frozen compound")
            .unwrap()
            .is_none()
    );
    assert!(host.pending_transaction().is_some());
    assert!(host.active_compound_edit().is_some());
    assert!(host.close_pane(a).unwrap());
    assert!(host.pending_transaction().is_none());
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());

    // 6. close_pane clears non-gesture pending_transaction owned by that pane too!
    let c = host.create_pane(vp).unwrap();
    let delta = EditDelta::new(
        host.doc(),
        vec![EditOp::UpdateCurveKey {
            track: tx,
            id: kx,
            key: CurveKey::new(Tick(100), 8.0, linear),
        }],
    );
    assert!(
        host.apply_edit_from(Some(c), &delta, "Pane-c delta")
            .unwrap()
            .is_none()
    );
    assert!(host.pending_transaction().is_some());
    assert!(host.close_pane(c).unwrap());
    assert!(host.pending_transaction().is_none());

    // Remaining pane b is completely unblocked and can edit immediately!
    assert!(
        host.apply_edit_from(Some(b), &delta, "Pane-b delta")
            .unwrap()
            .is_none()
    );
    host.accept_pending().unwrap().unwrap();
    assert!((host.doc().curve_track(tx).unwrap().key(kx).unwrap().value - 8.0).abs() < 1e-9);
}

#[test]
fn s4_p1_4_workspace_and_editor_play_and_toggle_resume_follow() {
    use crate::PlayheadFollowMode;

    let mut ws = crate::DopesheetWorkspace::new(DocId(8104), Viewport2D::default());
    ws.session_mut().follow_mode = PlayheadFollowMode::Page;

    // Suspend follow while playing via manual viewport pan; calling ws.play() again while
    // already playing does not bump playback state revision, so only delegating through
    // MultiViewHost::play (which calls session.resume_follow()) clears the suspension!
    ws.play();
    ws.session_mut().suspend_follow_if_playing();
    assert!(ws.session().is_follow_suspended());
    ws.play();
    assert!(!ws.session().is_follow_suspended());

    // toggle_playback() pausing and resuming playback also leaves follow active.
    ws.session_mut().suspend_follow_if_playing();
    assert!(ws.session().is_follow_suspended());
    ws.toggle_playback(); // Playing -> Paused
    assert!(!ws.session().is_follow_suspended());
    ws.toggle_playback(); // Paused -> Playing
    assert!(!ws.session().is_follow_suspended());

    // Same through borrowed TimelineEditor::Pane.
    let mut host = MultiViewHost::new(DocId(8105));
    let p = host.create_pane(Viewport2D::default()).unwrap();
    host.pane_mut(p).unwrap().session_mut().follow_mode = PlayheadFollowMode::Page;
    {
        let mut ed = host.editor(p).unwrap();
        ed.play();
        ed.session_mut().suspend_follow_if_playing();
        assert!(ed.session().is_follow_suspended());
        ed.play();
        assert!(!ed.session().is_follow_suspended());
    }
}

#[test]
fn s4_p1_5_pin_and_ruler_controls_handle_zero_canvas_without_panicking() {
    use crate::CurveIsolationMode;
    use crate::model::{CurveTrack, TrackKind};
    use crate::time::ruler::RulerMode;

    let mut doc = TimelineDoc::new(DocId(8106));
    let t0 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t1 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();

    let mut ws = crate::DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    // Simulate uninitialized / minimized zero-sized canvas.
    ws.session_mut().viewport.canvas_px = (0.0, 0.0);

    // None of these may panic on (0.0, 0.0) canvas!
    assert!(ws.toggle_pin_curve(t0));
    ws.set_curve_isolation(CurveIsolationMode::DimUnpinned);
    ws.clear_pinned_curves();
    assert!(ws.toggle_pin_row(t0));
    assert!(ws.is_row_pinned(t0));
    ws.set_pinned_rows(&[t0, t1, t0]);
    assert!(ws.is_row_pinned(t1));
    ws.clear_pinned_rows();
    assert!(!ws.is_row_pinned(t0));

    // set_secondary_ruler_mode returns Result cleanly (no panic) on zero canvas.
    assert!(
        ws.set_secondary_ruler_mode(Some(RulerMode::Frames))
            .is_err()
    );

    // Once canvas has valid size, set_secondary_ruler_mode succeeds and updates projection.
    ws.session_mut().viewport.canvas_px = (800.0, 300.0);
    assert!(
        ws.set_secondary_ruler_mode(Some(RulerMode::Frames))
            .unwrap()
    );
    assert_eq!(
        ws.session().viewport.secondary_ruler_mode,
        Some(RulerMode::Frames)
    );
    let snap = ws.rebuild_snapshot().unwrap();
    assert_ne!(snap.secondary_ruler_ticks.len(), 0);
    assert!(ws.set_secondary_ruler_mode(None).unwrap());
    assert_eq!(
        ws.rebuild_snapshot().unwrap().secondary_ruler_ticks.len(),
        0
    );
}

#[test]
fn v08_host_workspace_auto_key_pin_row_retime_pivot_and_time_extend() {
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::{CurveKey, CurveTrack, TrackKind};
    use crate::{AutoKeyChange, AutoKeyMode, AutoKeyValue, RetimePivotMode, TimeExtendSide};

    let mut doc = TimelineDoc::new(DocId(8107));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(Tick(100), 1.0, linear))
        .unwrap();
    let k1 = curve
        .insert_key(CurveKey::new(Tick(200), 2.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let mut ws = crate::DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();

    // 1. Retime pivot mode getter/setter.
    assert_eq!(ws.retime_pivot_mode(), RetimePivotMode::OppositeEdge);
    ws.set_retime_pivot_mode(RetimePivotMode::Playhead);
    assert_eq!(ws.retime_pivot_mode(), RetimePivotMode::Playhead);
    ws.editor()
        .set_retime_pivot_mode(RetimePivotMode::Custom(Tick(150)));
    assert_eq!(ws.retime_pivot_mode(), RetimePivotMode::Custom(Tick(150)));

    // 2. Sticky row pinning & projection.
    assert!(!ws.is_row_pinned(track));
    assert!(ws.toggle_pin_row(track));
    assert!(ws.is_row_pinned(track));
    ws.clear_pinned_rows();
    assert!(!ws.is_row_pinned(track));
    ws.set_pinned_rows(&[track, track]);
    assert!(ws.is_row_pinned(track));
    assert_eq!(ws.session().pinned_rows.len(), 1);

    // 3. Auto-Key: Off, ReplaceOnly, InsertOrReplace, External Commit/History, ReadOnly rejection.
    assert_eq!(ws.auto_key_mode(), AutoKeyMode::Off);
    ws.seek(TickReal::from_tick(Tick(150)));
    let changes = [AutoKeyChange {
        track,
        value: AutoKeyValue::Scalar(5.0),
    }];
    assert!(ws.apply_auto_key(&changes).unwrap().is_none());
    assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 2);

    ws.set_auto_key_mode(AutoKeyMode::ReplaceOnly);
    // No key at 150 -> ReplaceOnly is a no-op.
    assert!(ws.apply_auto_key(&changes).unwrap().is_none());
    assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 2);
    // Seek to existing key at 100 -> ReplaceOnly updates k0.
    ws.seek(TickReal::from_tick(Tick(100)));
    assert!(ws.apply_auto_key(&changes).unwrap().is_some());
    assert!((ws.doc().curve_track(track).unwrap().key(k0).unwrap().value - 5.0).abs() < 1e-9);

    // InsertOrReplace under CommitPolicy::External + HistoryPolicy::External.
    ws.set_auto_key_mode(AutoKeyMode::InsertOrReplace);
    ws.set_commit_policy(CommitPolicy::External);
    ws.set_history_policy(HistoryPolicy::External);
    ws.seek(TickReal::from_tick(Tick(150)));
    assert!(ws.apply_auto_key(&changes).unwrap().is_none());
    assert_eq!(ws.pending_transaction().unwrap().label(), "Auto-key");
    let pub_tx = ws.accept_pending().unwrap().unwrap();
    assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 3);
    // Undo via external record restores 2 keys cleanly.
    let undo_rec = pub_tx.undo.expect("external undo record");
    ws.replay_undo(undo_rec).unwrap();
    assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 2);

    // ReadOnly capability blocks apply_auto_key.
    ws.set_edit_capabilities(EditCapabilities::SELECTION)
        .unwrap();
    assert!(matches!(
        ws.apply_auto_key(&changes),
        Err(CoreError::EditRejected("missing edit capability"))
    ));
    ws.set_edit_capabilities(EditCapabilities::full()).unwrap();

    // 4. Live TimeExtend: External freeze, reject, cancel, mode-switch cleanup, and accept!
    assert!(
        ws.begin_time_extend(TimeExtendSide::Right, Tick(150))
            .unwrap()
    );
    assert_eq!(ws.active_gesture(), Some(GestureKind::TimeExtend));
    assert!(ws.update_time_extend(40).unwrap());
    // Freeze non-consumingly under CommitPolicy::External.
    assert!(ws.commit_time_extend().unwrap().is_none());
    assert!(ws.session().is_awaiting_commit());
    assert!(ws.pending_transaction().is_some());
    assert!(ws.pending_transaction().unwrap().preview_stamp().is_some());
    assert!(matches!(
        ws.update_time_extend(60),
        Err(CoreError::EditRejected("gesture awaiting commit"))
    ));
    // Committed doc still has original k1 at 200 before approval.
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(k1).unwrap().tick,
        Tick(200)
    );

    // Reject restores Begin state and clears pending.
    ws.reject_pending().unwrap();
    assert!(ws.pending_transaction().is_none());
    assert!(ws.active_gesture().is_none());
    assert!(ws.doc().active_preview_stamp().is_none());
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(k1).unwrap().tick,
        Tick(200)
    );

    // Re-begin, update, cancel_time_extend clears gesture & lease cleanly.
    assert!(
        ws.begin_time_extend(TimeExtendSide::Right, Tick(150))
            .unwrap()
    );
    assert!(ws.update_time_extend(30).unwrap());
    assert!(ws.cancel_time_extend().unwrap());
    assert!(ws.active_gesture().is_none());
    assert!(ws.doc().active_preview_stamp().is_none());

    // Re-begin, freeze via commit_active_gesture, then accept -> commits + returns external undo!
    assert!(
        ws.begin_time_extend(TimeExtendSide::Right, Tick(150))
            .unwrap()
    );
    assert!(ws.update_time_extend(50).unwrap());
    assert!(ws.commit_active_gesture().unwrap().is_none());
    let ext_pub = ws.accept_pending().unwrap().unwrap();
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(k1).unwrap().tick,
        Tick(250)
    );
    ws.replay_undo(ext_pub.undo.unwrap()).unwrap();
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(k1).unwrap().tick,
        Tick(200)
    );
}

#[test]
fn w5b_duplicate_keys_direct_staging_never_deadlocks_on_controlled_release() {
    use crate::Modifiers;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::{CurveKey, CurveTrack, TrackKind};

    let mut doc = TimelineDoc::new(DocId(8201));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(Tick(80), 1.0, linear))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let vp = Viewport2D {
        time_spanned: 400.0,
        canvas_px: (400.0, 200.0),
        ..Viewport2D::default()
    };
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let pane = host.create_pane(vp).unwrap();
    host.pane_mut(pane)
        .unwrap()
        .session_mut()
        .snap_config
        .enabled_time = false;
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };

    let drag_duplicate = |host: &mut MultiViewHost, pane: SessionId| {
        let snap = host.rebuild_snapshot(pane).unwrap();
        let key_px = (snap.dopesheet_keys[0].x_px, snap.dopesheet_keys[0].row_y_px);
        host.handle_input(
            pane,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: key_px,
                modifiers: alt,
            },
        )
        .unwrap();
        host.handle_input(
            pane,
            TimelineInput::PointerMove {
                pointer_px: (key_px.0 + 40.0, key_px.1),
                modifiers: alt,
            },
        )
        .unwrap();
        assert_eq!(
            host.pane(pane).unwrap().session().active_gesture(),
            Some(GestureKind::DuplicateKeys)
        );
        host.handle_input(
            pane,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (key_px.0 + 40.0, key_px.1),
                modifiers: alt,
            },
        )
        .unwrap()
    };

    // 1. Controlled handle_input stages self.pending directly (no PendingAction::Timeline)
    //    and Escape cleanly unfreezes even if apply_input_outcome is skipped!
    let out = drag_duplicate(&mut host, pane);
    assert!(out.pending_action.is_none());
    assert_ne!(out.proposal_id, 0);
    assert!(host.pane(pane).unwrap().session().is_awaiting_commit());
    assert_eq!(
        host.pending_transaction().unwrap().label(),
        "Duplicate keys"
    );
    let esc = host
        .handle_input(
            pane,
            TimelineInput::KeyDown {
                key: crate::TimelineKey::Escape,
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(esc.consumed);
    assert!(host.pending_transaction().is_none());
    assert!(!host.pane(pane).unwrap().session().is_awaiting_commit());
    assert_eq!(host.pane(pane).unwrap().session().active_gesture(), None);
    assert_eq!(host.doc().curve_track(track).unwrap().times().len(), 1);

    // 2. Skipping apply_input_outcome and calling reject_pending() directly also unblocks cleanly.
    let _out2 = drag_duplicate(&mut host, pane);
    assert!(host.pending_transaction().is_some());
    host.reject_pending().unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(!host.pane(pane).unwrap().session().is_awaiting_commit());
    assert_eq!(host.doc().curve_track(track).unwrap().times().len(), 1);

    // 3. Controlled handle_input + direct accept_pending() commits the duplicated key.
    let _out3 = drag_duplicate(&mut host, pane);
    assert!(host.pending_transaction().is_some());
    let published = host.accept_pending().unwrap().unwrap();
    assert_eq!(published.summary.label, "Duplicate keys");
    assert!(host.pending_transaction().is_none());
    assert!(!host.pane(pane).unwrap().session().is_awaiting_commit());
    assert_eq!(host.doc().curve_track(track).unwrap().times().len(), 2);

    // 4. Immediate dispatch_input still commits seamlessly via proposal_id handoff.
    host.undo().unwrap();
    assert_eq!(host.doc().curve_track(track).unwrap().times().len(), 1);
    let snap = host.rebuild_snapshot(pane).unwrap();
    let key_px = (snap.dopesheet_keys[0].x_px, snap.dopesheet_keys[0].row_y_px);
    host.dispatch_input(
        pane,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: key_px,
            modifiers: alt,
        },
    )
    .unwrap();
    host.dispatch_input(
        pane,
        TimelineInput::PointerMove {
            pointer_px: (key_px.0 + 60.0, key_px.1),
            modifiers: alt,
        },
    )
    .unwrap();
    let up = host
        .dispatch_input(
            pane,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (key_px.0 + 60.0, key_px.1),
                modifiers: alt,
            },
        )
        .unwrap();
    assert!(up.committed.is_some());
    assert!(host.pending_transaction().is_none());
    assert_eq!(host.doc().curve_track(track).unwrap().times().len(), 2);
}

#[test]
fn w5b_compound_commit_guard_targeted_cancel_time_extend_and_scoped_no_change_cleanup() {
    use crate::TimeExtendSide;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::model::{ChannelGroup, CurveKey, CurveTrack, TrackKind};
    use crate::studio::InspectorModel;
    use crate::transaction::EditOp;
    use alloc::vec;

    let mut doc = TimelineDoc::new(DocId(8202));
    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..Default::default()
    };
    let mut c_x = CurveTrack::default();
    let kx = c_x
        .insert_key(CurveKey::new(Tick(100), 1.0, linear))
        .unwrap();
    let kx2 = c_x
        .insert_key(CurveKey::new(Tick(200), 2.0, linear))
        .unwrap();
    let mut c_y = CurveTrack::default();
    let _ky = c_y
        .insert_key(CurveKey::new(Tick(100), 3.0, linear))
        .unwrap();
    let tx = doc.add_track(None, TrackKind::Curve(c_x)).unwrap();
    let ty = doc.add_track(None, TrackKind::Curve(c_y)).unwrap();
    doc.add_channel_group(ChannelGroup::Vec2([tx, ty])).unwrap();

    let vp = Viewport2D {
        time_spanned: 400.0,
        canvas_px: (400.0, 200.0),
        ..Viewport2D::default()
    };
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    host.set_commit_policy(CommitPolicy::External);
    let a = host.create_pane(vp).unwrap();
    let b = host.create_pane(vp).unwrap();

    // 1. Duplicate commit_compound_edit while frozen pending awaits approval returns
    //    Err(EditRejected) WITHOUT cancelling the frozen CompoundEditSession or wiping pending.
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((tx, kx));
    let sel_a = host.pane(a).unwrap().session().selection.clone();
    let snap_at_100 = InspectorModel::inspect_compound(host.doc(), &sel_a, Tick(100)).unwrap();
    host.begin_compound_edit(a, &snap_at_100).unwrap();
    host.update_compound_edit(a, &[4.5, 6.5], 0b11).unwrap();
    assert!(
        host.commit_compound_edit(a, "Compound edit")
            .unwrap()
            .is_none()
    );
    assert!(host.pending_transaction().is_some());
    assert!(host.active_compound_edit().is_some());
    let dup = host.commit_compound_edit(a, "Compound edit duplicate");
    assert!(matches!(
        dup,
        Err(CoreError::EditRejected("transaction awaiting approval"))
    ));
    assert!(host.pending_transaction().is_some());
    assert!(host.active_compound_edit().is_some());
    assert!(host.active_compound_edit().unwrap().1.is_frozen());
    assert!(host.doc().active_preview_stamp().is_some());
    // Accepting the preserved pending transaction still commits cleanly!
    host.accept_pending().unwrap().unwrap();
    assert!((host.doc().curve_track(tx).unwrap().key(kx).unwrap().value - 4.5).abs() < 1e-9);
    assert!(host.active_compound_edit().is_none());

    // 2. Targeted cancel_time_extend on pane `a` preserves an independent CompoundEditSession
    //    and its External pending transaction on the same pane!
    assert!(
        host.begin_time_extend(a, TimeExtendSide::Right, Tick(150))
            .unwrap()
    );
    assert!(host.update_time_extend(a, 40).unwrap());
    let te_lease = host.doc().active_preview_stamp();
    assert!(te_lease.is_some());
    // Start a lease-free CompoundEditSession at Tick(50) (inserts new keys) and freeze it.
    let track_sel = crate::interaction::SelectionSet {
        tracks: vec![tx],
        ..Default::default()
    };
    let snap_at_50 = InspectorModel::inspect_compound(host.doc(), &track_sel, Tick(50)).unwrap();
    assert_eq!(snap_at_50.tick, Tick(50));
    host.begin_compound_edit(a, &snap_at_50).unwrap();
    assert!(host.active_compound_edit().unwrap().1.lease().is_none());
    host.update_compound_edit(a, &[7.0, 8.0], 0b11).unwrap();
    assert!(
        host.commit_compound_edit(a, "Compound insert at 50")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        host.pending_transaction().unwrap().label(),
        "Compound insert at 50"
    );
    assert_eq!(
        host.pane(a).unwrap().session().active_gesture(),
        Some(GestureKind::TimeExtend)
    );
    // Cancelling TimeExtend must clear ONLY TimeExtend + its preview lease, NOT compound_edit!
    assert!(host.cancel_time_extend(a).unwrap());
    assert_eq!(host.pane(a).unwrap().session().active_gesture(), None);
    assert!(host.doc().active_preview_stamp().is_none());
    assert!(host.active_compound_edit().is_some());
    assert!(host.active_compound_edit().unwrap().1.is_frozen());
    assert_eq!(
        host.pending_transaction().unwrap().label(),
        "Compound insert at 50"
    );
    // Accepting the preserved compound pending transaction succeeds cleanly.
    host.accept_pending().unwrap().unwrap();
    assert!(
        host.doc()
            .curve_track(tx)
            .unwrap()
            .times()
            .contains(&Tick(50))
    );
    assert_eq!(
        host.doc().curve_track(tx).unwrap().key(kx2).unwrap().tick,
        Tick(200)
    );

    // 3. Frozen TimeExtend cancelled via cancel_time_extend clears its own frozen pending.
    assert!(
        host.begin_time_extend(a, TimeExtendSide::Right, Tick(150))
            .unwrap()
    );
    assert!(host.update_time_extend(a, 25).unwrap());
    assert!(host.commit_time_extend(a).unwrap().is_none());
    assert_eq!(host.pending_transaction().unwrap().label(), "Time extend");
    assert!(host.cancel_time_extend(a).unwrap());
    assert!(host.pending_transaction().is_none());
    assert_eq!(host.pane(a).unwrap().session().active_gesture(), None);
    assert!(host.doc().active_preview_stamp().is_none());

    // 4. accept_pending on a NoChange pending transaction from pane `b` preserves pane `a`'s
    //    active CompoundEditSession and its live preview lease!
    let snap_a2 = InspectorModel::inspect_compound(host.doc(), &sel_a, Tick(100)).unwrap();
    host.begin_compound_edit(a, &snap_a2).unwrap();
    host.update_compound_edit(a, &[9.5, 10.5], 0b11).unwrap();
    let compound_preview = host.doc().active_preview_stamp();
    assert!(compound_preview.is_some());
    // Stage a NoChange delta from unrelated pane `b` (writes exact current value of kx2).
    let current_kx2 = host.doc().curve_track(tx).unwrap().key(kx2).unwrap();
    let noop_delta = EditDelta::new(
        host.doc(),
        vec![EditOp::UpdateCurveKey {
            track: tx,
            id: kx2,
            key: current_kx2,
        }],
    );
    assert!(
        host.apply_edit_from(Some(b), &noop_delta, "Pane-b no-op")
            .unwrap()
            .is_none()
    );
    assert_eq!(host.pending_transaction().unwrap().label(), "Pane-b no-op");
    // Accepting the NoChange pending transaction returns Ok(None) AND preserves pane `a`'s compound edit!
    assert!(host.accept_pending().unwrap().is_none());
    assert!(host.pending_transaction().is_none());
    assert!(host.active_compound_edit().is_some());
    assert_eq!(host.active_compound_edit().unwrap().0, a);
    assert_eq!(host.doc().active_preview_stamp(), compound_preview);
    // Clean up: commit pane `a`'s preserved compound edit and accept.
    assert!(
        host.commit_compound_edit(a, "Commit preserved compound")
            .unwrap()
            .is_none()
    );
    host.accept_pending().unwrap().unwrap();
    assert!((host.doc().curve_track(tx).unwrap().key(kx).unwrap().value - 9.5).abs() < 1e-9);
}
