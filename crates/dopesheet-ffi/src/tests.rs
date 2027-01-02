use super::*;

use std::ffi::CStr;
use std::mem::MaybeUninit;

fn last_error_text() -> String {
    // SAFETY: The getter returns a non-null C string. This copies it before any other ABI call.
    unsafe { CStr::from_ptr(ds_last_error()) }
        .to_str()
        .unwrap()
        .to_owned()
}

#[test]
fn plan_requirements_saturate_both_output_and_total_bytes() {
    let mut req = dopesheet_core::eval::PlaybackRequirements::default();
    req.output_slots = usize::MAX / size_of::<f64>() + 1;
    assert_eq!(DsPlaybackRequirements::from(req).scratch_bytes, usize::MAX);
    req.output_slots = 1;
    req.scratch_bytes = usize::MAX - 1;
    assert_eq!(DsPlaybackRequirements::from(req).scratch_bytes, usize::MAX);
}

#[test]
fn errors_are_local_to_each_thread_and_cleared_by_success() {
    let mut count = 42;
    // SAFETY: A null document is a checked error and count is a writable slot.
    let status = unsafe { ds_doc_track_count(ptr::null(), &mut count) };
    assert_eq!(status, DS_STATUS_NULL_POINTER);
    assert_eq!(count, 42);
    assert_eq!(last_error_text(), "doc is NULL");

    std::thread::spawn(|| {
        assert!(last_error_text().is_empty());
        // SAFETY: The library checks the null result pointer before use.
        let status = unsafe { ds_doc_id(ptr::null(), ptr::null_mut()) };
        assert_eq!(status, DS_STATUS_NULL_POINTER);
        assert!(!last_error_text().is_empty());
        ds_clear_last_error();
        assert!(last_error_text().is_empty());
    })
    .join()
    .unwrap();

    assert_eq!(last_error_text(), "doc is NULL");
    assert_eq!(ds_abi_version(), DS_ABI_VERSION);
    assert!(last_error_text().is_empty());
}

#[cfg(panic = "unwind")]
#[test]
fn status_boundary_catches_panics() {
    assert_eq!(
        error::status(|| panic!("test panic")),
        DS_STATUS_INTERNAL_PANIC,
    );
    assert_eq!(last_error_text(), "internal Rust panic");
    ds_clear_last_error();
    assert!(last_error_text().is_empty());
}

#[test]
fn empty_batches_accept_null_arrays() {
    let doc = ds_doc_new(9);
    assert!(!doc.is_null());
    let mut curve = ptr::null_mut();
    let mut quat = ptr::null_mut();
    // SAFETY: The handles are owned here, the result slots are distinct, and the arrays are empty.
    unsafe {
        assert_eq!(
            ds_curve_batch_compile(doc, ptr::null(), 0, &mut curve),
            DS_STATUS_OK
        );
        assert_eq!(
            ds_quat_batch_compile(doc, ptr::null(), 0, &mut quat),
            DS_STATUS_OK
        );
        assert_eq!(
            ds_curve_batch_eval(curve, doc, 0, ptr::null(), ptr::null_mut(), 0),
            DS_STATUS_OK,
        );
        assert_eq!(
            ds_quat_batch_eval(quat, doc, 0, ptr::null(), ptr::null_mut(), 0),
            DS_STATUS_OK,
        );
        ds_curve_batch_free(curve);
        ds_quat_batch_free(quat);
        ds_doc_free(doc);
    }
}

