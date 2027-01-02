//! C99 boundary for Dopesheet documents, `.dsbin` archives, and compiled evaluation.
//!
//! Compare [`ds_abi_version`] against [`DS_ABI_VERSION`] (`1`) before using a loaded library.
//! Both single-threaded batches ([`DsCurveBatch`], [`DsQuatBatch`]) and immutable multi-threaded
//! playback plans ([`DsCurvePlan`], [`DsQuatPlan`], [`DsGroupPlan`] paired with one exclusive
//! [`DsPlaybackScratch`] per worker thread) share the same `EvalPolicy::playback()` semantics by
//! default (`DS_EVAL_PLAYBACK`), with explicit plan flags available to override mute/lock/solo.
//!
//! The public contract for pointers, buffer lengths, and synchronization lives in
//! [`dopesheet.h`](https://github.com/Latias94/dopesheet/blob/main/crates/dopesheet-ffi/include/dopesheet.h)
//! and the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md).
//! The safety requirements below apply to non-null pointers. Null arguments follow the documented
//! input and error rules.

mod error;
mod plan;
pub use plan::*;

fn curve_requests(requests: &[DsCurveEvalRequest]) -> Result<Vec<CurveEvalRequest>> {
    requests
        .iter()
        .map(|req| {
            check_slot::<f64>(req.slot)?;
            let blend = match req.blend {
                0 => BlendMode::Override,
                1 => BlendMode::Additive,
                _ => {
                    return Err(Error::new(
                        DS_STATUS_INVALID_ARGUMENT,
                        "unknown curve blend mode",
                    ));
                }
            };
            Ok(CurveEvalRequest {
                track: req.track.into(),
                slot: req.slot,
                weight: req.weight,
                blend,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;

use std::ffi::c_char;
use std::ops::Range;
use std::{ptr, slice};

use dopesheet_core::binary::{DecodeLimits, decode_doc_with_limits, encode_doc};
use dopesheet_core::curve::{Interpolation, KeyTangent, QuatInterp};
use dopesheet_core::eval::{
    BlendMode, CompiledCurveBatch, CompiledQuatBatch, CurveEvalRequest, EvalPolicy, QuatBlendMode,
    QuatEvalRequest, evaluate_curve_at, evaluate_quat_at,
};
use dopesheet_core::id::{DocId, TrackId};
use dopesheet_core::model::{CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackKind};
use dopesheet_core::time::Tick;

pub use error::{
    DS_STATUS_CAPACITY_EXCEEDED, DS_STATUS_INTERNAL_PANIC, DS_STATUS_INVALID_ARGUMENT,
    DS_STATUS_INVALID_DATA, DS_STATUS_NULL_POINTER, DS_STATUS_OK, DS_STATUS_OUT_OF_RANGE,
    DS_STATUS_STALE_DOCUMENT, DsStatus,
};
use error::{Error, Result};

pub const DS_ABI_VERSION: u32 = 1;

/// Opaque owner of a timeline document.
#[derive(Debug)]
pub struct DsDoc(TimelineDoc);

/// Opaque owner of a compiled scalar batch and its reusable scratch storage.
#[derive(Debug)]
pub struct DsCurveBatch {
    compiled: CompiledCurveBatch,
    scratch: Vec<f64>,
}

/// Opaque owner of a compiled quaternion batch.
#[derive(Debug)]
pub struct DsQuatBatch(CompiledQuatBatch);

// The C contract permits shared document reads and transfer of ownership across threads.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<DsDoc>();
    assert_sync::<DsDoc>();
    assert_send::<DsCurveBatch>();
    assert_send::<DsQuatBatch>();
};

/// A generational track ID within a document.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DsTrackId {
    pub index: u32,
    pub generation: u32,
}

impl From<DsTrackId> for TrackId {
    fn from(track: DsTrackId) -> Self {
        Self::from_raw(track.index, track.generation)
    }
}

impl From<TrackId> for DsTrackId {
    fn from(track: TrackId) -> Self {
        Self {
            index: track.index(),
            generation: track.generation(),
        }
    }
}

/// Stable C tags independent of the declaration order of the core variants.
#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DsTrackKind {
    Group = 0,
    Curve = 1,
    Quat = 2,
    Discrete = 3,
    Clip = 4,
    Marker = 5,
}

pub use DsTrackKind::{
    Clip as DS_TRACK_KIND_CLIP, Curve as DS_TRACK_KIND_CURVE, Discrete as DS_TRACK_KIND_DISCRETE,
    Group as DS_TRACK_KIND_GROUP, Marker as DS_TRACK_KIND_MARKER, Quat as DS_TRACK_KIND_QUAT,
};

impl From<&TrackKind> for DsTrackKind {
    fn from(kind: &TrackKind) -> Self {
        match kind {
            TrackKind::Group => Self::Group,
            TrackKind::Curve(_) => Self::Curve,
            TrackKind::Quat(_) => Self::Quat,
            TrackKind::Discrete(_) => Self::Discrete,
            TrackKind::Clip(_) => Self::Clip,
            TrackKind::Marker(_) => Self::Marker,
        }
    }
}

/// C layout of the `.dsbin` resource budgets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DsDecodeLimits {
    pub max_input_bytes: usize,
    pub max_tracks: usize,
    pub max_total_keys: usize,
    pub max_total_clips: usize,
    pub max_total_markers: usize,
    pub max_modifiers_per_track: usize,
    pub max_string_bytes: usize,
    pub max_peak_memory_bytes: usize,
    pub max_validation_work_units: u64,
}

impl From<DsDecodeLimits> for DecodeLimits {
    fn from(limits: DsDecodeLimits) -> Self {
        Self {
            max_input_bytes: limits.max_input_bytes,
            max_tracks: limits.max_tracks,
            max_total_keys: limits.max_total_keys,
            max_total_clips: limits.max_total_clips,
            max_total_markers: limits.max_total_markers,
            max_modifiers_per_track: limits.max_modifiers_per_track,
            max_string_bytes: limits.max_string_bytes,
            max_peak_memory_bytes: limits.max_peak_memory_bytes,
            max_validation_work_units: limits.max_validation_work_units,
        }
    }
}

impl From<DecodeLimits> for DsDecodeLimits {
    fn from(limits: DecodeLimits) -> Self {
        let DecodeLimits {
            max_input_bytes,
            max_tracks,
            max_total_keys,
            max_total_clips,
            max_total_markers,
            max_modifiers_per_track,
            max_string_bytes,
            max_peak_memory_bytes,
            max_validation_work_units,
        } = limits;
        Self {
            max_input_bytes,
            max_tracks,
            max_total_keys,
            max_total_clips,
            max_total_markers,
            max_modifiers_per_track,
            max_string_bytes,
            max_peak_memory_bytes,
            max_validation_work_units,
        }
    }
}

/// Returns the tighter limit for every resource. Zero remains a hard limit.
#[unsafe(no_mangle)]
pub extern "C" fn ds_decode_limits_tighten(a: DsDecodeLimits, b: DsDecodeLimits) -> DsDecodeLimits {
    error::call(
        |_| DsDecodeLimits::default(),
        || Ok(DecodeLimits::from(a).tighten(DecodeLimits::from(b)).into()),
    )
}

/// C layout of one weighted scalar write.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DsCurveEvalRequest {
    pub track: DsTrackId,
    pub slot: usize,
    pub weight: f64,
    pub blend: u8,
}

