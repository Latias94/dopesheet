#ifndef DOPESHEET_H
#define DOPESHEET_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Ownership and pointer validity
 *
 * A successful ds_doc_new, ds_doc_decode_dsbin or ds_*_batch_compile transfers
 * ownership of a live handle to the caller. Release it at most once with its
 * matching ds_*_free. Passing a freed, dangling or forged handle is undefined
 * behavior. All ds_*_free functions accept NULL as a no-op.
 *
 * Every supplied pointer must be correctly aligned and valid for the full
 * indicated range in a single live allocation. Inputs must be initialized and
 * readable. Outputs must be writable and may be uninitialized. Keep the memory
 * valid throughout the call. Writable ranges must be disjoint from all other
 * arguments, except for the in-place batch and plan modes described below.
 * NULL is permitted for empty arrays, optional inputs and outputs, and free
 * or destroy calls. Required pointers produce DS_STATUS_NULL_POINTER when NULL.
 * Status functions write result slots only on success. Batch evaluation writes
 * to its output buffer as described below.
 *
 * Concurrency
 *
 * Threads may share a DsDoc for concurrent read-only calls, including batch
 * compilation and evaluation, while no thread mutates or frees it. Mutating
 * or freeing a document requires exclusive access. Each batch holds mutable
 * span caches. Serialize all calls using the same DsCurveBatch or DsQuatBatch,
 * including destruction, through external synchronization.
 *
 * Panics
 *
 * With panic = "unwind", the library catches unwinding Rust panics and sets
 * the thread-local error. Status functions return DS_STATUS_INTERNAL_PANIC.
 * ds_doc_new returns NULL, ds_abi_version returns 0, and void functions report
 * the error through ds_last_error. Output from an evaluation that panics may
 * be incomplete. OOM aborts and builds with panic = "abort" can terminate the
 * process. Null and range checks cannot establish pointer validity or catch UB.
 */

typedef struct DsDoc DsDoc;
typedef struct DsCurvePlan DsCurvePlan;
typedef struct DsQuatPlan DsQuatPlan;
typedef struct DsGroupPlan DsGroupPlan;
typedef struct DsPlaybackScratch DsPlaybackScratch;
typedef struct DsCurveBatch DsCurveBatch;
typedef struct DsQuatBatch DsQuatBatch;

typedef int32_t DsStatus;
enum {
    DS_STATUS_OK = 0,
    DS_STATUS_NULL_POINTER = 1,
    DS_STATUS_INVALID_ARGUMENT = 2,
    DS_STATUS_OUT_OF_RANGE = 3,
    DS_STATUS_INVALID_DATA = 4,
    DS_STATUS_CAPACITY_EXCEEDED = 5,
    DS_STATUS_STALE_DOCUMENT = 6,
    DS_STATUS_INTERNAL_PANIC = 99
};

/*
 * Unknown track IDs and unrepresentable slot indices return OUT_OF_RANGE.
 * Invalid tags, values, and track kinds return INVALID_ARGUMENT. Invalid
 * archives return INVALID_DATA. Decode budgets and batch output lengths can
 * produce CAPACITY_EXCEEDED.
 */

#define DS_ABI_VERSION UINT32_C(1)

/* IDs encode the arena index and generation. Pass them back unchanged. */
typedef struct DsTrackId {
    uint32_t index;
    uint32_t generation;
} DsTrackId;

/* Track tags returned by ds_doc_track_at. A group track is a hierarchy node. */
typedef int32_t DsTrackKind;
enum {
    DS_TRACK_KIND_GROUP = 0,
    DS_TRACK_KIND_CURVE = 1,
    DS_TRACK_KIND_QUAT = 2,
    DS_TRACK_KIND_DISCRETE = 3,
    DS_TRACK_KIND_CLIP = 4,
    DS_TRACK_KIND_MARKER = 5
};

enum {
    DS_CURVE_INTERP_CONSTANT = 0,
    DS_CURVE_INTERP_LINEAR = 1,
    DS_CURVE_INTERP_CUBIC_BEZIER = 2
};

enum {
    DS_QUAT_INTERP_CONSTANT = 0,
    DS_QUAT_INTERP_SLERP = 1,
    DS_QUAT_INTERP_SQUAD = 2,
    DS_QUAT_INTERP_CUBIC_HERMITE = 3
};

