#include "dopesheet.h"

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#ifdef _WIN32
#include <windows.h>
#else
#include <pthread.h>
#endif

#define CHECK(condition)                                                       \
    do {                                                                       \
        if (!(condition)) {                                                    \
            fprintf(stderr, "%s:%d: %s (%s)\n", __FILE__, __LINE__, #condition, \
                    ds_last_error());                                          \
            exit(EXIT_FAILURE);                                                \
        }                                                                      \
    } while (0)

static void check_near(double actual, double expected)
{
    CHECK(fabs(actual - expected) < 1e-12);
}

static void check_quat(const double actual[4], const double expected[4])
{
    size_t i;
    for (i = 0; i < 4; ++i) {
        check_near(actual[i], expected[i]);
    }
}

static void check_null_calls(void)
{
    size_t count;
    const char *message;

    CHECK(ds_doc_track_count(NULL, &count) == DS_STATUS_NULL_POINTER);
    message = ds_last_error();
    CHECK(message != NULL && message[0] != '\0');
    ds_clear_last_error();
    CHECK(ds_last_error()[0] == '\0');

    CHECK(ds_curve_batch_eval(NULL, NULL, 0, NULL, NULL, 0) == DS_STATUS_NULL_POINTER);
    CHECK(ds_quat_batch_eval(NULL, NULL, 0, NULL, NULL, 0) == DS_STATUS_NULL_POINTER);
    ds_doc_free(NULL);
    ds_curve_batch_free(NULL);
    ds_quat_batch_free(NULL);
    ds_bytes_free(NULL, 0);
    CHECK(ds_last_error()[0] == '\0');
}

static DsDoc *round_trip(const DsDoc *doc)
{
    uint8_t *bytes = NULL;
    size_t len = 0;
    DsDecodeLimits limits = {
        .max_tracks = 2,
        .max_total_keys = 4,
        .max_string_bytes = 64,
        .max_peak_memory_bytes = 64 * 1024,
        .max_validation_work_units = 1024
    };
    DsDoc *decoded = NULL;

    CHECK(ds_doc_encode_dsbin(doc, &bytes, &len) == DS_STATUS_OK);
    CHECK(bytes != NULL && len > 16);
    CHECK(bytes[4] == 2 && bytes[5] == 0);
    limits.max_input_bytes = len;

    CHECK(ds_doc_decode_dsbin(bytes, len - 1, &limits, &decoded) == DS_STATUS_INVALID_DATA);
    CHECK(ds_last_error()[0] != '\0' && decoded == NULL);
    bytes[len - 1] ^= 1;
    CHECK(ds_doc_decode_dsbin(bytes, len, &limits, &decoded) == DS_STATUS_INVALID_DATA);
    CHECK(ds_last_error()[0] != '\0' && decoded == NULL);
    bytes[len - 1] ^= 1;

    DsDecodeLimits cap = limits;
    cap.max_tracks = 1;
    cap.max_input_bytes = SIZE_MAX;
    cap.max_validation_work_units = UINT64_MAX;
    DsDecodeLimits tight = ds_decode_limits_tighten(limits, cap);
    CHECK(tight.max_input_bytes == len && tight.max_tracks == 1);
    CHECK(tight.max_validation_work_units == 1024);
    CHECK(ds_doc_decode_dsbin(bytes, len, &tight, &decoded) == DS_STATUS_CAPACITY_EXCEEDED);
    CHECK(ds_doc_decode_dsbin(bytes, len, &limits, &decoded) == DS_STATUS_OK);
    CHECK(decoded != NULL && ds_last_error()[0] == '\0');

    ds_bytes_free(bytes, len);
    return decoded;
}

