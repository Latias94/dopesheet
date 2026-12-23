use super::*;
use crate::interaction::{EditPolicy, TrackFilter};
use crate::model::{TrackFlags, TrackProperties};
use crate::time::ruler::RulerMode;
use crate::{CaptureEffect, ScrollAlignment};

#[test]
fn pane_query_shares_the_expanded_index_and_retains_collapsed_topology() {
    let mut doc = setup(720);
    let root = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        root,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    let (child, _) = add_curve(&mut doc, Some(root), [key(80, 1.)]);
    let sibling = clip_track(&mut doc);
    let mut view = session(1);
    view.viewport.canvas_px.1 = 76.;
    view.sync_document(&mut doc).unwrap();
    view.scroll_tracks(&doc, 12.).unwrap();
    let alloc = allocation_counter::measure(|| {
        assert!(!view.reconcile_viewport(&doc).unwrap());
        let q = view.pane_query(&doc).unwrap();
        assert_eq!(q.row_count(), 3);
        assert_eq!(q.row_metrics().max_scroll_y_px.to_bits(), 24_f32.to_bits());
        assert_eq!(q.visible_row_range(), 0..3);
        assert_eq!(q.track_at_row(1), Some(child));
        assert_eq!(q.track_at_row(3), None);
        assert_eq!(q.row_of_track(sibling), Some(2));
        assert_eq!(q.row_at_canvas_y(27.), None);
        assert_eq!(q.row_at_canvas_y(39.), Some(0));
        assert_eq!(q.row_at_canvas_y(40.), Some(1));
        assert_eq!(q.row_at_canvas_y(76.), None);
        assert_eq!(q.row_content_bounds(1), Some((24., 48.)));
        assert_eq!(q.row_screen_bounds(1), Some((40., 64.)));
        assert_eq!(q.row_screen_bounds(3), None);
        assert_eq!(q.row_content_bounds(usize::MAX), None);
        assert_eq!(q.row_depth(child), Some(1));
        assert_eq!(q.parent_of(child), Some(root));
        assert_eq!(q.parent_of(root), None);
        assert_eq!(q.subtree_len(root), Some(2));
        assert_eq!(q.subtree_len(child), Some(1));
        assert!(q.is_effectively_locked(child) && !q.is_effectively_locked(sibling));
        assert!(q.is_visible(child));
    });
    assert_eq!(alloc.bytes_total, 0);
    view.toggle_collapsed(&doc, root).unwrap();
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 0_f32.to_bits());
    assert!(
        !view
            .scroll_to_track(&doc, child, ScrollAlignment::Top)
            .unwrap()
    );
    let q = view.pane_query(&doc).unwrap();
    assert_eq!(q.row_of_track(child), None);
    assert!(!q.is_visible(child));
    assert_eq!(q.subtree_len(root), Some(2));
    assert_eq!(q.track_at_row(1), Some(sibling));
}

#[test]
fn scroll_alignment_and_anchored_resizing_clamp_at_the_document_end() {
    use ScrollAlignment::{Bottom, Center, Nearest, Top};
    let mut doc = setup(721);
    let tracks: Vec<_> = (0..10).map(|_| clip_track(&mut doc)).collect();
    let mut view = session(1);
    view.viewport.canvas_px.1 = 100.;
    for (alignment, expected, changed) in [
        (Nearest, 72., true),
        (Nearest, 72., false),
        (Top, 120., true),
        (Center, 96., true),
        (Bottom, 72., true),
    ] {
        assert_eq!(
            view.scroll_to_track(&doc, tracks[5], alignment).unwrap(),
            changed
        );
        assert_eq!(view.viewport.scroll_y_px.to_bits(), f32::to_bits(expected));
    }
    let layout = view.viewport.layout;
    view.set_row_height_anchored(&doc, 48., 40.).unwrap();
    assert_eq!(view.pane_query(&doc).unwrap().row_at_canvas_y(40.), Some(3));
    view.scroll_to_track(&doc, tracks[9], Bottom).unwrap();
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 408_f32.to_bits());
    assert!(view.set_row_height_anchored(&doc, 24., 28.).unwrap());
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 168_f32.to_bits());
    assert!(
        view.set_layout_anchored(&doc, layout.scaled(2.).unwrap(), 64.)
            .unwrap()
    );
    assert!(view.set_layout_anchored(&doc, layout, 64.).unwrap());
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 168_f32.to_bits());
    let old = view.viewport;
    assert!(view.set_row_height_anchored(&doc, 0., 40.).is_err());
    assert_eq!(view.viewport, old);
    doc.remove_track(tracks[9]).unwrap();
    view.sync_document(&mut doc).unwrap();
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 144_f32.to_bits());
}

