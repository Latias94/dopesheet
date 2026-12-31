//! Stress the exported C99 entry points with caller-owned buffers and handles.

use std::ffi::CStr;
use std::hint::black_box;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

use dopesheet_core::binary::{DSBIN_HEADER_LEN, decode_doc};
use dopesheet_core::eval::{
    BlendMode, CompiledCurveBatch, CompiledQuatBatch, CurveEvalRequest, EvalPolicy, QuatBlendMode,
    QuatEvalRequest,
};
use dopesheet_core::time::Tick;
use dopesheet_ffi::{
    DS_STATUS_CAPACITY_EXCEEDED, DS_STATUS_INVALID_ARGUMENT, DS_STATUS_INVALID_DATA,
    DS_STATUS_NULL_POINTER, DS_STATUS_OK, DS_STATUS_STALE_DOCUMENT, DsCurveBatch,
    DsCurveEvalRequest, DsDecodeLimits, DsDoc, DsQuatBatch, DsQuatEvalRequest, DsStatus, DsTrackId,
    ds_bytes_free, ds_curve_batch_compile, ds_curve_batch_eval, ds_curve_batch_free,
    ds_doc_add_curve_track, ds_doc_add_quat_track, ds_doc_decode_dsbin, ds_doc_encode_dsbin,
    ds_doc_free, ds_doc_insert_curve_key, ds_doc_insert_quat_key, ds_doc_new, ds_doc_track_count,
    ds_last_error, ds_quat_batch_compile, ds_quat_batch_eval, ds_quat_batch_free,
};

// Numeric enum values from dopesheet.h.
const CURVE_LINEAR: u8 = 1;
const CURVE_OVERRIDE: u8 = 0;
const CURVE_ADDITIVE: u8 = 1;
const QUAT_SLERP_INTERP: u8 = 1;
const QUAT_OVERRIDE: u8 = 0;
const QUAT_SLERP_BLEND: u8 = 1;

#[cfg(miri)]
const THREADS: usize = 4;
#[cfg(not(miri))]
const THREADS: usize = 8;

#[cfg(miri)]
const CURVES: usize = 8;
#[cfg(not(miri))]
const CURVES: usize = 256;

#[cfg(miri)]
const QUATS: usize = 4;
#[cfg(not(miri))]
const QUATS: usize = 64;
const FIRST_TICK: i64 = -9_007_199_254_740_993;
const KEY_SPACING: i64 = 128;
const SAMPLE_TICKS: usize = 512;
const POSES: [[f64; 4]; 4] = [
    [0.0, 0.0, 0.0, 1.0],
    [0.5, 0.5, 0.5, 0.5],
    [0.0, 1.0, 0.0, 0.0],
    [0.5, -0.5, 0.5, 0.5],
];

struct SyncDocPtr(*const DsDoc);

// SAFETY: ADR-0008 permits sharing a live C99 document for read-only calls. The
// owning Doc outlives the scoped workers, and all test mutations require &mut Doc.
unsafe impl Send for SyncDocPtr {}
// SAFETY: Workers borrow the same immutable document and own their mutable
// batches and buffers. Doc cannot be mutated or freed while they borrow it.
unsafe impl Sync for SyncDocPtr {}

struct Doc(SyncDocPtr);

impl Doc {
    fn new() -> Self {
        Self::from_owned(ds_doc_new(0xfedc_ba98_7654_3210))
    }

    fn from_owned(doc: *mut DsDoc) -> Self {
        assert!(
            !doc.is_null(),
            "expected an owned document: {}",
            last_error()
        );
        Self(SyncDocPtr(doc))
    }

    fn as_mut_ptr(&mut self) -> *mut DsDoc {
        self.0.0.cast_mut()
    }

    fn decode(bytes: &[u8], limits: &DsDecodeLimits) -> Self {
        let mut decoded = ptr::null_mut();
        // SAFETY: The input and limits are initialized and the result slot is writable and disjoint.
        expect_status(
            unsafe { ds_doc_decode_dsbin(bytes.as_ptr(), bytes.len(), limits, &mut decoded) },
            DS_STATUS_OK,
        );
        Self::from_owned(decoded)
    }