/// C layout of one weighted quaternion write.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DsQuatEvalRequest {
    pub track: DsTrackId,
    pub slot: usize,
    pub weight: f64,
    pub blend: u8,
}

fn check_pointer<T>(pointer: *const T, name: &str) -> Result<()> {
    if pointer.is_null() {
        return Err(Error::new(
            DS_STATUS_NULL_POINTER,
            format!("{name} is NULL"),
        ));
    }
    if !pointer.is_aligned() {
        return Err(Error::new(
            DS_STATUS_INVALID_ARGUMENT,
            format!("{name} is misaligned"),
        ));
    }
    Ok(())
}

fn array_range<T>(pointer: *const T, len: usize, name: &str) -> Result<Range<usize>> {
    if len == 0 {
        return Ok(0..0);
    }
    check_pointer(pointer, name)?;
    let start = pointer.addr();
    let end = len
        .checked_mul(size_of::<T>())
        .filter(|&bytes| bytes <= isize::MAX as usize)
        .and_then(|bytes| start.checked_add(bytes))
        .ok_or_else(|| {
            Error::new(
                DS_STATUS_INVALID_ARGUMENT,
                format!("{name} range overflows"),
            )
        })?;
    Ok(start..end)
}

// The caller supplies a readable, initialized array valid for the returned lifetime.
unsafe fn input_slice<'a, T>(pointer: *const T, len: usize, name: &str) -> Result<&'a [T]> {
    if len == 0 {
        return Ok(&[]);
    }
    array_range(pointer, len, name)?;
    // SAFETY: The caller provides the readable array. Its address and length passed the checks.
    Ok(unsafe { slice::from_raw_parts(pointer, len) })
}