static void check_curve_batch(const DsDoc *doc, DsTrackId track, int64_t tick)
{
    const DsCurveEvalRequest requests[] = {
        {track, 1, 1.0, DS_CURVE_BLEND_OVERRIDE},
        {track, 0, 0.5, DS_CURVE_BLEND_ADDITIVE}
    };
    const double base[] = {10.0, 20.0, 30.0};
    double out[3];
    double in_place[] = {10.0, 20.0, 30.0};
    double overlap[] = {10.0, 20.0, 30.0, 40.0, 50.0};
    DsCurveBatch *batch = NULL;

    CHECK(ds_curve_batch_compile(doc, requests, 2, &batch) == DS_STATUS_OK);
    CHECK(ds_curve_batch_eval(batch, doc, tick, base, out, 1) == DS_STATUS_CAPACITY_EXCEEDED);
    CHECK(ds_curve_batch_eval(batch, doc, tick, base, out, 3) == DS_STATUS_OK);
    check_near(out[0], 12.0);
    check_near(out[1], 4.0);
    check_near(out[2], 30.0);
    CHECK(ds_curve_batch_eval(batch, doc, tick, in_place, in_place, 3) == DS_STATUS_OK);
    check_near(in_place[0], 12.0);
    check_near(in_place[1], 4.0);
    check_near(in_place[2], 30.0);

    CHECK(ds_curve_batch_eval(batch, doc, tick, overlap, overlap + 1, 3)
          == DS_STATUS_INVALID_ARGUMENT);
    CHECK(ds_curve_batch_eval(batch, doc, tick, overlap + 1, overlap, 3)
          == DS_STATUS_INVALID_ARGUMENT);
    CHECK(ds_curve_batch_eval(batch, doc, tick, overlap, overlap + 2, 3)
          == DS_STATUS_INVALID_ARGUMENT);
    check_near(overlap[0], 10.0);
    check_near(overlap[1], 20.0);
    check_near(overlap[2], 30.0);
    check_near(overlap[3], 40.0);
    check_near(overlap[4], 50.0);
    ds_curve_batch_free(batch);
}

static void check_duplicate_overrides(DsDoc *doc, DsTrackId first, int64_t tick)
{
    DsTrackId last;
    DsCurveBatch *batch = NULL;
    const double base = 7.0;
    const double sentinels[] = {-777.0, 999.0};
    size_t i;

    CHECK(ds_doc_add_curve_track(doc, -0.0, &last) == DS_STATUS_OK);
    const DsCurveEvalRequest requests[] = {
        {first, 0, 1.0, DS_CURVE_BLEND_OVERRIDE},
        {last, 0, 1.0, DS_CURVE_BLEND_OVERRIDE}
    };
    CHECK(ds_curve_batch_compile(doc, requests, 2, &batch) == DS_STATUS_OK);
    for (i = 0; i < 2; ++i) {
        double out = sentinels[i];
        double in_place = sentinels[i];
        CHECK(ds_curve_batch_eval(batch, doc, tick, &base, &out, 1) == DS_STATUS_OK);
        CHECK(out == 0.0 && signbit(out));
        CHECK(ds_curve_batch_eval(batch, doc, tick, &in_place, &in_place, 1) == DS_STATUS_OK);
        CHECK(in_place == 0.0 && signbit(in_place));
    }
    ds_curve_batch_free(batch);
}

static void check_quat_batch(DsDoc *doc, const DsDoc *other, DsTrackId track, int64_t tick)
{
    const DsQuatEvalRequest request = {track, 1, 0.5, DS_QUAT_BLEND_SLERP};
    const double base[] = {1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0};
    const double identity[] = {0.0, 0.0, 0.0, 1.0};
    const double sine = sqrt(0.5);
    const double blended[] = {0.0, 0.0, sine, sine};
    double out[8];
    double in_place[] = {1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0};
    double overlap[] = {1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0};
    DsQuatBatch *batch = NULL;

    CHECK(ds_quat_batch_compile(doc, &request, 1, &batch) == DS_STATUS_OK);
    CHECK(ds_quat_batch_eval(batch, doc, tick, base, out, 2) == DS_STATUS_OK);
    check_quat(out, base);
    check_quat(out + 4, blended);
    CHECK(ds_quat_batch_eval(batch, doc, tick, in_place, in_place, 2) == DS_STATUS_OK);
    check_quat(in_place, base);
    check_quat(in_place + 4, blended);
    CHECK(ds_quat_batch_eval(batch, doc, tick, overlap, overlap + 1, 2)
          == DS_STATUS_INVALID_ARGUMENT);
    check_quat(overlap, base);
    check_quat(overlap + 4, base + 4);
    check_near(overlap[8], 0.0);

    CHECK(ds_quat_batch_eval(batch, other, tick, base, out, 2) == DS_STATUS_STALE_DOCUMENT);
    CHECK(ds_doc_insert_quat_key(doc, track, tick + 1, identity, DS_QUAT_INTERP_CONSTANT)
          == DS_STATUS_OK);
    CHECK(ds_quat_batch_eval(batch, doc, tick, base, out, 2) == DS_STATUS_STALE_DOCUMENT);
    CHECK(ds_last_error()[0] != '\0');
    check_quat(out + 4, blended);
    ds_quat_batch_free(batch);
}