#[test]
fn duplicate_full_overrides_assign_the_last_track_in_both_buffer_modes() {
    let doc = ds_doc_new(1);
    assert!(!doc.is_null());
    let mut batch = ptr::null_mut();
    // SAFETY: This test owns both handles. Each buffer is live for the call,
    // and the in-place call uses the same pointer for input and output.
    unsafe {
        let requests = [42.0, -0.0].map(|value| {
            let mut track = MaybeUninit::uninit();
            assert_eq!(
                ds_doc_add_curve_track(doc, value, track.as_mut_ptr()),
                DS_STATUS_OK
            );
            DsCurveEvalRequest {
                track: track.assume_init(),
                slot: 0,
                weight: 1.0,
                blend: 0,
            }
        });
        assert_eq!(
            ds_curve_batch_compile(doc, requests.as_ptr(), requests.len(), &mut batch),
            DS_STATUS_OK
        );
        for sentinel in [-777.0, 999.0] {
            let mut out = sentinel;
            assert_eq!(
                ds_curve_batch_eval(batch, doc, 0, &7.0, &mut out, 1),
                DS_STATUS_OK
            );
            assert_eq!(out.to_bits(), (-0.0_f64).to_bits());
            let mut in_place = sentinel;
            let values = &raw mut in_place;
            assert_eq!(
                ds_curve_batch_eval(batch, doc, 0, values, values, 1),
                DS_STATUS_OK
            );
            assert_eq!(in_place.to_bits(), (-0.0_f64).to_bits());
        }
        ds_curve_batch_free(batch);
        ds_doc_free(doc);
    }
}

#[test]
fn rejected_edits_preserve_the_compiled_publication() {
    let doc = ds_doc_new(1);
    assert!(!doc.is_null());
    let mut track = MaybeUninit::uninit();
    let mut batch = ptr::null_mut();
    // SAFETY: Handles retain exclusive ownership in this test. Inputs are readable,
    // and each raw result pointer references a separate writable slot.
    unsafe {
        assert_eq!(
            ds_doc_add_curve_track(doc, 2.0, track.as_mut_ptr()),
            DS_STATUS_OK
        );
        let track = track.assume_init();
        let request = DsCurveEvalRequest {
            track,
            slot: 0,
            weight: 1.0,
            blend: 0,
        };
        assert_eq!(
            ds_curve_batch_compile(doc, &request, 1, &mut batch),
            DS_STATUS_OK
        );
        assert_eq!(
            ds_doc_insert_curve_key(doc, track, 0, 1.0, u8::MAX),
            DS_STATUS_INVALID_ARGUMENT
        );
        assert_eq!(
            ds_doc_insert_curve_key(doc, track, 0, f64::NAN, 0),
            DS_STATUS_INVALID_ARGUMENT
        );
        let stale_track = DsTrackId {
            generation: track.generation + 1,
            ..track
        };
        let base = 0.0;
        let mut out = -1.0;
        assert_eq!(
            ds_eval_curve_at(doc, stale_track, 0, &mut out),
            DS_STATUS_OUT_OF_RANGE
        );
        assert_eq!(out, -1.0);
        assert_eq!(
            ds_curve_batch_eval(batch, doc, 0, &base, &mut out, 1),
            DS_STATUS_OK
        );
        assert_eq!(out, 2.0);

        assert_eq!(ds_doc_insert_curve_key(doc, track, 0, 1.0, 0), DS_STATUS_OK);
        assert_eq!(
            ds_curve_batch_eval(batch, doc, 0, &base, &mut out, 1),
            DS_STATUS_STALE_DOCUMENT
        );
        assert_eq!(out, 2.0);
        ds_curve_batch_free(batch);
        ds_doc_free(doc);
    }
}

#[test]
fn range_checks_reject_byte_length_and_end_address_overflow() {
    let value = [0.0; 4];
    assert_eq!(
        error::status(|| array_range(&raw const value, usize::MAX, "values").map(drop)),
        DS_STATUS_INVALID_ARGUMENT,
    );
    let aligned_end = ptr::without_provenance::<u8>(usize::MAX);
    assert_eq!(
        error::status(|| array_range(aligned_end, 1, "values").map(drop)),
        DS_STATUS_INVALID_ARGUMENT,
    );
}

