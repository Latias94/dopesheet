use super::*;
use super::{
    input::pointer_button,
    pack::{id_words, tick_words},
};
use dopesheet::ClipId;
#[cfg(feature = "binary")]
use dopesheet::binary::{DecodeLimits, decode_doc_with_limits, encode_doc};
use dopesheet::curve::{Interpolation, KeyTangent};
use dopesheet::model::{ClipLoopMode, CurveKey, CurveTrack, TrackKind, UnitTag};
use dopesheet::view::TimelineViewSnapshot;
use dopesheet::view::{VisibleClip, VisibleClipMediaSegment, VisibleKeyMarker};
use dopesheet::{DocId, EditCapabilities, KeyId, PayloadId, Tick, TickReal};
#[cfg(target_arch = "wasm32")]
use js_sys::Float32Array;

fn seconds(value: f64) -> Tick {
    Tick((value * dopesheet::FLICKS_PER_SECOND as f64).round() as i64)
}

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
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    doc.set_track_properties(
        track,
        dopesheet::model::TrackProperties {
            name: "Move".into(),
            unit: UnitTag::Meters,
            ..Default::default()
        },
    )
    .unwrap();
    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.fit_all().unwrap();
    (studio, track)
}

#[test]
fn presets_and_commands_use_the_workspace_bindings() {
    let (mut studio, _) = small_studio();
    for invalid in [f64::NAN, -1., 1.5, 256.] {
        assert!(studio.set_key_map_preset(invalid).is_err());
        assert!(studio.execute_command(invalid).is_err());
    }
    assert!(studio.set_key_map_preset(4.).is_err());
    assert!(studio.execute_command(12.).is_err());
    studio.set_key_map_preset(1.).unwrap();
    assert!(studio.key_down("KeyR", false, false, false).unwrap());
    assert!(studio.retime_cage_enabled());
    assert!(studio.execute_command(0.).unwrap());
    assert!(studio.key_down("KeyC", false, true, false).unwrap());
    assert!(studio.workspace.clipboard().is_some());
    assert!(studio.key_down("KeyA", false, false, true).unwrap());
    studio.set_key_map_preset(2.).unwrap();
    assert_eq!(
        studio.workspace.session().key_map,
        dopesheet::KeyMap::maya()
    );
    studio.set_key_map_preset(3.).unwrap();
    assert!(studio.key_down("Digit0", false, false, false).unwrap());
    studio.set_key_map_preset(0.).unwrap();
    assert!(studio.key_down("KeyA", false, true, false).unwrap());
    assert!(studio.execute_command(1.).unwrap());
    assert!(!studio.key_down("KeyR", false, false, false).unwrap());
}

#[test]
fn anchored_heights_and_graph_queries_follow_the_projection() {
    let (mut studio, track) = small_studio();
    let [i, g] = id_words(track.raw()).map(f64::from);
    studio.set_view_mode(0.).unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.value_axis_ticks(56.), [0.; 0]);
    for bad in [0., -1., f32::INFINITY, f32::NAN] {
        assert!(studio.set_row_height_policy_uniform(bad, 48.).is_err());
        assert!(
            studio
                .set_row_height_policy_by_kind(24., bad, 24., 24., 24., 24., 48.)
                .is_err()
        );
        assert!(studio.set_track_row_height(i, g, Some(bad), 48.).is_err());
    }
    assert!(studio.set_track_row_height(i, g, None, f32::NAN).is_err());
    assert!(
        studio
            .set_row_height_policy_by_kind(20., 33., 24., 28., 36., 26., 48.)
            .unwrap()
    );
    for (height, expected) in [(Some(44.), 44.), (None, 33.)] {
        assert!(studio.set_track_row_height(i, g, height, 48.).unwrap());
        studio.update_snapshot().unwrap();
        assert_eq!(studio.buffers.rows[1], expected);
    }
    assert!(studio.set_row_height_policy_uniform(31., 48.).unwrap());
    studio.set_view_mode(1.).unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.buffers.rows[1], 31.);
    for bad in [0., -1., f32::NAN, f32::INFINITY] {
        assert_eq!(studio.value_axis_ticks(bad), [0.; 0]);
    }
    let ticks = studio.value_axis_ticks(56.);

    assert_eq!(ticks.len() % 4, 0);
    let zero = ticks
        .as_chunks::<4>()
        .0
        .iter()
        .find(|t| t[0] == 0.)
        .unwrap();
    assert_eq!(zero[3], 1.);
    let words = studio.curve_ranges();
    assert_eq!(words.len(), 14);
    assert_eq!(words[..2], id_words(track.raw()));
    let snapshot = studio.workspace.snapshot();
    for (pair, len) in words[2..].as_chunks::<2>().0.iter().zip([
        snapshot.curve_segments.len(),
        snapshot.polyline_points.len(),
        snapshot.m4_strips.len(),
        snapshot.m4_points.len(),
        snapshot.graph_keys.len(),
        snapshot.m4_spans.len(),
    ]) {
        assert_eq!(*pair, [0, len as u32]);
    }
}

#[test]
fn mode_change_drains_the_queued_capture_release() {
    let (mut studio, _) = small_studio();
    studio.set_view_mode(0.).unwrap();
    assert!(
        studio
            .pointer_down(90., 70., 1., false, false, false)
            .unwrap()
    );
    studio.set_view_mode(1.).unwrap();
    assert_eq!(studio.capture_effect_code(), 2);
    assert_eq!(studio.captured_button_code(), -1);
    assert_eq!(
        studio.workspace.take_pending_capture_release(),
        CaptureEffect::NoChange
    );
    studio.update_snapshot().unwrap();
    assert_eq!(studio.capture_effect_code(), 0);
}

#[cfg(feature = "demo")]
#[test]
fn projects_the_complete_studio_and_reuses_dense_buffers() {
    let mut studio = WasmStudio::new_studio_demo(1080.0, 820.0);
    studio.set_view_mode(0.0).unwrap();
    let sheet_stats = studio.rebuild_snapshot().unwrap();
    assert!(sheet_stats.total_doc_keys > 100_000);
    assert_eq!(sheet_stats.max_track_keys, 100_000);
    assert!(sheet_stats.rows >= 10);
    assert!(sheet_stats.clips >= 3);
    assert_eq!(sheet_stats.crossfades, 1);
    assert_eq!(sheet_stats.markers, 4);
    assert!(studio.color_strips_len() > 0);
    assert!(studio.color_stops_len() > 0);
    assert!(studio.discrete_bands_len() > 0);
    assert!(studio.ruler_markers_len() > 0);
    assert!(studio.clip_warp_points_len() > 0);
    assert!(studio.density_spans_len() > 0);

    studio.set_view_mode(2.0).unwrap();
    let stats = studio.rebuild_snapshot().unwrap();
    assert_eq!(stats.m4_strips, 1);
    assert!(stats.ruler_ticks > 0 && stats.curve_segments > 0);
    assert!(studio.tangent_handles_len() > 0);
    assert!(studio.quat_discontinuities_len() > 0);
    assert!(studio.curve_flags_len() > 0);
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
    let points = studio.buffers.m4_points.as_ptr();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.buffers.m4_points.as_ptr(), points);
    assert!(
        studio
            .wheel(500.0, 500.0, 0.0, -32.0, false, true, false)
            .unwrap()
    );
    assert_eq!(studio.rebuild_snapshot().unwrap().m4_strips, 1);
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
        row_index: 0,
        track_id,
        key_id,
        tick,
        x_px: 12.5,
        row_y_px: 32.0,
        interpolation: Interpolation::Linear,
        flags: dopesheet::KeyMarkerFlags::default(),
    });
    snapshot.clips.push(VisibleClip {
        row_index: 0,
        range: TickRange::try_new(Tick(0), Tick(10)).unwrap(),
        track_id,
        clip_id,
        payload: PayloadId(u64::MAX),
        loop_mode: ClipLoopMode::Loop,
        x0: 10.0,
        x1: 20.0,
        row_y: 40.0,
        height: 32.0,
        has_warp: false,
        source_uv: (0.0, 1.0),
        fade_in: None,
        fade_out: None,
        media_segment_start: 0,
        media_segment_len: 1,
        media_segments_truncated: false,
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
        .pack(studio.workspace.doc(), &snapshot, UpdatedLayers::ALL, None);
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

    studio.workspace.editor().seek(sample);
    assert_eq!(studio.playhead_tick(), tick.0);
    assert_eq!(studio.playhead_subtick(), 0xfedc_ba98_7654_3210);
    assert_eq!(tick_words(Tick::MAX), [u32::MAX, 0x7fff_ffff]);
}

fn signed_words(words: &[u32]) -> i64 {
    ((u64::from(words[1]) << 32) | u64::from(words[0])) as i64
}

#[cfg(feature = "binary")]
#[test]
fn bounded_import_preserves_the_active_document_on_failure() {
    let (mut studio, track) = small_studio();
    let archive = encode_doc(studio.workspace.doc()).unwrap();
    let limit = archive.len() - 1;
    assert!(
        matches!(decode_doc_with_limits(&archive, DecodeLimits {max_input_bytes:limit,..Default::default()}), Err(CoreError::CapacityExceeded { required, available }) if required == archive.len() && available == limit)
    );
    studio
        .select_track(
            track.index().into(),
            track.generation().into(),
            false,
            false,
        )
        .unwrap();
    assert!(studio.bake_selected_track().unwrap());
    let edited = studio.rebuild_snapshot().unwrap();
    let head = studio.workspace.doc().history_head();

    assert!(studio.load_dsbin(&archive, limit as f64).is_err());
    assert!(studio.load_dsbin(b"invalid", 100.).is_err());
    assert_eq!(studio.workspace.doc().history_head(), head);
    assert_eq!(
        studio.rebuild_snapshot().unwrap().total_doc_keys,
        edited.total_doc_keys
    );
    assert!(studio.workspace.can_undo());

    studio.load_dsbin(&archive, archive.len() as f64).unwrap();
    let restored = studio.rebuild_snapshot().unwrap();
    assert_eq!(restored.total_doc_keys, 4);
    assert!(!restored.can_undo && !restored.can_redo && !restored.is_playing);
    assert!(!studio.can_process_selection());
}

#[cfg(feature = "demo")]
#[test]
fn track_filters_apply_to_both_panes_and_the_graph_outliner() {
    let mut studio = WasmStudio::new_studio_demo(1080.0, 640.0);
    studio.set_track_filter("  POS.x ", true, true).unwrap();
    let stats = studio.rebuild_snapshot().unwrap();
    assert_eq!(stats.rows, 2);
    assert_eq!(stats.m4_strips, 0);
    assert_eq!(studio.buffers.track_names, b"Hero RigPos.X");

    studio.set_view_mode(1.).unwrap();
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
        .select_track(
            track.index().into(),
            track.generation().into(),
            false,
            false,
        )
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

#[cfg(feature = "demo")]
#[test]
fn shifted_equals_and_plus_aliases_zoom_with_the_default_keymap() {
    let mut studio = WasmStudio::new_studio_demo(960.0, 540.0);
    let span = |studio: &WasmStudio| studio.workspace.session().viewport.time_spanned;
    for (code, shift) in [("Equal", true), ("NumpadAdd", false), ("+", true)] {
        let before = span(&studio);
        assert!(studio.key_down(code, shift, false, false).unwrap());
        assert!(span(&studio) < before, "{code}");
    }
    for code in ["Minus", "NumpadSubtract", "-"] {
        let before = span(&studio);
        assert!(studio.key_down(code, false, false, false).unwrap());
        assert!(span(&studio) > before, "{code}");
    }
}

#[cfg(feature = "demo")]
#[test]
fn modifier_toggles_are_undoable_and_viewport_input_recovers() {
    let mut studio = WasmStudio::new_studio_demo(960.0, 540.0);
    assert_eq!(studio.modifier_mode(), Some(0));
    assert!(studio.set_modifier_mode(3.).unwrap());
    assert_eq!(studio.modifier_mode(), Some(3));
    assert!(!studio.set_modifier_mode(3.).unwrap());
    assert!(studio.undo().unwrap());
    assert_eq!(studio.modifier_mode(), Some(0));

    let before = studio.workspace.session().viewport;
    assert!(
        studio
            .pointer_down(250.0, 420.0, 1., false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_move(360.0, 420.0, false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_up(360.0, 420.0, 1., false, false, false)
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
    assert!(studio.set_ruler_mode(99.).is_err());
    assert_eq!(studio.workspace.session().viewport, after);
    assert!(studio.key_down("KeyF", false, false, false).unwrap());
    assert_eq!(studio.workspace.session().viewport, before);
}

#[test]
fn playback_loops_and_stop_pauses_at_the_start() {
    let (mut studio, _) = small_studio();
    studio.set_ruler_mode(0.).unwrap();
    studio.set_loop_enabled(true).unwrap();
    assert!(studio.key_down("Space", false, false, false).unwrap());
    studio.step_playback(3.25).unwrap();
    assert_eq!(studio.playhead_tick(), seconds(0.25).0);
    let stats = studio.rebuild_snapshot().unwrap();
    assert!(stats.is_playing);
    assert_eq!(stats.playhead_readout(), "00:00:00.250");
    studio.stop_playback().unwrap();
    assert_eq!(studio.playhead_tick(), 0);
    studio.step_playback(1.0).unwrap();
    assert!(!studio.rebuild_snapshot().unwrap().is_playing);
    assert_eq!(studio.playhead_tick(), 0);
}

#[cfg(all(feature = "demo", feature = "nle"))]
#[test]
fn clip_drag_projects_live_reflow_and_publishes_once() {
    let mut studio = WasmStudio::new_studio_demo(1080.0, 720.0);
    studio.set_view_mode(0.0).unwrap();
    studio.rebuild_snapshot().unwrap();
    let clip = studio.workspace.snapshot().clips[2];
    let origin = studio.workspace.doc().clip(clip.clip_id).unwrap().start;
    let x = clip.x0 + (clip.x1 - clip.x0) * 0.25;
    let y = clip.row_y + clip.height / 2.0;
    assert!(studio.pointer_down(x, y, 0., false, false, false).unwrap());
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
            .pointer_up(x + 32.0, y, 0., false, false, false)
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
    assert!(studio.pointer_down(x, y, 0., false, false, false).unwrap());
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
            .hovered_key()
            .is_none()
    );
    assert!(studio.workspace.doc().active_preview_stamp().is_none());
    assert!(
        !studio
            .pointer_up(x + 70.0, y, 0., false, false, false)
            .unwrap()
    );
    let stats = studio.rebuild_snapshot().unwrap();
    let restored = studio.workspace.snapshot().dopesheet_keys[1];
    assert_eq!((restored.key_id, restored.tick), (key.key_id, key.tick));
    assert!(!stats.can_undo);
}

#[cfg(feature = "demo")]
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
            .toggle_track_flag(parent.index().into(), parent.generation().into(), 2.)
            .unwrap()
    );
    let stamp = studio.workspace.stamp();
    assert!(!studio.can_process_selection());
    assert!(studio.simplify_selected_track(0.1).is_err());
    assert!(studio.bake_selected_track().is_err());
    assert!(studio.set_modifier_mode(1.).is_err());
    assert!(
        studio
            .toggle_track_flag(track.index().into(), track.generation().into(), 0.)
            .is_err()
    );
    assert!(
        studio
            .move_sibling(track.index().into(), track.generation().into(), true)
            .is_err()
    );
    assert_eq!(stamp, studio.workspace.stamp());
    assert_eq!(studio.modifier_mode(), Some(0));
    studio.undo().unwrap();
    assert!(studio.can_process_selection());
}

#[cfg(feature = "binary")]
#[test]
fn unprojectable_import_keeps_current_studio_and_history() {
    let (mut studio, track) = small_studio();
    studio
        .select_track(
            track.index().into(),
            track.generation().into(),
            false,
            false,
        )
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
    assert!(studio.load_dsbin(&bytes, bytes.len() as f64).is_err());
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
                .hovered_key()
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
                .hovered_key()
                .is_none()
        );
        assert!(!studio.cancel_interaction().unwrap());
    }
}

#[cfg(feature = "binary")]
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
        studio.load_dsbin(&bytes, bytes.len() as f64).unwrap();
        let viewport = studio.workspace.session().viewport;
        assert!(
            viewport.time_min <= Tick(lo).into() && viewport.time_max().unwrap() >= Tick(hi).into()
        );
    }
}