#[test]
fn reconciliation_resolves_timecode_and_clamps_selected_only_on_pointer_release() {
    let mut doc = setup(722);
    doc.set_timebase(crate::Timebase {
        frame_rate: FrameRate::FPS_24,
        ..Default::default()
    })
    .unwrap();
    let mut view = session(1);
    view.viewport.canvas_px.1 = 76.;
    view.viewport.ruler_mode = RulerMode::Smpte { drop_frame: true };
    view.selection.tracks = (0..5).map(|_| clip_track(&mut doc)).collect();
    assert!(view.reconcile_viewport(&doc).unwrap());
    assert_eq!(
        view.viewport.ruler_mode,
        RulerMode::Smpte { drop_frame: false }
    );
    view.set_track_filter(
        &doc,
        TrackFilter {
            selected_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    view.scroll_tracks(&doc, 1000.).unwrap();
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 72_f32.to_bits());
    let modifiers = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    view.handle_input(&mut doc, down((80., 40.), modifiers))
        .unwrap();
    let out = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (80., 40.),
                modifiers,
            },
        )
        .unwrap();
    assert!(
        out.changes.selection_changed && out.changes.scroll_changed && !out.changes.zoom_changed
    );
    assert_eq!(view.viewport.scroll_y_px.to_bits(), 48_f32.to_bits());
    assert_eq!(view.pane_query(&doc).unwrap().row_count(), 4);
}

#[test]
fn primary_curve_prefers_recent_keys_then_tracks_and_skips_inherited_locks() {
    let mut doc = setup(723);
    let (a, [ka]) = add_curve(&mut doc, None, [key(80, 1.)]);
    let (b, [kb]) = add_curve(&mut doc, None, [key(90, 2.)]);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (locked, [kc]) = add_curve(&mut doc, Some(group), [key(100, 3.)]);
    doc.set_track_properties(
        group,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    let mut view = session(1);
    view.selection.tracks = vec![b, a, locked, group];
    assert_eq!(view.primary_editable_curve(&doc), Some(a));
    view.selection.keys = vec![(a, ka), (b, kb), (locked, kc)];
    assert_eq!(view.primary_editable_curve(&doc), Some(b));
    doc.remove_track(b).unwrap();
    assert_eq!(view.primary_editable_curve(&doc), Some(a));
    view.set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    assert_eq!(view.primary_editable_curve(&doc), None);
}

#[test]
fn preferences_round_trip_without_document_handles_and_report_policy_cancellation() {
    let mut doc = setup(724);
    let (track, [id]) = add_curve(&mut doc, None, [key(80, 1.)]);
    let mut source = session(1);
    source.selection.keys.push((track, id));
    source.ripple_tracks.push(clip_track(&mut doc));
    source.profile.drag_threshold_px = 11.;
    source.retime_cage_enabled = true;
    source.follow_active_preview = true;
    source.soft_selection.enabled = true;
    source.track_filter.name_query = "filter".into();
    source
        .set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    let mut fresh = session(2);
    fresh
        .apply_preferences(&mut doc, source.preferences())
        .unwrap();
    assert_eq!(fresh.preferences(), source.preferences());
    assert!(fresh.selection.keys.is_empty() && fresh.ripple_tracks.is_empty());
    let mut active = session(3);
    active.profile.drag_threshold_px = 0.;
    begin(&mut active, &mut doc, (80., 40.));
    let cancelled = active
        .apply_preferences(&mut doc, source.preferences())
        .unwrap();
    assert_eq!(
        cancelled.capture,
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert!(doc.preview().active_lease().is_none());
}

#[test]
fn concurrent_pane_queries_cannot_replace_a_borrowed_index() {
    let mut doc = setup(727);
    let track = clip_track(&mut doc);
    let mut other = setup(728);
    let (curve, [a, b, _]) = add_curve(&mut other, None, [key(80, 0.), key(130, 1.), key(200, 0.)]);
    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.selection.keys.extend([(curve, a), (curve, b)]);
    let first = view.pane_query(&doc).unwrap();
    assert_eq!(view.pane_query(&doc).unwrap().track_at_row(0), Some(track));
    let conflict = crate::CoreError::EditRejected("pane rows in use by another document");
    assert_eq!(view.pane_query(&other).unwrap_err(), conflict);
    assert_eq!(
        view.hit_test_point(&other, (200., 40.)).unwrap_err(),
        conflict
    );
    assert_eq!(
        view.project_track_rows(&other, &mut Vec::new())
            .unwrap_err(),
        conflict
    );
    assert!(
        matches!(view.hit_test(&other, (200., 40.)), crate::interaction::HitTarget::Key { track, .. } if track == curve)
    );
    assert_eq!(
        view.curve_selection(&other, crate::interaction::SelectionScope::VisibleEditable),
        [(curve, a), (curve, b)]
    );
    assert_eq!(first.track_at_row(0), Some(track));
    drop(first);
    assert_eq!(view.pane_query(&other).unwrap().row_count(), 1);
}

#[test]
fn nearest_is_stable_when_a_row_covers_the_pane() {
    let mut doc = setup(729);
    let tracks = [(); 3].map(|()| clip_track(&mut doc));
    let mut view = session(1);
    view.viewport.layout.row_height_px = 100.;
    view.viewport.canvas_px.1 = view.viewport.layout.ruler_height_px + 60.;
    for (start, expected) in [(100., 100.), (120., 120.), (90., 100.), (155., 140.)] {
        view.viewport.scroll_y_px = start;
        for _ in 0..2 {
            view.scroll_to_track(&doc, tracks[1], ScrollAlignment::Nearest)
                .unwrap();
            assert_eq!(view.viewport.scroll_y_px.to_bits(), f32::to_bits(expected));
        }
    }
}