#[test]
fn archive_reload_rejects_previous_runtime_identity_with_stale_status() {
    let original = DsDoc(TimelineDoc::new(DocId(37)));
    let bytes = encode_doc(&original.0).unwrap();
    let loaded = DsDoc(decode_doc_with_limits(&bytes, DecodeLimits::default()).unwrap());
    assert_eq!(original.0.doc_id(), loaded.0.doc_id());
    assert_eq!(original.0.history_head(), loaded.0.history_head());
    assert_eq!(
        error::status(|| loaded
            .0
            .validate_stamp(original.0.stamp())
            .map_err(Error::from)),
        DS_STATUS_STALE_DOCUMENT
    );
    ds_clear_last_error();
}

#[test]
fn c_decode_budgets_preserve_zero_and_wide_work_limits() {
    let limits = DsDecodeLimits {
        max_input_bytes: 0,
        max_tracks: 1,
        max_total_keys: 2,
        max_total_clips: 3,
        max_total_markers: 4,
        max_modifiers_per_track: 5,
        max_string_bytes: 6,
        max_peak_memory_bytes: 7,
        max_validation_work_units: u64::from(u32::MAX) + 1,
    };
    let core = DecodeLimits::from(limits);
    assert_eq!(
        core.max_validation_work_units,
        limits.max_validation_work_units
    );
    assert_eq!(core.intersect(DecodeLimits::default()).max_input_bytes, 0);
}