enum {
    DS_CURVE_BLEND_OVERRIDE = 0,
    DS_CURVE_BLEND_ADDITIVE = 1
};

enum {
    DS_QUAT_BLEND_OVERRIDE = 0,
    DS_QUAT_BLEND_SLERP = 1
};

/* Custom decode limits apply literally, including zero. Pass NULL for defaults. */
typedef struct DsDecodeLimits {
    size_t max_input_bytes;
    size_t max_tracks;
    size_t max_total_keys;
    size_t max_total_clips;
    size_t max_total_markers;
    size_t max_modifiers_per_track;
    size_t max_string_bytes;
    size_t max_peak_memory_bytes;
    uint64_t max_validation_work_units;
} DsDecodeLimits;

/* Returns the smaller of the two limits for each field, preserving zeros.
 * An intercepted panic returns all zeros and records the error. */
DsDecodeLimits ds_decode_limits_tighten(DsDecodeLimits a, DsDecodeLimits b);

typedef struct DsCurveEvalRequest {
    DsTrackId track;
    size_t slot;
    double weight;
    uint8_t blend;
} DsCurveEvalRequest;

typedef struct DsQuatEvalRequest {
    DsTrackId track;
    size_t slot;
    double weight;
    uint8_t blend;
} DsQuatEvalRequest;

/* Supply the semantic channel group ID from the archive producer. Channel
 * groups have their own arena, separate from hierarchy tracks. */
typedef struct DsGroupEvalRequest {
    uint32_t index;
    uint32_t generation;
    double weight;
} DsGroupEvalRequest;

uint32_t ds_abi_version(void);

/*
 * Returns a non-NULL, NUL-terminated UTF-8 string for the calling thread.
 * The string is "" when no error is recorded. Use or copy it before the next
 * ds_* call on this thread. This getter leaves the error recorded. All other
 * ds_* calls clear the preceding error and record a new one on failure.
 */
const char *ds_last_error(void);
void ds_clear_last_error(void);

/* Returns NULL on failure. */
DsDoc *ds_doc_new(uint64_t doc_id);
DsStatus ds_doc_decode_dsbin(const uint8_t *bytes, size_t len,
                             const DsDecodeLimits *limits_or_null, DsDoc **out_doc);
/*
 * On success, release *out_bytes at most once with ds_bytes_free using exactly
 * the original pointer and *out_len. The buffer is independent of the document.
 */
DsStatus ds_doc_encode_dsbin(const DsDoc *doc, uint8_t **out_bytes, size_t *out_len);
void ds_bytes_free(uint8_t *bytes, size_t len);
void ds_doc_free(DsDoc *doc);

DsStatus ds_doc_id(const DsDoc *doc, uint64_t *out_doc_id);
DsStatus ds_doc_track_count(const DsDoc *doc, size_t *out_count);
/* Enumerates live tracks in arena order, skipping vacant slots. Pass the
 * returned ID unchanged to track APIs. out_track is required, out_kind may
 * be NULL. Ordinals >= ds_doc_track_count's result return DS_STATUS_OUT_OF_RANGE. */
DsStatus ds_doc_track_at(const DsDoc *doc, size_t ordinal, DsTrackId *out_track,
                         DsTrackKind *out_kind);
/* Batch-enumerates up to max_count live tracks in arena order starting at
 * start_ordinal in a single pass. doc and out_written are required. out_tracks
 * is required when max_count > 0; out_kinds_or_null may be NULL. When
 * start_ordinal equals ds_doc_track_count's result, writes *out_written = 0 and
 * returns DS_STATUS_OK; larger ordinals return DS_STATUS_OUT_OF_RANGE. */
DsStatus ds_doc_tracks(const DsDoc *doc, size_t start_ordinal,
                       DsTrackId *out_tracks, DsTrackKind *out_kinds_or_null,
                       size_t max_count, size_t *out_written);
/* Reads canonical ticks per second and display frames per second (num / den).
 * doc is required. Any or all outputs may be NULL. */
DsStatus ds_doc_timebase(const DsDoc *doc, int64_t *out_ticks_per_second,
                         uint32_t *out_fps_num, uint32_t *out_fps_den);