    fn encode(&self) -> EncodedBytes {
        let (mut bytes, mut len) = (ptr::null_mut(), 0);
        // SAFETY: The document stays live and the result slots are separate and writable.
        expect_status(
            unsafe { ds_doc_encode_dsbin(self.0.0, &mut bytes, &mut len) },
            DS_STATUS_OK,
        );
        EncodedBytes {
            ptr: NonNull::new(bytes).expect("encode returned a buffer"),
            len,
        }
    }
}

impl Drop for Doc {
    fn drop(&mut self) {
        // SAFETY: This owner returns its live, exclusively owned handle exactly once.
        unsafe { ds_doc_free(self.as_mut_ptr()) };
    }
}

struct EncodedBytes {
    ptr: NonNull<u8>,
    len: usize,
}

impl EncodedBytes {
    fn as_slice(&self) -> &[u8] {
        // SAFETY: Encode returned len initialized bytes. They stay live while borrowed.
        unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for EncodedBytes {
    fn drop(&mut self) {
        // SAFETY: This owner returns the original pointer and length exactly once.
        unsafe { ds_bytes_free(self.ptr.as_ptr(), self.len) };
    }
}

struct CurveBatch(NonNull<DsCurveBatch>);

impl CurveBatch {
    fn compile(doc: &SyncDocPtr, requests: &[DsCurveEvalRequest]) -> Self {
        let mut batch = ptr::null_mut();
        // SAFETY: The document and initialized requests stay live, with a disjoint result slot.
        expect_status(
            unsafe { ds_curve_batch_compile(doc.0, requests.as_ptr(), requests.len(), &mut batch) },
            DS_STATUS_OK,
        );
        Self(NonNull::new(batch).expect("compile returned a curve batch"))
    }

    fn eval(&mut self, doc: &SyncDocPtr, tick: i64, base: Option<&[f64]>, out: &mut [f64]) {
        assert!(base.is_none_or(|base| base.len() == out.len()));
        let dest = out.as_mut_ptr();
        let source = base.map_or(dest.cast_const(), <[f64]>::as_ptr);
        // SAFETY: The batch is exclusive and the document shared. Storage is live for out.len()
        // doubles, either disjoint through the Rust borrows or synchronized through one pointer.
        expect_status(
            unsafe { ds_curve_batch_eval(self.0.as_ptr(), doc.0, tick, source, dest, out.len()) },
            DS_STATUS_OK,
        );
    }
}

impl Drop for CurveBatch {
    fn drop(&mut self) {
        // SAFETY: This owner returns its live, exclusively owned batch exactly once.
        unsafe { ds_curve_batch_free(self.0.as_ptr()) };
    }
}

struct QuatBatch(NonNull<DsQuatBatch>);

impl QuatBatch {
    fn compile(doc: &SyncDocPtr, requests: &[DsQuatEvalRequest]) -> Self {
        let mut batch = ptr::null_mut();
        // SAFETY: The document and initialized requests stay live, with a disjoint result slot.
        expect_status(
            unsafe { ds_quat_batch_compile(doc.0, requests.as_ptr(), requests.len(), &mut batch) },
            DS_STATUS_OK,
        );
        Self(NonNull::new(batch).expect("compile returned a quaternion batch"))
    }

    fn eval(
        &mut self,
        doc: &SyncDocPtr,
        tick: i64,
        base: Option<&[[f64; 4]]>,
        out: &mut [[f64; 4]],
    ) {
        assert!(base.is_none_or(|base| base.len() == out.len()));
        let dest = out.as_mut_ptr();
        let source = base.map_or(dest.cast_const(), <[[f64; 4]]>::as_ptr);
        // SAFETY: The batch is exclusive and the document shared. Each live slot has four doubles.
        // Rust borrows separate the ranges for disjoint calls. In-place calls use the same pointer.
        expect_status(
            unsafe {
                ds_quat_batch_eval(
                    self.0.as_ptr(),
                    doc.0,
                    tick,
                    source.cast(),
                    dest.cast(),
                    out.len(),
                )
            },
            DS_STATUS_OK,
        );
    }
}

impl Drop for QuatBatch {
    fn drop(&mut self) {
        // SAFETY: This owner returns its live, exclusively owned batch exactly once.
        unsafe { ds_quat_batch_free(self.0.as_ptr()) };
    }
}

fn last_error() -> String {
    let message = ds_last_error();
    assert!(!message.is_null());
    // SAFETY: ADR-0008 guarantees a live NUL-terminated string until the next ABI call on this thread.
    unsafe { CStr::from_ptr(message) }
        .to_str()
        .unwrap()
        .to_owned()
}

#[track_caller]
fn expect_status(actual: DsStatus, expected: DsStatus) {
    assert_eq!(actual, expected, "{}", last_error());
    if expected != DS_STATUS_OK {
        assert!(
            !last_error().is_empty(),
            "status {actual} needs a diagnostic"
        );
    }
}

struct Scene {
    doc: Doc,
    curves: Vec<DsCurveEvalRequest>,
    quats: Vec<DsQuatEvalRequest>,
}

fn make_scene(curve_count: usize, quat_count: usize) -> Scene {
    assert!(curve_count.is_power_of_two());
    assert!(quat_count == 0 || quat_count.is_power_of_two());
    let mut doc = Doc::new();
    let mut curves = Vec::with_capacity(curve_count);
    let mut quats = Vec::with_capacity(quat_count);
    for index in 0..curve_count {
        let mut track = DsTrackId {
            index: 0,
            generation: 0,
        };
        // SAFETY: The document and stack result slot are live, exclusive and disjoint.
        expect_status(
            unsafe { ds_doc_add_curve_track(doc.as_mut_ptr(), index as f64 / 8.0, &mut track) },
            DS_STATUS_OK,
        );
        for key in 0..4 {
            let tick = FIRST_TICK + key * KEY_SPACING;
            let value = ((index * 17 + key as usize * 23) % 257) as f64 / 16.0 - 8.0;
            // SAFETY: The scene builder exclusively owns the live document.
            expect_status(
                unsafe {
                    ds_doc_insert_curve_key(doc.as_mut_ptr(), track, tick, value, CURVE_LINEAR)
                },
                DS_STATUS_OK,
            );
        }
        let additive = index % 3 == 0;
        curves.push(DsCurveEvalRequest {
            track,
            slot: (index * 37) % curve_count,
            weight: if additive { 0.25 } else { 1.0 },
            blend: if additive {
                CURVE_ADDITIVE
            } else {
                CURVE_OVERRIDE
            },
        });
    }
    for index in 0..quat_count {
        let mut track = DsTrackId {
            index: 0,
            generation: 0,
        };
        // SAFETY: The document and stack result slot are live, exclusive and disjoint.
        expect_status(
            unsafe { ds_doc_add_quat_track(doc.as_mut_ptr(), &mut track) },
            DS_STATUS_OK,
        );
        for key in 0..4 {
            let tick = FIRST_TICK + key * KEY_SPACING;
            let pose = &POSES[(index + key as usize) % POSES.len()];
            // SAFETY: The document is exclusive and pose provides four initialized doubles.
            expect_status(
                unsafe {
                    ds_doc_insert_quat_key(
                        doc.as_mut_ptr(),
                        track,
                        tick,
                        pose.as_ptr(),
                        QUAT_SLERP_INTERP,
                    )
                },
                DS_STATUS_OK,
            );
        }
        let blended = index % 2 == 0;
        quats.push(DsQuatEvalRequest {
            track,
            slot: (index * 37) % quat_count,
            weight: if blended { 0.5 } else { 1.0 },
            blend: if blended {
                QUAT_SLERP_BLEND
            } else {
                QUAT_OVERRIDE
            },
        });
    }
    Scene { doc, curves, quats }
}

fn rust_curve_requests(requests: &[DsCurveEvalRequest]) -> Vec<CurveEvalRequest> {
    requests
        .iter()
        .map(|request| CurveEvalRequest {
            track: request.track.into(),
            slot: request.slot,
            weight: request.weight,
            blend: if request.blend == CURVE_ADDITIVE {
                BlendMode::Additive
            } else {
                BlendMode::Override
            },
        })
        .collect()
}

fn sample_index(frame: usize) -> usize {
    // Alternate runs of adjacent ticks and jumps across several key spans.
    let stride = if (frame / 64) & 1 == 0 { 1 } else { 227 };
    (frame * stride) % SAMPLE_TICKS
}

fn sample_tick(index: usize) -> i64 {
    FIRST_TICK - 64 + index as i64
}

struct ReferenceSamples {
    curve_base: Vec<f64>,
    quat_base: Vec<[f64; 4]>,
    curves: Vec<Vec<f64>>,
    quats: Vec<Vec<[f64; 4]>>,
}

fn reference_samples(scene: &Scene) -> ReferenceSamples {
    let core = decode_doc(scene.doc.encode().as_slice()).unwrap();
    let mut curve_batch = CompiledCurveBatch::new();
    curve_batch
        .compile_with_policy(
            &core,
            &rust_curve_requests(&scene.curves),
            CURVES + 2,
            EvalPolicy::playback(),
        )
        .unwrap();
    let quat_requests: Vec<_> = scene
        .quats
        .iter()
        .map(|request| QuatEvalRequest {
            track: request.track.into(),
            slot: request.slot,
            weight: request.weight,
            blend: if request.blend == QUAT_SLERP_BLEND {
                QuatBlendMode::Slerp
            } else {
                QuatBlendMode::Override
            },
        })
        .collect();
    let mut quat_batch = CompiledQuatBatch::new();
    quat_batch
        .compile_with_policy(&core, &quat_requests, EvalPolicy::playback())
        .unwrap();

    // The trailing slots exercise the C API's preservation of unused base values.
    let curve_base: Vec<_> = (0..CURVES + 2).map(|slot| -0.25 * slot as f64).collect();
    let quat_base: Vec<_> = (0..QUATS + 2)
        .map(|slot| POSES[slot % POSES.len()])
        .collect();
    let mut curves = Vec::with_capacity(SAMPLE_TICKS);
    let mut quats = Vec::with_capacity(SAMPLE_TICKS);
    for index in 0..SAMPLE_TICKS {
        let time = Tick(sample_tick(index)).into();
        let mut curve_out = vec![0.0; curve_base.len()];
        let mut quat_out = quat_base.clone();
        curve_batch
            .evaluate(&core, time, &curve_base, &mut curve_out)
            .unwrap();
        quat_batch.evaluate(&core, time, &mut quat_out).unwrap();
        curves.push(curve_out);
        quats.push(quat_out);
    }
    ReferenceSamples {
        curve_base,
        quat_base,
        curves,
        quats,
    }
}

fn assert_same_bits(actual: &[f64], expected: &[f64], worker: usize, frame: usize) {
    assert_eq!(actual.len(), expected.len());
    for (component, (&actual, &expected)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "worker {worker}, frame {frame}, component {component}"
        );
    }
}

fn threaded_evaluations(frames: usize) -> Duration {
    let scene = make_scene(CURVES, QUATS);
    let reference = reference_samples(&scene);
    let start = Barrier::new(THREADS);
    let elapsed = Instant::now();
    thread::scope(|scope| {
        for worker in 0..THREADS {
            let (doc, curves, quats) = (&scene.doc.0, &scene.curves, &scene.quats);
            let (start, reference) = (&start, &reference);
            scope.spawn(move || {
                start.wait();
                let mut curve_batch = CurveBatch::compile(doc, curves);
                let mut quat_batch = QuatBatch::compile(doc, quats);
                let mut curve_out = vec![0.0; reference.curve_base.len()];
                let mut quat_out = vec![[0.0; 4]; reference.quat_base.len()];
                for frame in 0..frames {
                    let index = sample_index(frame);
                    let tick = sample_tick(index);
                    if (frame + worker) % 2 == 0 {
                        curve_out.copy_from_slice(&reference.curve_base);
                        quat_out.copy_from_slice(&reference.quat_base);
                        curve_batch.eval(doc, tick, None, &mut curve_out);
                        quat_batch.eval(doc, tick, None, &mut quat_out);
                    } else {
                        curve_batch.eval(doc, tick, Some(&reference.curve_base), &mut curve_out);
                        quat_batch.eval(doc, tick, Some(&reference.quat_base), &mut quat_out);
                    }
                    assert_same_bits(&curve_out, &reference.curves[index], worker, frame);
                    assert_same_bits(
                        quat_out.as_flattened(),
                        reference.quats[index].as_flattened(),
                        worker,
                        frame,
                    );
                }
            });
        }
    });
    elapsed.elapsed()
}

fn archive_limits(len: usize) -> DsDecodeLimits {
    DsDecodeLimits {
        max_input_bytes: len,
        max_tracks: 6,
        max_total_keys: 24,
        max_total_clips: 0,
        max_total_markers: 0,
        max_modifiers_per_track: 0,
        max_string_bytes: 16,
        max_peak_memory_bytes: 64 * 1024,
        max_validation_work_units: 128,
    }
}

fn archive_cycles(doc: &Doc, cycles: usize) -> (Duration, usize) {
    let expected = doc.encode();
    let limits = archive_limits(expected.len);
    let start = Instant::now();
    for cycle in 0..cycles {
        let encoded = doc.encode();
        let decoded = Doc::decode(encoded.as_slice(), &limits);
        // The decoded document owns everything it needs after the input allocation is freed.
        drop(encoded);
        assert_eq!(
            decoded.encode().as_slice(),
            expected.as_slice(),
            "archive cycle {cycle}"
        );
    }
    (start.elapsed(), expected.len)
}

fn check_corrupt_archives(doc: &Doc) {
    let bytes = doc.encode();
    let mut limits = archive_limits(bytes.len);
    #[cfg(miri)]
    const CORRUPT_CASES: usize = 25;
    #[cfg(not(miri))]
    const CORRUPT_CASES: usize = 500;
    for case in 0..CORRUPT_CASES {
        let mut corrupt = bytes.as_slice().to_vec();
        let mask = 1 << (case % 8);
        match case % 5 {
            0 => corrupt[case % 4] ^= mask,
            1 => corrupt[8 + case % 4] ^= mask,
            2 => corrupt[12 + case % 4] ^= mask,
            3 => corrupt[DSBIN_HEADER_LEN + (case * 31) % (bytes.len - DSBIN_HEADER_LEN)] ^= mask,
            _ => corrupt.truncate((case * 17) % bytes.len),
        }
        let mut decoded = ptr::null_mut();
        // SAFETY: Corruption affects only byte contents, with a live input, limits and result slot.
        let status =
            unsafe { ds_doc_decode_dsbin(corrupt.as_ptr(), corrupt.len(), &limits, &mut decoded) };
        assert_eq!(
            status,
            DS_STATUS_INVALID_DATA,
            "corrupt case {case}: {}",
            last_error()
        );
        assert!(!last_error().is_empty(), "corrupt case {case}");
        assert!(decoded.is_null(), "corrupt case {case} published a handle");
    }

    limits.max_total_keys -= 1;
    let mut decoded = ptr::null_mut();
    // SAFETY: Both inputs are initialized and the result slot is separate and writable.
    expect_status(
        unsafe { ds_doc_decode_dsbin(bytes.ptr.as_ptr(), bytes.len, &limits, &mut decoded) },
        DS_STATUS_CAPACITY_EXCEEDED,
    );
    assert!(decoded.is_null());
}

fn check_invalid_calls(scene: &mut Scene) {
    let mut curves = CurveBatch::compile(&scene.doc.0, &scene.curves);
    let mut quats = QuatBatch::compile(&scene.doc.0, &scene.quats);
    let curve = scene.curves[0];
    let quat = scene.quats[0];
    let mut scalar_storage = [1.0; 5];
    let mut quat_storage = [2.0; 9];
    let scalar = scalar_storage.as_mut_ptr();
    let rotation = quat_storage.as_mut_ptr();
    // SAFETY: Both pointers in each call cover the requested slot count in the same live array.
    // The ABI checks these deliberately offset ranges before creating any Rust slices.
    unsafe {
        expect_status(
            ds_curve_batch_eval(
                curves.0.as_ptr(),
                scene.doc.0.0,
                FIRST_TICK,
                scalar,
                scalar.add(1),
                4,
            ),
            DS_STATUS_INVALID_ARGUMENT,
        );
        expect_status(
            ds_quat_batch_eval(
                quats.0.as_ptr(),
                scene.doc.0.0,
                FIRST_TICK,
                rotation,
                rotation.add(1),
                2,
            ),
            DS_STATUS_INVALID_ARGUMENT,
        );
    }
    assert_eq!(scalar_storage.map(f64::to_bits), [1.0_f64.to_bits(); 5]);
    assert_eq!(quat_storage.map(f64::to_bits), [2.0_f64.to_bits(); 9]);

    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let invalid_curve = DsCurveEvalRequest {
            weight: value,
            ..curve
        };
        let invalid_quat = DsQuatEvalRequest {
            weight: value,
            ..quat
        };
        let invalid_pose = [value, 0.0, 0.0, 1.0];
        let (mut out_curve, mut out_quat) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: Requests and the pose are live, the result slots are disjoint, and the
        // document owner allows exclusive access for the insertion attempts.
        unsafe {
            expect_status(
                ds_curve_batch_compile(scene.doc.0.0, &invalid_curve, 1, &mut out_curve),
                DS_STATUS_INVALID_ARGUMENT,
            );
            expect_status(
                ds_quat_batch_compile(scene.doc.0.0, &invalid_quat, 1, &mut out_quat),
                DS_STATUS_INVALID_ARGUMENT,
            );
            expect_status(
                ds_doc_insert_curve_key(
                    scene.doc.as_mut_ptr(),
                    curve.track,
                    FIRST_TICK + 1,
                    value,
                    CURVE_LINEAR,
                ),
                DS_STATUS_INVALID_ARGUMENT,
            );
            expect_status(
                ds_doc_insert_quat_key(
                    scene.doc.as_mut_ptr(),
                    quat.track,
                    FIRST_TICK + 1,
                    invalid_pose.as_ptr(),
                    QUAT_SLERP_INTERP,
                ),
                DS_STATUS_INVALID_ARGUMENT,
            );
        }
        assert!(out_curve.is_null() && out_quat.is_null());
    }