fn buffers_are_in_place<T>(base: *const T, out: *mut T, len: usize) -> Result<bool> {
    check_buffers(base, len, out, len)
}

fn check_buffers<T>(base: *const T, base_len: usize, out: *mut T, out_len: usize) -> Result<bool> {
    let base_range = array_range(base, base_len, "base_values")?;
    let out_range = array_range(out, out_len, "out_values")?;
    if ptr::eq(base, out.cast_const()) {
        return Ok(true);
    }
    if base_range.start < out_range.end && out_range.start < base_range.end {
        return Err(Error::new(
            DS_STATUS_INVALID_ARGUMENT,
            "base_values and out_values partially overlap",
        ));
    }
    Ok(false)
}

fn check_batch(is_current: bool, required: usize, available: usize) -> Result<()> {
    if !is_current {
        return Err(Error::new(
            DS_STATUS_STALE_DOCUMENT,
            "batch was compiled for a different document instance or publication",
        ));
    }
    if available < required {
        return Err(Error::new(
            DS_STATUS_CAPACITY_EXCEEDED,
            format!("batch needs {required} slots, got {available}"),
        ));
    }
    Ok(())
}

fn check_slot<T>(slot: usize) -> Result<()> {
    if slot >= isize::MAX as usize / size_of::<T>() {
        return Err(Error::new(
            DS_STATUS_OUT_OF_RANGE,
            "slot index exceeds array limits",
        ));
    }
    Ok(())
}

/// Returns the C ABI revision.
#[unsafe(no_mangle)]
pub extern "C" fn ds_abi_version() -> u32 {
    error::call(|_| 0, || Ok(DS_ABI_VERSION))
}

/// Borrows the most recent error on the calling thread until the next ABI call.
#[unsafe(no_mangle)]
pub extern "C" fn ds_last_error() -> *const c_char {
    error::last_error()
}

/// Clears the calling thread's error.
#[unsafe(no_mangle)]
pub extern "C" fn ds_clear_last_error() {
    error::call(|_| (), || Ok(()));
}

/// Creates an empty timeline document. Returns null on failure.
#[unsafe(no_mangle)]
pub extern "C" fn ds_doc_new(doc_id: u64) -> *mut DsDoc {
    error::call(
        |_| ptr::null_mut(),
        || {
            Ok(Box::into_raw(Box::new(DsDoc(TimelineDoc::new(DocId(
                doc_id,
            ))))))
        },
    )
}

/// Decodes a new document from a `.dsbin` archive.
///
/// # Safety
/// `bytes` must be readable for `len` initialized bytes. Optional limits must be
/// initialized when non-null. `out_doc` must be writable and must not alias the inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_decode_dsbin(
    bytes: *const u8,
    len: usize,
    limits_or_null: *const DsDecodeLimits,
    out_doc: *mut *mut DsDoc,
) -> DsStatus {
    error::status(|| {
        check_pointer(out_doc, "out_doc")?;
        let limits = if limits_or_null.is_null() {
            DecodeLimits::default()
        } else {
            check_pointer(limits_or_null, "limits_or_null")?;
            // SAFETY: Non-null limits point to an aligned, initialized input.
            unsafe { limits_or_null.read() }.into()
        };
        // SAFETY: The caller provides `len` readable bytes or a zero-length input.
        let input = unsafe { input_slice(bytes, len, "bytes")? };
        let doc = decode_doc_with_limits(input, limits).map_err(Error::decode)?;
        // SAFETY: The checked result slot is writable and disjoint from the inputs.
        unsafe { out_doc.write(Box::into_raw(Box::new(DsDoc(doc)))) };
        Ok(())
    })
}

