use super::*;
use dopesheet::ClipId;
use dopesheet::view::{VisibleClip, VisibleClipMediaSegment, VisibleKeyMarker};

fn small_studio() -> (WasmStudio, TrackId) {
    let mut doc = TimelineDoc::new(DocId(2));
    let mut curve = CurveTrack::default();
    for i in 0..4 {
        curve
            .insert_key(CurveKey::new(
                seconds(f64::from(i)),
                f64::from(i) * 0.2,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    let track = add_track(
        &mut doc,
        None,
        TrackKind::Curve(curve),
        "Move",
        UnitTag::Meters,
    )
    .unwrap();
    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.fit_all().unwrap();
    (studio, track)
}

#[test]
fn projects_the_complete_studio_and_reuses_dense_buffers() {
    let mut studio = WasmStudio::new_studio_demo(1080.0, 640.0);
    let stats = studio.rebuild_snapshot().unwrap();
    assert_eq!(stats.total_doc_keys, 100_013);
    assert_eq!(stats.max_track_keys, 100_000);
    assert_eq!(stats.rows, 7);
    assert_eq!(stats.keys, 13);
    assert_eq!(stats.clips, 3);
    assert_eq!(stats.crossfades, 1);
    assert_eq!(stats.markers, 4);
    assert_eq!(stats.m4_strips, 1);
    assert!(stats.ruler_ticks > 0 && stats.curve_segments > 0);
    assert!(studio.density_spans_len() > 0);
    assert!(studio.tangent_handles_len() > 0);
    assert!(studio.media_segments_len() > 3 * studio.media_segments_stride());
    assert_eq!(studio.key_ids_len(), stats.keys * studio.key_ids_stride());
    assert!(studio.m4_points_len() / studio.m4_points_stride() < 1080 * 4);
    assert!(
        studio
            .buffers
            .curve_data
            .as_chunks::<6>()
            .0
            .iter()
            .any(|record| record[2] == 2)
    );
    assert!(
        studio
            .buffers
            .curve_data
            .as_chunks::<6>()
            .0
            .iter()
            .any(|record| record[2] == 3)
    );
    assert!(
        studio
            .buffers
            .key_ids
            .as_chunks::<8>()
            .0
            .iter()
            .any(|record| record[7] & 4 != 0)
    );
    assert!(
        studio
            .buffers
            .media_segment_data
            .as_chunks::<11>()
            .0
            .iter()
            .any(|record| record[10] == 1)
    );
    let points = studio.buffers.m4_points.as_ptr();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.buffers.m4_points.as_ptr(), points);
    assert!(
        studio
            .wheel(500.0, 500.0, 0.0, -32.0, false, true, false)
            .unwrap()
    );
    assert_eq!(studio.rebuild_snapshot().unwrap().m4_strips, 1);
    assert_eq!(studio.rebuild_snapshot().unwrap().total_doc_keys, 100_013);
}

#[test]
fn exact_handle_and_signed_tick_bits_survive_snapshot_packing() {
    let (mut studio, _) = small_studio();
    let track_id = TrackId::from_raw(0x0100_0001, 0xfedc_ba99);
    let key_id = KeyId::from_raw(0x1234_5679, u32::MAX);
    let clip_id = ClipId::from_raw(0x0100_0003, 0xb000_0003);
    let tick = Tick(-((1 << 54) + 123));
    let sample = TickReal((i128::from(tick.0) << 64) + i128::from(0xfedc_ba98_7654_3210_u64));
    let mut snapshot = TimelineViewSnapshot::default();
    snapshot.dopesheet_keys.push(VisibleKeyMarker {
        track_id,
        key_id,
        tick,
        x_px: 12.5,
        row_y_px: 32.0,
        selected: false,
        hovered: false,
        interpolation: Interpolation::Linear,
        has_dual_value: false,
    });
    snapshot.clips.push(VisibleClip {
        track_id,
        clip_id,
        payload: PayloadId(u64::MAX),
        loop_mode: ClipLoopMode::Loop,
        x0: 10.0,
        x1: 20.0,
        row_y: 40.0,
        height: 32.0,
        selected: false,
        hovered: false,
        has_warp: false,
        source_uv: (0.0, 1.0),
        media_segment_start: 0,
        media_segment_len: 1,
    });
    snapshot.clip_media_segments.push(VisibleClipMediaSegment {
        x0: 10.0,
        x1: 20.0,
        source_start_tick: sample,
        source_end_tick: Tick::MIN.into(),
        lap: i64::MIN,
        reversed: true,
    });
    studio
        .buffers
        .pack(studio.workspace.doc(), &snapshot, UpdatedLayers::ALL);
    assert_eq!(studio.buffers.keys_xy, [12.5, 32.0]);
    assert_eq!(
        &studio.buffers.key_ids[..4],
        &[0x0100_0001, 0xfedc_ba99, 0x1234_5679, u32::MAX]
    );
    assert_eq!(signed_words(&studio.buffers.key_ids[4..6]), tick.0);
    assert_eq!(
        &studio.buffers.clip_data[..4],
        &[0x0100_0001, 0xfedc_ba99, 0x0100_0003, 0xb000_0003]
    );
    assert_eq!(&studio.buffers.clip_data[10..], &[u32::MAX, u32::MAX]);
    assert_eq!(
        &studio.buffers.media_segment_data[..4],
        &[0x7654_3210, 0xfedc_ba98, 0xffff_ff85, 0xffbf_ffff]
    );
    assert_eq!(
        signed_words(&studio.buffers.media_segment_data[6..8]),
        i64::MIN
    );
    assert_eq!(
        signed_words(&studio.buffers.media_segment_data[8..10]),
        i64::MIN
    );

    studio.workspace.session_mut().playback.playhead = sample;
    assert_eq!(studio.playhead_tick(), tick.0);
    assert_eq!(studio.playhead_subtick(), 0xfedc_ba98_7654_3210);
    assert_eq!(tick_words(Tick::MAX), [u32::MAX, 0x7fff_ffff]);
}

fn signed_words(words: &[u32]) -> i64 {
    ((u64::from(words[1]) << 32) | u64::from(words[0])) as i64
}

#[test]
fn bounded_import_preserves_the_active_document_on_failure() {
    let (mut studio, track) = small_studio();
    let archive = encode_doc(studio.workspace.doc()).unwrap();
    let limit = archive.len() - 1;
    assert!(
        matches!(decode_limited(&archive, limit), Err(CoreError::CapacityExceeded { required, available }) if required == archive.len() && available == limit)
    );
    studio
        .select_track(track.index(), track.generation(), false, false)
        .unwrap();
    assert!(studio.bake_selected_track().unwrap());
    let edited = studio.rebuild_snapshot().unwrap();
    let head = studio.workspace.doc().history_head();

    assert!(studio.load_dsbin(&archive, limit).is_err());
    assert!(studio.load_dsbin(b"invalid", 100).is_err());
    assert_eq!(studio.workspace.doc().history_head(), head);
    assert_eq!(
        studio.rebuild_snapshot().unwrap().total_doc_keys,
        edited.total_doc_keys
    );
    assert!(studio.workspace.can_undo());

    studio.load_dsbin(&archive, archive.len()).unwrap();
    let restored = studio.rebuild_snapshot().unwrap();
    assert_eq!(restored.total_doc_keys, 4);
    assert!(!restored.can_undo && !restored.can_redo && !restored.is_playing);
    assert!(!studio.can_process_selection());
}

#[test]
fn track_filters_apply_to_both_panes_and_the_graph_outliner() {
    let mut studio = WasmStudio::new_studio_demo(1080.0, 640.0);
    studio.set_track_filter("  POS.x ", true, true).unwrap();
    let stats = studio.rebuild_snapshot().unwrap();
    assert_eq!(stats.rows, 2);
    assert_eq!(stats.m4_strips, 0);
    assert_eq!(studio.buffers.track_names, b"Hero RigPos.X");

    studio.set_view_mode(1).unwrap();
    let stats = studio.rebuild_snapshot().unwrap();
    assert_eq!(stats.rows, 2);
    assert_eq!(stats.keys, 0);
    assert!(stats.curve_segments > 0);
    assert_eq!(studio.buffers.track_names, b"Hero RigPos.X");

    studio.set_track_filter("unknown", false, false).unwrap();
    assert_eq!(studio.rebuild_snapshot().unwrap().rows, 0);
    assert_eq!(studio.track_names_len(), 0);
}

#[test]
fn bake_simplify_and_keyboard_history_share_one_workspace() {
    let (mut studio, track) = small_studio();
    studio
        .select_track(track.index(), track.generation(), false, false)
        .unwrap();
    assert!(studio.simplify_selected_track(0.001).unwrap());
    assert_eq!(studio.rebuild_snapshot().unwrap().total_doc_keys, 2);
    assert!(studio.key_down("KeyZ", false, true, false).unwrap());
    assert_eq!(studio.rebuild_snapshot().unwrap().total_doc_keys, 4);
    assert!(studio.key_down("KeyY", false, true, false).unwrap());
    assert_eq!(studio.rebuild_snapshot().unwrap().total_doc_keys, 2);
    assert!(studio.bake_selected_track().unwrap());
    assert!(studio.rebuild_snapshot().unwrap().total_doc_keys > 4);
    assert!(studio.undo().unwrap());
    assert_eq!(studio.rebuild_snapshot().unwrap().total_doc_keys, 2);
    assert!(studio.redo().unwrap());
    assert!(studio.rebuild_snapshot().unwrap().total_doc_keys > 4);
}

#[test]
fn modifier_toggles_are_undoable_and_viewport_input_recovers() {
    let mut studio = WasmStudio::new_studio_demo(960.0, 540.0);
    assert_eq!(studio.modifier_mode(), Some(0));
    assert!(studio.set_modifier_mode(3).unwrap());
    assert_eq!(studio.modifier_mode(), Some(3));
    assert!(!studio.set_modifier_mode(3).unwrap());
    assert!(studio.undo().unwrap());
    assert_eq!(studio.modifier_mode(), Some(0));

    let before = studio.workspace.session().viewport;
    assert!(
        studio
            .pointer_down(250.0, 420.0, 1, false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_move(360.0, 420.0, false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_up(360.0, 420.0, 1, false, false, false)
            .unwrap()
    );
    assert!(studio.workspace.session().viewport.time_min < before.time_min);
    assert!(
        studio
            .wheel(500.0, 400.0, 0.0, -30.0, false, false, true)
            .unwrap()
    );
    let after = studio.workspace.session().viewport;
    assert!(after.value_max - after.value_min < before.value_max - before.value_min);
    assert!(studio.resize(0.0, 540.0).is_err());
    assert!(
        studio
            .wheel(500.0, 400.0, 0.0, f32::NAN, false, false, false)
            .is_err()
    );
    assert!(studio.set_ruler_mode(99).is_err());
    assert_eq!(studio.workspace.session().viewport, after);
    assert!(studio.key_down("KeyF", false, false, false).unwrap());
    assert_eq!(studio.workspace.session().viewport, before);
}

#[test]
fn playback_loops_and_stop_pauses_at_the_start() {
    let (mut studio, _) = small_studio();
    studio.set_ruler_mode(0).unwrap();
    studio.set_loop_enabled(true).unwrap();
    assert!(studio.key_down("Space", false, false, false).unwrap());
    studio.step_playback(3.25).unwrap();
    assert_eq!(studio.playhead_tick(), seconds(0.25).0);
    let stats = studio.rebuild_snapshot().unwrap();
    assert!(stats.is_playing);
    assert_eq!(stats.playhead_readout(), "00:00:00.250");
    studio.stop_playback();
    assert_eq!(studio.playhead_tick(), 0);
    studio.step_playback(1.0).unwrap();
    assert!(!studio.rebuild_snapshot().unwrap().is_playing);
    assert_eq!(studio.playhead_tick(), 0);
}

#[test]
fn clip_drag_projects_live_reflow_and_publishes_once() {
    let mut studio = WasmStudio::new_studio_demo(1080.0, 640.0);
    studio.rebuild_snapshot().unwrap();
    let clip = studio.workspace.snapshot().clips[2];
    let origin = studio.workspace.doc().clip(clip.clip_id).unwrap().start;
    let x = clip.x0.midpoint(clip.x1);
    let y = clip.row_y + clip.height / 2.0;
    assert!(studio.pointer_down(x, y, 0, false, false, false).unwrap());
    assert!(
        studio
            .pointer_move(x + 32.0, y, false, false, false)
            .unwrap()
    );
    studio.rebuild_snapshot().unwrap();
    let live_x = studio.workspace.snapshot().clips[2].x0;
    assert!(live_x > clip.x0 + 20.0);
    assert_eq!(
        studio.workspace.doc().clip(clip.clip_id).unwrap().start,
        origin
    );
    assert!(
        studio
            .pointer_up(x + 32.0, y, 0, false, false, false)
            .unwrap()
    );
    assert!(studio.rebuild_snapshot().unwrap().can_undo);
    assert_eq!(
        studio.workspace.snapshot().clips[2].x0.to_bits(),
        live_x.to_bits()
    );
    assert!(studio.undo().unwrap());
    assert_eq!(
        studio.workspace.doc().clip(clip.clip_id).unwrap().start,
        origin
    );
    assert!(!studio.rebuild_snapshot().unwrap().can_undo);
}

#[test]
fn lost_pointer_capture_rolls_back_the_live_key() {
    let (mut studio, track) = small_studio();
    studio.rebuild_snapshot().unwrap();
    let key = studio.workspace.snapshot().dopesheet_keys[1];
    let (x, y) = (key.x_px, key.row_y_px);
    assert!(studio.pointer_down(x, y, 0, false, false, false).unwrap());
    assert!(
        studio
            .pointer_move(x + 70.0, y, false, false, false)
            .unwrap()
    );
    studio.rebuild_snapshot().unwrap();
    assert!(studio.workspace.snapshot().dopesheet_keys[1].tick > key.tick);
    assert_eq!(
        studio
            .workspace
            .doc()
            .curve_track(track)
            .unwrap()
            .key(key.key_id)
            .unwrap()
            .tick,
        key.tick
    );
    assert!(studio.cancel_interaction().unwrap());
    assert!(
        studio
            .workspace
            .session()
            .overlay_input()
            .hovered_key
            .is_none()
    );
    assert!(studio.workspace.doc().active_preview_stamp().is_none());
    assert!(
        !studio
            .pointer_up(x + 70.0, y, 0, false, false, false)
            .unwrap()
    );
    let stats = studio.rebuild_snapshot().unwrap();
    let restored = studio.workspace.snapshot().dopesheet_keys[1];
    assert_eq!((restored.key_id, restored.tick), (key.key_id, key.tick));
    assert!(!stats.can_undo);
}

#[test]
fn locked_parent_blocks_curve_processing_modifiers_and_row_edits() {
    let mut studio = WasmStudio::new_studio_demo(800., 500.);
    let track = studio.modifier_track.unwrap();
    let parent = studio
        .workspace
        .doc()
        .track(track)
        .unwrap()
        .parent()
        .unwrap();
    assert!(
        studio
            .toggle_track_flag(parent.index(), parent.generation(), 2)
            .unwrap()
    );
    let stamp = studio.workspace.stamp();
    assert!(!studio.can_process_selection());
    assert!(studio.simplify_selected_track(0.1).is_err());
    assert!(studio.bake_selected_track().is_err());
    assert!(studio.set_modifier_mode(1).is_err());
    assert!(
        studio
            .toggle_track_flag(track.index(), track.generation(), 0)
            .is_err()
    );
    assert!(
        studio
            .move_sibling(track.index(), track.generation(), true)
            .is_err()
    );
    assert_eq!(stamp, studio.workspace.stamp());
    assert_eq!(studio.modifier_mode(), Some(0));
    studio.undo().unwrap();
    assert!(studio.can_process_selection());
}

#[test]
fn unprojectable_import_keeps_current_studio_and_history() {
    let (mut studio, track) = small_studio();
    studio
        .select_track(track.index(), track.generation(), false, false)
        .unwrap();
    assert!(studio.bake_selected_track().unwrap());
    let old = studio.workspace.stamp();
    let viewport = studio.workspace.session().viewport;
    let mut doc = TimelineDoc::new(DocId(701));
    let mut curve = CurveTrack::default();
    for tick in [Tick::MIN, Tick::MAX] {
        curve
            .insert_key(CurveKey::new(tick, 1., KeyTangent::default()))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let bytes = encode_doc(&doc).unwrap();
    assert!(studio.load_dsbin(&bytes, bytes.len()).is_err());
    assert_eq!(studio.workspace.stamp(), old);
    assert_eq!(studio.workspace.session().viewport, viewport);
    assert!(studio.workspace.can_undo());
}

#[test]
fn escape_and_cancel_clear_hover_even_without_capture() {
    let (mut studio, _) = small_studio();
    studio.rebuild_snapshot().unwrap();
    let key = studio.workspace.snapshot().dopesheet_keys[1];
    for escape in [false, true] {
        studio
            .pointer_move(key.x_px, key.row_y_px, false, false, false)
            .unwrap();
        assert!(
            studio
                .workspace
                .session()
                .overlay_input()
                .hovered_key
                .is_some()
        );
        assert!(if escape {
            studio.key_down("Escape", false, false, false).unwrap()
        } else {
            studio.cancel_interaction().unwrap()
        });
        assert!(
            studio
                .workspace
                .session()
                .overlay_input()
                .hovered_key
                .is_none()
        );
        assert!(!studio.cancel_interaction().unwrap());
    }
}

#[test]
fn imports_shift_padding_at_tick_limits() {
    let (mut studio, _) = small_studio();
    for (lo, hi) in [(i64::MAX - 100, i64::MAX - 1), (i64::MIN, i64::MIN + 100)] {
        let mut doc = TimelineDoc::new(DocId(702));
        let mut curve = CurveTrack::default();
        for tick in [Tick(lo), Tick(hi)] {
            curve
                .insert_key(CurveKey::new(tick, 1., KeyTangent::default()))
                .unwrap();
        }
        doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let bytes = encode_doc(&doc).unwrap();
        studio.load_dsbin(&bytes, bytes.len()).unwrap();
        let viewport = studio.workspace.session().viewport;
        assert!(
            viewport.time_min <= Tick(lo).into() && viewport.time_max().unwrap() >= Tick(hi).into()
        );
    }
}

#[test]
fn leaving_graph_removes_all_retained_curve_buffers() {
    let mut studio = WasmStudio::new_studio_demo(1080., 640.);
    for mode in [1, 2] {
        studio.set_view_mode(mode).unwrap();
        studio.update_snapshot().unwrap();
        assert!(studio.curve_lines_len() > 0 && studio.polyline_points_len() > 0);
        assert!(studio.m4_strips_len() > 0 && studio.m4_points_len() > 0);
        studio.set_view_mode(0).unwrap();
        studio.update_snapshot().unwrap();
        let ranges = studio.dirty_ranges();
        for id in [9, 11, 12, 13] {
            assert!(ranges.as_chunks::<3>().0.contains(&[id, 0, 0]));
        }
        assert_eq!(
            [
                studio.curve_lines_len(),
                studio.polyline_points_len(),
                studio.m4_strips_len(),
                studio.m4_points_len()
            ],
            [0; 4]
        );
        studio.update_snapshot().unwrap();
        assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
    }
}

#[test]
fn rebuild_reprojects_rows_after_pan_and_selection_in_one_frame() {
    let (mut studio, track) = small_studio();
    for mode in [0, 1, 2] {
        studio.set_view_mode(mode).unwrap();
        studio.workspace.session_mut().selection.clear();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.buffers.row_data[4] & 1, 0);
        studio
            .wheel(100., 50., 12., 0., false, false, false)
            .unwrap();
        studio
            .select_track(track.index(), track.generation(), false, false)
            .unwrap();
        studio.rebuild_snapshot().unwrap();
        assert_eq!(studio.buffers.row_data[4] & 1, 1);
        assert_eq!(studio.dirty_layers_mask(), 63);
        studio.update_snapshot().unwrap();
        assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
    }
}

#[test]
fn exact_directed_phase_supplements_legacy_crossfade_buffers() {
    use dopesheet::{FadeCurve, FadeEnvelope, TransitionEnvelope};
    let mut studio = WasmStudio::new_studio_demo(1080., 640.);
    studio.update_snapshot().unwrap();
    let mut fade = studio.workspace.snapshot().crossfades[0];
    let edge = studio
        .workspace
        .doc()
        .transition(fade.transition_id)
        .unwrap();
    let right = edge.right_clip;
    let viewport = Viewport2D {
        time_spanned: 100.,
        canvas_px: (100., 200.),
        ..Default::default()
    };
    fade.x0 = 10.;
    fade.x1 = 30.;
    fade.visible_offset = Tick(15);
    fade.envelope = TransitionEnvelope {
        rising_clip: edge.left_clip,
        phase: FadeEnvelope {
            start: Tick(-10),
            duration: Tick(100),
            curve: FadeCurve::Exponential { exponent: 2. },
        },
    };
    assert_eq!(
        fade.right_weight(&viewport, right, 0.),
        1. - 0.25_f64.powi(2)
    );
    assert!((fade.right_weight(&viewport, right, 0.5) - (1. - 0.35_f64.powi(2))).abs() < 1e-12);
    fade.envelope.rising_clip = right;
    assert_eq!(fade.right_weight(&viewport, right, 0.), 0.25_f64.powi(2));
    fade.visible_offset = Tick((1_i64 << 55) + 3);
    let mut snapshot = TimelineViewSnapshot::default();
    snapshot.crossfades.push(fade);
    let mut buffers = SnapshotBuffers::default();
    buffers.pack_media(studio.workspace.doc(), &snapshot);
    assert_eq!(buffers.crossfade_data, studio.buffers.crossfade_data);
    let words = &buffers.crossfade_envelopes;
    assert_eq!(words.len(), studio.crossfade_envelopes_stride());
    assert_eq!(words[..2], id_words(right.raw()));
    assert_eq!(signed_words(&words[2..4]), -10);
    assert_eq!(signed_words(&words[4..6]), 100);
    assert_eq!(signed_words(&words[6..8]), fade.visible_offset.0);
    assert_eq!(words[8], 3);
    assert_eq!(words[9..11], u64_words(2_f64.to_bits()));
    assert!(
        studio
            .dirty_ranges()
            .as_chunks::<3>()
            .0
            .contains(&[36, 0, 17])
    );
}

#[test]
fn invalid_js_numbers_return_before_accessing_the_destination() {
    let (mut studio, _) = small_studio();
    studio.rebuild_snapshot().unwrap();
    assert!(studio.rows_len() > 0);
    // Any typed-array operation on this sentinel would panic on a native target.
    #[cfg(not(target_arch = "wasm32"))]
    let dst = JsValue::NULL;
    #[cfg(target_arch = "wasm32")]
    let dst = Float32Array::from(&[42_f32, 17.][..]);
    for invalid in [4_294_967_296.0, -1.0, 1.5, f64::NAN, f64::INFINITY] {
        assert_eq!(buffer_index(invalid), None);
        assert_eq!(studio.copy_range_into(invalid, 0., 1., &dst), 0);
        assert_eq!(studio.copy_range_into(0., invalid, 1., &dst), 0);
        assert_eq!(studio.copy_range_into(0., 0., invalid, &dst), 0);
        #[cfg(target_arch = "wasm32")]
        assert_eq!(dst.to_vec(), [42., 17.]);
    }
    assert_eq!(buffer_index(f64::from(u32::MAX)), Some(u32::MAX));
}

#[test]
fn incremental_playback_only_replaces_the_playhead_buffer() {
    let (mut studio, _) = small_studio();
    assert_eq!(studio.snapshot_identity(), [] as [u32; 0]);
    studio.update_snapshot().unwrap();
    assert_eq!(studio.dirty_layers_mask(), 63);
    let identity = studio.snapshot_identity();
    assert_eq!(identity.len(), 14);
    let old_keys = studio.buffers.keys_xy.clone();
    studio.workspace.editor().seek(Tick(1).into());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.dirty_layers_mask(), 16);
    assert_eq!(studio.dirty_ranges(), [31, 0, 1]);
    assert_eq!(studio.buffers.keys_xy, old_keys);
    assert_eq!(studio.snapshot_identity(), identity);
    studio.update_snapshot().unwrap();
    assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.dirty_layers_mask(), 63);
}

#[test]
fn compiled_player_preserves_large_ticks_subticks_and_unbound_slots() {
    let mut doc = TimelineDoc::new(DocId(u64::MAX));
    let start = (1_i64 << 54) + 1;
    let mut curve = CurveTrack::default();
    for i in [0, 1] {
        curve
            .insert_key(CurveKey::new(
                Tick(start + i),
                i as f64,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..Default::default()
                },
            ))
            .unwrap();
    }
    let id = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let [index, generation] = id_words(id.raw());
    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    let mut plan = studio
        .compile_curve_plan(
            &[index, generation, 0, 0, index, generation, 0, 1],
            &[1., 0.5],
            2,
        )
        .unwrap();
    for (tick, fraction, expected) in [(start, 0, 0.), (start, 1 << 63, 0.75), (start + 1, 0, 1.5)]
    {
        for sentinel in [-777., 999.] {
            let mut out = [sentinel; 2];
            plan.evaluate(&studio, tick, fraction, &[2., -0.], &mut out)
                .unwrap();
            assert_eq!(out[0], expected);
            assert_eq!(out[1].to_bits(), (-0.0_f64).to_bits());
        }
    }
    studio.workspace.doc_mut().remove_track(id).unwrap();
    assert!(
        plan.evaluate(&studio, start, 0, &[0.; 2], &mut [0.; 2])
            .is_err()
    );
}

#[test]
fn browser_profile_and_modifiers_reach_the_session() {
    let (mut studio, track) = small_studio();
    assert_eq!(pointer_button(0).unwrap(), PointerButton::Primary);
    studio
        .set_interaction_profile(5., 0.02, 2., true, true)
        .unwrap();
    studio
        .set_snap_policy(false, true, true, 1, 3., 4.)
        .unwrap();
    assert!(!studio.workspace.session().snap_config.enabled_time);
    assert!(studio.workspace.session().snap_config.enabled_value);
    studio
        .set_edit_capabilities(EditCapabilities::playback_only().bits())
        .unwrap();
    let [i, g] = id_words(track.raw());
    assert!(studio.select_track(i, g, false, false).is_err());
    studio.set_arrow_step(1, 5).unwrap();
    studio.key_down("ArrowRight", false, false, false).unwrap();
    assert_eq!(studio.playhead_tick(), 5);
}

#[test]
fn graph_only_outliner_refreshes_scroll_and_selection_without_repacking_curves() {
    let mut studio = DopesheetStudio::new_studio_demo(900., 180.);
    studio.set_view_mode(1).unwrap();
    studio.update_snapshot().unwrap();
    let first = studio.buffers.row_data[0];
    assert!(studio.scroll_tracks(64.).unwrap());
    studio.update_snapshot().unwrap();
    let row = &studio.buffers.row_data;
    assert_ne!(row[0], first);
    assert_eq!(studio.dirty_layers_mask() & 0b1010, 0b0010);
    let (index, generation) = (row[0], row[1]);
    studio
        .select_track(index, generation, false, false)
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.buffers.row_data[4] & 1, 1);
    let selected = studio.buffers.row_data.clone();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(selected, studio.buffers.row_data);
}
