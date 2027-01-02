use super::*;
use crate::time::ruler::RulerMode;
use crate::{
    CaptureEffect, CommitKind, CommitPrimary, FrameRate, LinkGroupId, PaneLinkPolicy,
    PendingPaneChanges, Timebase,
};
use OutlinerCommand as Cmd;

fn link(host: &mut MultiViewHost, panes: [SessionId; 2], policy: PaneLinkPolicy) {
    for id in panes {
        host.set_pane_link(id, Some(LinkGroupId::from_raw(7, 1)), policy)
            .unwrap();
    }
}

#[test]
fn publication_with_invalid_linked_peer() {
    let (mut host, [a, b, _], track, _) = host_fixture();
    link(&mut host, [a, b], PaneLinkPolicy::FILTER);
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .track_filter
        .selected_only = true;
    host.pane_mut(b).unwrap().session_mut().viewport.canvas_px.1 = 0.;
    let receipt = quantize(&mut host.editor(a).unwrap(), 20);
    assert_eq!(host.last_commit().unwrap().stamp, receipt.after_stamp);
    assert!(host.pane(b).unwrap().session().track_filter.selected_only);
    host.undo().unwrap().unwrap();
    host.redo().unwrap().unwrap();
    let out = host
        .execute_command(a, TimelineCommand::DeleteSelection)
        .unwrap();
    assert!(out.changes.document_changed);
    assert_eq!(out.committed.as_ref(), host.last_commit());
    assert_eq!(host.history().undo_len(), 2);
    host.pane_mut(b).unwrap().session_mut().viewport = viewport();
    host.update_snapshot(b).unwrap();
    assert!(host.doc().track(track).is_some());
}

#[test]
fn capability_change_during_linked_marquee() {
    for policy in [true, false] {
        let (mut host, [a, b, _], track, [key, ..]) = host_fixture();
        link(&mut host, [a, b], PaneLinkPolicy::SELECTION);
        host.handle_input(a, down(170.)).unwrap();
        host.handle_input(a, motion(230.)).unwrap();
        assert!(host.pane(b).unwrap().session().selection.is_empty());
        let cancelled = if policy {
            host.set_edit_policy(a, EditPolicy::ReadOnly).unwrap()
        } else {
            host.set_edit_capabilities(a, EditCapabilities::playback_only())
                .unwrap()
        };
        assert_eq!(
            cancelled.capture,
            CaptureEffect::Release(PointerButton::Primary)
        );
        assert!(cancelled.selection_changed);
        for pane in [a, b] {
            assert_eq!(
                host.pane(pane).unwrap().session().selection.keys,
                [(track, key)]
            );
        }
    }
    let (mut host, [a, b, _], track, _) = host_fixture();
    link(&mut host, [a, b], PaneLinkPolicy::SELECTION);
    host.set_edit_capabilities(b, EditCapabilities::playback_only())
        .unwrap();
    host.pane_mut(b)
        .unwrap()
        .session_mut()
        .selection
        .select_track(track, SelectionIntent::Replace);
    host.sync_links(a).unwrap();
    assert_eq!(host.pane(b).unwrap().last_link(), None);
    host.set_edit_capabilities(b, EditCapabilities::full())
        .unwrap();
    host.sync_links(b).unwrap();
    assert_eq!(host.pane(a).unwrap().session().selection.tracks, [track]);
}

#[test]
fn reload_incompatible_smpte_rate() {
    let make = |frame_rate| {
        let mut doc = TimelineDoc::new(DocId(501));
        doc.set_timebase(Timebase {
            frame_rate,
            ..Default::default()
        })
        .unwrap();
        doc
    };
    for reload in [true, false] {
        let mut ws = DopesheetWorkspace::from_doc(
            make(FrameRate::NTSC_29_97),
            Viewport2D {
                ruler_mode: RulerMode::Smpte { drop_frame: true },
                ..Default::default()
            },
        )
        .unwrap();
        ws.update_snapshot().unwrap();
        assert_eq!(
            ws.session().viewport.ruler_mode,
            RulerMode::Smpte { drop_frame: true }
        );
        let doc = make(FrameRate::FPS_24);
        if reload {
            ws.reload_doc(doc).unwrap();
        } else {
            let delta = EditDelta::new(
                ws.doc(),
                vec![EditOp::SetTimebase {
                    timebase: doc.timebase().clone(),
                }],
            );
            ws.apply_edit(&delta, "Change frame rate").unwrap().unwrap();
        }
        assert_eq!(
            ws.session().viewport.ruler_mode,
            RulerMode::Smpte { drop_frame: false }
        );
        ws.update_snapshot().unwrap();
    }
}