/// Encodes a document to a newly allocated `.dsbin` buffer.
///
/// # Safety
/// `doc` must be a live, read-only borrow. The two result slots must be writable
/// and disjoint from each other and the document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_encode_dsbin(
    doc: *const DsDoc,
    out_bytes: *mut *mut u8,
    out_len: *mut usize,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_bytes, "out_bytes")?;
        check_pointer(out_len, "out_len")?;
        // SAFETY: The caller keeps the checked document live and shared for the call.
        let bytes = encode_doc(unsafe { &(*doc).0 })?.into_boxed_slice();
        let len = bytes.len();
        let bytes = Box::into_raw(bytes).cast::<u8>();
        // SAFETY: The caller provides distinct writable slots. The buffer transfers to C.
        unsafe {
            out_bytes.write(bytes);
            out_len.write(len);
        }
        Ok(())
    })
}

/// Releases a buffer allocated by [`ds_doc_encode_dsbin`].
///
/// # Safety
/// Supply null or the original, exclusively owned allocation and its exact length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_bytes_free(bytes: *mut u8, len: usize) {
    error::call(
        |_| (),
        || {
            if !bytes.is_null() {
                let buffer = ptr::slice_from_raw_parts_mut(bytes, len);
                // SAFETY: The original pointer and length reconstruct the boxed slice once.
                drop(unsafe { Box::from_raw(buffer) });
            }
            Ok(())
        },
    );
}

/// Releases an owned document handle.
///
/// # Safety
/// Supply null or an exclusively owned live handle from this library, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_free(doc: *mut DsDoc) {
    error::call(
        |_| (),
        || {
            if !doc.is_null() {
                // SAFETY: The caller transfers the still-live document allocation back once.
                drop(unsafe { Box::from_raw(doc) });
            }
            Ok(())
        },
    );
}

/// Reads the logical document ID.
///
/// # Safety
/// `doc` must be a live, read-only borrow and `out_doc_id` must be writable and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_id(doc: *const DsDoc, out_doc_id: *mut u64) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_doc_id, "out_doc_id")?;
        // SAFETY: The caller supplies a live shared handle and a separate writable slot.
        unsafe { out_doc_id.write((*doc).0.doc_id().0) };
        Ok(())
    })
}

/// Counts live tracks, including groups and other track kinds loaded from archives.
///
/// # Safety
/// `doc` must be a live, read-only borrow and `out_count` must be writable and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_track_count(doc: *const DsDoc, out_count: *mut usize) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_count, "out_count")?;
        // SAFETY: The caller supplies a live shared handle and a separate writable slot.
        unsafe { out_count.write((*doc).0.tracks().count()) };
        Ok(())
    })
}

/// Reads a live track by zero-based ordinal, skipping vacant arena slots.
///
/// # Safety
/// Borrow a live document. Provide a writable track ID and optionally a writable
/// kind. All result slots must be disjoint from each other and the document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_track_at(
    doc: *const DsDoc,
    ordinal: usize,
    out_track: *mut DsTrackId,
    out_kind: *mut DsTrackKind,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_track, "out_track")?;
        if !out_kind.is_null() {
            check_pointer(out_kind, "out_kind")?;
        }
        // SAFETY: The caller keeps the checked document live and shared.
        let doc = unsafe { &(*doc).0 };
        let (id, entry) = doc
            .tracks()
            .nth(ordinal)
            .ok_or_else(|| Error::new(DS_STATUS_OUT_OF_RANGE, "track ordinal out of range"))?;
        // SAFETY: All supplied outputs are checked, writable and disjoint.
        unsafe {
            out_track.write(id.into());
            if !out_kind.is_null() {
                out_kind.write(entry.kind().into());
            }
        }
        Ok(())
    })
}