    let mut count = 0;
    let mut decoded = ptr::null_mut();
    // SAFETY: Nulls exercise documented rejection. Non-null outputs are live and writable.
    unsafe {
        expect_status(
            ds_doc_track_count(ptr::null(), &mut count),
            DS_STATUS_NULL_POINTER,
        );
        expect_status(
            ds_doc_decode_dsbin(ptr::null(), 1, ptr::null(), &mut decoded),
            DS_STATUS_NULL_POINTER,
        );
        expect_status(
            ds_doc_encode_dsbin(scene.doc.0.0, ptr::null_mut(), &mut count),
            DS_STATUS_NULL_POINTER,
        );
        expect_status(
            ds_curve_batch_eval(
                ptr::null_mut(),
                scene.doc.0.0,
                FIRST_TICK,
                ptr::null(),
                ptr::null_mut(),
                0,
            ),
            DS_STATUS_NULL_POINTER,
        );
        expect_status(
            ds_quat_batch_eval(
                ptr::null_mut(),
                scene.doc.0.0,
                FIRST_TICK,
                ptr::null(),
                ptr::null_mut(),
                0,
            ),
            DS_STATUS_NULL_POINTER,
        );
        ds_doc_free(ptr::null_mut());
        ds_bytes_free(ptr::null_mut(), 0);
        ds_curve_batch_free(ptr::null_mut());
        ds_quat_batch_free(ptr::null_mut());
    }
    assert!(decoded.is_null());
    assert!(last_error().is_empty());