typedef struct Player {
    const DsCurvePlan *plan;
    const DsDoc *doc;
    int64_t tick;
    double expected;
} Player;

#ifdef _WIN32
static DWORD WINAPI play(void *context)
#else
static void *play(void *context)
#endif
{
    Player *p = context;
    DsPlaybackScratch *scratch = ds_playback_scratch_create();
    double base[] = {0.0, -0.0};
    double out[2];
    int i;
    CHECK(scratch != NULL);
    CHECK(ds_playback_scratch_prepare(scratch, p->plan) == DS_STATUS_OK);
    for (i = 0; i < 100; ++i) {
        out[0] = i % 2 ? -777.0 : 999.0;
        CHECK(ds_curve_plan_evaluate(p->plan, p->doc, scratch, p->tick, base, out, 2) == DS_STATUS_OK);
        check_near(out[0], p->expected);
        CHECK(out[1] == 0.0 && signbit(out[1]));
    }
    ds_playback_scratch_destroy(scratch);
    return 0;
}

static void check_shared_plan(const DsDoc *doc, DsTrackId track, int64_t start)
{
    const DsCurveEvalRequest requests[] = {
        {track, 0, 1.0, DS_CURVE_BLEND_OVERRIDE},
        {track, 0, 0.5, DS_CURVE_BLEND_ADDITIVE}
    };
    DsCurvePlan *plan = NULL;
    DsPlaybackRequirements req;
    CHECK(ds_curve_plan_compile_with_policy(doc, requests, 2, 2, UINT32_MAX, &plan)
          == DS_STATUS_INVALID_ARGUMENT && plan == NULL);
    CHECK(ds_curve_plan_compile_with_policy(doc, requests, 2, 2, DS_EVAL_RAW, &plan) == DS_STATUS_OK);
    CHECK(ds_curve_plan_requirements(plan, &req) == DS_STATUS_OK);
    CHECK(req.output_slots == 2 && req.writes == 2 && req.scratch_bytes > 0);
    Player a = {plan, doc, start, 3.0};
    Player b = {plan, doc, start + 10, 6.0};
#ifdef _WIN32
    HANDLE worker = CreateThread(NULL, 0, play, &a, 0, NULL);
    CHECK(worker != NULL);
    play(&b);
    CHECK(WaitForSingleObject(worker, INFINITE) == WAIT_OBJECT_0);
    CHECK(CloseHandle(worker));
#else
    pthread_t worker;
    CHECK(pthread_create(&worker, NULL, play, &a) == 0);
    play(&b);
    CHECK(pthread_join(worker, NULL) == 0);
#endif
    ds_curve_plan_destroy(plan);
}