/// Enumerates live tracks in arena order starting at `start_ordinal` in a single pass.
///
/// # Safety
/// Borrow a live document. When `max_count > 0`, `out_tracks` must be writable for
/// `max_count` entries and optional `out_kinds_or_null` must be writable for `max_count`
/// entries when non-null. `out_written` must be writable. All output ranges must be disjoint
/// from each other and the document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_tracks(
    doc: *const DsDoc,
    start_ordinal: usize,
    out_tracks: *mut DsTrackId,
    out_kinds_or_null: *mut DsTrackKind,
    max_count: usize,
    out_written: *mut usize,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        let written_range = array_range(out_written, 1, "out_written")?;
        let tracks_range = array_range(out_tracks, max_count, "out_tracks")?;
        if tracks_range.start < written_range.end && written_range.start < tracks_range.end {
            return Err(Error::new(
                DS_STATUS_INVALID_ARGUMENT,
                "out_tracks and out_written overlap",
            ));
        }
        let kinds_range = if out_kinds_or_null.is_null() {
            0..0
        } else {
            array_range(out_kinds_or_null, max_count, "out_kinds_or_null")?
        };
        if kinds_range.start < written_range.end && written_range.start < kinds_range.end {
            return Err(Error::new(
                DS_STATUS_INVALID_ARGUMENT,
                "out_kinds_or_null and out_written overlap",
            ));
        }
        if tracks_range.start < kinds_range.end && kinds_range.start < tracks_range.end {
            return Err(Error::new(
                DS_STATUS_INVALID_ARGUMENT,
                "out_tracks and out_kinds_or_null overlap",
            ));
        }
        // SAFETY: The caller keeps the checked document live and shared.
        let doc = unsafe { &(*doc).0 };
        let mut iter = doc.tracks();
        for _ in 0..start_ordinal {
            if iter.next().is_none() {
                return Err(Error::new(
                    DS_STATUS_OUT_OF_RANGE,
                    "start_ordinal exceeds track count",
                ));
            }
        }
        let mut written = 0usize;
        for (id, entry) in iter.take(max_count) {
            // SAFETY: Output slices are non-overlapping, checked, and writable for `max_count`.
            unsafe {
                out_tracks.add(written).write(id.into());
                if !out_kinds_or_null.is_null() {
                    out_kinds_or_null.add(written).write(entry.kind().into());
                }
            }
            written += 1;
        }
        // SAFETY: `out_written` is checked, writable, and disjoint from the output buffers.
        unsafe { out_written.write(written) };
        Ok(())
    })
}

/// Reads the canonical tick rate and reduced display frame rate.
///
/// # Safety
/// Borrow a live document. Non-null outputs must be writable and disjoint
/// from each other and the document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_timebase(
    doc: *const DsDoc,
    out_ticks_per_second: *mut i64,
    out_fps_num: *mut u32,
    out_fps_den: *mut u32,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        if !out_ticks_per_second.is_null() {
            check_pointer(out_ticks_per_second, "out_ticks_per_second")?;
        }
        if !out_fps_num.is_null() {
            check_pointer(out_fps_num, "out_fps_num")?;
        }
        if !out_fps_den.is_null() {
            check_pointer(out_fps_den, "out_fps_den")?;
        }
        // SAFETY: The document is shared and all supplied outputs are checked,
        // writable and disjoint. No reference is formed to uninitialized storage.
        unsafe {
            let timebase = (*doc).0.timebase();
            if !out_ticks_per_second.is_null() {
                out_ticks_per_second.write(timebase.ticks_per_second);
            }
            if !out_fps_num.is_null() {
                out_fps_num.write(timebase.frame_rate.num());
            }
            if !out_fps_den.is_null() {
                out_fps_den.write(timebase.frame_rate.den());
            }
        }
        Ok(())
    })
}

/// Adds a scalar track with a finite default value.
///
/// # Safety
/// `doc` must be a live, exclusive borrow and `out_track` must be writable and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_add_curve_track(
    doc: *mut DsDoc,
    default_value: f64,
    out_track: *mut DsTrackId,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_track, "out_track")?;
        let mut curve = CurveTrack::default();
        curve.set_default_value(default_value)?;
        // SAFETY: The caller grants exclusive access to the checked document and result slot.
        unsafe {
            let track = (*doc).0.add_track(None, TrackKind::Curve(curve))?;
            out_track.write(track.into());
        }
        Ok(())
    })
}

