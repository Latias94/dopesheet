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