    let (curve_base, quat_base) = ([1.0; 4], [POSES[0]; 2]);
    let (mut curve_out, mut quat_out) = ([0.0; 4], [[0.0; 4]; 2]);
    curves.eval(&scene.doc.0, FIRST_TICK, Some(&curve_base), &mut curve_out);
    quats.eval(&scene.doc.0, FIRST_TICK, Some(&quat_base), &mut quat_out);
    let old_scalar_bits = curve_out.map(f64::to_bits);
    let old_quat_bits = quat_out.map(|quat| quat.map(f64::to_bits));

    // SAFETY: No worker is using the document. The insertion has exclusive access, then both
    // calls read the live document with exclusive batches and disjoint buffers of the given sizes.
    unsafe {
        expect_status(
            ds_doc_insert_curve_key(
                scene.doc.as_mut_ptr(),
                curve.track,
                FIRST_TICK + 1,
                2.0,
                CURVE_LINEAR,
            ),
            DS_STATUS_OK,
        );
        expect_status(
            ds_curve_batch_eval(
                curves.0.as_ptr(),
                scene.doc.0.0,
                FIRST_TICK,
                curve_base.as_ptr(),
                curve_out.as_mut_ptr(),
                curve_out.len(),
            ),
            DS_STATUS_STALE_DOCUMENT,
        );
        expect_status(
            ds_quat_batch_eval(
                quats.0.as_ptr(),
                scene.doc.0.0,
                FIRST_TICK,
                quat_base.as_ptr().cast(),
                quat_out.as_mut_ptr().cast(),
                quat_out.len(),
            ),
            DS_STATUS_STALE_DOCUMENT,
        );
    }
    assert_eq!(curve_out.map(f64::to_bits), old_scalar_bits);
    assert_eq!(quat_out.map(|quat| quat.map(f64::to_bits)), old_quat_bits);
}