fn outliner() -> (DopesheetWorkspace, TrackId, TrackId, TrackId) {
    let (mut doc, curve, _) = fixture();
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut last = group;
    for _ in 0..25 {
        last = doc.add_track(Some(group), TrackKind::Group).unwrap();
    }
    (
        DopesheetWorkspace::from_doc(doc, viewport()).unwrap(),
        curve,
        group,
        last,
    )
}

#[test]
fn outliner_command_roundtrip_and_capabilities() {
    let (mut ws, track, group, last) = outliner();
    let select = |track, intent| Cmd::SelectTrack { track, intent };
    let replace = select(track, SelectionIntent::Replace);
    let flag = Cmd::ToggleFlag {
        track,
        flag: TrackFlags::MUTE,
    };
    let reorder = Cmd::MoveSibling {
        track,
        forward: true,
    };
    let reparent = Cmd::MoveTrack {
        track,
        parent: Some(group),
        index: 0,
    };
    let press = ws.dispatch_input(down(90.)).unwrap();
    assert_eq!(
        press.capture,
        CaptureEffect::Acquire(PointerButton::Primary)
    );
    ws.dispatch_input(motion(96.)).unwrap();
    let out = ws.editor().execute_outliner_command(replace).unwrap();
    assert_eq!(out.capture, CaptureEffect::Release(PointerButton::Primary));
    assert!(out.captured_button.is_none() && out.changes.preview_changed);
    assert!(out.consumed && out.changes.selection_changed && out.needs_redraw);
    assert!(!out.needs_tick && out.committed.is_none());
    assert_eq!(ws.primary_editable_curve(), Some(track));
    assert!(
        !ws.execute_outliner_command(replace)
            .unwrap()
            .changes
            .selection_changed
    );
    for intent in [SelectionIntent::Extend, SelectionIntent::Toggle] {
        let out = ws.execute_outliner_command(select(group, intent)).unwrap();
        assert!(out.changes.selection_changed && !out.changes.document_changed);
        assert_eq!(
            ws.session().selection.tracks.contains(&group),
            intent == SelectionIntent::Extend
        );
    }
    let collapse = Cmd::ToggleCollapsed(group);
    let out = ws.execute_outliner_command(collapse).unwrap();
    assert!(out.changes.visibility_changed && out.committed.is_none());
    assert_eq!(ws.pane_query().unwrap().row_count(), 2);
    ws.execute_outliner_command(collapse).unwrap();
    for (cmd, kind, label) in [
        (flag, CommitKind::Edited, "Toggle track flag"),
        (reorder, CommitKind::Reordered, "Move track"),
        (reparent, CommitKind::Reordered, "Move track"),
    ] {
        let out = ws.execute_outliner_command(cmd).unwrap();
        assert!(out.consumed && out.changes.document_changed && out.needs_redraw);
        assert_eq!(out.committed.as_ref(), ws.last_commit());
        let summary = out.committed.unwrap();
        assert_eq!((summary.kind, summary.label.as_str()), (kind, label));
        assert_eq!(summary.primary, Some(CommitPrimary::Track(track)));
        assert_eq!(summary.counts.tracks, 1);
    }
    assert_eq!(
        ws.editor().pane_query().unwrap().parent_of(track),
        Some(group)
    );
    ws.editor().play();
    let out = ws
        .execute_outliner_command(Cmd::RevealTrack {
            track: last,
            alignment: ScrollAlignment::Bottom,
        })
        .unwrap();
    assert!(
        out.changes.viewport_changed && out.changes.scroll_changed && !out.changes.zoom_changed
    );
    assert!(out.needs_tick && out.needs_redraw && out.committed.is_none());
    let q = ws.pane_query().unwrap();
    assert!(
        q.visible_row_range()
            .contains(&q.row_of_track(last).unwrap())
    );
    drop(q);
    ws.set_edit_capabilities(EditCapabilities::playback_only())
        .unwrap();
    let head = ws.stamp();
    for cmd in [replace, flag, reorder, reparent] {
        let out = ws.execute_outliner_command(cmd).unwrap();
        assert!(!out.consumed && out.committed.is_none() && out.changes.is_empty());
    }
    assert_eq!(head, ws.stamp());
    assert_eq!(ws.primary_editable_curve(), None);
}