#[cfg(feature = "demo")]
#[test]
fn leaving_graph_removes_all_retained_curve_buffers() {
    let mut studio = WasmStudio::new_studio_demo(1080., 640.);
    for mode in [1., 2.] {
        studio.set_view_mode(mode).unwrap();
        studio.update_snapshot().unwrap();
        assert!(studio.curve_lines_len() > 0 && studio.polyline_points_len() > 0);
        assert!(studio.m4_strips_len() > 0 && studio.m4_points_len() > 0);
        studio.set_view_mode(0.).unwrap();
        studio.update_snapshot().unwrap();
        let ranges = studio.dirty_ranges();
        for id in [9, 11, 12, 13] {
            assert!(ranges.as_chunks::<4>().0.contains(&[id, 0, 0, 0]));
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
    for mode in [0., 1., 2.] {
        studio.set_view_mode(mode).unwrap();
        studio.workspace.session_mut().selection.clear();
        studio.update_snapshot().unwrap();
        assert!(!studio.buffers.selected_rows.contains(&0));
        studio
            .wheel(100., 50., 12., 0., false, false, false)
            .unwrap();
        studio
            .select_track(
                track.index().into(),
                track.generation().into(),
                false,
                false,
            )
            .unwrap();
        studio.rebuild_snapshot().unwrap();
        assert!(studio.buffers.selected_rows.contains(&0));
        assert_eq!(studio.dirty_layers_mask(), 511);
        studio.update_snapshot().unwrap();
        assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
    }
}

#[cfg(feature = "demo")]
#[test]
fn exact_directed_phase_supplements_legacy_crossfade_buffers() {
    use dopesheet::{FadeCurve, FadeEnvelope, TransitionEnvelope};
    let mut studio = WasmStudio::new_studio_demo(1080., 720.);
    studio.set_view_mode(0.0).unwrap();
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
    fade.visible_start_local = Tick(15).into();
    fade.visible_end_local = Tick(35).into();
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
    assert_eq!(words[9..11], pack::u64_words(2_f64.to_bits()));
    assert!(
        studio
            .dirty_ranges()
            .as_chunks::<4>()
            .0
            .contains(&[36, 0, 17, 17])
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
        assert!(abi::checked_u32(invalid).is_err());
        assert_eq!(studio.copy_range_into(invalid, 0., 1., &dst), 0);
        assert_eq!(studio.copy_range_into(0., invalid, 1., &dst), 0);
        assert_eq!(studio.copy_range_into(0., 0., invalid, &dst), 0);
        #[cfg(target_arch = "wasm32")]
        assert_eq!(dst.to_vec(), [42., 17.]);
    }
    assert_eq!(abi::checked_u32(f64::from(u32::MAX)).unwrap(), u32::MAX);
}

#[test]
fn incremental_playback_updates_only_the_scalar() {
    let (mut studio, _) = small_studio();
    assert_eq!(studio.snapshot_identity(), [] as [u32; 0]);
    studio.update_snapshot().unwrap();
    assert_eq!(studio.dirty_layers_mask(), 511);
    let identity = studio.snapshot_identity();
    assert_eq!(identity.len(), 14);
    let old_keys = studio.buffers.keys_xy.clone();
    studio.workspace.editor().seek(Tick(1).into());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.dirty_layers_mask(), 16);
    assert_eq!(studio.buffers.playhead_x, [studio.playhead_x_px()]);
    assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
    assert_eq!(studio.buffers.keys_xy, old_keys);
    assert_eq!(studio.snapshot_identity(), identity);
    studio.update_snapshot().unwrap();
    assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.dirty_layers_mask(), 511);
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
    let [index, generation] = id_words(id.raw()).map(f64::from);
    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    let mut plan = studio
        .compile_curve_plan(
            &[index, generation, 0., 0., index, generation, 0., 1.],
            &[1., 0.5],
            2.,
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
        .set_snap_policy(false, true, true, 1., 3., 4.)
        .unwrap();
    assert!(!studio.workspace.session().snap_config.enabled_time);
    assert!(studio.workspace.session().snap_config.enabled_value);
    studio
        .set_edit_capabilities(EditCapabilities::playback_only().bits().into())
        .unwrap();
    let [i, g] = id_words(track.raw());
    assert!(
        studio
            .select_track(i.into(), g.into(), false, false)
            .is_err()
    );
    studio.set_arrow_step(1., 5).unwrap();
    studio.key_down("ArrowRight", false, false, false).unwrap();
    assert_eq!(studio.playhead_tick(), 5);
}

#[cfg(feature = "demo")]
#[test]
fn graph_only_outliner_refreshes_scroll_and_selection_without_repacking_curves() {
    let mut studio = DopesheetStudio::new_studio_demo(900., 180.);
    studio.set_view_mode(1.).unwrap();
    studio.update_snapshot().unwrap();
    let first = studio.buffers.row_data[0];
    assert!(studio.scroll_tracks(64.).unwrap());
    studio.update_snapshot().unwrap();
    let row = &studio.buffers.row_data;
    assert_ne!(row[0], first);
    assert_eq!(studio.dirty_layers_mask() & 0b1010, 0b0010);
    let (index, generation) = (row[0], row[1]);
    studio
        .select_track(index.into(), generation.into(), false, false)
        .unwrap();
    studio.update_snapshot().unwrap();
    assert!(studio.buffers.selected_rows.contains(&0));
    let selected = studio.buffers.row_data.clone();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(selected, studio.buffers.row_data);
}

#[cfg(feature = "binary")]
#[test]
fn checked_numbers_reject_lossy_inputs_before_mutation() {
    let (mut studio, track) = small_studio();
    let [i, g] = id_words(track.raw()).map(f64::from);
    let bytes = encode_doc(studio.workspace.doc()).unwrap();
    let stamp = studio.workspace.stamp();
    let caps = studio.edit_capabilities();
    assert_eq!(abi::checked_u8(255.).unwrap(), u8::MAX);
    assert!(abi::checked_u8(256.).is_err());
    assert_eq!(abi::checked_u16(65535.).unwrap(), u16::MAX);
    assert!(studio.set_edit_capabilities(65536.).is_err());
    for n in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -1.,
        1.9,
        4_294_967_296.,
    ] {
        assert!(studio.set_view_mode(n).is_err());
        assert!(studio.set_ruler_mode(n).is_err());
        assert!(studio.set_arrow_step(n, 1).is_err());
        assert!(
            studio
                .set_snap_policy(true, false, false, n, 1., 2.)
                .is_err()
        );
        assert!(studio.set_edit_capabilities(n).is_err());
        assert!(
            studio
                .pointer_down(10., 10., n, false, false, false)
                .is_err()
        );
        assert!(studio.pointer_up(10., 10., n, false, false, false).is_err());
        assert!(studio.select_track(n, g, false, false).is_err());
        assert!(studio.toggle_collapsed(i, n).is_err());
        assert!(studio.move_sibling(n, g, true).is_err());
        assert!(studio.toggle_track_flag(i, g, n).is_err());
        assert!(studio.scroll_to_track(i, g, n).is_err());
        assert!(studio.load_dsbin(&bytes, n).is_err());
        assert!(studio.buffer_name(n).is_none());
        assert!(studio.compile_curve_plan(&[], &[], n).is_err());
        for field in 0..4 {
            let mut request = [i, g, 0., 0.];
            request[field] = n;
            assert!(studio.compile_curve_plan(&request, &[1.], 1.).is_err());
        }
    }
    assert_eq!(studio.workspace.stamp(), stamp);
    assert_eq!(studio.edit_capabilities(), caps);
    assert_eq!(studio.captured_button_code(), -1);
}

#[cfg(feature = "binary")]
#[test]
fn capture_reports_the_net_transition_of_each_call() {
    let (mut studio, track) = small_studio();
    let [i, g] = id_words(track.raw()).map(f64::from);
    let bytes = encode_doc(studio.workspace.doc()).unwrap();
    let capture = |s: &WasmStudio| (s.capture_effect_code(), s.captured_button_code());
    assert_eq!(capture(&studio), (0, -1));
    for action in ["escape", "select", "flag", "undo", "redo", "load", "up"] {
        assert!(
            studio
                .pointer_down(90., 70., 1., false, false, false)
                .unwrap()
        );
        assert_eq!(capture(&studio), (1, 1));
        assert!(studio.set_view_mode(1.5).is_err());
        assert_eq!(capture(&studio), (0, 1));
        assert!(
            !studio
                .pointer_up(90., 70., 0., false, false, false)
                .unwrap()
        );
        assert_eq!(capture(&studio), (0, 1));
        match action {
            "escape" => {
                studio.key_down("Escape", false, false, false).unwrap();
            }
            "select" => studio.select_track(i, g, false, false).unwrap(),
            "flag" => {
                assert!(studio.toggle_track_flag(i, g, 0.).unwrap());
            }
            "undo" => {
                assert!(studio.undo().unwrap());
            }
            "redo" => {
                assert!(studio.redo().unwrap());
            }
            "load" => {
                assert!(studio.load_dsbin(&bytes, 0.).is_err());
                assert_eq!(capture(&studio), (0, 1));
                studio.load_dsbin(&bytes, bytes.len() as f64).unwrap();
            }
            _ => {
                studio
                    .pointer_up(90., 70., 1., false, false, false)
                    .unwrap();
            }
        }
        assert_eq!(capture(&studio), (2, -1), "{action}");
        studio.update_snapshot().unwrap();
        assert_eq!(capture(&studio), (0, -1));
    }
    let key = studio.workspace.snapshot().dopesheet_keys[1];
    studio
        .pointer_down(key.x_px, key.row_y_px, 0., false, false, false)
        .unwrap();
    assert_eq!(capture(&studio), (1, 0));
    studio
        .pointer_move(key.x_px + 60., key.row_y_px, false, false, false)
        .unwrap();
    studio.set_edit_capabilities(0.).unwrap();
    assert_eq!(capture(&studio), (2, -1));
    assert!(studio.workspace.doc().active_preview_stamp().is_none());
}

#[test]
fn failed_projections_discard_every_packed_layer_and_recover() {
    let (mut studio, _) = small_studio();
    studio.update_snapshot().unwrap();
    let viewport = studio.workspace.session().viewport;
    let keys = studio.buffers.key_ids.clone();
    assert_eq!(keys.len(), 4 * studio.key_ids_stride());
    for force in [false, true] {
        studio.workspace.session_mut().viewport.time_spanned = f64::NAN;
        let result = if force {
            studio.rebuild_snapshot()
        } else {
            studio.update_snapshot()
        };
        assert!(result.is_err());
        assert_eq!(studio.dirty_layers_mask(), 0);
        assert_eq!(studio.dirty_ranges(), [] as [u32; 0]);
        assert!(studio.buffers.is_empty());
        studio.workspace.session_mut().viewport = viewport;
        studio.update_snapshot().unwrap();
        assert_eq!(studio.dirty_layers_mask(), 511);
        assert_eq!(studio.buffers.key_ids, keys);
    }
}

#[test]
fn primary_curve_and_commit_summary_follow_the_workspace() {
    let (mut studio, first) = small_studio();
    let curve = studio.workspace.doc().curve_track(first).unwrap().clone();
    let key = curve.dense_to_key()[0];
    let second = studio
        .workspace
        .doc_mut()
        .add_track(None, TrackKind::Curve(curve))
        .unwrap();
    studio.rebuild_snapshot().unwrap();
    let selection = &mut studio.workspace.session_mut().selection;
    selection.tracks.push(first);
    selection.keys.push((second, key));
    assert_eq!(studio.last_commit_kind_code(), 0);
    assert_eq!(studio.last_commit_label(), None);
    assert_eq!(studio.last_commit_total_count(), 0);
    assert!(studio.simplify_selected_track(0.001).unwrap());
    assert_eq!(
        studio
            .workspace
            .doc()
            .curve_track(first)
            .unwrap()
            .times()
            .len(),
        4
    );
    assert_eq!(
        studio
            .workspace
            .doc()
            .curve_track(second)
            .unwrap()
            .times()
            .len(),
        2
    );
    assert_eq!(
        studio.last_commit_label().as_deref(),
        Some("Simplify curve")
    );
    assert!(studio.last_commit_total_count() > 0);
    assert_eq!(
        studio.last_commit_total_count(),
        studio.workspace.last_commit().unwrap().counts.total()
    );
    assert!(studio.undo().unwrap());
    assert_eq!(studio.last_commit_kind_code(), 1);
    assert!(studio.redo().unwrap());
    assert_eq!(studio.last_commit_kind_code(), 2);
}

#[cfg(feature = "demo")]
#[test]
fn schema_five_preserves_row_coordinates_across_scroll_scale_and_collapse() {
    let mut studio = WasmStudio::new_studio_demo(900., 180.);
    assert_eq!(studio.schema_version(), 6);
    assert_eq!(studio.buffer_count(), 91);
    assert_eq!(studio.buffer_name(37.).as_deref(), Some("row_indices"));
    assert_eq!(studio.buffer_name(38.).as_deref(), Some("row_content_y"));
    studio.set_view_mode(1.).unwrap();
    studio.update_snapshot().unwrap();
    let initial_rows = studio.total_rows();
    assert!(initial_rows >= 10);
    assert_eq!(studio.content_height_px(), initial_rows as f32 * 30.);
    assert!(studio.max_scroll_y_px() > 0.);
    let headers = studio.header_rows_revision();
    let group = studio.workspace.header_rows()[0].track_id;
    let last = studio
        .workspace
        .pane_query()
        .unwrap()
        .track_at_row(initial_rows - 1)
        .unwrap();
    assert!(
        studio
            .scroll_to_track(last.index().into(), last.generation().into(), 3.)
            .unwrap()
    );
    assert!(studio.set_row_height_anchored(40., 80.).unwrap());
    let stats = studio.update_snapshot().unwrap();
    assert!(studio.header_rows_revision() > headers);
    assert_eq!(studio.content_height_px(), initial_rows as f32 * 40.);
    assert_eq!(
        studio.row_indices_len(),
        stats.rows * studio.row_indices_stride()
    );
    assert_eq!(
        studio.row_content_y_len(),
        stats.rows * studio.row_content_y_stride()
    );
    assert!(studio.buffers.row_indices[0] > 0);
    for (n, row) in studio.workspace.header_rows().iter().enumerate() {
        assert_eq!(studio.buffers.row_indices[n], row.row_index);
        assert_eq!(studio.buffers.row_content_y[n], row.row_index as f32 * 40.);
        assert_eq!(studio.buffers.rows[n * studio.rows_stride()], row.row_y_px);
    }
    assert!(
        studio
            .toggle_collapsed(group.index().into(), group.generation().into())
            .unwrap()
    );
    studio.update_snapshot().unwrap();
    assert!(studio.total_rows() < initial_rows);
}

#[test]
fn cage_packs_independent_graph_and_sheet_hit_ranges() {
    let (mut studio, _) = small_studio();
    let mut snapshot = TimelineViewSnapshot::default();
    snapshot.retime_cage_px = Some(dopesheet::view::VisibleRetimeCage {
        x0: 1.,
        x1: 5.,
        pivot_x_px: 3.,
        y_range_px: None,
        sheet_y_range_px: Some((9., 19.)),
    });
    studio
        .buffers
        .pack(studio.workspace.doc(), &snapshot, UpdatedLayers::ALL, None);
    assert_eq!(studio.retime_cage_len(), studio.retime_cage_stride());
    assert_eq!(
        studio.buffers.retime_cage,
        [1., 5., 3., 0., 0., 0., 1., 9., 19.]
    );
}