DsStatus ds_doc_add_curve_track(DsDoc *doc, double default_value, DsTrackId *out_track);

/*
 * Key insertion and evaluation use signed ticks in the document's timebase.
 * Newly created documents use 705,600,000 ticks per second. Interpolation
 * applies to the outgoing span. Scalar keys use the default tangents.
 */
DsStatus ds_doc_insert_curve_key(DsDoc *doc, DsTrackId track, int64_t tick,
                                 double value, uint8_t interp);
DsStatus ds_doc_add_quat_track(DsDoc *doc, DsTrackId *out_track);
/* The input is normalized on insertion. Cubic Hermite keys have zero derivatives. */
DsStatus ds_doc_insert_quat_key(DsDoc *doc, DsTrackId track, int64_t tick,
                                const double quat_xyzw[4], uint8_t interp);

DsStatus ds_eval_curve_at(const DsDoc *doc, DsTrackId track, int64_t tick,
                          double *out_value);
DsStatus ds_eval_quat_at(const DsDoc *doc, DsTrackId track, int64_t tick,
                         double out_xyzw[4]);

/*
 * Compilation copies reqs. A batch is bound to the document instance and
 * committed state used at compilation. Recompile after a successful mutation
 * or when switching to another document, including a reload with the same ID.
 * Evaluation with a different instance or committed state returns
 * DS_STATUS_STALE_DOCUMENT. Each request uses a zero-based slot. Evaluation
 * requires at least one slot beyond the largest requested index and preserves
 * base values in slots with no contributing writes. Weights must be finite.
 * Requests targeting the same slot are applied in request order.
 *
 * Both eval functions support disjoint base_values and out_values or exact
 * address equality for in-place evaluation. In-place storage must be writable.
 * Any partial overlap returns DS_STATUS_INVALID_ARGUMENT before writing. The
 * disjoint output may be uninitialized. NULL arrays are accepted with zero
 * slots, and NULL reqs are accepted with zero requests.
 */
DsStatus ds_curve_batch_compile(const DsDoc *doc, const DsCurveEvalRequest *reqs,
                                 size_t req_len, DsCurveBatch **out_batch);
DsStatus ds_curve_batch_eval(DsCurveBatch *batch, const DsDoc *doc, int64_t tick,
                              const double *base_values, double *out_values, size_t slot_len);
void ds_curve_batch_free(DsCurveBatch *batch);

/* Plans share immutable document publications across threads. Each concurrent
 * player owns one exclusive scratch. Prepare before evaluation or after changing
 * plans. Release handles once, after joining readers. All destroy calls accept NULL.
 * Scratch bytes include the output staging buffer. Evaluation accepts identical
 * or disjoint buffers and copies extra slots from base, as for scalar batches. */
typedef struct DsPlaybackRequirements {
    size_t sources, writes, controls, output_slots, scratch_bytes;
} DsPlaybackRequirements;

/* OR flags with PLAYBACK. Choose at most one mute, scope and lock option. */
enum {
    DS_EVAL_PLAYBACK = 0,
    DS_EVAL_IGNORE_MUTE = 1,
    DS_EVAL_MUTE_SELF_ONLY = 2,
    DS_EVAL_IGNORE_SOLO = 4,
    DS_EVAL_DOCUMENT_SOLO = 8,
    DS_EVAL_SOLO_SELF_ONLY = 16,
    DS_EVAL_SOLO_FLAGGED = 32,
    DS_EVAL_EXCLUDE_LOCKED = 64,
    DS_EVAL_LOCK_ANCESTORS_ONLY = 128,
    DS_EVAL_RAW = DS_EVAL_IGNORE_MUTE | DS_EVAL_IGNORE_SOLO
};

DsStatus ds_curve_plan_compile_with_policy(const DsDoc *doc, const DsCurveEvalRequest *reqs,
                                           size_t req_len, size_t output_slots, uint32_t flags,
                                           DsCurvePlan **out_plan);