static void check_real_plans(const DsDoc *doc, DsTrackId curve, DsTrackId quat, int64_t start)
{
    const uint64_t half = UINT64_C(1) << 63;
    const DsCurveEvalRequest scalar = {curve, 0, 1.0, DS_CURVE_BLEND_OVERRIDE};
    const DsQuatEvalRequest rotation = {quat, 0, 1.0, DS_QUAT_BLEND_OVERRIDE};
    const double angle = acos(-1.0) * 10.5 / 40.0;
    const double expected[] = {0.0, 0.0, sin(angle), cos(angle)};
    double values[] = {0.0, 0.0, 0.0, 1.0};
    double out[] = {42.0, 42.0, 42.0, 42.0};
    DsPlaybackRequirements req;
    DsPlaybackScratch *scratch = ds_playback_scratch_create();
    DsCurvePlan *cp = NULL;
    DsQuatPlan *qp = NULL;
    DsGroupPlan *gp = NULL;
    CHECK(scratch != NULL);
    CHECK(ds_curve_plan_compile_with_policy(doc, &scalar, 1, 1, DS_EVAL_PLAYBACK, &cp) == DS_STATUS_OK);
    CHECK(ds_playback_scratch_prepare(scratch, cp) == DS_STATUS_OK);
    CHECK(ds_curve_plan_evaluate_real(cp, doc, scratch, start + 10, half, values, 2, values + 1, 1)
          == DS_STATUS_INVALID_ARGUMENT);
    CHECK(ds_curve_plan_evaluate_real(cp, doc, scratch, start + 10, half, values, 1, out, 4)
          == DS_STATUS_OK);
    check_near(out[0], 4.1);
    CHECK(out[1] == 42.0);
    ds_curve_plan_destroy(cp);

    CHECK(ds_quat_plan_compile_with_policy(doc, &rotation, 1, DS_EVAL_PLAYBACK, &qp) == DS_STATUS_OK);
    CHECK(ds_quat_plan_requirements(qp, &req) == DS_STATUS_OK && req.output_slots == 1);
    CHECK(ds_playback_scratch_prepare_quat(scratch, qp) == DS_STATUS_OK);
    CHECK(ds_quat_plan_evaluate_real(qp, doc, scratch, start + 10, half, values, 3, out, 4)
          == DS_STATUS_CAPACITY_EXCEEDED);
    CHECK(ds_quat_plan_evaluate_real(qp, doc, scratch, start + 10, half, values, 4, out, 3)
          == DS_STATUS_CAPACITY_EXCEEDED);
    check_near(out[0], 4.1);
    CHECK(ds_quat_plan_evaluate_real(qp, doc, scratch, start + 10, half, values, 4, values, 4)
          == DS_STATUS_OK);
    check_quat(values, expected);
    ds_quat_plan_destroy(qp);

    /* This archive has no channel groups. An empty plan passes through the base. */
    CHECK(ds_group_plan_compile_with_policy(doc, NULL, 0, DS_EVAL_PLAYBACK, &gp) == DS_STATUS_OK);
    CHECK(ds_group_plan_requirements(gp, &req) == DS_STATUS_OK && req.output_slots == 0);
    CHECK(ds_playback_scratch_prepare_group(scratch, gp) == DS_STATUS_OK);
    CHECK(ds_group_plan_evaluate_real(gp, doc, scratch, -1, half, values, 4, out, 4) == DS_STATUS_OK);
    check_quat(out, expected);
    ds_group_plan_destroy(gp);
    ds_playback_scratch_destroy(scratch);
}