/// Inserts a scalar key with default tangents and the requested interpolation.
///
/// # Safety
/// `doc` must be a live, exclusive borrow for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_insert_curve_key(
    doc: *mut DsDoc,
    track: DsTrackId,
    tick: i64,
    value: f64,
    interp: u8,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        let interpolation = match interp {
            0 => Interpolation::Constant,
            1 => Interpolation::Linear,
            2 => Interpolation::CubicBezier,
            _ => {
                return Err(Error::new(
                    DS_STATUS_INVALID_ARGUMENT,
                    "unknown curve interpolation",
                ));
            }
        };
        let tangent = KeyTangent {
            interpolation,
            ..KeyTangent::default()
        };
        let key = CurveKey::new(Tick(tick), value, tangent);
        // SAFETY: The caller grants exclusive access to the checked document.
        unsafe {
            (*doc)
                .0
                .edit_curve_track(track.into(), |curve| curve.insert_key(key))?
        };
        Ok(())
    })
}

/// Adds an empty quaternion track.
///
/// # Safety
/// `doc` must be a live, exclusive borrow and `out_track` must be writable and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_add_quat_track(
    doc: *mut DsDoc,
    out_track: *mut DsTrackId,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_track, "out_track")?;
        // SAFETY: The caller grants exclusive access to the checked document and result slot.
        unsafe {
            let track = (*doc)
                .0
                .add_track(None, TrackKind::Quat(QuatTrack::default()))?;
            out_track.write(track.into());
        }
        Ok(())
    })
}

/// Inserts a quaternion key from four initialized doubles in x, y, z, w order.
///
/// # Safety
/// `doc` must be a live, exclusive borrow. `quat_xyzw` must be readable for four
/// doubles and disjoint from the document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_doc_insert_quat_key(
    doc: *mut DsDoc,
    track: DsTrackId,
    tick: i64,
    quat_xyzw: *const f64,
    interp: u8,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(quat_xyzw, "quat_xyzw")?;
        let interp = match interp {
            0 => QuatInterp::Constant,
            1 => QuatInterp::Slerp,
            2 => QuatInterp::Squad,
            3 => QuatInterp::CubicHermite,
            _ => {
                return Err(Error::new(
                    DS_STATUS_INVALID_ARGUMENT,
                    "unknown quaternion interpolation",
                ));
            }
        };
        // SAFETY: The input contains four initialized doubles and the document is exclusive.
        unsafe {
            let quat = quat_xyzw.cast::<[f64; 4]>().read();
            (*doc).0.edit_quat_track(track.into(), |quats| {
                quats.insert_key(Tick(tick), quat, interp)
            })?;
        }
        Ok(())
    })
}

/// Samples a committed scalar track at an integer tick.
///
/// # Safety
/// `doc` must be a live, read-only borrow and `out_value` must be writable and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_eval_curve_at(
    doc: *const DsDoc,
    track: DsTrackId,
    tick: i64,
    out_value: *mut f64,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_value, "out_value")?;
        // SAFETY: The caller supplies a live shared handle and a separate writable slot.
        unsafe {
            let value = evaluate_curve_at(&(*doc).0, track.into(), Tick(tick).into(), None)?;
            out_value.write(value);
        }
        Ok(())
    })
}

/// Samples a committed quaternion track at an integer tick in x, y, z, w order.
///
/// # Safety
/// `doc` must be a live, read-only borrow. `out_xyzw` must be writable for four
/// doubles and disjoint from the document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_eval_quat_at(
    doc: *const DsDoc,
    track: DsTrackId,
    tick: i64,
    out_xyzw: *mut f64,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_xyzw, "out_xyzw")?;
        // SAFETY: The caller supplies a live shared handle and four separate writable doubles.
        unsafe {
            let quat = evaluate_quat_at(&(*doc).0, track.into(), Tick(tick).into(), None)?;
            out_xyzw.cast::<[f64; 4]>().write(quat);
        }
        Ok(())
    })
}