#[test]
fn playhead_x_px_and_retime_cage_toggle_work_through_public_api() {
    let (mut studio, _) = small_studio();
    studio.set_view_mode(2.).unwrap();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.playhead_x_px(), studio.buffers.playhead_x[0]);
    let initial_x = studio.playhead_x_px();
    studio.step_playback(0.5).unwrap();
    studio.workspace.editor().seek(seconds(1.5).into());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.playhead_x_px(), studio.buffers.playhead_x[0]);
    assert!(studio.playhead_x_px() > initial_x);

    // Select multiple keys via public marquee drag and enable the retime cage through public API.
    assert!(!studio.retime_cage_enabled());
    assert_eq!(studio.retime_cage_len(), 0);
    let sheet_bottom = studio.dopesheet_bottom_px().unwrap();
    let ruler_h = studio.ruler_height_px();
    assert!(
        studio
            .pointer_down(2.0, ruler_h + 2.0, 0., false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_move(780.0, sheet_bottom - 2.0, false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_up(780.0, sheet_bottom - 2.0, 0., false, false, false)
            .unwrap()
    );
    assert!(studio.set_retime_cage_enabled(true).unwrap());
    assert!(!studio.set_retime_cage_enabled(true).unwrap());
    assert!(studio.retime_cage_enabled());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.buffer_name(39.).as_deref(), Some("retime_cage"));
    assert_eq!(studio.retime_cage_len(), studio.retime_cage_stride());
    assert_eq!(studio.buffers.retime_cage[3], 1.0); // graph_present
    assert_eq!(studio.buffers.retime_cage[6], 1.0); // sheet_present
    assert!(studio.buffers.retime_cage[1] > studio.buffers.retime_cage[0]);
    assert!(
        studio
            .dirty_ranges()
            .as_chunks::<4>()
            .0
            .contains(&[39, 0, 9, 9])
    );

    assert!(studio.set_retime_cage_enabled(false).unwrap());
    assert!(!studio.retime_cage_enabled());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.retime_cage_len(), 0);
    assert!(
        studio
            .dirty_ranges()
            .as_chunks::<4>()
            .0
            .contains(&[39, 0, 0, 0])
    );
}

#[cfg(feature = "binary")]
#[test]
fn every_archive_cap_is_checked_before_replacing_the_document() {
    use dopesheet::model::{Clip, ClipTrack, Marker, MarkerTrack};
    let (mut studio, track) = small_studio();
    studio.modifier_track = Some(track);
    studio.set_modifier_mode(1.).unwrap();
    let doc = studio.workspace.doc_mut();
    let range = TickRange::try_new(Tick::ZERO, seconds(1.)).unwrap();
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let clip = Clip::new(
        range,
        Tick::ZERO,
        dopesheet::FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    doc.add_clip(clips, clip).unwrap();
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(markers, Marker::new(range, PayloadId(2), "cue".into()))
        .unwrap();
    let bytes = encode_doc(studio.workspace.doc()).unwrap();
    let stamp = studio.workspace.stamp();
    let load = |s: &mut WasmStudio, [a, b, c, d, e, f, g, h, i]: [f64; 9]| {
        s.load_dsbin_with_limits(&bytes, a, b, c, d, e, f, g, h, i)
    };
    let caps = [f64::from(u32::MAX); 9];
    for field in 0..9 {
        let mut limits = caps;
        limits[field] = 1.9;
        assert!(load(&mut studio, limits).is_err());

        limits[field] = 0.;
        assert!(load(&mut studio, limits).is_err(), "field {field}");
        assert_eq!(studio.workspace.stamp(), stamp);
    }
    load(&mut studio, caps).unwrap();
    assert_ne!(studio.workspace.stamp(), stamp);
}

#[test]
fn same_length_edit_patches_only_the_middle_curve_and_matches_full_projection() {
    let (mut studio, first) = small_studio();
    let curve = studio.workspace.doc().curve_track(first).unwrap().clone();
    let key = curve.dense_to_key()[1];
    let track = studio
        .workspace
        .doc_mut()
        .add_track(None, TrackKind::Curve(curve.clone()))
        .unwrap();
    studio
        .workspace
        .doc_mut()
        .add_track(None, TrackKind::Curve(curve))
        .unwrap();
    studio.set_view_mode(2.).unwrap();
    studio.update_snapshot().unwrap();
    let mut lines = studio.buffers.curve_lines.clone();
    let mut data = studio.buffers.curve_data.clone();
    let storage = studio.storage_revision();
    let ranges = studio.curve_ranges().as_ptr();
    let patches = studio.dirty_ranges().as_ptr();
    let edit = dopesheet::plan_key_field_edit(
        studio.workspace.doc(),
        track,
        key,
        dopesheet::KeyFieldEdit::Value(0.55),
    )
    .unwrap();
    studio
        .workspace
        .apply_outcome(edit, "Adjust value")
        .unwrap()
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(storage, studio.storage_revision());
    assert_eq!(ranges, studio.curve_ranges().as_ptr());
    assert_eq!(patches, studio.dirty_ranges().as_ptr());
    let r = &studio
        .workspace
        .snapshot()
        .curve_ranges_for_track(track)
        .unwrap()
        .curve_segments;
    assert!(r.start > 0 && r.end * 8 < lines.len());
    assert_ne!(lines, studio.buffers.curve_lines);
    let mut seen = Vec::new();
    for &[id, start, len, total] in studio.dirty_ranges().as_chunks::<4>().0 {
        assert_ne!(id, 51);
        if !matches!(id, 9 | 10) {
            continue;
        }
        let (stride, size) = if id == 9 {
            (8, lines.len())
        } else {
            (6, data.len())
        };
        assert_eq!(
            [start as usize, len as usize, total as usize],
            [stride * r.start, stride * r.len(), size]
        );
        let slice = start as usize..(start + len) as usize;
        if id == 9 {
            lines[slice.clone()].copy_from_slice(&studio.buffers.curve_lines[slice]);
        } else {
            data[slice.clone()].copy_from_slice(&studio.buffers.curve_data[slice]);
        }
        seen.push(id);
    }
    assert_eq!(seen, [9, 10]);
    studio.rebuild_snapshot().unwrap();
    assert_eq!(lines, studio.buffers.curve_lines);
    assert_eq!(data, studio.buffers.curve_data);
}

#[test]
fn dense_output_rejects_invalid_js_numbers_without_changing_mode() {
    let (mut studio, _) = small_studio();
    studio.set_dense_curve_output(1.).unwrap();
    for invalid in [f64::NAN, f64::INFINITY, 1.9, -1., 3., 4_294_967_298.] {
        assert!(studio.set_dense_curve_output(invalid).is_err());
        assert_eq!(
            studio.workspace.session().viewport.dense_curve_output,
            dopesheet::view::DenseCurveOutput::Envelope
        );
    }
}

#[test]
fn dense_selection_indices_and_flags_follow_snapshot_controls() {
    use dopesheet::view::HoverTarget;
    let (mut studio, _) = small_studio();
    studio.set_view_mode(1.).unwrap();
    studio.update_snapshot().unwrap();
    let mut snapshot = TimelineViewSnapshot::default();
    let keys = &studio.workspace.snapshot().graph_keys[..2];
    snapshot
        .interaction
        .dense_graph_keys
        .extend_from_slice(keys);
    snapshot.interaction.hovered = Some(HoverTarget::Key {
        track_id: keys[0].track_id,
        key_id: keys[0].key_id,
    });
    let layers = UpdatedLayers {
        controls: true,
        ..Default::default()
    };
    assert_eq!(
        studio.buffer_name(53.).as_deref(),
        Some("selected_dense_graph_keys")
    );
    for (selected, flags) in [(&[1][..], [2, 1]), (&[0, 1][..], [3, 1]), (&[][..], [2, 0])] {
        snapshot.interaction.selected_dense_graph_keys = selected.to_vec();
        let buffers = &mut studio.buffers;
        buffers.begin_update(layers);
        buffers.pack(studio.workspace.doc(), &snapshot, layers, None);
        buffers.record_replacements(layers);
        assert_eq!(buffers.selected_dense_graph_keys, selected);
        let len = selected.len() as u32;
        assert!(
            buffers
                .dirty_ranges
                .as_chunks::<4>()
                .0
                .contains(&[53, 0, len, len])
        );
        assert_eq!(
            [
                buffers.dense_graph_key_ids[5],
                buffers.dense_graph_key_ids[11]
            ],
            flags
        );
    }
}

#[test]
fn segment_flags_round_trip_in_the_existing_six_words() {
    use dopesheet::view::{
        SegmentEndpointFlags, SegmentEndpoints, SegmentOriginFlags, VisibleCurveSegment,
    };
    let (studio, track_id) = small_studio();
    let mut snapshot = TimelineViewSnapshot::default();
    let endpoints = SegmentEndpoints {
        start: SegmentEndpointFlags(0x91),
        end: SegmentEndpointFlags(0x6e),
    };
    let origin = SegmentOriginFlags(0x0b);
    snapshot.curve_segments.push(VisibleCurveSegment::Line {
        track_id,
        color_token: 0,
        p0: [0., 1.],
        p1: [2., 3.],
        endpoints,
        origin,
    });
    let mut buffers = SnapshotBuffers::default();
    buffers.pack(studio.workspace.doc(), &snapshot, UpdatedLayers::ALL, None);
    assert_eq!(buffers.curve_data.len(), 6);
    assert_eq!(
        buffers.curve_data[3].to_le_bytes(),
        [endpoints.start.0, endpoints.end.0, origin.0, 0]
    );
}

#[cfg(feature = "demo")]
#[test]
fn hover_across_keys_clips_and_markers_keeps_static_storage_untouched() {
    let mut studio = WasmStudio::new_studio_demo(1080., 760.);
    studio.set_view_mode(0.0).unwrap();
    studio.update_snapshot().unwrap();
    let s = studio.workspace.snapshot();
    let key = s.dopesheet_keys[1];
    let clip = s.clips[2];
    let marker = s.markers[1];
    let revisions = (
        studio.static_content_revision(),
        studio.storage_revision(),
        studio.selection_revision(),
    );
    let names = studio.buffers.track_names.clone();
    let curves = studio.buffers.curve_lines.clone();
    let keys = studio.buffers.keys_xy.clone();
    for (x, y, kind, slot) in [
        (key.x_px, key.row_y_px, 1, 7usize),
        (
            clip.x0 + (clip.x1 - clip.x0) * 0.25,
            clip.row_y + clip.height / 2.,
            3,
            10,
        ),
        (marker.x0.midpoint(marker.x1), marker.row_y + 15., 5, 11),
    ] {
        let old = studio.hover_revision();
        studio.pointer_move(x, y, false, false, false).unwrap();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.buffers.hover_target.len(), 13);
        assert_eq!(studio.buffers.hover_target.first(), Some(&kind));
        assert_ne!(studio.buffers.hover_target[slot], u32::MAX);
        assert!(studio.hover_revision() > old);
        assert_eq!(
            revisions,
            (
                studio.static_content_revision(),
                studio.storage_revision(),
                studio.selection_revision()
            )
        );
        assert!(
            studio
                .dirty_ranges()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| matches!(p[0], 16 | 17 | 48..=50 | 53 | 64 | 65 | 72 | 73)),
            "{:?}",
            studio.dirty_ranges()
        );
        assert_eq!(names, studio.buffers.track_names);
        assert_eq!(curves, studio.buffers.curve_lines);
        assert_eq!(keys, studio.buffers.keys_xy);
    }
}

#[cfg(feature = "demo")]
#[test]
fn envelope_output_packs_direct_spans_and_marker_jumps_seek() {
    let mut studio = WasmStudio::new_studio_demo(1080., 640.);
    studio.update_snapshot().unwrap();
    studio.set_dense_curve_output(1.).unwrap();
    studio.update_snapshot().unwrap();
    assert!(studio.m4_spans_len() > 0);
    assert_eq!(studio.m4_points_len(), 0);
    let spans = &studio.workspace.snapshot().m4_spans;
    assert_eq!(studio.m4_spans_len(), spans.len() * 4);
    for (words, span) in studio.buffers.m4_spans.as_chunks::<4>().0.iter().zip(spans) {
        assert_eq!(*words, [span.x0, span.x1, span.min_y, span.max_y]);
    }
    studio.set_dense_curve_output(2.).unwrap();
    studio.update_snapshot().unwrap();
    assert!(studio.m4_spans_len() > 0 && studio.m4_points_len() > 0);
    studio.set_dense_curve_output(0.).unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.m4_spans_len(), 0);
    let seek = studio.playhead_seek_revision();
    assert!(studio.execute_command(7.).unwrap());
    assert_eq!(studio.playhead_tick(), seconds(4.8).0);
    assert!(studio.execute_command(6.).unwrap());
    assert_eq!(studio.playhead_tick(), seconds(2.8).0);
    assert_eq!(studio.playhead_seek_revision(), seek + 2);
}

#[test]
fn seek_counter_work_range_and_anchored_time_bar() {
    let mut empty = WasmStudio::new(800., 400.).unwrap();
    empty.update_snapshot().unwrap();
    assert_eq!(empty.schema_version(), 6);
    assert_eq!(empty.buffer_count(), 91);
    assert!(empty.time_bounds(0.).unwrap().is_none());
    let (mut studio, _) = small_studio();
    let extent = studio.time_bounds(1.).unwrap().unwrap();
    assert_eq!((extent.min, extent.max), (0, seconds(3.).0));
    let rev = studio.playhead_seek_revision();
    studio.seek(42);
    assert_eq!(studio.playhead_seek_revision(), rev + 1);
    studio.toggle_play();
    for _ in 0..3 {
        studio.step_playback(0.1).unwrap();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.transport_revisions().seek, rev + 1);
    }
    studio.set_loop_enabled(true).unwrap();
    studio.set_work_range(Some(111), Some(500)).unwrap();
    studio.stop_playback().unwrap();
    assert_eq!(studio.playhead_tick(), 111);
    studio.set_work_range(None, None).unwrap();
    studio.stop_playback().unwrap();
    assert_eq!(studio.playhead_tick(), 0);
    let (lo, hi) = (seconds(-5.).0, seconds(10.).0);
    let bar = studio.time_range_bar(lo, hi, 600., 12., 4.).unwrap();
    let x = bar[0].midpoint(bar[1]);
    assert!(
        studio
            .begin_time_range_drag(lo, hi, 600., 12., 4., 1.)
            .unwrap()
            .is_none()
    );
    let drag = studio
        .begin_time_range_drag(lo, hi, 600., 12., 4., x)
        .unwrap()
        .unwrap();
    assert!(studio.apply_time_range_drag(&drag, x + 40., 1).unwrap());
    let moved = studio.time_range_bar(lo, hi, 600., 12., 4.).unwrap();
    assert!((moved[0] - bar[0] - 40.).abs() < 0.001);
    assert!(!studio.apply_time_range_drag(&drag, x + 40., 1).unwrap());
    assert!(
        studio
            .jump_time_range_bar(lo, hi, 600., 12., 4., 0.)
            .unwrap()
    );
    let jumped = studio.time_range_bar(lo, hi, 600., 12., 4.).unwrap();
    assert!(jumped[0] < 1.0);

    // Symmetric value range bar + trough jump
    let vbar = studio.value_range_bar(-20., 20., 400., 12., 4.).unwrap();
    let vx = vbar[0].midpoint(vbar[1]);
    assert!(
        studio
            .begin_value_range_drag(-20., 20., 400., 12., 4., 0.)
            .unwrap()
            .is_none()
    );
    let vdrag = studio
        .begin_value_range_drag(-20., 20., 400., 12., 4., vx)
        .unwrap()
        .unwrap();
    assert!(
        studio
            .apply_value_range_drag(&vdrag, vx + 20., 0.1)
            .unwrap()
    );
    assert!(
        studio
            .jump_value_range_bar(-20., 20., 400., 12., 4., 0.)
            .unwrap()
    );
}