DsStatus ds_curve_plan_requirements(const DsCurvePlan *plan, DsPlaybackRequirements *out);
void ds_curve_plan_destroy(DsCurvePlan *plan);
DsPlaybackScratch *ds_playback_scratch_create(void);
DsStatus ds_playback_scratch_prepare(DsPlaybackScratch *scratch, const DsCurvePlan *plan);
void ds_playback_scratch_destroy(DsPlaybackScratch *scratch);
DsStatus ds_curve_plan_evaluate(const DsCurvePlan *plan, const DsDoc *doc,
                                DsPlaybackScratch *scratch, int64_t tick,
                                const double *base, double *out, size_t slot_len);

/* Compile quaternion writes with the selected DS_EVAL_* flags. The highest
 * requested slot plus one determines output_slots (zero for no requests).
 * Query requirements, prepare each reader's scratch, and destroy the owned
 * plan after use. The request array is borrowed only during compilation. */
DsStatus ds_quat_plan_compile_with_policy(const DsDoc *doc, const DsQuatEvalRequest *reqs,
                                          size_t req_len, uint32_t flags, DsQuatPlan **out_plan);
DsStatus ds_quat_plan_requirements(const DsQuatPlan *plan, DsPlaybackRequirements *out);
DsStatus ds_playback_scratch_prepare_quat(DsPlaybackScratch *scratch, const DsQuatPlan *plan);
void ds_quat_plan_destroy(DsQuatPlan *plan);

/* Compile channel groups with the same flags and lifetime rules. The plan
 * packs components in request order. Vectors and colors use their axis count,
 * Euler rotations use four xyzw components. output_slots counts doubles.
 * Finite weights are clamped to [0, 1]. */
DsStatus ds_group_plan_compile_with_policy(const DsDoc *doc, const DsGroupEvalRequest *reqs,
                                           size_t req_len, uint32_t flags, DsGroupPlan **out_plan);
DsStatus ds_group_plan_requirements(const DsGroupPlan *plan, DsPlaybackRequirements *out);
DsStatus ds_playback_scratch_prepare_group(DsPlaybackScratch *scratch, const DsGroupPlan *plan);
void ds_group_plan_destroy(DsGroupPlan *plan);

/* Sample at exactly floor_tick + frac_u64 / 2^64 ticks. For -0.5 ticks use
 * floor_tick = -1 and frac_u64 = UINT64_C(1) << 63. Zero fraction samples an
 * integer tick. All three calls take lengths in doubles. Both arrays must
 * cover output_slots doubles for curves and groups, or 4 * output_slots for
 * quaternions. Supply unit base rotations for blends that read them.
 * Arrays may be disjoint or start at the same address. Partial overlap is
 * rejected. Extra base values are copied through min(base_len, out_len),
 * leaving any further output untouched. Recompile after document mutation. */
DsStatus ds_curve_plan_evaluate_real(const DsCurvePlan *plan, const DsDoc *doc,
                                     DsPlaybackScratch *scratch, int64_t floor_tick,
                                     uint64_t frac_u64, const double *base, size_t base_len,
                                     double *out, size_t out_len);
DsStatus ds_quat_plan_evaluate_real(const DsQuatPlan *plan, const DsDoc *doc,
                                    DsPlaybackScratch *scratch, int64_t floor_tick,
                                    uint64_t frac_u64, const double *base_xyzw, size_t base_len,
                                    double *out_xyzw, size_t out_len);
DsStatus ds_group_plan_evaluate_real(const DsGroupPlan *plan, const DsDoc *doc,
                                     DsPlaybackScratch *scratch, int64_t floor_tick,
                                     uint64_t frac_u64, const double *base, size_t base_len,
                                     double *out, size_t out_len);

/*
 * Each quaternion slot contains four consecutive doubles in x, y, z, w order.
 * slot_len counts quaternions, so each buffer is 4 * slot_len doubles long.
 * Quaternion weights are clamped to [0, 1]. Supply unit base quaternions in
 * slots that are read by a slerp blend.
 */
DsStatus ds_quat_batch_compile(const DsDoc *doc, const DsQuatEvalRequest *reqs,
                                size_t req_len, DsQuatBatch **out_batch);
DsStatus ds_quat_batch_eval(DsQuatBatch *batch, const DsDoc *doc, int64_t tick,
                             const double *base_values, double *out_values, size_t slot_len);
void ds_quat_batch_free(DsQuatBatch *batch);

#ifdef __cplusplus
}
#endif

#endif /* DOPESHEET_H */