#[test]
fn header_rows_revision_and_metrics_across_modes_and_reload() {
    let (mut ws, track, _, last) = outliner();
    let graph = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    let mut rev = ws.header_rows_revision();
    for mode in [ViewMode::DopeSheet, graph, ViewMode::DopeSheet, graph] {
        ws.session_mut().viewport.mode = mode;
        assert!(ws.update_snapshot().unwrap().0.rows);
        assert!(ws.header_rows_revision() > rev);
        rev = ws.header_rows_revision();
        assert_eq!(
            ws.header_row_metrics(),
            ws.pane_query().unwrap().row_metrics()
        );
        assert_eq!(ws.header_row_metrics().total_rows, 27);
        assert_eq!(ws.editor().layer_revisions(), ws.snapshot().layer_revisions);
        assert!(!ws.update_snapshot().unwrap().0.rows);
        assert_eq!(ws.header_rows_revision(), rev);
        let layers = ws.layer_revisions();
        let selected = !ws.snapshot().interaction.is_row_selected(0);
        ws.execute_outliner_command(Cmd::SelectTrack {
            track,
            intent: SelectionIntent::Toggle,
        })
        .unwrap();
        let update = ws.update_snapshot_detailed().unwrap();
        assert!(update.layers.selection && !update.layers.rows);
        assert!(update.damage.contains(&crate::ProjectionDamage::Styles));
        assert_eq!(ws.snapshot().interaction.is_row_selected(0), selected);
        assert_eq!(ws.header_rows_revision(), rev);
        assert!(ws.layer_revisions().interaction > layers.interaction);
        rev = ws.header_rows_revision();
    }
    let layers = ws.layer_revisions();
    assert!(ws.scroll_to_track(last, ScrollAlignment::Nearest).unwrap());
    assert!(ws.update_snapshot().unwrap().0.rows);
    assert!(
        ws.snapshot()
            .damage()
            .contains(&crate::ProjectionDamage::Rows)
    );
    assert!(ws.layer_revisions().static_content > layers.static_content);
    assert!(ws.layer_revisions().non_playhead > layers.non_playhead);
    assert!(ws.header_rows_revision() > rev);
    rev = ws.header_rows_revision();
    ws.reload_doc(fixture().0).unwrap();
    assert!(ws.header_rows_revision() > rev);
    assert_eq!(ws.header_row_metrics(), RowMetrics::default());
    rev = ws.header_rows_revision();
    ws.update_snapshot().unwrap();
    assert!(ws.editor().header_rows_revision() > rev);
    assert_eq!(ws.editor().header_row_metrics().total_rows, 1);
}