#[test]
fn schema4_partial_patch_matches_full() {
    use dopesheet::model::{Clip, ClipFades, ClipTrack, FadeCurve, FadeEnvelope};
    use dopesheet::transaction::{EditDelta, EditOp};

    let mut doc = TimelineDoc::new(DocId(401));
    // Row 0: Leading curve track
    let mut curve_top = CurveTrack::default();
    for (t, v) in [(0.0, 0.0), (1.0, 0.5), (3.0, 0.2)] {
        curve_top
            .insert_key(CurveKey::new(
                seconds(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    ..Default::default()
                },
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(curve_top)).unwrap();

    // Row 1: Middle curve track with hold spans (Interpolation::Constant) + CubicBezier
    let mut curve_mid = CurveTrack::default();
    let hold_start = curve_mid
        .insert_key(CurveKey::new(
            seconds(0.4),
            0.3,
            KeyTangent {
                interpolation: Interpolation::Constant,
                ..Default::default()
            },
        ))
        .unwrap();
    curve_mid
        .insert_key(CurveKey::new(
            seconds(1.8),
            0.9,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                ..Default::default()
            },
        ))
        .unwrap();
    curve_mid
        .insert_key(CurveKey::new(
            seconds(3.0),
            0.1,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..Default::default()
            },
        ))
        .unwrap();
    let mid_curve_track = doc.add_track(None, TrackKind::Curve(curve_mid)).unwrap();

    // Row 2: Middle dense curve track producing density_spans
    let mut dense = CurveTrack::default();
    let mut dense_mid_key = None;
    for i in 0..400 {
        let t = Tick(seconds(0.2).0 + i * (seconds(2.4).0 / 400));
        let k = dense
            .insert_key(CurveKey::new(
                t,
                ((i as f64) * 0.1).sin() * 0.4,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..Default::default()
                },
            ))
            .unwrap();
        if i == 200 {
            dense_mid_key = Some((k, t));
        }
    }
    let dense_track = doc.add_track(None, TrackKind::Curve(dense)).unwrap();

    // Row 3: Middle clip track with fade_in and fade_out
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip_a = Clip::new(
        TickRange::try_new(seconds(0.2), seconds(1.2)).unwrap(),
        Tick::ZERO,
        dopesheet::FrameRate::FPS_24,
        PayloadId(101),
    )
    .unwrap();
    clip_a
        .set_legacy_fades(seconds(0.15), seconds(0.25))
        .unwrap();
    let clip_a_id = doc.add_clip(clip_track, clip_a).unwrap();
    let mut clip_b = Clip::new(
        TickRange::try_new(seconds(1.8), seconds(1.2)).unwrap(),
        Tick::ZERO,
        dopesheet::FrameRate::FPS_24,
        PayloadId(102),
    )
    .unwrap();
    clip_b
        .set_legacy_fades(seconds(0.10), seconds(0.20))
        .unwrap();
    doc.add_clip(clip_track, clip_b).unwrap();

    // Row 4: Trailing curve track
    let mut curve_bot = CurveTrack::default();
    for (t, v) in [(0.5, -0.4), (2.5, 0.7)] {
        curve_bot
            .insert_key(CurveKey::new(
                seconds(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::Constant,
                    ..Default::default()
                },
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(curve_bot)).unwrap();

    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.resize(800.0, 560.0).unwrap();
    studio.set_view_mode(2.0).unwrap();
    studio.fit_all().unwrap();
    studio.rebuild_snapshot().unwrap();
    assert!(studio.hold_spans_len() >= 2 * studio.hold_spans_stride());
    assert_eq!(studio.clip_fades_len(), 2 * studio.clip_fades_stride());
    assert!(studio.density_spans_len() > 0);
    assert_eq!(studio.curve_key_lod_alpha_len(), 4);

    // 1. Partial edit of middle curve track (moves Constant key -> hold_span + curve_segments)
    let mut client = studio.buffers.clone_all();
    let storage_before = studio.storage_revision();
    let edit_hold = dopesheet::plan_key_field_edit(
        studio.workspace.doc(),
        mid_curve_track,
        hold_start,
        dopesheet::KeyFieldEdit::Tick(seconds(0.65)),
    )
    .unwrap();
    studio
        .workspace
        .apply_outcome(edit_hold, "Move hold start")
        .unwrap()
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.storage_revision(), storage_before);
    let patched_ids: Vec<u32> = studio
        .dirty_ranges()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|r| r[0])
        .collect();
    assert!(patched_ids.contains(&54), "expected hold_spans patch");
    assert!(patched_ids.contains(&55), "expected hold_span_data patch");
    assert!(patched_ids.contains(&9), "expected curve_lines patch");
    assert!(
        patched_ids.contains(&58),
        "expected curve_key_lod_alpha patch"
    );
    client.apply_patches_from(&studio.buffers);
    studio.rebuild_snapshot().unwrap();
    client.assert_payload_bit_eq(&studio.buffers);

    // 2. Partial edit of middle clip track's fades (fade_in + fade_out)
    let mut client = studio.buffers.clone_all();
    let storage_before = studio.storage_revision();
    let new_in = Some(FadeEnvelope {
        start: Tick::ZERO,
        duration: seconds(0.42),
        curve: FadeCurve::Exponential { exponent: 2.25 },
    });
    let new_out = Some(FadeEnvelope {
        start: seconds(0.75),
        duration: seconds(0.45),
        curve: FadeCurve::SmoothStep,
    });
    let fade_delta = EditDelta::new(
        studio.workspace.doc(),
        vec![EditOp::SetClipFades {
            clip: clip_a_id,
            fades: ClipFades {
                incoming: new_in,
                outgoing: new_out,
            },
        }],
    );
    studio
        .workspace
        .apply_edit(&fade_delta, "Adjust clip fades")
        .unwrap()
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.storage_revision(), storage_before);
    let fade_patch_ids: Vec<u32> = studio
        .dirty_ranges()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|r| r[0])
        .collect();
    assert!(fade_patch_ids.contains(&56), "expected clip_fades patch");
    assert!(
        fade_patch_ids.contains(&57),
        "expected clip_fade_data patch"
    );
    assert!(!fade_patch_ids.contains(&20), "clip_labels must not repack");
    client.apply_patches_from(&studio.buffers);
    studio.rebuild_snapshot().unwrap();
    client.assert_payload_bit_eq(&studio.buffers);
    // Verify Exponential curve kind (3) + exponent (2.25) + SmoothStep (1) encoded cleanly.
    assert_eq!(studio.buffers.clip_fade_data[0] & 1, 1);
    assert_eq!((studio.buffers.clip_fade_data[0] >> 4) & 0xF, 3);
    assert_eq!(studio.buffers.clip_fades[3], 2.25);
    assert_eq!(studio.buffers.clip_fade_data[1] & 1, 1);
    assert_eq!((studio.buffers.clip_fade_data[1] >> 4) & 0xF, 1);

    // 3. Partial edit of middle dense curve track's density_spans
    let mut client = studio.buffers.clone_all();
    let (dk, dt) = dense_mid_key.unwrap();
    let edit_dense = dopesheet::plan_key_field_edit(
        studio.workspace.doc(),
        dense_track,
        dk,
        dopesheet::KeyFieldEdit::Tick(Tick(dt.0 + 100)),
    )
    .unwrap();
    studio
        .workspace
        .apply_outcome(edit_dense, "Nudge dense key")
        .unwrap()
        .unwrap();
    studio.update_snapshot().unwrap();
    client.apply_patches_from(&studio.buffers);
    studio.rebuild_snapshot().unwrap();
    client.assert_payload_bit_eq(&studio.buffers);
}

#[test]
fn schema4_zero_alloc_hover_overlay_and_partial_edit_packing() {
    let (mut studio, track) = small_studio();
    studio.set_view_mode(2.0).unwrap();
    studio.rebuild_snapshot().unwrap();

    // Warm hover, overlay, and partial-edit buffers.
    let key = studio.workspace.snapshot().dopesheet_keys[1];
    studio
        .pointer_move(key.x_px, key.row_y_px, false, false, false)
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.hover_time_len(), 1);
    assert_eq!(studio.hover_time_data_len(), 2);

    let hover_time_ptr = studio.buffers.hover_time.as_ptr();
    let hover_data_ptr = studio.buffers.hover_time_data.as_ptr();
    let static_rev = studio.static_content_revision();
    let storage_rev = studio.storage_revision();
    let overlay_rev = studio.overlay_revision();

    // Move hover within the canvas: hover_time updates with zero reallocation and zero static/storage/overlay bumps.
    studio
        .pointer_move(key.x_px + 25.0, key.row_y_px, false, false, false)
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.buffers.hover_time.as_ptr(), hover_time_ptr);
    assert_eq!(studio.buffers.hover_time_data.as_ptr(), hover_data_ptr);
    assert_eq!(studio.static_content_revision(), static_rev);
    assert_eq!(studio.storage_revision(), storage_rev);
    assert_eq!(studio.overlay_revision(), overlay_rev);

    // Drag a key to warm ghost_keys + drag_feedback, then continue dragging with zero buffer reallocations.
    studio
        .pointer_down(key.x_px, key.row_y_px, 0.0, false, false, false)
        .unwrap();
    studio
        .pointer_move(key.x_px + 24.0, key.row_y_px, false, false, false)
        .unwrap();
    studio.update_snapshot().unwrap();
    assert!(studio.ghost_keys_len() >= studio.ghost_keys_stride());
    assert_eq!(studio.drag_feedback_len(), studio.drag_feedback_stride());
    assert_eq!(
        studio.drag_feedback_data_len(),
        studio.drag_feedback_data_stride()
    );
    assert_eq!(studio.buffers.drag_feedback_data[0], 1); // MoveKeys

    let ghost_ptr = studio.buffers.ghost_keys.as_ptr();
    let ghost_data_ptr = studio.buffers.ghost_key_data.as_ptr();
    let fb_ptr = studio.buffers.drag_feedback.as_ptr();
    let fb_data_ptr = studio.buffers.drag_feedback_data.as_ptr();
    let keys_ptr = studio.buffers.keys_xy.as_ptr();
    let curves_ptr = studio.buffers.curve_lines.as_ptr();
    let storage_before_drag = studio.storage_revision();

    studio
        .pointer_move(key.x_px + 42.0, key.row_y_px, false, false, false)
        .unwrap();
    studio.update_snapshot().unwrap();
    assert_eq!(studio.storage_revision(), storage_before_drag);
    assert_eq!(studio.buffers.ghost_keys.as_ptr(), ghost_ptr);
    assert_eq!(studio.buffers.ghost_key_data.as_ptr(), ghost_data_ptr);
    assert_eq!(studio.buffers.drag_feedback.as_ptr(), fb_ptr);
    assert_eq!(studio.buffers.drag_feedback_data.as_ptr(), fb_data_ptr);
    assert_eq!(studio.buffers.keys_xy.as_ptr(), keys_ptr);
    assert_eq!(studio.buffers.curve_lines.as_ptr(), curves_ptr);

    // Cancel with Shift+Escape (modified Escape must still cancel!).
    assert!(studio.key_down("Escape", true, false, false).unwrap());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.drag_feedback_len(), 0);
    assert_eq!(studio.ghost_keys_len(), 0);
    let _ = track;
}

#[test]
fn schema4_encodes_row_semantics_summary_collapsed_tangents_and_overlays() {
    use dopesheet::curve::{CurveModifier, TangentMode};
    use dopesheet::model::{ChannelGroup, TrackFlags};
    use dopesheet::view::{
        TangentSide, ValueSnapKind, VisibleTangentHandle, VisibleValueSnapGuide,
    };

    let mut doc = TimelineDoc::new(DocId(402));
    let grp = doc.add_track(None, TrackKind::Group).unwrap();
    let make_curve = |val: f64| {
        let mut c = CurveTrack::default();
        for (t, v) in [(0.5, val), (2.0, val + 0.25)] {
            c.insert_key(CurveKey::new(
                seconds(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Aligned,
                    in_dt: -0.2 * dopesheet::FLICKS_PER_SECOND as f64,
                    out_dt: 0.2 * dopesheet::FLICKS_PER_SECOND as f64,
                    in_dv: 0.0,
                    out_dv: 0.0,
                    flags: dopesheet::TangentFlags::WEIGHTED,
                },
            ))
            .unwrap();
        }
        c
    };
    let tx = doc
        .add_track(Some(grp), TrackKind::Curve(make_curve(0.1)))
        .unwrap();
    let ty = doc
        .add_track(Some(grp), TrackKind::Curve(make_curve(0.2)))
        .unwrap();
    let tz = doc
        .add_track(Some(grp), TrackKind::Curve(make_curve(0.3)))
        .unwrap();
    doc.add_channel_group(ChannelGroup::Vec3([tx, ty, tz]))
        .unwrap();
    // Mute grp -> children inherit muted; also add a modifier to tx.
    let mut gp = doc.track(grp).unwrap().properties().clone();
    gp.flags |= TrackFlags::MUTE;
    doc.set_track_properties(grp, gp).unwrap();
    let mod_plan = dopesheet::interaction::plan_set_curve_modifiers(
        &doc,
        tx,
        vec![CurveModifier::Stepped {
            step_ticks: Tick(1000),
            offset_ticks: Tick::ZERO,
            range: None,
        }],
    )
    .unwrap();
    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio
        .workspace
        .apply_outcome(mod_plan, "Add modifier")
        .unwrap();
    // Add an unmuted soloed sibling track to trigger solo_dimmed on non-solo unmuted tracks.
    let unmuted_a = studio
        .workspace
        .doc_mut()
        .add_track(None, TrackKind::Curve(make_curve(0.4)))
        .unwrap();
    let unmuted_b = studio
        .workspace
        .doc_mut()
        .add_track(None, TrackKind::Curve(make_curve(0.5)))
        .unwrap();
    let mut sp = studio
        .workspace
        .doc()
        .track(unmuted_a)
        .unwrap()
        .properties()
        .clone();
    sp.flags |= TrackFlags::SOLO;
    studio
        .workspace
        .doc_mut()
        .set_track_properties(unmuted_a, sp)
        .unwrap();

    studio
        .set_work_range(Some(0), Some(seconds(2.0).0))
        .unwrap();
    studio.set_loop_enabled(true).unwrap();
    studio.set_loop_enabled(false).unwrap();
    studio.fit_all().unwrap();
    studio.rebuild_snapshot().unwrap();

    // Check loop_selection (remembered while loop disabled) & work_range.
    assert_eq!(studio.loop_range_len(), 0);
    assert_eq!(studio.loop_selection_len(), 3);
    assert_eq!(studio.buffers.loop_selection[2], 0.0);
    assert_eq!(studio.work_range_len(), 2);

    // Check row flags: inherited_muted (bit 6), solo_dimmed (bit 7), has_modifiers (bit 8), channel_role (bits 12..15).
    let find_flags = |target: TrackId| {
        studio
            .buffers
            .row_data
            .as_chunks::<10>()
            .0
            .iter()
            .find(|r| r[0] == target.index() && r[1] == target.generation())
            .unwrap()[4]
    };
    let fx = find_flags(tx);
    let fy = find_flags(ty);
    let fz = find_flags(tz);
    let fb = find_flags(unmuted_b);
    assert_ne!(fx & (1 << 6), 0, "tx must inherit muted");
    assert_ne!(fx & (1 << 8), 0, "tx must have has_modifiers");
    assert_eq!((fx >> 12) & 0xF, 1, "tx AxisX");
    assert_eq!((fy >> 12) & 0xF, 2, "ty AxisY");
    assert_eq!((fz >> 12) & 0xF, 3, "tz AxisZ");
    assert_ne!(fb & (1 << 7), 0, "unmuted_b must be solo_dimmed");

    // Collapse group -> summary_data word 5 bit 0 == 1.
    studio
        .toggle_collapsed(grp.index().into(), grp.generation().into())
        .unwrap();
    studio.update_snapshot().unwrap();
    assert!(
        studio
            .buffers
            .summary_data
            .as_chunks::<6>()
            .0
            .iter()
            .any(|s| s[5] & 1 == 1)
    );

    // Verify all 5 TangentMode values & value_snap_guide pack cleanly.
    let mut snap = TimelineViewSnapshot::default();
    for (idx, mode) in [
        TangentMode::AutoClamped,
        TangentMode::Auto,
        TangentMode::Vector,
        TangentMode::Aligned,
        TangentMode::Free,
    ]
    .into_iter()
    .enumerate()
    {
        snap.interaction.tangent_handles.push(VisibleTangentHandle {
            track_id: tx,
            key_id: KeyId::from_raw(idx as u32, 1),
            side: TangentSide::Outgoing,
            tangent_mode: mode,
            flags: dopesheet::TangentHandleFlags::new(idx == 0, idx == 1, false),
            knot_px: [10.0, 20.0],
            handle_px: [30.0, 40.0],
        });
    }
    snap.value_snap_guide_px = Some(VisibleValueSnapGuide {
        value: 0.75,
        y_px: 128.5,
        kind: ValueSnapKind::Grid,
    });
    let mut bufs = SnapshotBuffers::default();
    bufs.pack(studio.workspace.doc(), &snap, UpdatedLayers::ALL, None);
    for (idx, rec) in bufs.tangent_data.as_chunks::<6>().0.iter().enumerate() {
        assert_eq!((rec[5] >> 4) & 0xF, idx as u32);
    }
    assert_eq!(bufs.value_snap_guide, [128.5, 0.75, 0.0]);
}