#[test]
fn archived_muted_curve_has_shared_plan_and_independent_players() {
    use dopesheet_core::model::{TrackFlags, TrackProperties};
    let mut source = DsDoc(TimelineDoc::new(DocId(81)));
    let mut track = DsTrackId {
        index: 0,
        generation: 0,
    };
    // SAFETY: All inputs are live, outputs are exclusive locals and the archive
    // remains owned until decode completes. Scoped readers join before destruction.
    unsafe {
        assert_eq!(
            ds_doc_add_curve_track(&mut source, 5.0, &mut track),
            DS_STATUS_OK
        );
        source
            .0
            .set_track_properties(
                track.into(),
                TrackProperties {
                    flags: TrackFlags::MUTE,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut bytes = ptr::null_mut();
        let mut len = 0;
        assert_eq!(
            ds_doc_encode_dsbin(&source, &mut bytes, &mut len),
            DS_STATUS_OK
        );
        assert_eq!(&slice::from_raw_parts(bytes, len)[..6], b"DSBT\x02\x00");
        let mut decoded = ptr::null_mut();
        assert_eq!(
            ds_doc_decode_dsbin(bytes, len, ptr::null(), &mut decoded),
            DS_STATUS_OK
        );
        ds_bytes_free(bytes, len);
        let doc = &*decoded;
        let request = DsCurveEvalRequest {
            track,
            slot: 0,
            weight: 1.,
            blend: 0,
        };
        let mut batch = ptr::null_mut();
        assert_eq!(
            ds_curve_batch_compile(doc, &request, 1, &mut batch),
            DS_STATUS_OK
        );
        let mut base = [3., -0.];
        assert_eq!(
            ds_curve_batch_eval(batch, doc, 0, base.as_ptr(), base.as_mut_ptr(), 2),
            DS_STATUS_OK
        );
        assert_eq!(
            base.map(f64::to_bits),
            [3_f64.to_bits(), (-0_f64).to_bits()]
        );
        ds_curve_batch_free(batch);
        for (flags, expected) in [(DS_EVAL_PLAYBACK, 3.), (DS_EVAL_RAW, 5.)] {
            let mut handle = ptr::null_mut();
            assert_eq!(
                ds_curve_plan_compile_with_policy(doc, &request, 1, 2, flags, &mut handle),
                DS_STATUS_OK
            );
            let plan = &*handle;
            std::thread::scope(|scope| {
                for tick in [i64::MIN, 0, i64::MAX] {
                    scope.spawn(move || {
                        let player = ds_playback_scratch_create();
                        let mut slots = [3., -0.];
                        assert_eq!(
                            ds_curve_plan_evaluate(
                                plan,
                                doc,
                                player,
                                tick,
                                slots.as_ptr(),
                                slots.as_mut_ptr(),
                                2
                            ),
                            DS_STATUS_CAPACITY_EXCEEDED
                        );
                        assert_eq!(ds_playback_scratch_prepare(player, plan), DS_STATUS_OK);
                        assert_eq!(
                            ds_curve_plan_evaluate(
                                plan,
                                doc,
                                player,
                                tick,
                                slots.as_ptr(),
                                slots.as_mut_ptr(),
                                2
                            ),
                            DS_STATUS_OK
                        );
                        assert_eq!(slots[0], expected);
                        assert_eq!(slots[1].to_bits(), (-0.0_f64).to_bits());
                        ds_playback_scratch_destroy(player);
                    });
                }
            });
            ds_curve_plan_destroy(handle);
        }
        ds_doc_free(decoded);
    }
}

#[test]
fn discover_recycled_and_sparse_tracks_after_archive_reload() {
    let mut source = TimelineDoc::new(DocId(51));
    let old = source.add_track(None, TrackKind::Group).unwrap();
    let hole = source.add_track(None, TrackKind::Group).unwrap();
    let group = source.add_track(None, TrackKind::Group).unwrap();
    let quat = source
        .add_track(Some(group), TrackKind::Quat(Default::default()))
        .unwrap();
    let discrete = source
        .add_track(None, TrackKind::Discrete(Default::default()))
        .unwrap();
    let clip = source
        .add_track(None, TrackKind::Clip(Default::default()))
        .unwrap();
    let marker = source
        .add_track(None, TrackKind::Marker(Default::default()))
        .unwrap();
    source.remove_track(old).unwrap();
    let curve = source
        .add_track(None, TrackKind::Curve(Default::default()))
        .unwrap();
    assert_eq!(curve.index(), 0);
    assert_ne!(curve.generation(), old.generation());
    source.remove_track(hole).unwrap();
    let expected = [
        (curve, DS_TRACK_KIND_CURVE),
        (group, DS_TRACK_KIND_GROUP),
        (quat, DS_TRACK_KIND_QUAT),
        (discrete, DS_TRACK_KIND_DISCRETE),
        (clip, DS_TRACK_KIND_CLIP),
        (marker, DS_TRACK_KIND_MARKER),
    ];
    let bytes = encode_doc(&source).unwrap();
    let mut doc = ptr::null_mut();
    let mut count = 0;
    let mut track = DsTrackId::from(old);
    let mut kind = DS_TRACK_KIND_GROUP;
    // SAFETY: The archive stays live through decode. Each output is a distinct local,
    // and the returned document is owned here until the final free.
    unsafe {
        assert_eq!(
            ds_doc_decode_dsbin(bytes.as_ptr(), bytes.len(), ptr::null(), &mut doc),
            DS_STATUS_OK
        );
        assert_eq!(ds_doc_track_count(doc, &mut count), DS_STATUS_OK);
        assert_eq!(count, expected.len());
        for (ordinal, (id, tag)) in expected.into_iter().enumerate() {
            assert_eq!(
                ds_doc_track_at(doc, ordinal, &mut track, &mut kind),
                DS_STATUS_OK
            );
            assert_eq!((track, kind), (id.into(), tag));
        }
        assert_eq!(
            ds_doc_track_at(doc, 0, &mut track, ptr::null_mut()),
            DS_STATUS_OK
        );
        assert_eq!(track, curve.into());
        let mut value = 42.0;
        assert_eq!(ds_eval_curve_at(doc, track, 0, &mut value), DS_STATUS_OK);
        assert_eq!(value, 0.0);
        for ordinal in [count, usize::MAX] {
            assert_eq!(
                ds_doc_track_at(doc, ordinal, &mut track, &mut kind),
                DS_STATUS_OUT_OF_RANGE
            );
            assert_eq!((track, kind), (curve.into(), DS_TRACK_KIND_MARKER));
        }
        assert_eq!(
            ds_doc_track_at(doc, 0, ptr::null_mut(), &mut kind),
            DS_STATUS_NULL_POINTER
        );
        assert_eq!(
            ds_doc_track_at(ptr::null(), 0, &mut track, &mut kind),
            DS_STATUS_NULL_POINTER
        );

        // Batch enumeration matches ds_doc_track_at across full and paginated reads.
        let mut all_tracks = [DsTrackId::from(old); 8];
        let mut all_kinds = [DS_TRACK_KIND_GROUP; 8];
        let mut written = 99;
        assert_eq!(
            ds_doc_tracks(
                doc,
                0,
                all_tracks.as_mut_ptr(),
                all_kinds.as_mut_ptr(),
                all_tracks.len(),
                &mut written
            ),
            DS_STATUS_OK
        );
        assert_eq!(written, expected.len());
        for (i, (id, tag)) in expected.into_iter().enumerate() {
            assert_eq!((all_tracks[i], all_kinds[i]), (id.into(), tag));
        }

        // Paginated two-by-two traversal with optional kinds omitted.
        let mut page = [DsTrackId::from(old); 2];
        let mut offset = 0;
        let mut collected = Vec::new();
        loop {
            assert_eq!(
                ds_doc_tracks(
                    doc,
                    offset,
                    page.as_mut_ptr(),
                    ptr::null_mut(),
                    2,
                    &mut written
                ),
                DS_STATUS_OK
            );
            collected.extend_from_slice(&page[..written]);
            offset += written;
            if written == 0 {
                break;
            }
        }
        assert_eq!(offset, expected.len());
        assert_eq!(
            collected,
            expected
                .into_iter()
                .map(|(id, _)| DsTrackId::from(id))
                .collect::<Vec<_>>()
        );

        // Zero max_count allows NULL output buffers; start_ordinal > count fails cleanly.
        written = 77;
        assert_eq!(
            ds_doc_tracks(
                doc,
                count,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                &mut written
            ),
            DS_STATUS_OK
        );
        assert_eq!(written, 0);
        written = 77;
        assert_eq!(
            ds_doc_tracks(
                doc,
                count + 1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                &mut written
            ),
            DS_STATUS_OUT_OF_RANGE
        );
        assert_eq!(written, 77);
        assert_eq!(
            ds_doc_tracks(doc, 0, ptr::null_mut(), ptr::null_mut(), 1, &mut written),
            DS_STATUS_NULL_POINTER
        );
        assert_eq!(
            ds_doc_tracks(
                doc,
                0,
                all_tracks.as_mut_ptr(),
                ptr::null_mut(),
                1,
                ptr::null_mut()
            ),
            DS_STATUS_NULL_POINTER
        );
        assert_eq!(
            ds_doc_tracks(
                ptr::null(),
                0,
                all_tracks.as_mut_ptr(),
                ptr::null_mut(),
                1,
                &mut written
            ),
            DS_STATUS_NULL_POINTER
        );
        ds_doc_free(doc);
    }
}

#[test]
fn custom_timebase_supports_independent_optional_outputs() {
    use dopesheet_core::time::{FrameRate, TempoMap, Timebase};
    let mut doc = DsDoc(TimelineDoc::new(DocId(52)));
    doc.0
        .set_timebase(Timebase {
            ticks_per_second: 48_000,
            frame_rate: FrameRate::NTSC_29_97,
            tempo_map: TempoMap::try_new(48_000, TempoMap::default().points().to_vec()).unwrap(),
            ..Timebase::default()
        })
        .unwrap();
    // SAFETY: The document is shared. Outputs are distinct writable locals or null.
    unsafe {
        for mask in 0..8 {
            let (mut ticks, mut num, mut den) = (0, 0, 0);
            assert_eq!(
                ds_doc_timebase(
                    &doc,
                    if mask & 1 != 0 {
                        &mut ticks
                    } else {
                        ptr::null_mut()
                    },
                    if mask & 2 != 0 {
                        &mut num
                    } else {
                        ptr::null_mut()
                    },
                    if mask & 4 != 0 {
                        &mut den
                    } else {
                        ptr::null_mut()
                    }
                ),
                DS_STATUS_OK
            );
            assert_eq!(ticks, if mask & 1 != 0 { 48_000 } else { 0 });
            assert_eq!(num, if mask & 2 != 0 { 30_000 } else { 0 });
            assert_eq!(den, if mask & 4 != 0 { 1001 } else { 0 });
        }
        assert_eq!(
            ds_doc_timebase(
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut()
            ),
            DS_STATUS_NULL_POINTER
        );
    }
}

#[test]
fn tightening_is_monotone_commutative_and_idempotent_for_every_budget() {
    let a = DsDecodeLimits {
        max_input_bytes: 0,
        max_tracks: 21,
        max_total_keys: 2,
        max_total_clips: 23,
        max_total_markers: 4,
        max_modifiers_per_track: 25,
        max_string_bytes: 6,
        max_peak_memory_bytes: 27,
        max_validation_work_units: u64::MAX,
    };
    let b = DsDecodeLimits {
        max_input_bytes: 20,
        max_tracks: 1,
        max_total_keys: 22,
        max_total_clips: 3,
        max_total_markers: 24,
        max_modifiers_per_track: 5,
        max_string_bytes: 26,
        max_peak_memory_bytes: 7,
        max_validation_work_units: 1 << 48,
    };
    let tight = ds_decode_limits_tighten(a, b);
    assert_eq!(
        tight,
        DsDecodeLimits {
            max_input_bytes: 0,
            max_tracks: 1,
            max_total_keys: 2,
            max_total_clips: 3,
            max_total_markers: 4,
            max_modifiers_per_track: 5,
            max_string_bytes: 6,
            max_peak_memory_bytes: 7,
            max_validation_work_units: 1 << 48,
        }
    );
    assert_eq!(ds_decode_limits_tighten(b, a), tight);
    for limits in [a, b, tight] {
        assert_eq!(ds_decode_limits_tighten(limits, limits), limits);
        assert_eq!(ds_decode_limits_tighten(tight, limits), tight);
    }
}

#[test]
fn signed_floor_and_unsigned_fraction_cover_the_full_q64_64_range() {
    use dopesheet_core::time::TickReal;
    for (floor, value) in [(-1, -0.5), (0, 0.5)] {
        assert_eq!(
            plan::tick_real(floor, 1 << 63),
            TickReal::try_from_f64(value).unwrap()
        );
    }
    assert_eq!(plan::tick_real(-1, 1 << 63).0, -(1i128 << 63));
    assert_eq!(plan::tick_real(i64::MIN, 0).0, i128::MIN);
    assert_eq!(plan::tick_real(i64::MAX, u64::MAX).0, i128::MAX);
    assert_eq!(plan::tick_real(-1, u64::MAX).0, -1);
}

#[test]
fn half_tick_plan_outputs_match_core_bit_for_bit() {
    use dopesheet_core::eval::{
        CompiledGroupPlan, GroupEvalRequest, PlaybackParams, PlaybackScratch,
    };
    use dopesheet_core::model::ChannelGroup;
    use dopesheet_core::time::TickReal;

    let mut doc = DsDoc(TimelineDoc::new(DocId(53)));
    let [x, y] = [0, 1].map(|_| {
        doc.0
            .add_track(None, TrackKind::Curve(Default::default()))
            .unwrap()
    });
    let rotation = doc
        .0
        .add_track(None, TrackKind::Quat(Default::default()))
        .unwrap();
    let group = doc.0.add_channel_group(ChannelGroup::Vec2([x, y])).unwrap();
    let curve_req = DsCurveEvalRequest {
        track: x.into(),
        slot: 0,
        weight: 1.0,
        blend: 0,
    };
    let quat_req = DsQuatEvalRequest {
        track: rotation.into(),
        slot: 0,
        weight: 1.0,
        blend: 0,
    };
    let group_req = DsGroupEvalRequest {
        index: group.index(),
        generation: group.generation(),
        weight: 0.5,
    };
    let mut curve_plan = ptr::null_mut();
    let mut quat_plan = ptr::null_mut();
    let mut group_plan = ptr::null_mut();
    let mut scratch = DsPlaybackScratch::default();
    let half = 1 << 63;
    // SAFETY: This test owns all handles, keeps the document live and uses distinct
    // initialized arrays or exact in-place buffers. All plans are released once.
    unsafe {
        for (tick, pose) in [(-1, [0., 0., 0., 1.]), (1, [0., 0., 1., 0.])] {
            assert_eq!(
                ds_doc_insert_curve_key(&mut doc, x.into(), tick, tick as f64, 1),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_doc_insert_curve_key(&mut doc, y.into(), tick, 4.0 - tick as f64, 1),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_doc_insert_quat_key(&mut doc, rotation.into(), tick, pose.as_ptr(), 1),
                DS_STATUS_OK
            );
        }
        assert_eq!(
            ds_curve_plan_compile_with_policy(
                &doc,
                &curve_req,
                1,
                1,
                DS_EVAL_PLAYBACK,
                &mut curve_plan
            ),
            DS_STATUS_OK
        );
        assert_eq!(
            ds_quat_plan_compile_with_policy(&doc, &quat_req, 1, DS_EVAL_PLAYBACK, &mut quat_plan),
            DS_STATUS_OK
        );
        assert_eq!(
            ds_group_plan_compile_with_policy(
                &doc,
                &group_req,
                1,
                DS_EVAL_PLAYBACK,
                &mut group_plan
            ),
            DS_STATUS_OK
        );
        let reference =
            CompiledGroupPlan::compile(&doc.0, &[GroupEvalRequest { group, weight: 0.5 }]).unwrap();
        let mut player = PlaybackScratch::new();
        player.prepare(&reference.requirements()).unwrap();
        for (floor, value) in [(-1, -0.5), (0, 0.5)] {
            let time = TickReal::try_from_f64(value).unwrap();
            let base = [7.0, -0.0];
            let mut out = [42.0; 3];
            assert_eq!(
                ds_playback_scratch_prepare(&mut scratch, curve_plan),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_curve_plan_evaluate_real(
                    curve_plan,
                    &doc,
                    &mut scratch,
                    floor,
                    half,
                    base.as_ptr(),
                    2,
                    out.as_mut_ptr(),
                    3
                ),
                DS_STATUS_OK
            );
            let scalar = evaluate_curve_at(&doc.0, x, time, None).unwrap();
            assert_eq!(
                out.map(f64::to_bits),
                [scalar, -0.0, 42.0].map(f64::to_bits)
            );

            let mut pose = [0., 0., 0., 1.];
            assert_eq!(
                ds_playback_scratch_prepare_quat(&mut scratch, quat_plan),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_quat_plan_evaluate_real(
                    quat_plan,
                    &doc,
                    &mut scratch,
                    floor,
                    half,
                    pose.as_ptr(),
                    4,
                    pose.as_mut_ptr(),
                    4
                ),
                DS_STATUS_OK
            );
            let expected = evaluate_quat_at(&doc.0, rotation, time, None).unwrap();
            assert_eq!(pose.map(f64::to_bits), expected.map(f64::to_bits));

            let mut packed = base;
            let mut expected = base;
            reference
                .evaluate(
                    &doc.0,
                    PlaybackParams::new(time),
                    &mut player,
                    &mut expected,
                )
                .unwrap();
            assert_eq!(
                ds_playback_scratch_prepare_group(&mut scratch, group_plan),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_group_plan_evaluate_real(
                    group_plan,
                    &doc,
                    &mut scratch,
                    floor,
                    half,
                    packed.as_ptr(),
                    2,
                    packed.as_mut_ptr(),
                    2
                ),
                DS_STATUS_OK
            );
            assert_eq!(packed.map(f64::to_bits), expected.map(f64::to_bits));
        }
        ds_curve_plan_destroy(curve_plan);
        ds_quat_plan_destroy(quat_plan);
        ds_group_plan_destroy(group_plan);
    }
}

#[test]
fn muted_solo_ancestor_does_not_silence_other_batch_sources() {
    use dopesheet_core::model::{TrackFlags, TrackProperties};
    let mut doc = DsDoc(TimelineDoc::new(DocId(82)));
    let group = doc.0.add_track(None, TrackKind::Group).unwrap();
    let curves = [Some(group), None].map(|parent| {
        doc.0
            .add_track(parent, TrackKind::Curve(CurveTrack::default()))
            .unwrap()
    });
    let quats = [Some(group), None].map(|parent| {
        doc.0
            .add_track(parent, TrackKind::Quat(QuatTrack::default()))
            .unwrap()
    });
    let scalar = [0, 1].map(|slot| DsCurveEvalRequest {
        track: curves[slot].into(),
        slot,
        weight: 1.,
        blend: 0,
    });
    let rotation = [0, 1].map(|slot| DsQuatEvalRequest {
        track: quats[slot].into(),
        slot,
        weight: 1.,
        blend: 0,
    });
    let base = [0., 0., 0., 1.];
    let pose = [0., 1., 0., 0.];
    // SAFETY: The document and request arrays outlive the owned batches. Each
    // in-place buffer covers both slots and all batches are freed before edits.
    unsafe {
        for i in 0..2 {
            assert_eq!(
                ds_doc_insert_curve_key(&mut doc, curves[i].into(), 0, 5., 1),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_doc_insert_quat_key(&mut doc, quats[i].into(), 0, pose.as_ptr(), 1),
                DS_STATUS_OK
            );
        }
        for (flags, active) in [
            (TrackFlags::SOLO, 0),
            (TrackFlags::SOLO | TrackFlags::MUTE, 1),
        ] {
            doc.0
                .set_track_properties(
                    group,
                    TrackProperties {
                        flags,
                        ..Default::default()
                    },
                )
                .unwrap();
            let mut curve_batch = ptr::null_mut();
            let mut quat_batch = ptr::null_mut();
            assert_eq!(
                ds_curve_batch_compile(&doc, scalar.as_ptr(), 2, &mut curve_batch),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_quat_batch_compile(&doc, rotation.as_ptr(), 2, &mut quat_batch),
                DS_STATUS_OK
            );
            let mut values = [3.; 2];
            let mut poses = [base; 2];
            let p = poses.as_mut_ptr().cast::<f64>();
            assert_eq!(
                ds_curve_batch_eval(
                    curve_batch,
                    &doc,
                    0,
                    values.as_ptr(),
                    values.as_mut_ptr(),
                    2
                ),
                DS_STATUS_OK
            );
            assert_eq!(
                ds_quat_batch_eval(quat_batch, &doc, 0, p, p, 2),
                DS_STATUS_OK
            );
            ds_curve_batch_free(curve_batch);
            ds_quat_batch_free(quat_batch);
            assert_eq!(values[active], 5.);
            assert_eq!(values[1 - active], 3.);
            assert_eq!(poses[active], pose);
            assert_eq!(poses[1 - active], base);
        }
    }
}

#[test]
fn ds_track_kind_matches_c_int32_abi() {
    assert_eq!(
        core::mem::size_of::<DsTrackKind>(),
        core::mem::size_of::<i32>()
    );
    assert_eq!(
        core::mem::align_of::<DsTrackKind>(),
        core::mem::align_of::<i32>()
    );
}