#[test]
fn commit_summary_across_dispatch_undo_redo_and_direct_edits() {
    let (doc, track, [key, ..]) = fixture();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().snap_config.enabled_time = false;
    for controlled in [false, true] {
        ws.dispatch_input(down(90.)).unwrap();
        ws.dispatch_input(motion(80.)).unwrap();
        let out = if controlled {
            let mut out = ws.handle_input(up(80.)).unwrap();
            assert_eq!(
                ws.pending_transaction().map(PendingTransaction::kind),
                Some(CommitKind::Moved)
            );
            assert!(out.committed.is_none());
            ws.apply_input_outcome(&mut out).unwrap().unwrap();
            assert!(!out.has_pending_action());
            out
        } else {
            ws.dispatch_input(up(80.)).unwrap()
        };
        assert_eq!(out.capture, CaptureEffect::Release(PointerButton::Primary));
        assert_eq!(ws.editor().last_commit(), out.committed.as_ref());
        let summary = out.committed.unwrap();
        assert_eq!(summary.kind, CommitKind::Moved);
        assert_eq!(summary.label, "Move keys");
        assert_eq!(summary.primary, Some(CommitPrimary::Key { track, key }));
        assert_eq!(summary.counts.keys, 1);
        assert_eq!(summary.stamp, ws.doc().publication_stamp());
        let out = ws.execute_command(TimelineCommand::Undo).unwrap();
        assert_eq!(out.committed.as_ref(), ws.last_commit());
        assert_eq!(out.committed.unwrap().kind, CommitKind::Undo);
        assert_eq!(ws.last_commit().unwrap().label, "Move keys");
        let out = ws.dispatch_input(history_input(true)).unwrap();
        assert_eq!(out.committed.as_ref(), ws.last_commit());
        assert_eq!(out.committed.unwrap().kind, CommitKind::Redo);
        ws.undo().unwrap().unwrap();
        assert_eq!(ws.last_commit().unwrap().kind, CommitKind::Undo);
    }
    ws.dispatch_input(down(90.)).unwrap();
    ws.dispatch_input(motion(80.)).unwrap();
    ws.commit_active_gesture().unwrap().unwrap();
    assert_eq!(ws.last_commit().unwrap().kind, CommitKind::Moved);
    assert_eq!(
        ws.last_commit().unwrap().primary,
        Some(CommitPrimary::Key { track, key })
    );
    let delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::SetTrackProperties {
            track,
            properties: crate::model::TrackProperties {
                name: "Renamed".into(),
                ..Default::default()
            },
        }],
    );
    let receipt = ws.apply_edit(&delta, "Rename").unwrap().unwrap();
    assert_eq!(
        ws.last_commit(),
        Some(&CommitSummary::from_delta(
            CommitKind::Edited,
            "Rename",
            &delta,
            &receipt
        ))
    );
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.last_commit().unwrap().label, "Rename");
    ws.redo().unwrap().unwrap();
    assert_eq!(ws.last_commit().unwrap().kind, CommitKind::Redo);
    assert_eq!(ws.last_commit().unwrap().label, "Rename");
    ws.jump_history(ws.stamp(), 0).unwrap().unwrap();
    assert_eq!(ws.last_commit().unwrap().label, "Move keys");
    ws.jump_history_stamped(ws.history().jump_stamp().unwrap(), 2)
        .unwrap()
        .unwrap();
    assert_eq!(ws.last_commit().unwrap().label, "Rename");
    assert_eq!(
        ws.last_commit().unwrap().stamp,
        ws.doc().publication_stamp()
    );
    let saved = ws.last_commit().cloned();
    assert!(
        ws.execute_command(TimelineCommand::Redo)
            .unwrap()
            .committed
            .is_none()
    );
    assert_eq!(ws.last_commit(), saved.as_ref());
    ws.doc_mut().add_track(None, TrackKind::Group).unwrap();
    ws.reconcile_external_doc_edit().unwrap();
    assert!(ws.last_commit().is_none());
    ws.execute_outliner_command(Cmd::ToggleFlag {
        track,
        flag: TrackFlags::MUTE,
    })
    .unwrap();
    ws.reload_doc(fixture().0).unwrap();
    assert!(ws.last_commit().is_none());
}