#[test]
fn schema4_wheel_granularity_advance_view_modes_and_palette_json() {
    let (mut studio, _) = small_studio();
    studio.set_view_mode(2.0).unwrap();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.repaint_hint_code(), 0);
    assert_eq!(studio.repaint_after_ms(), 0);

    // Line-granularity Ctrl+wheel starts smooth ViewportAnimator -> Continuous repaint hint.
    assert!(
        studio
            .pointer_wheel(300.0, 200.0, 0.0, -3.0, false, true, false, Some(1.0))
            .unwrap()
    );
    assert_eq!(studio.repaint_hint_code(), 1);
    let mut settled = false;
    for _ in 0..40 {
        let out = studio.advance_view(0.05).unwrap();
        if out.repaint_hint == 0 {
            settled = true;
            break;
        }
    }
    assert!(settled, "smooth wheel zoom must converge to Idle");

    // Reduced motion snaps Line-granularity wheel immediately in 0ms (remains Idle).
    studio.set_reduced_motion(true);
    assert!(studio.reduced_motion());
    assert!(
        studio
            .pointer_wheel(300.0, 200.0, 0.0, -3.0, false, true, false, Some(1.0))
            .unwrap()
    );
    assert_eq!(studio.repaint_hint_code(), 0);
    assert!(
        studio
            .pointer_wheel(300.0, 200.0, 0.0, -1.0, false, true, false, Some(9.0))
            .is_err()
    );

    // Follow, tool, and retime pivot modes round-trip and reject out-of-range codes.
    for m in 0..=2 {
        studio.set_follow_mode(f64::from(m)).unwrap();
        assert_eq!(studio.follow_mode(), m);
        studio.set_retime_pivot_mode(f64::from(m), None).unwrap();
        assert_eq!(studio.retime_pivot_mode(), m);
    }
    studio
        .set_retime_pivot_mode(3.0, Some(seconds(1.5).0))
        .unwrap();
    assert_eq!(studio.retime_pivot_mode(), 3);
    assert_eq!(studio.retime_pivot_custom_tick(), Some(seconds(1.5).0));
    assert!(studio.set_follow_mode(3.0).is_err());
    assert!(studio.set_retime_pivot_mode(4.0, None).is_err());
    for m in 0..=6 {
        studio.set_tool_mode(f64::from(m)).unwrap();
        assert_eq!(studio.tool_mode(), m);
    }
    assert!(studio.set_tool_mode(7.0).is_err());

    // Key repeat SSOT matches dopesheet::studio::key_allows_repeat.
    assert!(studio.key_allows_repeat("ArrowRight"));
    assert!(studio.key_allows_repeat("Equal"));
    assert!(!studio.key_allows_repeat("Space"));
    assert!(!studio.key_allows_repeat("Escape"));
    assert!(!studio.key_allows_repeat("KeyZ"));

    // advance_frame advances playback and reports Continuous while playing.
    studio.toggle_play();
    let frame = studio.advance_frame(0.1).unwrap();
    assert!(frame.needs_redraw);
    assert!(frame.needs_tick);
    assert_eq!(frame.repaint_hint, 1);
    studio.toggle_play();
    let idle = studio.advance_frame(0.016).unwrap();
    assert_eq!(idle.repaint_hint, 0);

    // All 3 TimelinePalette presets serialize valid JSON containing split playhead/selection & 5 tangents.
    for preset in [0.0, 1.0, 2.0] {
        let json = studio.palette_json(preset).unwrap();
        assert!(json.starts_with('{') && json.ends_with('}'));
        assert!(json.contains("\"playhead\":"));
        assert!(json.contains("\"selection\":"));
        assert!(json.contains("\"tangent_colors\":["));
        assert!(json.contains("\"axis_colors\":["));
        assert!(json.contains("\"curve_colors\":["));
    }
    assert!(studio.palette_json(3.0).is_err());
}

#[test]
fn playback_with_concurrent_hover_time_move_preserves_hover_time_patch_and_transport_cap_gates_hint()
 {
    let (mut studio, _) = small_studio();
    studio.set_view_mode(2.0).unwrap();
    studio.rebuild_snapshot().unwrap();

    // Start playback and move pointer over empty canvas so hover_time updates in the same frame.
    studio.toggle_play();
    let _ = studio.pointer_move(240.0, 200.0, false, false, false);
    let _ = studio.update_snapshot().unwrap();
    assert_eq!(studio.buffers.hover_time, [240.0]);

    // Advance playback AND move pointer to a new X on empty canvas before update_snapshot().
    let _ = studio.advance_frame(0.05).unwrap();
    let _ = studio.pointer_move(360.0, 200.0, false, false, false);
    let _ = studio.update_snapshot().unwrap();
    assert_eq!(
        studio.buffers.hover_time,
        [360.0],
        "Playhead-only fast path must not drop concurrent hover_time buffer patches"
    );

    // Revoking TRANSPORT while playing must not leave repaint_hint stuck on Continuous.
    assert_eq!(studio.repaint_hint_code(), 1);
    studio
        .workspace
        .set_edit_capabilities(dopesheet::interaction::EditCapabilities::SELECTION)
        .unwrap();
    assert_eq!(studio.repaint_hint_code(), 0);
    let frame = studio.advance_frame(0.016).unwrap();
    assert_eq!(frame.repaint_hint, 0);
    assert!(!frame.needs_tick);
}

// ============================================================================
// Schema 5 Oracle, Zero-Alloc, and Studio Panel Bridge Tests
// ============================================================================

#[cfg(all(feature = "demo", feature = "nle"))]
fn assert_patch_oracle(studio: &mut WasmStudio, retained: &mut SnapshotBuffers, label: &str) {
    studio.update_snapshot().unwrap();
    retained.apply_patches_from(&studio.buffers);
    let patched = retained.clone_all();
    studio.rebuild_snapshot().unwrap();
    patched.assert_payload_bit_eq(&studio.buffers);
    *retained = studio.buffers.clone_all();
    let _ = label;
}

#[test]
fn schema5_buffer_registry_bit_packing_and_palette_ssot() {
    use dopesheet::model::KeyframeType;
    use dopesheet::studio::TimelinePalette;
    use dopesheet::view::{
        HoverTarget, TangentHandleFlags, TangentSide, VisibleGraphKey, VisibleTangentHandle,
    };

    let (studio, track) = small_studio();
    assert_eq!(studio.schema_version(), 6);
    assert_eq!(studio.buffer_count(), 91);
    for id in 0..91 {
        assert!(
            studio.buffer_name(f64::from(id)).is_some(),
            "missing buffer_name for id {id}"
        );
    }
    assert!(studio.buffer_name(91.0).is_none());
    assert_eq!(
        studio.buffer_name(88.0).as_deref(),
        Some("secondary_ruler_ticks")
    );
    assert_eq!(
        studio.buffer_name(89.0).as_deref(),
        Some("secondary_ruler_data")
    );
    assert_eq!(
        studio.buffer_name(90.0).as_deref(),
        Some("secondary_ruler_labels")
    );

    // Palette JSON delegates directly to `TimelinePalette::to_json_string()` with zero drift.
    assert_eq!(
        studio.palette_json(0.0).unwrap(),
        TimelinePalette::dark_studio().to_json_string()
    );
    assert_eq!(
        studio.palette_json(1.0).unwrap(),
        TimelinePalette::light_studio().to_json_string()
    );
    assert_eq!(
        studio.palette_json(2.0).unwrap(),
        TimelinePalette::high_contrast().to_json_string()
    );

    // Verify `pack_controls` preserves KeyframeType bits 8..=10 via `|=` and encodes `weighted` bit 2.
    let mut snap = TimelineViewSnapshot::default();
    let key_id = KeyId::from_raw(7, 2);
    snap.interaction.dense_graph_keys.push(VisibleGraphKey {
        track_id: track,
        key_id,
        tick: seconds(1.0),
        value: 0.5,
        position_px: [100.0, 80.0],
        interpolation: Interpolation::CubicBezier,
        key_type: KeyframeType::Extreme,
    });
    snap.interaction.selected_dense_graph_keys.push(0);
    snap.interaction.hovered = Some(HoverTarget::Key {
        track_id: track,
        key_id,
    });
    snap.interaction.tangent_handles.push(VisibleTangentHandle {
        track_id: track,
        key_id,
        side: TangentSide::Outgoing,
        tangent_mode: dopesheet::curve::TangentMode::Free,
        flags: TangentHandleFlags::new(true, true, true),
        knot_px: [100.0, 80.0],
        handle_px: [140.0, 60.0],
    });
    let mut bufs = SnapshotBuffers::default();
    bufs.pack(studio.workspace.doc(), &snap, UpdatedLayers::ALL, None);
    let dense_flags = bufs.dense_graph_key_ids[5];
    assert_eq!(
        dense_flags & 0b11,
        0b11,
        "selected + hovered bits preserved"
    );
    assert_eq!(
        (dense_flags >> 8) & 0x7,
        u32::from(KeyframeType::Extreme.as_u8()),
        "KeyframeType bits 8..=10 must survive pack_controls via |="
    );
    let tan_flags = bufs.tangent_data[5];
    assert_eq!(tan_flags & 1, 1, "tangent selected bit 0");
    assert_eq!((tan_flags >> 1) & 1, 1, "tangent hovered bit 1");
    assert_eq!((tan_flags >> 2) & 1, 1, "tangent weighted bit 2");
    assert_eq!((tan_flags >> 4) & 0xF, 4, "tangent Free mode");

    // Verify hover_target encodes kind 10 = MarkerEdge (with is_end) and kind 12 = ClipWarpKey.
    snap.interaction.hovered = Some(HoverTarget::MarkerEdge {
        track_id: track,
        marker_id: dopesheet::MarkerId::from_raw(3, 1),
        is_end: true,
    });
    bufs.clear();
    bufs.pack(studio.workspace.doc(), &snap, UpdatedLayers::ALL, None);
    assert_eq!(bufs.hover_target[0], 10);
    assert_eq!(bufs.hover_target[5], 1);

    snap.interaction.hovered = Some(HoverTarget::ClipWarpKey {
        track_id: track,
        clip_id: ClipId::from_raw(5, 1),
        warp_track_id: track,
        key_id,
    });
    bufs.clear();
    bufs.pack(studio.workspace.doc(), &snap, UpdatedLayers::ALL, None);
    assert_eq!(bufs.hover_target[0], 12);

    // Verify drag_feedback_data stride 11 preserves full i64 ticks + ClipEditKind + secondary_duration + source_in.
    let large_delta: i64 = (1_i64 << 52) + 99;
    let large_dur: i64 = (1_i64 << 51) + 77;
    let large_sec: i64 = (1_i64 << 50) + 55;
    let large_src: i64 = -((1_i64 << 49) + 33);
    let fb = dopesheet::interaction::ActiveDragFeedback {
        anchor_px: [200.0, 120.0],
        kind: dopesheet::interaction::DragFeedbackKind::Clip {
            action: dopesheet::interaction::ClipEditKind::Slip,
            delta_ticks: i128::from(large_delta),
            duration: Tick(large_dur),
            secondary_duration: Some(Tick(large_sec)),
            source_in: Some(Tick(large_src)),
            feasibility: dopesheet::nle::EditFeasibility {
                contiguous_delta_range: (0, 0),
                min_blocker: None,
                max_blocker: None,
            },
            clamped_min: false,
            clamped_max: true,
        },
    };
    bufs.clear();
    bufs.pack(studio.workspace.doc(), &snap, UpdatedLayers::ALL, Some(fb));
    assert_eq!(bufs.drag_feedback_data.len(), 11);
    assert_eq!(bufs.drag_feedback_data[0], 10);
    assert_eq!(bufs.drag_feedback_data[1] & (1 << 1), 1 << 1); // clamped_max
    assert_eq!(bufs.drag_feedback_data[1] & (1 << 4), 1 << 4); // has secondary_duration
    assert_eq!(bufs.drag_feedback_data[1] & (1 << 5), 1 << 5); // has source_in
    assert_eq!(signed_words(&bufs.drag_feedback_data[2..4]), large_delta);
    assert_eq!(signed_words(&bufs.drag_feedback_data[4..6]), large_dur);
    assert_eq!(signed_words(&bufs.drag_feedback_data[6..8]), large_sec);
    assert_eq!(signed_words(&bufs.drag_feedback_data[8..10]), large_src);
    assert_eq!(bufs.drag_feedback_data[10], 4); // ClipEditKind::Slip
}

#[cfg(all(feature = "demo", feature = "nle"))]
#[test]
fn schema5_partial_patch_matches_full() {
    let mut studio = WasmStudio::new_studio_demo(1200.0, 820.0);
    studio.rebuild_snapshot().unwrap();
    let mut retained = studio.buffers.clone_all();

    // 1. Lightweight Styles pass (Off <-> DimUnpinned): ONLY buffer 84 (`curve_flags`) patched!
    let pos_x = studio.modifier_track.unwrap();
    assert!(
        studio
            .toggle_pin_curve(pos_x.index().into(), pos_x.generation().into())
            .unwrap()
    );
    assert_patch_oracle(&mut studio, &mut retained, "pin_curve");

    let static_before = studio.static_content_revision();
    let storage_before = studio.storage_revision();
    assert!(studio.apply_toolbar_action(4.0, 2.0).unwrap()); // DimUnpinned
    studio.update_snapshot().unwrap();
    let patched_ids: Vec<u32> = studio
        .dirty_ranges()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|r| r[0])
        .collect();
    assert!(
        patched_ids.contains(&84),
        "DimUnpinned must patch curve_flags (84): {patched_ids:?}"
    );
    assert!(
        !patched_ids.contains(&9) && !patched_ids.contains(&10) && !patched_ids.contains(&51),
        "Off -> DimUnpinned must not repack curve geometry: {patched_ids:?}"
    );
    assert_eq!(studio.storage_revision(), storage_before);
    let _ = static_before;
    retained.apply_patches_from(&studio.buffers);
    let after_styles = retained.clone_all();
    studio.rebuild_snapshot().unwrap();
    after_styles.assert_payload_bit_eq(&studio.buffers);
    retained = studio.buffers.clone_all();

    // Switch DimUnpinned -> Off.
    assert!(studio.apply_toolbar_action(4.0, 0.0).unwrap());
    assert_patch_oracle(&mut studio, &mut retained, "isolation_off");

    // 2. Ghost reference curve capture / toggle / clear (`70..=71`, zero static/storage bump).
    assert!(studio.apply_toolbar_action(5.0, 0.0).unwrap()); // CaptureGhosts
    assert_patch_oracle(&mut studio, &mut retained, "ghost_capture");
    assert!(studio.ghost_curve_segments_len() > 0);
    let s_rev = studio.static_content_revision();
    let st_rev = studio.storage_revision();
    assert!(studio.apply_toolbar_action(6.0, 0.0).unwrap()); // ToggleGhosts off
    studio.update_snapshot().unwrap();
    assert_eq!(studio.ghost_curve_segments_len(), 0);
    assert_eq!(studio.static_content_revision(), s_rev);
    assert_eq!(studio.storage_revision(), st_rev);
    retained.apply_patches_from(&studio.buffers);
    let ghost_off = retained.clone_all();
    studio.rebuild_snapshot().unwrap();
    ghost_off.assert_payload_bit_eq(&studio.buffers);
    retained = studio.buffers.clone_all();
    assert!(studio.apply_toolbar_action(7.0, 0.0).unwrap()); // ClearGhosts
    assert_patch_oracle(&mut studio, &mut retained, "ghost_clear");

    // 3. Quat GraphSeriesKind (XYZW vs AngularVelocityDeg) + quat_discontinuities (`80..=81`).
    assert!(studio.quat_discontinuities_len() > 0);
    assert!(
        studio
            .buffers
            .curve_data
            .as_chunks::<6>()
            .0
            .iter()
            .any(|rec| {
                let kind = rec[3].to_le_bytes()[3];
                (1..=4).contains(&kind)
            }),
        "Quat XYZW series_kind must be packed in curve_data[3] byte 3"
    );
    assert!(studio.apply_toolbar_action(3.0, 1.0).unwrap()); // AngularVelocityDeg
    assert_patch_oracle(&mut studio, &mut retained, "quat_velocity");
    assert!(
        studio
            .buffers
            .curve_data
            .as_chunks::<6>()
            .0
            .iter()
            .any(|rec| rec[3].to_le_bytes()[3] == 5),
        "QuatAngularVelocity (5) must be packed in curve_data[3] byte 3"
    );
    assert!(studio.apply_toolbar_action(3.0, 0.0).unwrap());
    assert_patch_oracle(&mut studio, &mut retained, "quat_xyzw");

    // 4. DopeSheet view: color_strips (74..=76), discrete_bands (77..=79), ruler_markers (82..=83),
    //    clip_warp_points (86..=87), Razor hover (72..=73 + kind 11), and Ripple GhostOverlay (68..=69).
    studio.set_view_mode(0.0).unwrap();
    assert_patch_oracle(&mut studio, &mut retained, "sheet_mode");
    assert!(studio.color_strips_len() > 0);
    assert!(studio.color_stops_len() > 0);
    assert!(studio.discrete_bands_len() > 0);
    assert!(studio.discrete_labels_len() > 0);
    assert!(studio.ruler_markers_len() > 0);
    assert!(studio.ruler_marker_labels_len() > 0);
    assert!(studio.clip_warp_points_len() > 0);

    // Toggle clip warp overlay off -> buffers 86..=87 clear cleanly.
    assert!(studio.apply_toolbar_action(8.0, 0.0).unwrap());
    assert_patch_oracle(&mut studio, &mut retained, "clip_warp_off");
    assert_eq!(studio.clip_warp_points_len(), 0);
    assert!(studio.apply_toolbar_action(8.0, 0.0).unwrap());
    assert_patch_oracle(&mut studio, &mut retained, "clip_warp_on");
    assert!(studio.clip_warp_points_len() > 0);

    // Razor hover over a clip populates buffers 72..=73 + hover_target kind 11.
    let clip = studio.workspace.snapshot().clips[0];
    studio.set_tool_mode(4.0).unwrap(); // Razor
    studio
        .pointer_move(
            clip.x0.midpoint(clip.x1),
            clip.row_y + clip.height * 0.5,
            false,
            false,
            false,
        )
        .unwrap();
    assert_patch_oracle(&mut studio, &mut retained, "razor_hover");
    assert_eq!(studio.razor_guide_len(), 3);
    assert_eq!(studio.razor_guide_data_len(), 7);
    assert_eq!(studio.buffers.hover_target[0], 11);

    // Leaving Razor tool clears razor_guide cleanly!
    studio.set_tool_mode(0.0).unwrap();
    assert_patch_oracle(&mut studio, &mut retained, "leave_razor");
    assert_eq!(studio.razor_guide_len(), 0);
    assert_eq!(studio.razor_guide_data_len(), 0);

    // Ripple GhostOverlay mode populates ripple_ghosts (68..=69) during ripple drag!
    studio.set_ripple_preview_mode(0.0).unwrap();
    assert_eq!(studio.ripple_preview_mode(), 0);
    studio.set_tool_mode(3.0).unwrap(); // Ripple
    let left_clip = studio.workspace.snapshot().clips[0];
    let edge_x = left_clip.x1;
    let clip_y = left_clip.row_y + left_clip.height * 0.5;
    assert!(
        studio
            .pointer_down(edge_x, clip_y, 0.0, false, false, false)
            .unwrap()
    );
    assert!(
        studio
            .pointer_move(edge_x + 40.0, clip_y, false, false, false)
            .unwrap()
    );
    assert_patch_oracle(&mut studio, &mut retained, "ripple_ghost_overlay");
    assert!(studio.ripple_ghosts_len() > 0);
    assert!(studio.ripple_ghost_data_len() > 0);
    assert!(studio.cancel_interaction().unwrap());
    assert_patch_oracle(&mut studio, &mut retained, "ripple_cancel");
    assert_eq!(studio.ripple_ghosts_len(), 0);
    studio.set_tool_mode(0.0).unwrap();

    // 5. UTF-8 search name_match_start/end in row_data stride 10.
    studio
        .set_filter_chips(0.0, false, -1.0, "Tint", None, None)
        .unwrap();
    assert_patch_oracle(&mut studio, &mut retained, "search_tint");
    assert!(
        studio
            .buffers
            .row_data
            .as_chunks::<10>()
            .0
            .iter()
            .any(|r| r[8] != u32::MAX && r[9] > r[8]),
        "row_data stride 10 must carry UTF-8 name_match offsets"
    );
    studio
        .set_filter_chips(0.0, false, -1.0, "", None, None)
        .unwrap();
    assert_patch_oracle(&mut studio, &mut retained, "clear_filter");

    // 6. SubSequence drill-in populates overlay_ranges (85) context_range & pops cleanly.
    let subseq_clip = studio.workspace.snapshot().clips[1];
    assert!(
        studio
            .drill_into_clip(
                subseq_clip.track_id.index().into(),
                subseq_clip.track_id.generation().into(),
                subseq_clip.clip_id.index().into(),
                subseq_clip.clip_id.generation().into(),
            )
            .unwrap()
    );
    studio.rebuild_snapshot().unwrap();
    let bc = studio.breadcrumb_json();
    assert!(bc.contains("\"is_nested\":true"));
    assert!(bc.contains("Hero Stunt SubSeq"));
    assert_eq!(studio.overlay_ranges_len(), 6);
    assert_eq!(studio.buffers.overlay_ranges[0], 1.0); // has_context
    assert!(studio.pop_subsequence().unwrap());
    studio.rebuild_snapshot().unwrap();
    assert!(studio.breadcrumb_json().contains("\"is_nested\":false"));
}