int main(void)
{
    const uint64_t doc_id = UINT64_C(0xfedcba9876543210);
    const int64_t start = -INT64_C(9007199254740993);
    const double identity[] = {0.0, 0.0, 0.0, 1.0};
    const double half_turn[] = {0.0, 0.0, 1.0, 0.0};
    const double sine = sqrt(0.5);
    const double quarter_turn[] = {0.0, 0.0, sine, sine};
    DsDoc *doc;
    DsDoc *decoded;
    DsTrackId curve;
    DsTrackId quat;
    size_t count;
    uint64_t decoded_id;
    double value;
    double rotation[4];

    CHECK(ds_abi_version() == DS_ABI_VERSION);
    check_null_calls();
    doc = ds_doc_new(doc_id);
    CHECK(doc != NULL);
    CHECK(ds_doc_add_curve_track(doc, 3.0, &curve) == DS_STATUS_OK);
    CHECK(ds_eval_curve_at(doc, curve, start, &value) == DS_STATUS_OK);
    check_near(value, 3.0);
    CHECK(ds_doc_insert_curve_key(doc, curve, start, 2.0, DS_CURVE_INTERP_LINEAR) == DS_STATUS_OK);
    CHECK(ds_doc_insert_curve_key(doc, curve, start + 20, 6.0, DS_CURVE_INTERP_LINEAR)
          == DS_STATUS_OK);

    CHECK(ds_doc_add_quat_track(doc, &quat) == DS_STATUS_OK);
    CHECK(ds_doc_insert_quat_key(doc, quat, start, identity, DS_QUAT_INTERP_SLERP) == DS_STATUS_OK);
    CHECK(ds_doc_insert_quat_key(doc, quat, start + 20, half_turn, DS_QUAT_INTERP_SLERP)
          == DS_STATUS_OK);

    decoded = round_trip(doc);
    CHECK(ds_doc_id(decoded, &decoded_id) == DS_STATUS_OK && decoded_id == doc_id);
    CHECK(ds_doc_track_count(decoded, &count) == DS_STATUS_OK && count == 2);
    DsTrackKind kind;
    DsTrackId found;
    int64_t ticks;
    uint32_t num, den;
    CHECK(ds_doc_timebase(decoded, &ticks, &num, &den) == DS_STATUS_OK);
    CHECK(ticks == 705600000 && num == 60 && den == 1);
    CHECK(ds_doc_timebase(decoded, NULL, NULL, NULL) == DS_STATUS_OK);
    CHECK(ds_doc_timebase(NULL, NULL, NULL, NULL) == DS_STATUS_NULL_POINTER);
    CHECK(ds_doc_track_at(decoded, 0, &found, &kind) == DS_STATUS_OK);
    CHECK(kind == DS_TRACK_KIND_CURVE && found.index == curve.index && found.generation == curve.generation);
    CHECK(ds_doc_track_at(decoded, 1, &quat, &kind) == DS_STATUS_OK && kind == DS_TRACK_KIND_QUAT);
    CHECK(ds_doc_track_at(decoded, 0, &curve, NULL) == DS_STATUS_OK);
    CHECK(ds_doc_track_at(decoded, count, &found, &kind) == DS_STATUS_OUT_OF_RANGE);
    CHECK(kind == DS_TRACK_KIND_QUAT && found.index == curve.index);
    DsTrackId batch_tracks[4];
    DsTrackKind batch_kinds[4];
    size_t written = 99;
    CHECK(ds_doc_tracks(decoded, 0, batch_tracks, batch_kinds, 4, &written) == DS_STATUS_OK);
    CHECK(written == 2);
    CHECK(batch_kinds[0] == DS_TRACK_KIND_CURVE && batch_tracks[0].index == curve.index
          && batch_tracks[0].generation == curve.generation);
    CHECK(batch_kinds[1] == DS_TRACK_KIND_QUAT && batch_tracks[1].index == quat.index
          && batch_tracks[1].generation == quat.generation);
    CHECK(ds_doc_tracks(decoded, 1, batch_tracks, NULL, 1, &written) == DS_STATUS_OK);
    CHECK(written == 1 && batch_tracks[0].index == quat.index);
    CHECK(ds_doc_tracks(decoded, count, NULL, NULL, 0, &written) == DS_STATUS_OK && written == 0);
    written = 77;
    CHECK(ds_doc_tracks(decoded, count + 1, NULL, NULL, 0, &written) == DS_STATUS_OUT_OF_RANGE);
    CHECK(written == 77);
    check_real_plans(decoded, curve, quat, start);
    CHECK(ds_eval_curve_at(decoded, curve, start + 10, &value) == DS_STATUS_OK);
    check_near(value, 4.0);
    CHECK(ds_eval_quat_at(decoded, quat, start + 10, rotation) == DS_STATUS_OK);
    check_quat(rotation, quarter_turn);
    check_curve_batch(decoded, curve, start + 10);
    check_shared_plan(decoded, curve, start);
    check_duplicate_overrides(decoded, curve, start + 10);
    check_quat_batch(decoded, doc, quat, start + 20);

    ds_doc_free(decoded);
    ds_doc_free(doc);
    puts("Dopesheet C99 smoke test passed");
    return EXIT_SUCCESS;
}