#[test]
fn publication_log_ring_eviction() {
    let (mut host, [a, b, _], track, _) = host_fixture();
    host.set_publication_log_capacity(4);
    host.update_snapshot(a).unwrap();
    host.update_snapshot(b).unwrap();
    let mut receipts = Vec::new();
    for i in 1..=15 {
        let delta = EditDelta::new(
            host.doc(),
            vec![EditOp::InsertCurveKey {
                track,
                key: CurveKey::new(Tick(i), 1., KeyTangent::default()),
            }],
        );
        receipts.push(host.apply_edit(&delta, "Insert").unwrap().unwrap());
        let log = host.publication_log();
        let retained = receipts.len().min(4);
        assert_eq!(log.len(), retained);
        let head = host.doc().publication_stamp();
        let alloc = allocation_counter::measure(|| {
            for count in 1..=retained {
                let expected = &receipts[receipts.len() - count..];
                let PendingPaneChanges::Incremental(changes) =
                    log.pending(expected[0].before_stamp.publish_rev, head)
                else {
                    panic!("missing contiguous changes")
                };
                assert_eq!(changes.len(), count);
                assert!(changes.iter().eq(expected.iter().map(|r| &r.changes)));
                assert!(
                    log.scopes(count)
                        .eq(expected.iter().map(|r| crate::ChangeScope {
                            before: r.before_stamp,
                            after: r.after_stamp,
                            changes: &r.changes
                        }))
                );
            }
            assert_eq!(log.scopes(0).count(), 0);
        });
        assert_eq!(alloc.bytes_total, 0);
        if i % 3 == 0 {
            assert!(
                matches!(host.pending_changes(a), PendingPaneChanges::Incremental(changes) if changes.len()==3)
            );
            host.update_snapshot(a).unwrap();
        }
    }
    assert_eq!(host.pending_changes(b), PendingPaneChanges::FullRebuild);
    host.set_publication_log_capacity(2);
    assert_eq!(
        host.publication_log().scopes(2).next().unwrap().after,
        receipts[13].after_stamp
    );
    host.set_publication_log_capacity(0);
    host.undo().unwrap();
    assert!(host.publication_log().is_empty());
    assert_eq!(host.pending_changes(a), PendingPaneChanges::FullRebuild);
}

#[test]
fn row_scaling_and_scroll_report_the_projected_anchor() {
    let (mut ws, _, _, _) = outliner();
    let track = ws.pane_query().unwrap().track_at_row(12).unwrap();
    assert!(
        ws.editor()
            .scroll_to_track(track, ScrollAlignment::Center)
            .unwrap()
    );
    let anchor = 132.;
    let row = ws.pane_query().unwrap().row_at_canvas_y(anchor);
    assert_eq!(row, Some(12));
    assert!(ws.set_row_height_anchored(31., anchor).unwrap());
    assert_eq!(
        ws.editor().pane_query().unwrap().row_at_canvas_y(anchor),
        row
    );
    assert!(
        ws.editor()
            .set_layout_anchored(
                RowLayoutConfig {
                    row_height_px: 29.,
                    ruler_height_px: 34.,
                    ..Default::default()
                },
                anchor
            )
            .unwrap()
    );
    assert_eq!(ws.pane_query().unwrap().row_at_canvas_y(anchor), row);
    ws.session_mut().viewport.scroll_y_px = 50_000.;
    assert!(ws.reconcile_viewport().unwrap());
    assert!(!ws.editor().reconcile_viewport().unwrap());
    let out = ws
        .dispatch_input(TimelineInput::Wheel {
            delta_x: 0.,
            delta_y: -1.,
            pointer_px: (50., 80.),
            modifiers: Modifiers::default(),
            granularity: crate::WheelGranularity::Pixel,
        })
        .unwrap();
    assert!(out.changes.scroll_changed && !out.changes.zoom_changed);
    let out = ws
        .handle_input(TimelineInput::Wheel {
            delta_x: 0.,
            delta_y: 1.,
            pointer_px: (50., 80.),
            modifiers: Modifiers {
                ctrl: true,
                ..Default::default()
            },
            granularity: crate::WheelGranularity::Pixel,
        })
        .unwrap();
    assert!(out.changes.zoom_changed && !out.changes.scroll_changed);
}

#[test]
fn graph_pan_with_one_ulp_of_span_drift_is_not_zoom() {
    let mut ws = DopesheetWorkspace::new(
        DocId(42),
        Viewport2D {
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            value_min: 0.,
            value_max: 1.,
            canvas_px: (400., 238.),
            ..viewport()
        },
    );
    let out = ws
        .dispatch_input(TimelineInput::Wheel {
            delta_x: 0.,
            delta_y: -84.,
            pointer_px: (90., 90.),
            modifiers: Modifiers::default(),
            granularity: crate::WheelGranularity::Pixel,
        })
        .unwrap();
    let vp = ws.session().viewport;
    assert_eq!((vp.value_max - vp.value_min).to_bits(), 1_f64.to_bits() - 1);
    assert!(
        out.changes.viewport_changed && !out.changes.zoom_changed && !out.changes.scroll_changed
    );
}