#[cfg(feature = "demo")]
#[test]
fn schema5_steady_state_pack_zero_alloc() {
    let mut studio = WasmStudio::new_studio_demo(1200.0, 820.0);
    let pos_x = studio.modifier_track.unwrap();
    studio
        .toggle_pin_curve(pos_x.index().into(), pos_x.generation().into())
        .unwrap();
    studio.apply_toolbar_action(5.0, 0.0).unwrap(); // CaptureGhosts
    studio.rebuild_snapshot().unwrap();

    // Warm styles & hover & ghost buffers so capacities are steady-state.
    studio.apply_toolbar_action(4.0, 2.0).unwrap(); // DimUnpinned
    studio.update_snapshot().unwrap();
    studio.apply_toolbar_action(4.0, 0.0).unwrap(); // Off
    studio.update_snapshot().unwrap();
    studio
        .pointer_move(300.0, 200.0, false, false, false)
        .unwrap();
    studio.update_snapshot().unwrap();

    // Capture pointers of hot buffers; verify steady-state updates never reallocate!
    let curve_flags_ptr = studio.buffers.curve_flags.as_ptr();
    let curve_flags_cap = studio.buffers.curve_flags.capacity();
    let ghost_seg_ptr = studio.buffers.ghost_curve_segments.as_ptr();
    let ghost_seg_cap = studio.buffers.ghost_curve_segments.capacity();
    let hover_ptr = studio.buffers.hover_time.as_ptr();
    let playhead_ptr = studio.buffers.playhead_x.as_ptr();
    let dirty_ptr = studio.buffers.dirty_ranges.as_ptr();

    // 1. Steady-state playback step -> 0 patches, zero reallocations.
    studio.toggle_play();
    for _ in 0..10 {
        studio.advance_frame(1.0 / 60.0).unwrap();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.dirty_ranges_len(), 0);
    }
    assert_eq!(studio.buffers.playhead_x.as_ptr(), playhead_ptr);
    assert_eq!(studio.buffers.dirty_ranges.as_ptr(), dirty_ptr);
    studio.toggle_play();

    // 2. Steady-state Off <-> DimUnpinned styles pass -> zero reallocations, only buffer 84 dirty.
    for mode in [2.0, 0.0, 2.0, 0.0] {
        studio.apply_toolbar_action(4.0, mode).unwrap();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.buffers.curve_flags.as_ptr(), curve_flags_ptr);
        assert_eq!(studio.buffers.curve_flags.capacity(), curve_flags_cap);
    }

    // 3. Steady-state Ghost toggle off/on -> zero reallocations.
    for _ in 0..4 {
        studio.apply_toolbar_action(6.0, 0.0).unwrap();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.buffers.ghost_curve_segments.as_ptr(), ghost_seg_ptr);
        assert_eq!(
            studio.buffers.ghost_curve_segments.capacity(),
            ghost_seg_cap
        );
    }

    // 4. Steady-state hover move -> zero reallocations.
    for x in [320.0, 360.0, 410.0] {
        studio.pointer_move(x, 200.0, false, false, false).unwrap();
        studio.update_snapshot().unwrap();
        assert_eq!(studio.buffers.hover_time.as_ptr(), hover_ptr);
    }
}

#[test]
fn schema5_resize_preserves_y_axis_mode_and_studio_panel_bridges() {
    let (mut studio, track) = small_studio();
    // P2-13: resize in Split mode MUST preserve YAxisMode (Normalized & GroupedByUnit).
    studio.set_view_mode(2.0).unwrap();
    studio.set_y_axis_mode(1.0).unwrap();
    assert_eq!(studio.y_axis_mode(), 1);
    studio.resize(960.0, 540.0).unwrap();
    assert_eq!(studio.y_axis_mode(), 1, "resize must preserve Normalized");
    studio.set_y_axis_mode(2.0).unwrap();
    studio.resize(1280.0, 720.0).unwrap();
    assert_eq!(
        studio.y_axis_mode(),
        2,
        "resize must preserve GroupedByUnit"
    );

    // Outliner inline rename validates DocumentStamp token, clears state on failure, and commits cleanly with Undo.
    studio.rebuild_snapshot().unwrap();
    let outliner = studio.outliner_json();
    let token = extract_json_str(&outliner, "stamp_token").unwrap();
    assert!(
        studio
            .begin_rename(track.index().into(), track.generation().into())
            .unwrap()
    );
    assert!(studio.commit_rename("0:0:0", "Bad").is_err());
    // Failed commit must clear inline_rename so Tab focus is never trapped!
    assert!(
        studio.outliner_json().contains("\"active\":false"),
        "failed commit_rename must clear inline_rename state"
    );
    assert_eq!(studio.focus_tab(false, false, false), 4);
    studio.set_focus_region(3.0).unwrap();

    assert!(
        studio
            .begin_rename(track.index().into(), track.generation().into())
            .unwrap()
    );
    assert!(studio.commit_rename(&token, "Renamed \"Track\"").unwrap());
    assert_eq!(
        studio
            .workspace
            .doc()
            .track(track)
            .unwrap()
            .properties()
            .name,
        "Renamed \"Track\""
    );
    // Select the renamed track and verify exact JSON escaping of embedded quotes!
    studio
        .select_track(
            track.index().into(),
            track.generation().into(),
            false,
            false,
        )
        .unwrap();
    let insp = studio.inspector_json();
    assert!(
        insp.contains("\"name\":\"Renamed \\\"Track\\\"\""),
        "inspector_json must contain exact escaped renamed track name: {insp}"
    );

    // History panel & validated jump_history reject stale tokens.
    let hist = studio.history_json(Some(32.0));
    let jump_token = extract_json_str(&hist, "jump_stamp_token").unwrap();
    assert!(studio.jump_history("0:0:0:0", 0.0).is_err());
    assert!(studio.jump_history(&jump_token, 0.0).unwrap());
    assert_eq!(
        studio
            .workspace
            .doc()
            .track(track)
            .unwrap()
            .properties()
            .name,
        "Move"
    );

    // Viewport bars JSON geometry & pointer handlers work cleanly.
    let tbar = studio.time_bar_geometry_json(400.0, 20.0, 6.0).unwrap();
    assert!(tbar.contains("\"thumb_start_px\":"));
    let vbar = studio.value_bar_geometry_json(200.0, 20.0, 6.0).unwrap();
    assert!(vbar.contains("\"interactive\":"));
    assert!(studio.time_bar_double_click().is_ok());
    assert!(studio.value_bar_double_click().is_ok());

    // Focus ring Tab traversal.
    assert_eq!(studio.focus_region(), 3); // TimelineCanvas
    assert_eq!(studio.focus_tab(false, false, false), 4); // Inspector
    assert_eq!(studio.focus_tab(false, true, false), -1); // Blocked by active text input
    assert_eq!(studio.focus_tab(true, false, false), 3); // Back to TimelineCanvas

    // Context menu JSON + stale stamp rejection.
    let menu = studio.context_menu_json(100.0, 100.0).unwrap();
    assert!(menu.contains("\"entries\":["));
    assert!(studio.execute_context_action("0:0:0", 0.0, 0.0).is_err());
    studio.close_context_menu();
}

#[cfg(feature = "demo")]
#[test]
fn host_managed_compound_edit_survives_update_snapshot_and_cancels_on_transitions() {
    let mut studio = WasmStudio::new_studio_demo(1200.0, 820.0);
    studio.rebuild_snapshot().unwrap();

    // Pos.X is already selected in the demo and belongs to the Vec3 channel group.
    let pos_x = studio.modifier_track.unwrap();
    let orig_val = studio.workspace.doc().curve_track(pos_x).unwrap().values()[1];
    let insp = studio.inspector_json();
    let stamp = extract_json_str(&insp, "stamp_token").unwrap();
    let group_index = extract_json_u32(&insp, "group_index").unwrap();
    let group_gen = extract_json_u32(&insp, "group_gen").unwrap();

    // 1. Cross-frame begin -> update -> update_snapshot -> commit creates 1 Undo entry.
    assert!(
        studio
            .begin_compound_edit(&stamp, f64::from(group_index), f64::from(group_gen))
            .unwrap()
    );
    assert!(
        studio
            .inspector_json()
            .contains("\"compound_edit_active\":true")
    );
    assert!(
        studio
            .update_compound_edit(&[1.42, 0.52, -0.1], 1.0)
            .unwrap()
    );
    // Live preview survives update_snapshot without cancelling or losing the preview lease!
    studio.update_snapshot().unwrap();
    assert!(
        studio
            .inspector_json()
            .contains("\"compound_edit_active\":true")
    );
    assert!(studio.workspace.doc().active_preview_stamp().is_some());
    assert!(studio.commit_compound_edit().unwrap());
    assert!(
        studio
            .inspector_json()
            .contains("\"compound_edit_active\":false")
    );
    assert!((studio.workspace.doc().curve_track(pos_x).unwrap().values()[1] - 1.42).abs() < 1e-9);
    assert_eq!(studio.workspace.history().current_position(), 1);
    assert!(studio.undo().unwrap());
    assert!(
        (studio.workspace.doc().curve_track(pos_x).unwrap().values()[1] - orig_val).abs() < 1e-9
    );
    assert!(!studio.workspace.can_undo());

    // 2. cancel_interaction cancels active compound edit cleanly.
    let stamp2 = extract_json_str(&studio.inspector_json(), "stamp_token").unwrap();
    assert!(
        studio
            .begin_compound_edit(&stamp2, f64::from(group_index), f64::from(group_gen))
            .unwrap()
    );
    assert!(
        studio
            .update_compound_edit(&[0.99, 0.52, -0.1], 1.0)
            .unwrap()
    );
    assert!(studio.cancel_interaction().unwrap());
    assert!(
        studio
            .inspector_json()
            .contains("\"compound_edit_active\":false")
    );
    assert!(studio.workspace.doc().active_preview_stamp().is_none());

    // 3. Switching sequence (drill_into_clip) cancels active compound edit before switching.
    let stamp3 = extract_json_str(&studio.inspector_json(), "stamp_token").unwrap();
    assert!(
        studio
            .begin_compound_edit(&stamp3, f64::from(group_index), f64::from(group_gen))
            .unwrap()
    );
    studio.set_view_mode(0.0).unwrap();
    studio.rebuild_snapshot().unwrap();
    let subseq_clip = studio.workspace.snapshot().clips[1];
    assert!(
        studio
            .drill_into_clip(
                subseq_clip.track_id.index().into(),
                subseq_clip.track_id.generation().into(),
                subseq_clip.clip_id.index().into(),
                subseq_clip.clip_id.generation().into(),
            )
            .unwrap()
    );
    // Child doc loop range uses child bounds (0..4.5s), NOT parent demo_loop (0.85..8.75s)!
    studio.set_loop_enabled(true).unwrap();
    let child_loop = studio.workspace.session().loop_selection().unwrap();
    assert_eq!(child_loop.start(), Tick::ZERO);
    assert_eq!(child_loop.duration(), seconds(4.5));
    assert!(studio.pop_subsequence().unwrap());

    // 4. execute_command and undo cancel active compound edit cleanly.
    let stamp4 = extract_json_str(&studio.inspector_json(), "stamp_token").unwrap();
    assert!(
        studio
            .begin_compound_edit(&stamp4, f64::from(group_index), f64::from(group_gen))
            .unwrap()
    );
    assert!(studio.execute_command(0.0).unwrap()); // SelectAll
    assert!(
        studio
            .inspector_json()
            .contains("\"compound_edit_active\":false")
    );
}

