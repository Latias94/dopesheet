//! Cross-check public axes, retained projections and standalone interaction.
#![allow(clippy::float_cmp)]
use super::*;
use crate::interaction::{HitTarget, HitTest};
use crate::model::{Marker, MarkerTrack, TopologyIndex, TrackProperties, UnitTag};
use crate::transaction::{EditDelta, EditOp};
use crate::view::*;

#[test]
fn value_grid_is_finite_bounded_and_reusable() {
    for (top, bottom, min, max) in [
        (0., 0., 1., 2.),
        (0., -1., 1., 2.),
        (0., 10., 2., 1.),
        (f32::NAN, 1., 0., 1.),
        (0., 1., 0., f64::INFINITY),
    ] {
        assert!(ValueAxis::new(top, bottom, min, max).is_err());
    }
    let axis = ValueAxis::new(10., 210., -10., 10.).unwrap();
    assert_eq!(axis.zero_y_px(), Some(110.));
    assert_eq!(axis.delta_value(10.), -1.);
    assert_eq!(axis.value_to_y_offset(3., 2.), 60.);
    assert!(axis.contains_y(210.) && !axis.contains_y(9.));
    assert_eq!(
        axis.ticks_iter(40.)
            .map(|tick| tick.value)
            .collect::<Vec<_>>(),
        [-10., -5., 0., 5., 10.]
    );
    let huge = ValueAxis::new(0., 256., -f64::MAX, f64::MAX).unwrap();
    assert_eq!(huge.zero_y_px(), Some(128.));
    assert_eq!(huge.delta_value(128.), -f64::MAX);
    for value in [-f64::MAX, 0., f64::MAX] {
        assert_eq!(huge.y_to_value(huge.value_to_y(value)), value);
    }
    let flat = ValueAxis::new(10., 210., 5., 5.).unwrap();
    assert_eq!(flat.zero_y_px(), None);
    assert_eq!(flat.y_to_value(120.), 5.);
    assert_eq!(flat.value_to_y(5.), 110.);
    assert_eq!(flat.ticks_iter(32.).count(), 1);
    assert_eq!(axis.ticks_iter(f32::NAN).count(), 0);
    let mut ticks = Vec::new();
    for a in [
        axis,
        flat,
        huge,
        ValueAxis::new(0., 256., 1e-9, 1e9).unwrap(),
        ValueAxis::new(0., 256., -1e-9, 1e-9).unwrap(),
        ValueAxis::new(0., 256., f64::MAX.next_down(), f64::MAX).unwrap(),
        ValueAxis::new(0., 256., 0., f64::from_bits(3)).unwrap(),
    ] {
        a.solve_ticks(19., &mut ticks);
        assert_ne!(ticks, [] as [ValueTick; 0]);
        let alloc = allocation_counter::measure(|| {
            ValueTickSolver.solve(a, 19., &mut ticks);
            assert!(a.ticks_iter(19.).eq(ticks.iter().copied()));
            assert!(
                ticks
                    .windows(2)
                    .all(|p| p[0].value < p[1].value && p[0].y_px >= p[1].y_px)
            );
            for tick in &ticks {
                assert!(
                    tick.y_px.is_finite() && (a.min_value()..=a.max_value()).contains(&tick.value)
                );
                assert!((0.0..=1.0).contains(&tick.fraction));
                assert_eq!(tick.is_zero, tick.value == 0.0);
            }
        });
        assert_eq!(alloc.bytes_total, 0);
    }
}