fn report_curve_overhead() {
    const CHANNELS: usize = 16_384;
    const FRAMES: usize = 1_024;
    let scene = make_scene(CHANNELS, 0);
    let core = decode_doc(scene.doc.encode().as_slice()).unwrap();
    let mut rust = CompiledCurveBatch::new();
    rust.compile_with_policy(
        &core,
        &rust_curve_requests(&scene.curves),
        CHANNELS,
        EvalPolicy::playback(),
    )
    .unwrap();
    let mut ffi = CurveBatch::compile(&scene.doc.0, &scene.curves);
    let base = vec![0.5; CHANNELS];
    let (mut rust_out, mut ffi_out) = (vec![0.0; CHANNELS], vec![0.0; CHANNELS]);
    let warm_tick = sample_tick(123);
    ffi.eval(&scene.doc.0, warm_tick, Some(&base), &mut ffi_out);
    rust.evaluate(&core, Tick(warm_tick).into(), &base, &mut rust_out)
        .unwrap();
    assert_same_bits(&ffi_out, &rust_out, 0, 0);

    let start = Instant::now();
    for frame in 0..FRAMES {
        // SAFETY: The batch is local and exclusive, the document live, and the buffers disjoint
        // and valid for CHANNELS doubles. Black-boxing the pointers preserves their extents.
        let status = unsafe {
            ds_curve_batch_eval(
                ffi.0.as_ptr(),
                scene.doc.0.0,
                sample_tick(sample_index(frame)),
                black_box(base.as_ptr()),
                black_box(ffi_out.as_mut_ptr()),
                CHANNELS,
            )
        };
        expect_status(status, DS_STATUS_OK);
        black_box(&ffi_out);
    }
    let ffi_elapsed = start.elapsed();
    let start = Instant::now();
    for frame in 0..FRAMES {
        let time = Tick(sample_tick(sample_index(frame))).into();
        rust.evaluate(&core, time, black_box(&base), black_box(&mut rust_out))
            .unwrap();
        black_box(&rust_out);
    }
    let rust_elapsed = start.elapsed();
    assert_same_bits(&ffi_out, &rust_out, 0, FRAMES - 1);

    let ffi_ns = ffi_elapsed.as_secs_f64() * 1e9 / FRAMES as f64;
    let rust_ns = rust_elapsed.as_secs_f64() * 1e9 / FRAMES as f64;
    println!(
        "case=ffi_curve_overhead channels={CHANNELS} calls={FRAMES} ffi_ns_per_call={ffi_ns:.1} rust_ns_per_call={rust_ns:.1} overhead_ns_per_call={:.1} ratio={:.3}",
        ffi_ns - rust_ns,
        ffi_ns / rust_ns
    );
}