#[cfg(all(feature = "demo", feature = "nle"))]
#[test]
fn edit_capabilities_and_stamps_gate_all_panel_mutations() {
    use dopesheet::model::{ChannelGroup, TrackKind};

    let mut studio = WasmStudio::new_studio_demo(1200.0, 820.0);
    studio.set_view_mode(0.0).unwrap();
    studio.rebuild_snapshot().unwrap();

    // Locate all track & entity handles from the demo document.
    let doc = studio.workspace.doc();
    let pos_x = studio.modifier_track.unwrap();
    let pos_x_key = doc.curve_track(pos_x).unwrap().dense_to_key()[1];
    let vec3_gid = doc
        .channel_groups_for_track(pos_x)
        .next()
        .map(|(id, _)| id)
        .unwrap();
    let (euler_gid, euler_track) = doc
        .channel_groups()
        .find_map(|(id, g)| match *g {
            ChannelGroup::Euler { tracks, .. } => Some((id, tracks[0])),
            _ => None,
        })
        .unwrap();
    let quat_track = doc
        .tracks()
        .find_map(|(id, e)| matches!(e.kind(), TrackKind::Quat(_)).then_some(id))
        .unwrap();
    let (disc_track, disc_key) = doc
        .tracks()
        .find_map(|(id, e)| match e.kind() {
            TrackKind::Discrete(d) => Some((id, d.dense_to_key()[0])),
            _ => None,
        })
        .unwrap();
    let (marker_track, marker_id) = doc
        .tracks()
        .find_map(|(id, e)| match e.kind() {
            TrackKind::Marker(m) => Some((id, m.markers()[0])),
            _ => None,
        })
        .unwrap();
    let non_warp_clip = doc
        .tracks()
        .find_map(|(_, e)| match e.kind() {
            TrackKind::Clip(c) => c.clips().first().copied(),
            _ => None,
        })
        .unwrap();

    // Make one valid edit so history has a position to jump back to.
    let init_stamp = extract_json_str(&studio.outliner_json(), "stamp_token").unwrap();
    assert!(
        studio
            .toggle_ruler_pinned(
                &init_stamp,
                marker_track.index().into(),
                marker_track.generation().into(),
            )
            .unwrap()
    );
    let hist_pos_before = studio.workspace.history().current_position();
    assert_eq!(hist_pos_before, 1);

    // Verify quat inspector exposes has_cubic_hermite_opposite_hemisphere:true before align.
    studio
        .select_track(
            quat_track.index().into(),
            quat_track.generation().into(),
            false,
            false,
        )
        .unwrap();
    assert!(
        studio
            .inspector_json()
            .contains("\"has_cubic_hermite_opposite_hemisphere\":true")
    );

    // Verify stale stamp token & non-Euler selection rejections (with full capabilities).
    let good_stamp = extract_json_str(&studio.outliner_json(), "stamp_token").unwrap();
    studio
        .select_track(
            pos_x.index().into(),
            pos_x.generation().into(),
            false,
            false,
        )
        .unwrap();
    assert!(
        studio.euler_filter(&good_stamp, None, None, true).is_err(),
        "euler_filter must reject non-Euler selection instead of falling back"
    );
    assert!(
        studio
            .toggle_ruler_pinned(
                "0:0:0",
                marker_track.index().into(),
                marker_track.generation().into()
            )
            .is_err()
    );
    assert!(
        studio
            .align_quat_hemispheres(
                "0:0:0",
                quat_track.index().into(),
                quat_track.generation().into()
            )
            .is_err()
    );
    assert!(
        studio
            .euler_filter(
                "0:0:0",
                Some(euler_gid.index().into()),
                Some(euler_gid.generation().into()),
                true,
            )
            .is_err()
    );
    assert!(studio.set_key_type("0:0:0", 1.0).is_err());
    assert!(studio.tangent_op("0:0:0", 0.0, 0.0, 0.0).is_err());
    assert!(
        studio
            .enable_clip_warp_curve(
                "0:0:0",
                non_warp_clip.index().into(),
                non_warp_clip.generation().into()
            )
            .is_err()
    );

    // Verify stale selection_token rejection on set_discrete_payload and set_marker_properties.
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .keys
        .push((disc_track, disc_key));
    let disc_insp = studio.inspector_json();
    let disc_sel_token = extract_json_str(&disc_insp, "selection_token").unwrap();
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .keys
        .push((pos_x, pos_x_key));
    assert!(
        studio
            .set_discrete_payload(
                &good_stamp,
                &disc_sel_token,
                disc_track.index().into(),
                disc_track.generation().into(),
                "2",
            )
            .is_err()
    );

    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .markers
        .push(marker_id);
    let marker_insp = studio.inspector_json();
    let marker_sel_token = extract_json_str(&marker_insp, "selection_token").unwrap();
    studio.workspace.session_mut().selection.clear();
    assert!(
        studio
            .set_marker_properties(
                &good_stamp,
                &marker_sel_token,
                marker_id.index().into(),
                marker_id.generation().into(),
                "",
                5.0,
            )
            .is_err()
    );

    // Now restrict EditCapabilities to SELECTION only and verify ALL 14 panel mutations fail
    // without modifying document stamp, history position, or preview lease!
    studio
        .set_edit_capabilities(EditCapabilities::SELECTION.bits().into())
        .unwrap();
    let stamp_before = studio.workspace.stamp();
    let stamp_str = extract_json_str(&studio.outliner_json(), "stamp_token").unwrap();
    let jump_str = extract_json_str(&studio.history_json(Some(32.0)), "jump_stamp_token").unwrap();

    // 1. commit_rename
    assert!(
        studio
            .begin_rename(pos_x.index().into(), pos_x.generation().into())
            .unwrap()
    );
    assert!(studio.commit_rename(&stamp_str, "BlockedName").is_err());

    // 2. toggle_ruler_pinned
    assert!(
        studio
            .toggle_ruler_pinned(
                &stamp_str,
                marker_track.index().into(),
                marker_track.generation().into(),
            )
            .is_err()
    );

    // 3. finish_flag_paint
    assert!(
        studio
            .begin_flag_paint(pos_x.index().into(), pos_x.generation().into(), 0.0, true)
            .unwrap()
    );
    assert!(studio.finish_flag_paint().is_err());

    // 4. finish_reparent_drop
    studio
        .begin_reparent_drag(quat_track.index().into(), quat_track.generation().into())
        .unwrap();
    assert!(
        studio
            .finish_reparent_drop(
                &stamp_str,
                marker_track.index().into(),
                marker_track.generation().into(),
                0.0,
            )
            .is_err()
    );

    // 5. apply_inspector_compound & 6. begin_compound_edit
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .keys
        .push((pos_x, pos_x_key));
    assert!(
        studio
            .apply_inspector_compound(
                &stamp_str,
                vec3_gid.index().into(),
                vec3_gid.generation().into(),
                &[1.5, 0.5, 0.0],
                1.0,
            )
            .is_err()
    );
    assert!(
        studio
            .begin_compound_edit(
                &stamp_str,
                vec3_gid.index().into(),
                vec3_gid.generation().into(),
            )
            .is_err()
    );

    // 7. align_quat_hemispheres
    assert!(
        studio
            .align_quat_hemispheres(
                &stamp_str,
                quat_track.index().into(),
                quat_track.generation().into(),
            )
            .is_err()
    );

    // 8. euler_filter
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .tracks
        .push(euler_track);
    assert!(
        studio
            .euler_filter(
                &stamp_str,
                Some(euler_gid.index().into()),
                Some(euler_gid.generation().into()),
                true,
            )
            .is_err()
    );

    // 9. set_key_type & 10. tangent_op
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .keys
        .push((pos_x, pos_x_key));
    assert!(studio.set_key_type(&stamp_str, 3.0).is_err());
    assert!(studio.tangent_op(&stamp_str, 2.0, 0.0, 0.0).is_err());

    // 11. enable_clip_warp_curve
    assert!(
        studio
            .enable_clip_warp_curve(
                &stamp_str,
                non_warp_clip.index().into(),
                non_warp_clip.generation().into(),
            )
            .is_err()
    );

    // 12. set_discrete_payload
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .keys
        .push((disc_track, disc_key));
    let cur_disc_sel = extract_json_str(&studio.inspector_json(), "selection_token").unwrap();
    assert!(
        studio
            .set_discrete_payload(
                &stamp_str,
                &cur_disc_sel,
                disc_track.index().into(),
                disc_track.generation().into(),
                "2",
            )
            .is_err()
    );

    // 13. set_marker_properties
    studio.workspace.session_mut().selection.clear();
    studio
        .workspace
        .session_mut()
        .selection
        .markers
        .push(marker_id);
    let cur_marker_sel = extract_json_str(&studio.inspector_json(), "selection_token").unwrap();
    assert!(
        studio
            .set_marker_properties(
                &stamp_str,
                &cur_marker_sel,
                marker_id.index().into(),
                marker_id.generation().into(),
                "",
                6.0,
            )
            .is_err()
    );

    // 14. jump_history
    assert!(studio.jump_history(&jump_str, 0.0).is_err());

    // Document stamp, history, and preview MUST all remain untouched!
    assert_eq!(studio.workspace.stamp(), stamp_before);
    assert_eq!(
        studio.workspace.history().current_position(),
        hist_pos_before
    );
    assert!(studio.workspace.doc().active_preview_stamp().is_none());
    assert!(!studio.workspace.active_compound_edit());

    // Re-enable capabilities and verify align_quat_hemispheres clears CubicHermite warning!
    studio
        .set_edit_capabilities(EditCapabilities::full().bits().into())
        .unwrap();
    studio
        .select_track(
            quat_track.index().into(),
            quat_track.generation().into(),
            false,
            false,
        )
        .unwrap();
    assert!(
        studio
            .align_quat_hemispheres(
                &stamp_str,
                quat_track.index().into(),
                quat_track.generation().into(),
            )
            .unwrap()
    );
    assert!(
        studio
            .inspector_json()
            .contains("\"has_cubic_hermite_opposite_hemisphere\":false")
    );
}