#[test]
fn track_projection_matches_locked_normalized_and_grouped_graph_keys() {
    let mut doc = setup(801);
    let (a, _) = add_curve(&mut doc, None, [key(30, 10.), key(70, 30.)]);
    let (b, _) = add_curve(&mut doc, None, [key(20, 1.), key(65, 2.)]);
    doc.set_track_properties(
        b,
        TrackProperties {
            unit: UnitTag::Meters,
            ..Default::default()
        },
    )
    .unwrap();
    let mut vp = viewport();
    let mut out = TimelineViewSnapshot::default();
    assert!(ValueAxis::from_viewport(&vp).is_err());
    let overlay = ViewOverlayInput {
        extremum_lock: Some((-10., 70.)),
        track_extremum_locks: &[(a, 0., 40.), (b, 0., 4.)],
        ..Default::default()
    };
    for mode in [
        YAxisMode::Normalized,
        YAxisMode::GroupedByUnit,
        YAxisMode::Raw,
    ] {
        vp.mode = ViewMode::Split {
            split_ratio: 0.5,
            y_mode: mode,
        };
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut out).unwrap();
        let display = out.value_axis(&vp).unwrap();
        let raw = mode == YAxisMode::Raw;
        assert_eq!(
            (display.min_value(), display.max_value()),
            if raw { (-10., 70.) } else { (-1., 1.) }
        );
        assert_eq!(out.graph_keys.len(), 4);
        let alloc = allocation_counter::measure(|| {
            for k in &out.graph_keys {
                let axis = out.track_value_axis(&vp, k.track_id).unwrap();
                let y = axis.value_to_y(k.value);
                assert_eq!(y as f32, k.position_px[1]);
                assert!((axis.y_to_value(y) - k.value).abs() < 1e-12);
                assert_eq!(
                    axis.delta_value(display.height_px() / 2.),
                    if raw {
                        -40.
                    } else if k.track_id == a {
                        -20.
                    } else {
                        -2.
                    }
                );
            }
        });
        assert_eq!(alloc.bytes_total, 0);
        if !raw {
            assert!(
                out.track_value_axis(&vp, TrackId::from_raw(1000, 1))
                    .is_err()
            );
        }
    }
}

fn kind_layout() -> RowLayoutConfig {
    RowLayoutConfig {
        height_policy: RowHeightPolicy::ByKind(TrackKindHeights {
            group: 12.,
            curve: 32.,
            clip: 48.,
            ..TrackKindHeights::uniform(20.)
        }),
        ..Default::default()
    }
}