#[test]
fn ffi_multithreaded_shared_doc_per_thread_batches_stress() {
    #[cfg(miri)]
    const FRAMES: usize = 16;
    #[cfg(not(miri))]
    const FRAMES: usize = 2_000;
    threaded_evaluations(FRAMES);
}

#[test]
fn ffi_dsbin_encode_decode_lifecycle_and_adversarial_stress() {
    #[cfg(miri)]
    const CYCLES: usize = 8;
    #[cfg(not(miri))]
    const CYCLES: usize = 500;
    let mut scene = make_scene(4, 2);
    archive_cycles(&scene.doc, CYCLES);
    check_corrupt_archives(&scene.doc);
    check_invalid_calls(&mut scene);
}

#[test]
#[ignore = "release-only C99 concurrency and overhead soak"]
fn soak_ffi_8_threads_50k_evals_and_overhead_report() {
    const FRAMES: usize = 50_000;
    const CYCLES: usize = 5_000;
    let elapsed = threaded_evaluations(FRAMES).as_secs_f64();
    println!(
        "case=ffi_threaded threads={THREADS} frames_per_thread={FRAMES} curve_channels={CURVES} quat_channels={QUATS} elapsed_ms={:.3} frames_per_sec={:.0} parity=bit_exact",
        elapsed * 1_000.0,
        (THREADS * FRAMES) as f64 / elapsed
    );

    let scene = make_scene(4, 2);
    let (elapsed, len) = archive_cycles(&scene.doc, CYCLES);
    let elapsed = elapsed.as_secs_f64();
    println!(
        "case=ffi_dsbin cycles={CYCLES} archive_bytes={len} elapsed_ms={:.3} cycles_per_sec={:.0} parity=bit_exact",
        elapsed * 1_000.0,
        CYCLES as f64 / elapsed
    );
    report_curve_overhead();
}