#[cfg(feature = "nle")]
#[test]
fn context_menu_ripple_delete_targets_right_clicked_clip_not_selection() {
    use dopesheet::model::{Clip, ClipPlacementPolicy, ClipTrack};
    use dopesheet::{FrameRate, TickRange};

    let mut doc = TimelineDoc::new(DocId(901));
    let clip_track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let clip_a = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(seconds(0.0), seconds(2.0)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let clip_b = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(seconds(3.0), seconds(2.0)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();
    let clip_c = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(seconds(6.0), seconds(2.0)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(3),
            )
            .unwrap(),
        )
        .unwrap();

    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.set_view_mode(0.0).unwrap();
    studio.fit_all().unwrap();
    studio.rebuild_snapshot().unwrap();

    // Select Clip A, then open context menu on Clip B.
    studio.workspace.session_mut().selection.clear();
    studio.workspace.session_mut().selection.clips.push(clip_a);
    let vis_b = studio
        .workspace
        .snapshot()
        .clips
        .iter()
        .copied()
        .find(|c| c.clip_id == clip_b)
        .unwrap();
    let menu_json = studio
        .context_menu_json(
            vis_b.x0.midpoint(vis_b.x1),
            vis_b.row_y + vis_b.height * 0.5,
        )
        .unwrap();
    let stamp = extract_json_str(&menu_json, "stamp_token").unwrap();
    let ripple_id = studio
        .context_menu_actions
        .iter()
        .position(|a| *a == StudioContextAction::RippleDeleteSelection)
        .expect("RippleDeleteSelection entry must exist on clip context menu");

    let res = studio
        .execute_context_action(&stamp, ripple_id as f64, 0.0)
        .unwrap();
    assert!(res.contains("\"kind\":\"edit\""), "unexpected res: {res}");
    // ONLY Clip B was deleted; Clip A remains intact and Clip C rippled earlier!
    assert!(studio.workspace.doc().clip(clip_a).is_some());
    assert!(studio.workspace.doc().clip(clip_b).is_none());
    assert!(studio.workspace.doc().clip(clip_c).unwrap().start < seconds(6.0));
    assert_eq!(studio.workspace.history().current_position(), 1);

    // Single-step Undo restores Clip B and Clip C's original start!
    assert!(studio.undo().unwrap());
    assert!(studio.workspace.doc().clip(clip_a).is_some());
    assert!(studio.workspace.doc().clip(clip_b).is_some());
    assert_eq!(
        studio.workspace.doc().clip(clip_c).unwrap().start,
        seconds(6.0)
    );
}

#[test]
fn offscreen_ruler_pinned_marker_edit_in_same_frame_as_visible_track_repacks_ruler_markers() {
    use dopesheet::TickRange;
    use dopesheet::model::{Marker, MarkerTrack, TrackFlags, TrackProperties};
    use dopesheet::transaction::{EditDelta, EditOp};

    let mut doc = TimelineDoc::new(DocId(902));
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(seconds(1.0), 0.5, KeyTangent::default()))
        .unwrap();
    curve
        .insert_key(CurveKey::new(seconds(3.0), 0.8, KeyTangent::default()))
        .unwrap();
    let visible_curve = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    doc.set_track_properties(
        visible_curve,
        TrackProperties {
            name: "VisibleCurve".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let pinned_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.set_track_properties(
        pinned_track,
        TrackProperties {
            name: "HiddenCues".into(),
            flags: TrackFlags::RULER_PINNED,
            ..Default::default()
        },
    )
    .unwrap();
    let mut marker = Marker::new(
        TickRange::try_new(seconds(0.5), seconds(1.5)).unwrap(),
        PayloadId(10),
        "OldCue".into(),
    );
    marker.color_token = 1;
    let marker_id = doc.add_marker(pinned_track, marker).unwrap();

    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.set_view_mode(0.0).unwrap();
    studio.fit_all().unwrap();
    // Filter Outliner so only `VisibleCurve` is in `visible_rows`, leaving `HiddenCues` off-screen!
    studio
        .set_filter_chips(0.0, false, -1.0, "VisibleCurve", None, None)
        .unwrap();
    studio.rebuild_snapshot().unwrap();
    assert_eq!(studio.workspace.snapshot().visible_rows.len(), 1);
    assert_eq!(studio.workspace.snapshot().ruler_markers.len(), 1);
    let mut retained = studio.buffers.clone_all();

    // Edit BOTH the visible curve track AND the off-screen RULER_PINNED marker track in one frame!
    let mut updated_marker = studio.workspace.doc().marker(marker_id).unwrap().clone();
    updated_marker.range = TickRange::try_new(seconds(1.2), seconds(2.0)).unwrap();
    updated_marker.label = "UpdatedCue".into();
    updated_marker.color_token = 4;
    let mut delta = EditDelta::new(
        studio.workspace.doc(),
        vec![
            EditOp::UpdateCurveKey {
                track: visible_curve,
                id: k0,
                key: CurveKey::new(seconds(1.25), 0.9, KeyTangent::default()),
            },
            EditOp::ReplaceMarker {
                track: pinned_track,
                id: marker_id,
                marker: updated_marker,
            },
        ],
    );
    delta.dirty_tracks = vec![visible_curve, pinned_track];
    studio
        .workspace
        .apply_edit(&delta, "Edit curve + offscreen pinned marker")
        .unwrap();

    studio.update_snapshot().unwrap();
    retained.apply_patches_from(&studio.buffers);
    let patched = retained.clone_all();
    studio.rebuild_snapshot().unwrap();
    patched.assert_payload_bit_eq(&studio.buffers);
    assert_eq!(studio.buffers.ruler_marker_labels, b"UpdatedCue");
    assert_eq!(studio.buffers.ruler_markers[7], 4);
}

#[test]
fn s5_p2_12_value_bar_pointer_move_returns_cleanly_in_dopesheet_and_mixed_grouped_by_unit() {
    use dopesheet::model::{CurveTrack, TrackKind, TrackProperties, UnitTag};
    use dopesheet::time::Tick;

    let mut doc = TimelineDoc::new(DocId(410));
    let mut t1 = CurveTrack::default();
    t1.insert_key(CurveKey::new(Tick::ZERO, 0.0, KeyTangent::default()))
        .unwrap();
    t1.insert_key(CurveKey::new(seconds(2.0), 10.0, KeyTangent::default()))
        .unwrap();
    let tid1 = doc.add_track(None, TrackKind::Curve(t1)).unwrap();
    doc.set_track_properties(
        tid1,
        TrackProperties {
            name: "Distance".into(),
            unit: UnitTag::Meters,
            ..Default::default()
        },
    )
    .unwrap();

    let mut t2 = CurveTrack::default();
    t2.insert_key(CurveKey::new(Tick::ZERO, 0.0, KeyTangent::default()))
        .unwrap();
    t2.insert_key(CurveKey::new(seconds(2.0), 180.0, KeyTangent::default()))
        .unwrap();
    let tid2 = doc.add_track(None, TrackKind::Curve(t2)).unwrap();
    doc.set_track_properties(
        tid2,
        TrackProperties {
            name: "Angle".into(),
            unit: UnitTag::Degrees,
            ..Default::default()
        },
    )
    .unwrap();

    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.resize(960.0, 600.0).unwrap();
    studio.set_view_mode(2.0).unwrap(); // Split + Raw
    studio.fit_all().unwrap();
    studio.rebuild_snapshot().unwrap();

    // Start a valid value-bar drag while in Split + Raw mode.
    let vbar = studio.value_bar_geometry_json(200.0, 24.0, 6.0).unwrap();
    assert!(vbar.contains("\"interactive\":true"));
    let start_y = 100.0;
    assert!(
        studio
            .value_bar_pointer_down(200.0, 24.0, 6.0, start_y)
            .unwrap()
    );
    let _ = studio.value_bar_pointer_move(start_y + 15.0).unwrap();

    // Switch to DopeSheet while value_drag is active: pointer_move must return Ok(false) cleanly.
    studio.set_view_mode(0.0).unwrap();
    let vbar_sheet = studio.value_bar_geometry_json(200.0, 24.0, 6.0).unwrap();
    assert!(vbar_sheet.contains("\"interactive\":false"));
    assert!(!studio.value_bar_pointer_move(start_y + 30.0).unwrap());
    assert!(
        !studio
            .value_bar_pointer_down(200.0, 24.0, 6.0, start_y)
            .unwrap()
    );
    assert!(!studio.value_bar_double_click().unwrap());

    // Switch back to Split + Raw, start a drag, then switch to mixed-unit GroupedByUnit.
    studio.set_view_mode(2.0).unwrap();
    studio.set_y_axis_mode(0.0).unwrap();
    studio.rebuild_snapshot().unwrap();
    assert!(
        studio
            .value_bar_pointer_down(200.0, 24.0, 6.0, start_y)
            .unwrap()
    );
    assert!(studio.set_y_axis_mode(2.0).unwrap()); // GroupedByUnit with Meters + Degrees -> normalized
    let vbar_mixed = studio.value_bar_geometry_json(200.0, 24.0, 6.0).unwrap();
    assert!(vbar_mixed.contains("\"interactive\":false"));
    assert!(!studio.value_bar_pointer_move(start_y + 25.0).unwrap());
    assert!(
        !studio
            .value_bar_pointer_down(200.0, 24.0, 6.0, start_y)
            .unwrap()
    );
    assert!(!studio.value_bar_double_click().unwrap());
}

#[test]
fn schema6_secondary_ruler_pinned_rows_work_range_and_v08_apis() {
    use dopesheet::interaction::{ActiveDragFeedback, DragFeedbackKind};
    use dopesheet::model::{CurveTrack, TrackKind, TrackProperties};
    use dopesheet::time::Tick;
    use dopesheet::view::HoverTarget;

    let mut doc = TimelineDoc::new(DocId(420));
    let mut tracks = Vec::new();
    for i in 0..4 {
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(
                seconds(0.5),
                f64::from(i),
                KeyTangent::default(),
            ))
            .unwrap();
        curve
            .insert_key(CurveKey::new(
                seconds(2.0),
                f64::from(i) + 1.0,
                KeyTangent::default(),
            ))
            .unwrap();
        let tid = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        doc.set_track_properties(
            tid,
            TrackProperties {
                name: format!("Track {i}"),
                ..Default::default()
            },
        )
        .unwrap();
        tracks.push(tid);
    }

    let mut studio = WasmStudio::from_doc(doc, Viewport2D::default());
    studio.resize(960.0, 560.0).unwrap();
    studio.set_view_mode(2.0).unwrap();
    studio.fit_all().unwrap();
    studio
        .set_work_range(Some(seconds(0.5).0), Some(seconds(2.0).0))
        .unwrap();

    let stats = studio.rebuild_snapshot().unwrap();
    assert_eq!(stats.secondary_ruler_ticks, 0);
    assert_eq!(stats.pinned_rows_height_px, 0.0);
    assert_eq!(studio.secondary_ruler_mode(), 0);
    assert_eq!(studio.secondary_ruler_height_px(), 0.0);
    assert_eq!(studio.effective_ruler_height_px(), studio.ruler_height_px());
    assert_eq!(studio.buffers.secondary_ruler_ticks.len(), 0);
    let mut retained = studio.buffers.clone_all();

    // 1. Secondary ruler mode 0..=4 + Schema 6 buffer 88..=90 packing + patch parity.
    for (mode, expected_mode) in [(1.0, 1u8), (2.0, 2), (3.0, 3), (4.0, 4)] {
        assert!(studio.set_secondary_ruler_mode(mode).unwrap());
        assert_eq!(studio.secondary_ruler_mode(), expected_mode);
        assert!(studio.secondary_ruler_height_px() > 0.0);
        assert_eq!(
            studio.effective_ruler_height_px(),
            studio.ruler_height_px() + studio.secondary_ruler_height_px()
        );
        let st = studio.update_snapshot().unwrap();
        assert!(st.secondary_ruler_ticks > 0);
        retained.apply_patches_from(&studio.buffers);
        let patched = retained.clone_all();
        studio.rebuild_snapshot().unwrap();
        patched.assert_payload_bit_eq(&studio.buffers);
        retained = studio.buffers.clone_all();
        assert_eq!(
            studio.buffers.secondary_ruler_ticks.len(),
            st.secondary_ruler_ticks * studio.secondary_ruler_ticks_stride()
        );
        assert_eq!(
            studio.buffers.secondary_ruler_data.len(),
            st.secondary_ruler_ticks * studio.secondary_ruler_data_stride()
        );
        assert_ne!(studio.buffers.secondary_ruler_labels.len(), 0);
    }
    assert!(studio.set_secondary_ruler_mode(5.0).is_err());

    // Disable secondary ruler cleanly clears buffers 88..=90 via patches.
    assert!(studio.set_secondary_ruler_mode(0.0).unwrap());
    let st_off = studio.update_snapshot().unwrap();
    assert_eq!(st_off.secondary_ruler_ticks, 0);
    retained.apply_patches_from(&studio.buffers);
    let patched_off = retained.clone_all();
    studio.rebuild_snapshot().unwrap();
    patched_off.assert_payload_bit_eq(&studio.buffers);
    retained = studio.buffers.clone_all();

    // 2. Sticky pinned rows: toggle_pin_row, row_pinned bit 11, pinned_rows_height_px, clear_pinned_rows.
    let t2_raw = tracks[2].raw();
    assert!(
        !studio
            .is_row_pinned(f64::from(t2_raw.index), f64::from(t2_raw.generation))
            .unwrap()
    );
    assert!(
        studio
            .toggle_pin_row(f64::from(t2_raw.index), f64::from(t2_raw.generation))
            .unwrap()
    );
    assert!(
        studio
            .is_row_pinned(f64::from(t2_raw.index), f64::from(t2_raw.generation))
            .unwrap()
    );
    let st_pin = studio.update_snapshot().unwrap();
    assert!(st_pin.pinned_rows_height_px > 0.0);
    assert_eq!(studio.pinned_rows_height_px(), st_pin.pinned_rows_height_px);
    // First row in packed row_data must be Track 2 with bit 11 (`row_pinned`) set!
    assert_eq!(studio.buffers.row_data[0], t2_raw.index);
    assert_eq!(studio.buffers.row_data[1], t2_raw.generation);
    assert_ne!(studio.buffers.row_data[4] & (1 << 11), 0);
    // Second row must not have bit 11 set.
    assert_eq!(studio.buffers.row_data[10 + 4] & (1 << 11), 0);
    retained.apply_patches_from(&studio.buffers);
    let patched_pin = retained.clone_all();
    studio.rebuild_snapshot().unwrap();
    patched_pin.assert_payload_bit_eq(&studio.buffers);

    let tb_pin = studio.toolbar_state_json();
    assert!(tb_pin.contains("\"pinned_row_count\":1"));
    assert!(studio.clear_pinned_rows().unwrap());
    assert!(!studio.clear_pinned_rows().unwrap());
    let st_unpin = studio.update_snapshot().unwrap();
    assert_eq!(st_unpin.pinned_rows_height_px, 0.0);
    assert_eq!(studio.buffers.row_data[4] & (1 << 11), 0);

    // 3. Auto-Key & Retime Pivot modes + toolbar_state_json sync.
    for m in 0..=2u8 {
        studio.set_auto_key_mode(f64::from(m)).unwrap();
        assert_eq!(studio.auto_key_mode(), m);
    }
    assert!(studio.set_auto_key_mode(3.0).is_err());
    studio
        .set_retime_pivot_mode(3.0, Some(seconds(1.25).0))
        .unwrap();
    assert_eq!(studio.retime_pivot_mode(), 3);
    assert_eq!(studio.retime_pivot_custom_tick(), Some(seconds(1.25).0));
    let tb = studio.toolbar_state_json();
    assert!(tb.contains("\"auto_key_mode\":2"));
    assert!(tb.contains("\"retime_pivot_mode\":3"));
    assert!(tb.contains(&format!(
        "\"retime_pivot_custom_tick\":\"{}\"",
        seconds(1.25).0
    )));
    assert!(tb.contains("\"ruler_mode\":"));
    assert!(tb.contains("\"secondary_ruler_mode\":0"));

    // 4. WorkRange hover (codes 13 & 14) + WorkRange & TimeExtend drag feedback (codes 14 & 15).
    let mut mock_snap = TimelineViewSnapshot::default();
    mock_snap.interaction.hovered = Some(HoverTarget::WorkRangeEdge { is_end: true });
    let mut bufs = SnapshotBuffers::default();
    bufs.pack(
        studio.workspace.doc(),
        &mock_snap,
        UpdatedLayers {
            hover: true,
            overlay: true,
            ..UpdatedLayers::default()
        },
        Some(ActiveDragFeedback {
            anchor_px: [120.0, 24.0],
            kind: DragFeedbackKind::WorkRange {
                start: seconds(0.5),
                end: seconds(2.5),
            },
        }),
    );
    assert_eq!(bufs.hover_target[0], 13);
    assert_eq!(bufs.hover_target[5], 1);
    assert_eq!(bufs.drag_feedback_data[0], 14);
    assert_eq!(
        i64::from_le_bytes([
            bufs.drag_feedback_data[2] as u8,
            (bufs.drag_feedback_data[2] >> 8) as u8,
            (bufs.drag_feedback_data[2] >> 16) as u8,
            (bufs.drag_feedback_data[2] >> 24) as u8,
            bufs.drag_feedback_data[3] as u8,
            (bufs.drag_feedback_data[3] >> 8) as u8,
            (bufs.drag_feedback_data[3] >> 16) as u8,
            (bufs.drag_feedback_data[3] >> 24) as u8,
        ]),
        seconds(0.5).0
    );

    mock_snap.interaction.hovered = Some(HoverTarget::WorkRangeBody);
    bufs.clear();
    bufs.pack(
        studio.workspace.doc(),
        &mock_snap,
        UpdatedLayers {
            hover: true,
            overlay: true,
            ..UpdatedLayers::default()
        },
        Some(ActiveDragFeedback {
            anchor_px: [200.0, 80.0],
            kind: DragFeedbackKind::TimeExtend {
                pivot: seconds(1.0),
                side: dopesheet::TimeExtendSide::Right,
                delta: seconds(0.5),
            },
        }),
    );
    assert_eq!(bufs.hover_target[0], 14);
    assert_eq!(bufs.drag_feedback_data[0], 15);
    assert_eq!(bufs.drag_feedback_data[1], 1); // Right

    // 5. TimeExtend WASM lifecycle: begin -> update -> live feedback code 15 -> commit & cancel.
    assert!(studio.begin_time_extend(2.0, seconds(1.0).0).is_err());
    let orig_t0_k1 = studio
        .workspace
        .doc()
        .curve_track(tracks[0])
        .unwrap()
        .times()[1];
    assert!(studio.begin_time_extend(1.0, seconds(1.0).0).unwrap());
    assert!(studio.update_time_extend(seconds(0.5).0).unwrap());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.buffers.drag_feedback_data[0], 15);
    assert_eq!(studio.buffers.drag_feedback_data[1], 1);
    assert!(studio.cancel_time_extend().unwrap());
    assert_eq!(
        studio
            .workspace
            .doc()
            .curve_track(tracks[0])
            .unwrap()
            .times()[1],
        orig_t0_k1
    );

    assert!(studio.begin_time_extend(1.0, seconds(1.0).0).unwrap());
    assert!(studio.update_time_extend(seconds(0.5).0).unwrap());
    assert!(studio.commit_time_extend().unwrap());
    assert_eq!(
        studio
            .workspace
            .doc()
            .curve_track(tracks[0])
            .unwrap()
            .times()[1],
        Tick(orig_t0_k1.0 + seconds(0.5).0)
    );
    assert!(studio.undo().unwrap());
    assert_eq!(
        studio
            .workspace
            .doc()
            .curve_track(tracks[0])
            .unwrap()
            .times()[1],
        orig_t0_k1
    );
}

#[test]
fn clear_hover_preserves_active_sculpt_and_compound_leases() {
    let (mut studio, track) = small_studio();
    studio.set_view_mode(2.0).unwrap();
    studio.rebuild_snapshot().unwrap();

    // Select a key and establish a canvas hover state.
    let key_id = studio
        .workspace
        .doc()
        .curve_track(track)
        .unwrap()
        .dense_to_key()[1];
    studio.workspace.session_mut().selection.select_key(
        track,
        key_id,
        dopesheet::interaction::SelectionIntent::Replace,
    );
    let y = studio.ruler_height_px() + 16.0;
    studio.pointer_move(200.0, y, false, false, false).unwrap();
    studio.update_snapshot().unwrap();
    assert!(studio.hover_time_len() > 0);

    // 1. Start a CurveSculpt lease, then clear canvas hover (e.g., canvas pointerleave).
    assert!(studio.begin_curve_sculpt(1.0).unwrap());
    assert!(studio.clear_hover());
    assert!(!studio.clear_hover());
    studio.update_snapshot().unwrap();
    assert_eq!(studio.hover_time_len(), 0);
    assert_eq!(studio.hover_target_len(), 0);
    assert!(studio.update_curve_sculpt(0.5).unwrap());
    assert!(studio.commit_curve_sculpt().unwrap());
    assert!(studio.workspace.can_undo());

    // 2. Also verify clear_hover does not cancel an active CompoundEditSession.
    let mut doc = TimelineDoc::new(DocId(91));
    let mut tracks = Vec::new();
    for i in 0..3 {
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(
                seconds(0.0),
                0.2 * f64::from(i + 1),
                KeyTangent::default(),
            ))
            .unwrap();
        tracks.push(doc.add_track(None, TrackKind::Curve(curve)).unwrap());
    }
    let group_id = doc
        .add_channel_group(dopesheet::model::ChannelGroup::Vec3([
            tracks[0], tracks[1], tracks[2],
        ]))
        .unwrap();
    let mut compound_studio = WasmStudio::from_doc(doc, Viewport2D::default());
    compound_studio.fit_all().unwrap();
    compound_studio.rebuild_snapshot().unwrap();
    compound_studio
        .select_track(
            f64::from(tracks[0].index()),
            f64::from(tracks[0].generation()),
            false,
            false,
        )
        .unwrap();
    let insp = compound_studio.inspector_json();
    let stamp = extract_json_str(&insp, "stamp_token").unwrap();
    let [gi, gg] = id_words(group_id.raw()).map(f64::from);
    compound_studio
        .pointer_move(
            180.0,
            compound_studio.ruler_height_px() + 16.0,
            false,
            false,
            false,
        )
        .unwrap();
    compound_studio.update_snapshot().unwrap();
    assert!(compound_studio.hover_time_len() > 0);
    assert!(compound_studio.begin_compound_edit(&stamp, gi, gg).unwrap());
    assert!(compound_studio.clear_hover());
    compound_studio.update_snapshot().unwrap();
    assert_eq!(compound_studio.hover_time_len(), 0);
    assert!(
        compound_studio
            .update_compound_edit(&[0.9, 0.4, 0.6], 1.0)
            .unwrap()
    );
    assert!(compound_studio.commit_compound_edit().unwrap());
    assert!(
        (compound_studio
            .workspace
            .doc()
            .curve_track(tracks[0])
            .unwrap()
            .values()[0]
            - 0.9)
            .abs()
            < 1e-6
    );
}

fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

#[cfg(feature = "demo")]
fn extract_json_u32(json: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\":");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse::<u32>().ok()
}