#[test]
fn variable_prefix_bounds_and_fractional_edges_match_the_streaming_walk() {
    let mut doc = setup(802);
    let root = doc.add_track(None, TrackKind::Group).unwrap();
    let (a, _) = add_curve(&mut doc, Some(root), [key(80, 0.)]);
    clip_track(&mut doc);
    let mut vp = viewport();
    vp.layout = kind_layout();
    let overlay = ViewOverlayInput {
        row_height_overrides: &[(a, 40.)],
        ..Default::default()
    };
    let topology = TopologyIndex::build(&doc);
    let mut filter = FilterWorkspace::default();
    let mut rows = ExpandedRowIndex::default();
    filter.rebuild_with_layout(&doc, &topology, &overlay, &[], &vp.layout, &mut rows);
    let mut scaled = rows.clone();
    scaled.rebuild_heights(&doc, &vp.layout.scaled(2.).unwrap(), &[]);
    let alloc = allocation_counter::measure(|| {
        filter.rebuild_with_layout(&doc, &topology, &overlay, &[], &vp.layout, &mut rows);
        assert_eq!(rows.row_content_bounds(2), Some((52., 100.)));
        assert_eq!(rows.row_content_bounds(3), None);
        assert_eq!(rows.row_at_y(0., 52., 24.), Some(2));
        assert_eq!(rows.visible_window(12., 40., 24.), 1..2);
        let axis = rows.row_axis(28., 68., 12., 24.).unwrap();
        assert_eq!(axis.metrics(3).max_scroll_y_px, 60.);
        assert_eq!(axis.row_height(1), 40.);
        assert_eq!(axis.visible_range(3), 1..2);
        assert_eq!(
            axis.anchored_scroll_y(scaled.row_axis(28., 68., 0., 24.).unwrap(), 48.),
            36.
        );
        for scroll in [0., 12., 12_f32.next_down(), 12_f32.next_up(), 51.99, 100.] {
            let axis = rows.row_axis(28_f32.next_up(), 80., scroll, 24.).unwrap();
            let range = rows.visible_window_for_axis(axis);
            for i in 0..3 {
                assert_eq!(range.contains(&i), axis.clipped_screen_bounds(i).is_some());
                let edge = axis.screen_bounds(i).0 as f32;
                for y in [edge.next_down(), edge, edge.next_up()] {
                    let expected = (0..3).find(|&j| {
                        axis.clipped_screen_bounds(j)
                            .is_some_and(|(lo, hi)| (lo..hi).contains(&f64::from(y)))
                    });
                    assert_eq!(axis.row_at_canvas_y(y, 3), expected);
                }
            }
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    for h in [0., -1., f32::INFINITY, f32::NAN] {
        vp.layout.height_policy = RowHeightPolicy::ByKind(TrackKindHeights {
            quat: h,
            ..TrackKindHeights::uniform(20.)
        });
        assert!(vp.validate().is_err() && vp.validate_for_projection().is_err());
        assert!(vp.layout.scaled(2.).is_err());
    }
}

#[test]
fn mixed_heights_drive_hit_marquee_anchor_scroll_preferences_and_pruning() {
    let mut doc = setup(803);
    let root = doc.add_track(None, TrackKind::Group).unwrap();
    let (curve, [id]) = add_curve(&mut doc, Some(root), [key(80, 1.)]);
    let lane = clip_track(&mut doc);
    let clip_id = clip(&mut doc, lane, 60, 110);
    for _ in 0..5 {
        clip_track(&mut doc);
    }
    let mut view = session(1);
    view.viewport.layout = kind_layout();
    view.viewport.canvas_px.1 = 140.;
    view.sync_document(&mut doc).unwrap();
    assert!(
        view.set_track_row_height(&doc, curve, Some(40.), None)
            .unwrap()
    );
    assert!(
        view.set_track_row_height(&doc, curve, Some(f32::NAN), None)
            .is_err()
    );
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_eq!(out.visible_rows[1].row_y_px, 40.);
    assert_eq!(out.clips[0].height, 48.);
    let standalone = HitTest::new(&doc, &view.viewport, view.read_view(), view.overlay_input());
    for y in [39.999, 40., 60., 79.999, 80., 104., 128.] {
        assert_eq!(view.hit_test(&doc, (80., y)), standalone.hit_test((80., y)));
    }
    assert!(matches!(view.hit_test(&doc,(80.,60.)),HitTarget::Key{track,..} if track==curve));
    view.handle_input(&mut doc, down((50., 54.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((90., 66.))).unwrap();
    assert_eq!(view.selection.keys, [(curve, id)]);
    let alloc = allocation_counter::measure(|| {
        view.handle_input(&mut doc, motion((90., 90.))).unwrap();
        assert_eq!(view.selection.clips, [clip_id]);
        view.handle_input(&mut doc, motion((90., 66.))).unwrap();
        assert_eq!(view.selection.clips, [] as [ClipId; 0]);
    });
    assert_eq!(alloc.bytes_total, 0);
    view.handle_input(&mut doc, up((90., 66.))).unwrap();
    view.scroll_to_track(&doc, lane, ScrollAlignment::Top)
        .unwrap();
    assert_eq!(view.viewport.scroll_y_px, 52.);
    let alloc = allocation_counter::measure(|| {
        view.set_track_row_height_anchored(&doc, curve, Some(50.), 76.)
            .unwrap();
        assert_eq!(view.viewport.scroll_y_px, 62.);
        let layout = view.viewport.layout.scaled(1.5).unwrap();
        view.set_layout_anchored(&doc, layout, 76.).unwrap();
        let q = view.pane_query(&doc).unwrap();
        assert_eq!(q.row_content_bounds(1), Some((18., 68.)));
        assert_eq!(q.row_screen_bounds(2), Some((4., 76.)));
        assert_eq!(q.row_at_canvas_y(76.), Some(3));
    });
    assert_eq!(alloc.bytes_total, 0);
    let prefs = view.preferences();
    view.clear_row_height_overrides();
    assert_eq!(view.row_height_override(curve), None);
    view.apply_preferences(&mut doc, prefs).unwrap();
    assert_eq!(view.row_height_override(curve), Some(50.));
    doc.remove_track(curve).unwrap();
    view.sync_document(&mut doc).unwrap();
    assert_eq!(view.row_height_override(curve), None);
}

#[test]
fn graph_outliner_scroll_damages_only_rows_and_selection_is_retained() {
    let mut doc = setup(804);
    let (first, _) = add_curve(&mut doc, None, [key(80, 1.)]);
    for _ in 0..6 {
        let lane = clip_track(&mut doc);
        clip(&mut doc, lane, 30, 90);
    }
    let mut view = session(1);
    view.viewport.layout = kind_layout();
    view.viewport.canvas_px.1 = 108.;
    view.set_track_row_height(&doc, first, Some(36.), None)
        .unwrap();
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_eq!(out.clips.len(), 1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let mut expected = Vec::with_capacity(8);
    let rev = out.layer_revisions;
    let alloc = allocation_counter::measure(|| {
        for scroll in [20., 84., 97., 0.] {
            view.viewport.scroll_y_px = scroll;
            let update = update_view_snapshot_detailed(&mut doc, &view, &mut out).unwrap();
            assert_eq!(
                update.layers,
                UpdatedLayers {
                    rows: true,
                    ..Default::default()
                }
            );
            assert_eq!(update.damage, [ProjectionDamage::Rows]);
            let metrics =
                project_track_rows(&doc, &view.viewport, &view.overlay_input(), &mut expected)
                    .unwrap();
            assert_eq!(out.row_metrics, metrics);
            assert_eq!(out.visible_rows, expected);
            assert!(
                out.dopesheet_keys.is_empty()
                    && out.summary_keys.is_empty()
                    && out.density_spans.is_empty()
            );
            assert!(out.clips.is_empty() && out.markers.is_empty() && out.crossfades.is_empty());
            assert!(out.row_ranges(0).is_none());
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(out.layer_revisions.storage, rev.storage);
    let rev = out.layer_revisions;
    view.selection.tracks.push(first);
    let layers = update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert!(layers.selection && !layers.rows && !out.damage().contains(&ProjectionDamage::Rows));
    assert!(out.interaction.is_row_selected(0));
    assert_eq!(out.layer_revisions.rows, rev.rows);
    assert_eq!(out.layer_revisions.non_playhead, rev.non_playhead + 1);
    assert_eq!(out.layer_revisions.static_content, rev.static_content);
    view.set_track_row_height(&doc, first, None, None).unwrap();
    assert_eq!(
        update_view_snapshot(&mut doc, &view, &mut out).unwrap(),
        UpdatedLayers {
            rows: true,
            selection: true,
            ..Default::default()
        }
    );
    assert_eq!(out.visible_rows[0].height_px, 32.);
}

fn assert_curve_slices(out: &TimelineViewSnapshot, tracks: &[TrackId]) {
    assert_eq!(out.curve_count(), tracks.len());
    let mut ends = [0; 6];
    for (i, &track) in tracks.iter().enumerate() {
        let r = out.curve_ranges(i).unwrap();
        assert_eq!(r.track_id, track);
        assert_eq!(out.curve_ranges_for_track(track), Some(r));
        assert_eq!(
            out.curve_ranges_for_track(TrackId::from_raw(track.index(), track.generation() + 1)),
            None
        );
        for (end, range) in ends.iter_mut().zip([
            &r.curve_segments,
            &r.polyline_points,
            &r.m4_strips,
            &r.m4_points,
            &r.graph_keys,
            &r.m4_spans,
        ]) {
            assert_eq!(*end, range.start);
            *end = range.end;
        }
        assert_eq!(
            out.curve_segments_for(i),
            &out.curve_segments[r.curve_segments.clone()]
        );
        assert_eq!(out.m4_strips_for(i), &out.m4_strips[r.m4_strips.clone()]);
        assert_eq!(out.graph_keys_for(i), &out.graph_keys[r.graph_keys.clone()]);
        assert_eq!(out.m4_spans_for(i), &out.m4_spans[r.m4_spans.clone()]);
        for segment in out.curve_segments_for(i) {
            let id = match *segment {
                VisibleCurveSegment::Polyline {
                    track_id,
                    point_start,
                    point_len,
                    ..
                } => {
                    assert!(
                        point_start >= r.polyline_points.start
                            && point_start + point_len <= r.polyline_points.end
                    );
                    track_id
                }
                VisibleCurveSegment::Step { track_id, .. }
                | VisibleCurveSegment::Line { track_id, .. }
                | VisibleCurveSegment::CubicBezier { track_id, .. } => track_id,
            };
            assert_eq!(id, track);
        }
        for strip in out.m4_strips_for(i) {
            assert_eq!(strip.track_id, track);
            assert!(
                strip.point_start >= r.m4_points.start
                    && strip.point_start + strip.point_len <= r.m4_points.end
            );
        }
        assert!(out.graph_keys_for(i).iter().all(|k| k.track_id == track));
        assert!(out.m4_spans_for(i).iter().all(|span| span.x0 <= span.x1));
    }
    assert_eq!(
        ends,
        [
            out.curve_segments.len(),
            out.polyline_points.len(),
            out.m4_strips.len(),
            out.m4_points.len(),
            out.graph_keys.len(),
            out.m4_spans.len()
        ]
    );
    assert!(out.curve_ranges(tracks.len()).is_none());
    assert_eq!(out.graph_keys_for(usize::MAX), []);
}

#[test]
fn curve_ranges_follow_partial_rebase_dense_restyle_and_mode_switches() {
    let mut doc = setup(805);
    let (a, _) = add_curve(&mut doc, None, [key(10, 0.), key(80, 1.)]);
    clip_track(&mut doc);
    let (b, ids) = add_curve(
        &mut doc,
        None,
        core::array::from_fn::<_, 101, _>(|i| {
            let mut k = key(i as i64, 0.);
            k.tangent.interpolation = Interpolation::CubicBezier;
            k
        }),
    );
    let (c, _) = add_curve(&mut doc, None, [key(20, -1.), key(90, 1.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.canvas_px.0 = 32.;
    view.viewport.time_spanned = 100.;
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_curve_slices(&out, &[a, b, c]);
    assert_ne!(out.m4_strips_for(1), []);
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track: a,
            key: key(40, 2.),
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
    assert!(!update.full_rebuild && update.layers.curves);
    assert_eq!(out.graph_keys_for(0).len(), 3);
    assert_curve_slices(&out, &[a, b, c]);
    for i in 0..6 {
        if i % 2 == 0 {
            view.selection.keys.push((b, ids[50]));
        } else {
            view.selection.keys.clear();
        }
        let alloc = allocation_counter::measure(|| {
            let layers = update_view_snapshot(&mut doc, &view, &mut out).unwrap();
            assert!(!layers.curves && !layers.geometry && layers.selection && layers.controls);
            assert_curve_slices(&out, &[a, b, c]);
            assert_eq!(
                out.interaction
                    .tangent_handles
                    .iter()
                    .filter(|h| h.track_id == b)
                    .count(),
                if i % 2 == 0 { 2 } else { 0 }
            );
        });
        if i >= 3 {
            assert_eq!(alloc.bytes_total, 0);
        }
        let mut reference = TimelineViewSnapshot::default();
        build_view_snapshot(
            &mut doc,
            view.read_view(),
            &view.viewport,
            &view.overlay_input(),
            &mut reference,
        )
        .unwrap();
        for j in 0..3 {
            assert_eq!(out.curve_ranges(j), reference.curve_ranges(j));
        }
    }
    view.viewport.mode = ViewMode::DopeSheet;
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_curve_slices(&out, &[]);
    assert_eq!(out.curve_ranges_for_track(b), None);
    view.viewport.mode = ViewMode::Split {
        y_mode: YAxisMode::Normalized,
        split_ratio: 0.5,
    };
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_curve_slices(&out, &[a, b, c]);
    out.clear();
    assert_curve_slices(&out, &[]);
}

#[test]
fn packed_labels_are_owned_utf8_and_skip_playhead_updates() {
    let mut doc = setup(806);
    let lane = clip_track(&mut doc);
    clip(&mut doc, lane, 10, 30);
    let cues = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        cues,
        Marker::new(range(25, 35), PayloadId(1), "entrée 🎵".into()),
    )
    .unwrap();
    for (id, name) in [(lane, "映像"), (cues, "Cues")] {
        doc.set_track_properties(
            id,
            TrackProperties {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let view = session(1);
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let mut pool = SnapshotTextPool::default();
    pool.pack_layers(&doc, &out, UpdatedLayers::ALL);
    assert_eq!(pool.as_bytes(), "映像Cues映像entrée 🎵".as_bytes());
    assert_eq!(pool.row_name(1), Some("Cues"));
    assert_eq!(pool.marker_label(0), Some("entrée 🎵"));
    assert_eq!(pool.clip_label(1), None);
    doc.set_track_properties(
        lane,
        TrackProperties {
            name: "Film".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let alloc = allocation_counter::measure(|| {
        pool.pack_layers(
            &doc,
            &out,
            UpdatedLayers {
                playhead: true,
                ..Default::default()
            },
        );
        assert_eq!(pool.clip_label(0), Some("映像"));
        for layers in [
            UpdatedLayers {
                rows: true,
                ..Default::default()
            },
            UpdatedLayers {
                geometry: true,
                ..Default::default()
            },
        ] {
            pool.clear();
            assert!(pool.as_bytes().is_empty() && pool.marker_label(0).is_none());
            pool.pack_layers(&doc, &out, layers);
            assert_eq!(pool.row_name(0), Some("Film"));
            assert_eq!(pool.clip_label(0), Some("Film"));
        }
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn graph_scroll_warms_capacity_for_denser_windows() {
    let mut doc = setup(807);
    let tall = clip_track(&mut doc);
    for _ in 0..32 {
        doc.add_track(None, TrackKind::Group).unwrap();
    }
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.layout = kind_layout();
    view.set_track_row_height(&doc, tall, Some(300.), None)
        .unwrap();
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert_eq!(out.visible_rows.len(), 1);
    let alloc = allocation_counter::measure(|| {
        view.scroll_tracks(&doc, 301.).unwrap();
        update_view_snapshot(&mut doc, &view, &mut out).unwrap();
        assert_eq!(out.visible_rows.len(), 22);
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn axis_compensates_cancellation_and_advances_above_the_integer_limit() {
    let axis = ValueAxis::new(0., 100., 0., 1.).unwrap();
    assert_eq!(axis.value_to_y_offset(1e20, -1e20), 100.);
    let axis = ValueAxis::new(0., 100., 1e16, 1e16 + 100.).unwrap();
    assert_eq!(axis.value_to_y_offset(1e16, 0.25), 99.75);
    for lo in [1e16, -1e16 - 100.] {
        let axis = ValueAxis::new(0., 100., lo, lo + 100.).unwrap();
        let ticks: Vec<_> = axis.ticks_iter(0.1).map(|tick| tick.value).collect();
        assert_eq!(ticks.len(), 51);
        assert_eq!((ticks[0], ticks[50]), (lo, lo + 100.));
        assert!(ticks.windows(2).all(|w| w[1] > w[0]));
    }
}

#[test]
fn fractional_scroll_rounds_into_the_requested_row_on_both_edges() {
    let axis = RowAxis::new(28., 108., 0., 17.3).unwrap();
    for row in 8..90 {
        for alignment in [ScrollAlignment::Top, ScrollAlignment::Bottom] {
            let scroll = axis.scroll_y_for_row(row, 100, alignment);
            let aligned = RowAxis::new(28., 108., scroll, 17.3).unwrap();
            let (top, bottom) = aligned.screen_bounds(row);
            if alignment == ScrollAlignment::Top {
                assert!(top <= 28. && top > 27.999);
                assert_eq!(aligned.row_at_canvas_y(28., 100), Some(row));
            } else {
                assert!((108.0..108.001).contains(&bottom));
                assert_eq!(aligned.row_at_canvas_y(108_f32.next_down(), 100), Some(row));
            }
        }
    }
}

#[test]
fn row_validation_and_document_aware_layout_anchoring() {
    let mut doc = setup(1021);
    let (t, _) = add_curve(&mut doc, None, [key(40, 1.)]);
    let mut view = session(1);
    assert!(
        view.set_track_row_height(&doc, t, Some(1e-16), None)
            .is_err()
    );
    let mut prefs = view.preferences();
    prefs.row_height_overrides.push((t, 1e-16));
    assert!(prefs.validated_for_doc(&doc).is_err());
    let mut vp = viewport();
    vp.layout.height_policy = RowHeightPolicy::ByKind(TrackKindHeights::uniform(1e-16));
    assert!(vp.validate().is_err());
    let uniform = view.viewport.layout;
    assert!(
        view.viewport
            .set_layout_anchored(kind_layout(), 40.)
            .is_err()
    );
    view.set_layout_anchored(&doc, kind_layout(), 40.).unwrap();
    assert!(view.viewport.set_layout_anchored(uniform, 40.).is_err());
    assert_eq!(view.viewport.layout, kind_layout());
}

#[test]
fn rendered_fractional_center_is_inside_a_zero_height_marquee() {
    let mut doc = setup(1022);
    let (t, [id]) = add_curve(&mut doc, None, [key(80, 1.)]);
    let mut view = session(1);
    view.viewport.layout.row_height_px = 17.3;
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    let y = out.dopesheet_keys[0].row_y_px;
    view.hit_radii.key_px = 0.;
    assert!(matches!(
        view.hit_test(&doc, (80., y)),
        HitTarget::Key { .. }
    ));
    view.handle_input(&mut doc, down((50., y), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((90., y))).unwrap();
    assert_eq!(view.selection.keys, [(t, id)]);
}

#[test]
fn scrolled_away_sheet_cage_does_not_hit_the_next_row() {
    let mut doc = setup(1023);
    let (t, ids) = add_curve(&mut doc, None, [key(80, 1.), key(100, 1.)]);
    for _ in 0..4 {
        clip_track(&mut doc);
    }
    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.selection.keys.extend(ids.map(|id| (t, id)));
    view.viewport.canvas_px.1 = 100.;
    view.viewport.scroll_y_px = 24.;
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    assert!(out.retime_cage_px.unwrap().sheet_y_range_px.is_none());
    assert!(!matches!(
        view.hit_test(&doc, (80., 29.)),
        HitTarget::RetimeCageHandle(_)
    ));
}

#[test]
fn graph_only_heights_and_live_header_tracks_do_not_damage_content() {
    let mut doc = setup(1024);
    let (t, _) = add_curve(&mut doc, None, [key(80, 1.)]);
    let lane = clip_track(&mut doc);
    let id = clip(&mut doc, lane, 100, 150);
    let cues = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let cue = doc
        .add_marker(cues, Marker::new(range(20, 25), PayloadId(1), "cue".into()))
        .unwrap();
    let mut view = session(1);
    view.follow_active_preview = true;
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    let mut out = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut out).unwrap();
    for by_kind in [true, false] {
        if by_kind {
            view.viewport.layout = kind_layout();
        } else {
            view.set_track_row_height(&doc, t, Some(50.), None).unwrap();
        }
        let update = update_view_snapshot_detailed(&mut doc, &view, &mut out).unwrap();
        assert_eq!(
            update.layers,
            UpdatedLayers {
                rows: true,
                ..Default::default()
            }
        );
    }
    preview_header_tracks(&mut doc, SessionId(2), lane, id, cues, cue);
    let update = update_view_snapshot_detailed(&mut doc, &view, &mut out).unwrap();
    assert!(!update.layers.geometry && !update.layers.curves);
    for track in [lane, cues] {
        assert!(!out.damage().contains(&ProjectionDamage::Track(track)));
    }
}

#[test]
fn following_marquee_selects_live_clip_and_marker_positions() {
    let mut doc = setup(1025);
    let lane = clip_track(&mut doc);
    let id = clip(&mut doc, lane, 30, 60);
    let cues = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let cue = doc
        .add_marker(cues, Marker::new(range(20, 25), PayloadId(1), "cue".into()))
        .unwrap();
    preview_header_tracks(&mut doc, SessionId(1), lane, id, cues, cue);
    let mut peer = session(2);
    peer.follow_active_preview = true;
    peer.profile.marquee_targets |= crate::interaction::MarqueeTargetMask::MARKERS;
    peer.handle_input(&mut doc, down((180., 32.), Modifiers::default()))
        .unwrap();
    peer.handle_input(&mut doc, motion((240., 75.))).unwrap();
    #[cfg(feature = "nle")]
    assert_eq!(peer.selection.clips, [id]);
    #[cfg(not(feature = "nle"))]
    assert_eq!(peer.selection.clips, [] as [ClipId; 0]);
    assert_eq!(peer.selection.markers, [cue]);
}

fn preview_header_tracks(
    doc: &mut TimelineDoc,
    owner: SessionId,
    lane: TrackId,
    id: ClipId,
    cues: TrackId,
    cue: crate::MarkerId,
) {
    #[cfg(feature = "nle")]
    {
        let lease = doc.begin_clip_preview_lease(owner, &[lane, cues]).unwrap();
        let mut moved = doc.clip(id).unwrap().clone();
        moved.start = Tick(200);
        doc.update_clip_preview_lease(lease, &[(lane, moved)], &[(cue, range(200, 205))])
            .unwrap();
    }
    #[cfg(not(feature = "nle"))]
    {
        assert_eq!(doc.clip_owner(id), Some(lane));
        let lease = doc.begin_marker_lease(owner, &[(cues, vec![cue])]).unwrap();
        doc.update_marker_lease(lease, |_, _, _| Ok(range(200, 205)))
            .unwrap();
        assert_eq!(
            doc.resolve_clip(id, ReadView::ActivePreview).unwrap().start,
            doc.clip(id).unwrap().start
        );
    }
}