#[test]
fn graph_pan_at_large_offsets_preserves_host_zoom_state() {
    let mut ws = DopesheetWorkspace::new(
        DocId(43),
        Viewport2D {
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            value_min: 1_073_741_823.5,
            value_max: 1_073_741_824.5,
            ..viewport()
        },
    );
    for alt in [false, true] {
        let out = ws
            .dispatch_input(TimelineInput::Wheel {
                delta_x: 0.,
                delta_y: 10.,
                pointer_px: (90., 90.),
                modifiers: Modifiers {
                    alt,
                    ..Default::default()
                },
                granularity: crate::WheelGranularity::Pixel,
            })
            .unwrap();
        assert!(out.changes.viewport_changed);
        assert_eq!(out.changes.zoom_changed, alt);
    }
}

#[test]
fn unoriginated_publications_restore_linked_marquee_baselines() {
    let (mut host, [a, b, _], track, [key, ..]) = host_fixture();
    link(&mut host, [a, b], PaneLinkPolicy::SELECTION);
    for step in 0..4 {
        host.dispatch_input(a, down(170.)).unwrap();
        host.dispatch_input(a, motion(230.)).unwrap();
        assert!(host.pane(b).unwrap().session().selection.is_empty());
        let receipt = match step {
            0 => {
                let delta = EditDelta::new(
                    host.doc(),
                    vec![EditOp::SetTrackProperties {
                        track,
                        properties: crate::model::TrackProperties {
                            name: "renamed".into(),
                            ..Default::default()
                        },
                    }],
                );
                host.apply_edit(&delta, "Rename")
            }
            1 => host.undo(),
            2 => host.redo(),
            _ => host.jump_history(host.stamp(), 0),
        };
        assert!(receipt.unwrap().is_some());
        assert_all_panes(&host, track, key);
    }
}

#[test]
fn peer_publication_delivers_one_release_on_tick_pointer_up_or_poll() {
    use CaptureEffect::{Acquire, NoChange, Release};
    let primary = PointerButton::Primary;
    let tick = TimelineInput::TickDt(TickReal::ZERO);
    for step in 0..4 {
        let (mut host, [a, b, _], _, _) = host_fixture();
        assert_eq!(
            host.dispatch_input(a, down(170.)).unwrap().capture,
            Acquire(primary)
        );
        host.dispatch_input(b, down(90.)).unwrap();
        let published = host.dispatch_input(b, up(75.)).unwrap();
        assert!(published.changes.document_changed);
        host.update_snapshot(a).unwrap();
        match step {
            0 | 1 => {
                let event = if step == 0 { tick } else { up(170.) };
                let out = host.dispatch_input(a, event).unwrap();
                assert_eq!(out.capture, Release(primary));
                assert!(out.needs_redraw);
            }
            2 => assert_eq!(host.take_pending_capture_release(a), Release(primary)),
            _ => assert_eq!(
                host.dispatch_input(a, down(170.)).unwrap().capture,
                Acquire(primary)
            ),
        }
        assert_eq!(
            host.editor(a).unwrap().take_pending_capture_release(),
            NoChange
        );
        assert_eq!(host.dispatch_input(a, tick).unwrap().capture, NoChange);
    }
}

#[test]
fn workspace_can_drain_release_after_snapshot_sync() {
    let (doc, track, _) = fixture();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    assert_eq!(
        ws.dispatch_input(down(90.)).unwrap().capture,
        CaptureEffect::Acquire(PointerButton::Primary)
    );
    ws.doc_mut().remove_track(track).unwrap();
    ws.update_snapshot().unwrap();
    assert_eq!(
        ws.take_pending_capture_release(),
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert_eq!(
        ws.editor().take_pending_capture_release(),
        CaptureEffect::NoChange
    );
    assert_eq!(
        ws.dispatch_input(up(90.)).unwrap().capture,
        CaptureEffect::NoChange
    );
}