/// Compiles scalar requests against the document's committed state.
///
/// # Safety
/// `doc` must be a live, read-only borrow. `reqs` must be readable for `req_len`
/// initialized requests. `out_batch` must be writable and disjoint from the inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_batch_compile(
    doc: *const DsDoc,
    reqs: *const DsCurveEvalRequest,
    req_len: usize,
    out_batch: *mut *mut DsCurveBatch,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_batch, "out_batch")?;
        // SAFETY: The caller provides an initialized array or zero requests.
        let requests = unsafe { input_slice(reqs, req_len, "reqs")? };
        let requests = curve_requests(requests)?;
        // curve_requests validated each slot against the maximum slice length.
        let slots = requests.iter().map(|r| r.slot + 1).max().unwrap_or(0);
        let mut compiled = CompiledCurveBatch::new();
        // SAFETY: The caller keeps the checked document live and shared for the call.
        let doc = unsafe { &(*doc).0 };
        compiled.compile_with_policy(doc, &requests, slots, EvalPolicy::playback())?;
        let out_len = compiled.output_len();
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(out_len)
            .map_err(|_| Error::new(DS_STATUS_CAPACITY_EXCEEDED, "curve batch output scratch"))?;
        scratch.resize(out_len, 0.0);
        let batch = Box::new(DsCurveBatch { compiled, scratch });
        // SAFETY: The checked result slot is writable and disjoint from the inputs.
        unsafe { out_batch.write(Box::into_raw(batch)) };
        Ok(())
    })
}

/// Evaluates a compiled scalar batch from disjoint or identical buffers.
///
/// # Safety
/// `batch` must be a live, exclusive borrow. `doc` must be a live, read-only borrow.
/// The buffers must be live for `slot_len` doubles, disjoint from the handles,
/// with readable initialized input and writable output. Exact in-place buffers
/// must be both initialized and writable. Partial overlap is rejected.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_batch_eval(
    batch: *mut DsCurveBatch,
    doc: *const DsDoc,
    tick: i64,
    base_values: *const f64,
    out_values: *mut f64,
    slot_len: usize,
) -> DsStatus {
    error::status(|| {
        check_pointer(batch, "batch")?;
        check_pointer(doc, "doc")?;
        let in_place = buffers_are_in_place(base_values, out_values, slot_len)?;
        // SAFETY: The caller guarantees exclusive batch access and shared document access.
        let (batch, doc) = unsafe { (&mut *batch, &(*doc).0) };
        check_batch(
            batch.compiled.is_valid_for(doc),
            batch.compiled.output_len(),
            slot_len,
        )?;
        if slot_len == 0 {
            return Ok(());
        }
        let time = Tick(tick).into();
        let DsCurveBatch { compiled, scratch } = batch;
        if in_place {
            // SAFETY: The pointers are equal and the caller supplies initialized, writable storage.
            // This is the sole slice created from the C buffers in this branch.
            let values = unsafe { slice::from_raw_parts_mut(out_values, slot_len) };
            let active = &mut values[..scratch.len()];
            scratch.copy_from_slice(active);
            compiled.evaluate(doc, time, scratch, active)?;
        } else {
            // SAFETY: The base range is initialized and disjoint from the output and handles.
            let base = unsafe { slice::from_raw_parts(base_values, slot_len) };
            let (active, tail) = base.split_at(scratch.len());
            compiled.evaluate(doc, time, active, scratch)?;
            // SAFETY: The checked output is writable for both segments. The base and
            // Rust-owned scratch ranges are disjoint from it, so raw writes can initialize it.
            unsafe {
                out_values.copy_from_nonoverlapping(scratch.as_ptr(), scratch.len());
                out_values
                    .add(scratch.len())
                    .copy_from_nonoverlapping(tail.as_ptr(), tail.len());
            }
        }
        Ok(())
    })
}

/// Releases an owned scalar batch.
///
/// # Safety
/// Supply null or an exclusively owned live scalar batch, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_batch_free(batch: *mut DsCurveBatch) {
    error::call(
        |_| (),
        || {
            if !batch.is_null() {
                // SAFETY: The caller transfers the still-live scalar batch allocation back once.
                drop(unsafe { Box::from_raw(batch) });
            }
            Ok(())
        },
    );
}

fn quat_requests(requests: &[DsQuatEvalRequest]) -> Result<Vec<QuatEvalRequest>> {
    requests
        .iter()
        .map(|req| {
            check_slot::<[f64; 4]>(req.slot)?;
            let blend = match req.blend {
                0 => QuatBlendMode::Override,
                1 => QuatBlendMode::Slerp,
                _ => {
                    return Err(Error::new(
                        DS_STATUS_INVALID_ARGUMENT,
                        "unknown quaternion blend mode",
                    ));
                }
            };
            Ok(QuatEvalRequest {
                track: req.track.into(),
                slot: req.slot,
                weight: req.weight,
                blend,
            })
        })
        .collect()
}

/// Compiles quaternion requests against the document's committed state.
///
/// # Safety
/// `doc` must be a live, read-only borrow. `reqs` must be readable for `req_len`
/// initialized requests. `out_batch` must be writable and disjoint from the inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_quat_batch_compile(
    doc: *const DsDoc,
    reqs: *const DsQuatEvalRequest,
    req_len: usize,
    out_batch: *mut *mut DsQuatBatch,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_batch, "out_batch")?;
        // SAFETY: The caller provides an initialized array or zero requests.
        let requests = unsafe { input_slice(reqs, req_len, "reqs")? };
        let requests = quat_requests(requests)?;
        let mut batch = CompiledQuatBatch::new();
        // SAFETY: The caller keeps the checked document live and shared for the call.
        batch.compile_with_policy(unsafe { &(*doc).0 }, &requests, EvalPolicy::playback())?;
        // SAFETY: The checked result slot is writable and disjoint from the inputs.
        unsafe { out_batch.write(Box::into_raw(Box::new(DsQuatBatch(batch)))) };
        Ok(())
    })
}

/// Evaluates a compiled batch of x, y, z, w quaternion slots.
///
/// # Safety
/// `batch` must be a live, exclusive borrow. `doc` must be a live, read-only borrow.
/// The buffers must be live for `4 * slot_len` doubles, disjoint from the handles,
/// with readable initialized input and writable output. Exact in-place buffers
/// must be both initialized and writable. Partial overlap is rejected.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_quat_batch_eval(
    batch: *mut DsQuatBatch,
    doc: *const DsDoc,
    tick: i64,
    base_values: *const f64,
    out_values: *mut f64,
    slot_len: usize,
) -> DsStatus {
    error::status(|| {
        check_pointer(batch, "batch")?;
        check_pointer(doc, "doc")?;
        let base = base_values.cast::<[f64; 4]>();
        let out = out_values.cast::<[f64; 4]>();
        let in_place = buffers_are_in_place(base, out, slot_len)?;
        // SAFETY: The caller guarantees exclusive batch access and shared document access.
        let (batch, doc) = unsafe { (&mut (*batch).0, &(*doc).0) };
        check_batch(batch.is_valid_for(doc), batch.output_len(), slot_len)?;
        if slot_len == 0 {
            return Ok(());
        }
        if !in_place {
            // SAFETY: The validated ranges are disjoint, with initialized input and writable output.
            unsafe { out.copy_from_nonoverlapping(base, slot_len) };
        }
        // SAFETY: The output is writable and now initialized by the copy or the in-place input.
        // The C input is never borrowed as a slice.
        let out = unsafe { slice::from_raw_parts_mut(out, slot_len) };
        batch.evaluate(doc, Tick(tick).into(), out)?;
        Ok(())
    })
}

/// Releases an owned quaternion batch.
///
/// # Safety
/// Supply null or an exclusively owned live quaternion batch, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_quat_batch_free(batch: *mut DsQuatBatch) {
    error::call(
        |_| (),
        || {
            if !batch.is_null() {
                // SAFETY: The caller transfers the still-live quaternion batch allocation back once.
                drop(unsafe { Box::from_raw(batch) });
            }
            Ok(())
        },
    );
}
