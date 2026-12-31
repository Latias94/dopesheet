//! Deterministic integration stress tests. Run ignored workloads in release mode.

#![forbid(unsafe_code)]

use std::ops::ControlFlow;
use std::panic::{UnwindSafe, catch_unwind};
use std::time::Instant;

use dopesheet::binary::{
    DSBIN_HEADER_LEN, DecodeLimits, decode_doc, decode_doc_with_limits, encode_doc,
    encode_doc_v1_compatible, inspect_header,
};
use dopesheet::curve::{
    BakeOptions, BakeStep, CurveModifier, CurveSmoothMode, Interpolation, KeyTangent, QuatInterp,
    SimplifyOptions, SmoothFilter, SmoothOptions, TangentMode, TangentScratch, plan_bake_curve,
    plan_simplify_curve, plan_smooth_curve, recalc_tangents_with_scratch,
};
use dopesheet::eval::{
    BlendMode, CompiledCurveBatch, CompiledQuatBatch, EvalCursor, EvalInterval, EvalPolicy,
    EventHit, EventHitKind, LayerCurveRequest, QuatBlendMode, QuatEvalRequest, evaluate_curve_at,
    evaluate_curve_at_view, evaluate_quat_at, evaluate_subsequence_curves, sample_clips,
    sample_subsequence_clips, sample_subsequence_events, sample_warped_clip_events,
    visit_warped_clip_events,
};
use dopesheet::gltf::{
    GltfError, GltfImportLimits, NoExternalBuffers, import_gltf_json_with_resolver,
};
use dopesheet::model::preview::{KeyCollisionPolicy, ReadView};
use dopesheet::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack,
    DiscreteTrack, QuatTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
};
use dopesheet::nle::{RippleOptions, plan_ripple, plan_split};
use dopesheet::otio::{OtioError, export_otio_bundle, import_otio_bundle};
use dopesheet::parallel::{ShardedCurveBatch, ShardedQuatBatch};
use dopesheet::time::{FrameRate, TempoMap, Tick, TickRange, TickReal, Timebase};
use dopesheet::transaction::{AppliedDelta, EditDelta, EditOp, HistoryStack, apply_delta};
use dopesheet::view::{
    TimelineViewSnapshot, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode, build_view_snapshot,
};
use dopesheet::{
    CoreError, DocId, LeaseId, PayloadId, ScalarCurveRef, SessionId, SubSequenceBinding,
    SubSequenceConfig, SubSequenceRef, SubSequenceResolver, TrackId,
};
use serde_json::{Value, json};

const STATE_SEED: u64 = 0x98a6_768c_93ac_2f01;
const PARSER_SEED: u64 = 0xa3ea_410b_3c17_90e5;
const ROTATIONS: [[f64; 4]; 4] = [
    [0.0, 0.0, 0.0, 1.0],
    [0.5, 0.5, 0.5, 0.5],
    [0.0, 1.0, 0.0, 0.0],
    [0.5, -0.5, 0.5, 0.5],
];

struct Xorshift64(u64);

impl Xorshift64 {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, upper: usize) -> usize {
        (self.next() % upper as u64) as usize
    }
}

fn tick(value: i64) -> TickReal {
    TickReal::from(Tick(value))
}

fn range(start: i64, duration: i64) -> TickRange {
    TickRange::try_new(Tick(start), Tick(duration)).unwrap()
}

fn linear_key(time: i64, value: f64) -> CurveKey {
    CurveKey::new(
        Tick(time),
        value,
        KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        },
    )
}

fn add_curve(doc: &mut TimelineDoc, parent: Option<TrackId>, keys: &[(i64, f64)]) -> TrackId {
    let mut curve = CurveTrack::default();
    for &(time, value) in keys {
        curve.insert_key(linear_key(time, value)).unwrap();
    }
    doc.add_track(parent, TrackKind::Curve(curve)).unwrap()
}

fn add_clip_track(doc: &mut TimelineDoc, policy: ClipPlacementPolicy) -> TrackId {
    doc.add_track(None, TrackKind::Clip(ClipTrack::new(policy)))
        .unwrap()
}

fn ms(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn dense_pipeline(key_count: usize, queries: usize) {
    const SPACING: i64 = 70_560;
    let mut rng = Xorshift64(0xbc9b_a125_a4e9_8cd1);
    let mut doc = TimelineDoc::new(DocId(100));
    let mut curve = CurveTrack::default();
    let tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        tangent_mode: TangentMode::AutoClamped,
        ..KeyTangent::default()
    };
    let start = Instant::now();
    for index in 0..key_count {
        let value = (rng.below(8193) as f64 - 4096.0) / 1024.0;
        curve
            .insert_key(CurveKey::new(Tick(index as i64 * SPACING), value, tangent))
            .unwrap();
    }
    let insert_ms = ms(start.elapsed());

    let start = Instant::now();
    let mut tangents = curve.tangents().to_vec();
    recalc_tangents_with_scratch(
        curve.times(),
        curve.values(),
        |_| None,
        &mut tangents,
        CurveSmoothMode::LocalAuto,
        false,
        &mut TangentScratch::default(),
    )
    .unwrap();
    for (index, tangent) in tangents.into_iter().enumerate() {
        let key = curve.dense_to_key()[index];
        let sample = CurveKey::new(curve.times()[index], curve.values()[index], tangent);
        curve.update_key(key, sample).unwrap();
    }
    let recalc_ms = ms(start.elapsed());

    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let end = (key_count as i64 - 1) * SPACING;
    let viewport = Viewport2D {
        time_spanned: end as f64,
        canvas_px: (320.0, 400.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        },
        ..Viewport2D::default()
    };
    let start = Instant::now();
    // This populates the track-owned CurveEnvelopeTree used by the M4 projection.
    let bounds = doc
        .query_curve_range_bounds(track, ReadView::Committed, TickReal::ZERO, tick(end))
        .unwrap()
        .unwrap();
    let envelope_ms = ms(start.elapsed());
    assert!(bounds.min_v <= -3.5 && bounds.max_v >= 3.5);

    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = ViewOverlayInput::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let start = Instant::now();
    let allocation = allocation_counter::measure(|| {
        for _ in 0..3 {
            build_view_snapshot(
                &mut doc,
                ReadView::Committed,
                &viewport,
                &overlay,
                &mut snapshot,
            )
            .unwrap();
        }
    });
    let snapshot_ms = ms(start.elapsed());
    assert_eq!(
        allocation.bytes_total, 0,
        "warmed {key_count}-key snapshot allocated"
    );
    assert!(
        snapshot
            .m4_strips
            .iter()
            .any(|strip| strip.track_id == track && strip.point_len > 2)
    );
    assert!(
        snapshot
            .m4_points
            .iter()
            .flatten()
            .all(|value| value.is_finite())
    );

    let sequential = (0..queries / 2).map(|i| tick(i as i64 * SPACING + SPACING / 4));
    let random = (0..queries - queries / 2).map(|_| tick(rng.below(end as usize) as i64));
    let start = Instant::now();
    let mut cursor = EvalCursor::new();
    let samples: Vec<_> = sequential
        .chain(random)
        .map(|time| {
            let actual = evaluate_curve_at(&doc, track, time, Some(&mut cursor)).unwrap();
            let uncached = evaluate_curve_at(&doc, track, time, None).unwrap();
            assert!(actual.is_finite());
            assert_eq!(actual.to_bits(), uncached.to_bits(), "cursor at {time:?}");
            (time, actual.to_bits())
        })
        .collect();
    let eval = start.elapsed();

    let start = Instant::now();
    let bytes = encode_doc(&doc).unwrap();
    let encode_ms = ms(start.elapsed());
    let start = Instant::now();
    let restored = decode_doc_with_limits(
        &bytes,
        DecodeLimits {
            max_input_bytes: bytes.len(),
            max_tracks: 1,
            max_total_keys: key_count,
            max_peak_memory_bytes: 512 * 1024 * 1024,
            ..DecodeLimits::default()
        },
    )
    .unwrap();
    let decode_ms = ms(start.elapsed());
    assert_ne!(doc.instance_id(), restored.instance_id());
    assert!(
        encode_doc(&restored).unwrap() == bytes,
        "{key_count}-key archive changed bits"
    );
    for (time, expected) in samples {
        let actual = evaluate_curve_at(&restored, track, time, Some(&mut cursor)).unwrap();
        assert_eq!(actual.to_bits(), expected, "archive sample at {time:?}");
    }

    println!(
        "case=dense_pipeline keys={key_count} queries={queries} insert_ms={insert_ms:.3} recalc_ms={recalc_ms:.3} envelope_ms={envelope_ms:.3} eval_with_parity_ms={:.3} queries_per_sec={:.0} snapshot_calls=3 snapshot_ms={snapshot_ms:.3} snapshot_alloc_bytes={} archive_bytes={} encode_ms={encode_ms:.3} decode_ms={decode_ms:.3} parity=bit_exact",
        ms(eval),
        queries as f64 / eval.as_secs_f64(),
        allocation.bytes_total,
        bytes.len()
    );
}

fn set_flags(doc: &mut TimelineDoc, track: TrackId, flags: TrackFlags) {
    doc.set_track_properties(
        track,
        TrackProperties {
            flags,
            ..TrackProperties::default()
        },
    )
    .unwrap();
}

fn sharded_batches(
    curve_count: usize,
    quat_count: usize,
    frames: usize,
    hot_recompiles: usize,
    shard_counts: &[usize],
) {
    let start = Instant::now();
    let mut doc = TimelineDoc::new(DocId(200));
    let weight_track = add_curve(
        &mut doc,
        None,
        &[(0, 0.0), (32, 0.0), (64, 1.0), (96, 1.0), (128, 0.0)],
    );
    let solo_slots = [
        curve_count / 4,
        curve_count / 2,
        3 * curve_count / 4,
        curve_count - 1,
    ];
    let mut curves = Vec::with_capacity(curve_count + 1);
    for slot in 0..curve_count {
        let value = slot as f64 / 32.0;
        let track = if slot == 0 {
            weight_track
        } else {
            add_curve(
                &mut doc,
                None,
                &[(0, value + 1.0), (64, value - 2.0), (128, value + 3.0)],
            )
        };
        if slot != 0 && slot % 17 == 0 {
            set_flags(&mut doc, track, TrackFlags::MUTE);
        }
        curves.push(LayerCurveRequest {
            track,
            slot,
            weight: if slot % 2 == 0 { 0.5 } else { 1.0 },
            weight_track: (solo_slots.contains(&slot) || slot % 31 == 0).then_some(weight_track),
            blend: if slot % 2 == 0 {
                BlendMode::Additive
            } else {
                BlendMode::Override
            },
        });
    }
    let solo_tracks = solo_slots.map(|slot| curves[slot].track);
    let ordinary = curves[solo_slots[0] - 1].track;
    let extra_write = LayerCurveRequest {
        slot: solo_slots[0],
        weight: 0.25,
        blend: BlendMode::Additive,
        ..curves[solo_slots[0]]
    };
    curves.reverse();
    curves.push(extra_write);

    let mut quats = Vec::with_capacity(quat_count);
    for slot in (0..quat_count).rev() {
        let mut quat = QuatTrack::default();
        for key in 0..3 {
            quat.insert_key(
                Tick(64 * key as i64),
                ROTATIONS[(slot + key) % ROTATIONS.len()],
                QuatInterp::Slerp,
            )
            .unwrap();
        }
        let track = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
        if slot % 11 == 0 {
            set_flags(&mut doc, track, TrackFlags::MUTE);
        }
        quats.push(QuatEvalRequest {
            track,
            slot,
            weight: if slot % 2 == 0 { 0.75 } else { 1.0 },
            blend: if slot % 2 == 0 {
                QuatBlendMode::Slerp
            } else {
                QuatBlendMode::Override
            },
        });
    }
    let build_ms = ms(start.elapsed());
    let curve_base = vec![-42.0; curve_count];
    let quat_base = vec![ROTATIONS[0]; quat_count];
    let (mut serial_curves, mut parallel_curves) = (curve_base.clone(), curve_base.clone());
    let (mut serial_quats, mut parallel_quats) = (quat_base.clone(), quat_base.clone());

    for &shards in shard_counts {
        let (mut serial_curve, mut serial_quat) =
            (CompiledCurveBatch::new(), CompiledQuatBatch::new());
        let (mut parallel_curve, mut parallel_quat) =
            (ShardedCurveBatch::new(), ShardedQuatBatch::new());
        let mut compile_ms = 0.0;
        let mut playback_ms = 0.0;
        for phase in 0..=hot_recompiles {
            for (index, track) in solo_tracks.into_iter().enumerate() {
                let flags = if index == phase % solo_tracks.len() {
                    TrackFlags::SOLO
                } else {
                    TrackFlags::SOLO | TrackFlags::MUTE
                };
                set_flags(&mut doc, track, flags);
            }
            set_flags(
                &mut doc,
                ordinary,
                if phase % 2 == 0 {
                    TrackFlags::MUTE
                } else {
                    TrackFlags::default()
                },
            );
            if !quats.is_empty() {
                // Leave both audible and suppressed quaternion tracks when the document has SOLO.
                set_flags(&mut doc, quats[0].track, TrackFlags::SOLO);
                set_flags(
                    &mut doc,
                    quats[1].track,
                    if phase % 2 == 0 {
                        TrackFlags::SOLO
                    } else {
                        TrackFlags::SOLO | TrackFlags::MUTE
                    },
                );
            }
            let start = Instant::now();
            serial_curve
                .compile_layers_with_policy(&doc, &curves, EvalPolicy::playback())
                .unwrap();
            parallel_curve
                .compile_layers_into_with_policy(&doc, &curves, shards, EvalPolicy::playback())
                .unwrap();
            serial_quat
                .compile_with_policy(&doc, &quats, EvalPolicy::playback())
                .unwrap();
            parallel_quat.compile_into(&doc, &quats, shards).unwrap();
            compile_ms += ms(start.elapsed());

            let start = Instant::now();
            let phase_start = phase * frames / (hot_recompiles + 1);
            let phase_end = (phase + 1) * frames / (hot_recompiles + 1);
            for frame in phase_start..phase_end {
                let time = tick([0, 53, 96, 128][(frame - phase_start) % 4]);
                serial_curve
                    .evaluate(&doc, time, &curve_base, &mut serial_curves)
                    .unwrap();
                parallel_curve
                    .evaluate(&doc, time, &curve_base, &mut parallel_curves)
                    .unwrap();
                let ordinary_slot_is_base = serial_curves[1].to_bits() == curve_base[1].to_bits();
                assert_eq!(
                    ordinary_slot_is_base,
                    time > TickReal::ZERO && time < tick(128),
                    "animated SOLO at {time:?}"
                );
                for (slot, (&actual, &expected)) in
                    parallel_curves.iter().zip(&serial_curves).enumerate()
                {
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "curve shards={shards} phase={phase} frame={frame} slot={slot}"
                    );
                }
                serial_quats.copy_from_slice(&quat_base);
                serial_quat.evaluate(&doc, time, &mut serial_quats).unwrap();
                parallel_quat
                    .evaluate(&doc, time, &quat_base, &mut parallel_quats)
                    .unwrap();
                for (slot, (actual, expected)) in
                    parallel_quats.iter().zip(&serial_quats).enumerate()
                {
                    assert_eq!(
                        actual.map(f64::to_bits),
                        expected.map(f64::to_bits),
                        "quat shards={shards} phase={phase} frame={frame} slot={slot}"
                    );
                }
            }
            playback_ms += ms(start.elapsed());
        }
        println!(
            "case=sharded_batches curves={curve_count} quats={quat_count} shards={shards} frames={frames} hot_recompiles={hot_recompiles} scene_ms={build_ms:.3} serial_and_parallel_compile_ms={compile_ms:.3} playback_with_parity_ms={playback_ms:.3} frames_per_sec={:.0} parity=bit_exact",
            frames as f64 * 1_000.0 / playback_ms
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Mutation {
    InsertCurve,
    UpdateCurve,
    RemoveCurve,
    InsertQuat,
    UpdateQuat,
    RemoveQuat,
    Simplify,
    Bake,
    Smooth,
    MoveTrack,
    AddModifier,
    RemoveModifier,
    AddClip,
    ReplaceClip,
    SplitClip,
    Ripple,
    Undo,
    Redo,
    Jump,
    Live,
}

impl Mutation {
    const ALL: [Self; 20] = [
        Self::InsertCurve,
        Self::UpdateCurve,
        Self::RemoveCurve,
        Self::InsertQuat,
        Self::UpdateQuat,
        Self::RemoveQuat,
        Self::Simplify,
        Self::Bake,
        Self::Smooth,
        Self::MoveTrack,
        Self::AddModifier,
        Self::RemoveModifier,
        Self::AddClip,
        Self::ReplaceClip,
        Self::SplitClip,
        Self::Ripple,
        Self::Undo,
        Self::Redo,
        Self::Jump,
        Self::Live,
    ];
}

struct EditScene {
    doc: TimelineDoc,
    history: HistoryStack,
    groups: [TrackId; 2],
    curve: TrackId,
    quat: TrackId,
    clips: TrackId,
    preview_curve: TrackId,
}

impl EditScene {
    fn new() -> Self {
        let mut doc = TimelineDoc::new(DocId(300));
        let groups = [(); 2].map(|()| doc.add_track(None, TrackKind::Group).unwrap());
        let curve = add_curve(
            &mut doc,
            Some(groups[0]),
            &[
                (0, 0.0),
                (24, 0.5),
                (48, 4.0),
                (72, -2.0),
                (96, 2.0),
                (144, 5.0),
            ],
        );
        let mut quat = QuatTrack::default();
        for (index, pose) in ROTATIONS.into_iter().enumerate() {
            quat.insert_key(Tick(index as i64 * 48), pose, QuatInterp::Slerp)
                .unwrap();
        }
        let quat = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
        let clips = add_clip_track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
        for (index, mode) in [ClipLoopMode::Loop, ClipLoopMode::PingPong]
            .into_iter()
            .enumerate()
        {
            doc.add_clip(
                clips,
                loop_clip(index as i64 * 64, 48, PayloadId(index as u64), mode),
            )
            .unwrap();
        }
        let preview_curve = add_curve(&mut doc, None, &[(0, 1.0), (32, 3.0), (64, 2.0)]);
        Self {
            doc,
            history: HistoryStack::new(24),
            groups,
            curve,
            quat,
            clips,
            preview_curve,
        }
    }

    fn record(&mut self, delta: &EditDelta, mutation: Mutation) {
        let applied = apply_delta(&mut self.doc, delta)
            .unwrap()
            .into_inner()
            .expect("fixture publishes an edit");
        assert_commit(&applied, &self.doc);
        self.history
            .record(applied, format!("{mutation:?}"))
            .unwrap();
    }

    fn live(&mut self, rng: &mut Xorshift64) {
        let lease = self.doc.preview().active_lease().unwrap_or_else(|| {
            self.doc
                .begin_lease(
                    SessionId(1 + rng.next() % 2),
                    &[self.preview_curve],
                    KeyCollisionPolicy::OverwriteExisting,
                )
                .unwrap()
        });
        let key = self
            .doc
            .curve_track(self.preview_curve)
            .unwrap()
            .dense_to_key()[1];
        let mut cursor = EvalCursor::new();
        for offset in [0.5, 1.25] {
            self.doc
                .update_lease_curve(lease, self.preview_curve, |drag| {
                    let mut next = drag.begin;
                    if drag.id == key {
                        next.value += offset;
                    }
                    Ok(next)
                })
                .unwrap();
            let committed =
                evaluate_curve_at(&self.doc, self.preview_curve, tick(32), Some(&mut cursor))
                    .unwrap();
            let preview = evaluate_curve_at_view(
                &self.doc,
                self.preview_curve,
                ReadView::Preview(lease),
                tick(32),
                Some(&mut cursor),
            )
            .unwrap();
            assert_eq!(committed.to_bits(), 3.0_f64.to_bits());
            assert_eq!(preview.to_bits(), (3.0 + offset).to_bits());
        }
    }

    fn step(&mut self, mutation: Mutation, rng: &mut Xorshift64, step: usize) {
        let doc = &self.doc;
        let curve = self.curve;
        let quat = self.quat;
        let delta = match mutation {
            Mutation::InsertCurve | Mutation::UpdateCurve | Mutation::RemoveCurve => {
                let track = doc.curve_track(curve).unwrap();
                let index = rng.below(track.times().len());
                let id = track.dense_to_key()[index];
                let value = (rng.below(257) as f64 - 128.0) / 8.0;
                let op = match mutation {
                    Mutation::InsertCurve => EditOp::InsertCurveKey {
                        track: curve,
                        key: linear_key(free_key_tick(track.times(), rng).0, value),
                    },
                    Mutation::UpdateCurve => EditOp::UpdateCurveKey {
                        track: curve,
                        id,
                        key: linear_key(free_key_tick(track.times(), rng).0, value),
                    },
                    _ if track.times().len() > 3 => EditOp::RemoveCurveKey { track: curve, id },
                    _ => return,
                };
                Some(EditDelta::new(doc, vec![op]))
            }
            Mutation::InsertQuat | Mutation::UpdateQuat | Mutation::RemoveQuat => {
                let TrackKind::Quat(track) = doc.track(quat).unwrap().kind() else {
                    unreachable!()
                };
                let index = rng.below(track.times().len());
                let id = track.dense_to_key()[index];
                let pose = ROTATIONS[rng.below(ROTATIONS.len())];
                let interp =
                    [QuatInterp::Constant, QuatInterp::Slerp, QuatInterp::Squad][rng.below(3)];
                let op = match mutation {
                    Mutation::InsertQuat => EditOp::InsertQuatKey {
                        track: quat,
                        tick: free_key_tick(track.times(), rng),
                        quat: pose,
                        interp,
                    },
                    Mutation::UpdateQuat => EditOp::UpdateQuatKey {
                        track: quat,
                        id,
                        tick: free_key_tick(track.times(), rng),
                        quat: pose,
                        interp,
                    },
                    _ if track.times().len() > 2 => EditOp::RemoveQuatKey { track: quat, id },
                    _ => return,
                };
                Some(EditDelta::new(doc, vec![op]))
            }
            Mutation::Simplify => plan_simplify_curve(
                doc,
                curve,
                None,
                &[],
                SimplifyOptions {
                    max_error: 0.5,
                    ..SimplifyOptions::default()
                },
            )
            .unwrap()
            .into_delta(),
            Mutation::Bake => plan_bake_curve(
                doc,
                curve,
                ReadView::Committed,
                BakeOptions {
                    range: Some((Tick::ZERO, Tick(144))),
                    // Exercise the inverse of clearing the entire stack on a bounded bake.
                    modifier_policy: dopesheet::curve::ModifierBakePolicy::ClearTrackModifiers,
                    ..BakeOptions::new(BakeStep::FixedTickStep(Tick([6, 12, 18][rng.below(3)])))
                },
            )
            .unwrap()
            .into_delta(),
            Mutation::Smooth => plan_smooth_curve(
                doc,
                curve,
                None,
                SmoothOptions {
                    filter: SmoothFilter::MovingAverage {
                        window_radius: 1 + rng.below(3),
                    },
                    pin_endpoints: true,
                },
            )
            .unwrap()
            .into_delta(),
            Mutation::MoveTrack => {
                let current = doc.track(curve).unwrap().parent();
                let parent = self
                    .groups
                    .into_iter()
                    .find(|&group| Some(group) != current);
                Some(EditDelta::new(
                    doc,
                    vec![EditOp::MoveTrack {
                        track: curve,
                        parent,
                        insert_before: None,
                    }],
                ))
            }
            Mutation::AddModifier => {
                let modifiers = doc.curve_track(curve).unwrap().modifiers();
                let modifier = CurveModifier::Noise {
                    scale_ticks: 16.0,
                    strength: 0.25,
                    seed: rng.next(),
                    phase_ticks: 0.0,
                    octaves: 2,
                    range: None,
                };
                let mut ops = Vec::new();
                if modifiers.len() >= 4 {
                    ops.push(EditOp::RemoveCurveModifier {
                        track: curve,
                        index: 0,
                    });
                }
                ops.push(EditOp::AddCurveModifier {
                    track: curve,
                    modifier,
                });
                Some(EditDelta::new(doc, ops))
            }
            Mutation::RemoveModifier => {
                let count = doc.curve_track(curve).unwrap().modifiers().len();
                (count > 0).then(|| {
                    EditDelta::new(
                        doc,
                        vec![EditOp::RemoveCurveModifier {
                            track: curve,
                            index: rng.below(count),
                        }],
                    )
                })
            }
            Mutation::AddClip | Mutation::ReplaceClip | Mutation::SplitClip | Mutation::Ripple => {
                self.clip_edit(mutation, rng, step)
            }
            Mutation::Undo => {
                if let Some(receipt) = self.history.undo(&mut self.doc).unwrap() {
                    assert!(receipt.new_head.0 > receipt.old_head.0);
                }
                return;
            }
            Mutation::Redo => {
                // A branch edit may clear redo. Create a redo entry when needed.
                if self.history.redo_len() == 0
                    && self.history.undo(&mut self.doc).unwrap().is_none()
                {
                    return;
                }
                let receipt = self.history.redo(&mut self.doc).unwrap().unwrap();
                assert!(receipt.new_head.0 > receipt.old_head.0);
                return;
            }
            Mutation::Jump => {
                let head = doc.stamp();
                let current = self.history.current_position();
                let retained = self.history.undo_len() + self.history.redo_len();
                if retained != 0 {
                    let other = rng.below(retained);
                    let target = other + usize::from(other >= current);
                    let mut prior = head.history_head;
                    let receipts = self.history.jump_to(&mut self.doc, head, target).unwrap();
                    assert_eq!(receipts.len(), current.abs_diff(target));
                    for receipt in receipts {
                        assert_eq!(receipt.old_head, prior);
                        assert!(receipt.new_head.0 > prior.0);
                        prior = receipt.new_head;
                    }
                    assert_eq!(prior, self.doc.history_head());
                    assert_eq!(self.history.current_position(), target);
                }
                return;
            }
            Mutation::Live => {
                self.live(rng);
                return;
            }
        };
        if let Some(delta) = delta {
            self.record(&delta, mutation);
        }
    }

    fn clip_edit(
        &self,
        mutation: Mutation,
        rng: &mut Xorshift64,
        step: usize,
    ) -> Option<EditDelta> {
        let doc = &self.doc;
        let track = self.clips;
        let ids = doc.clip_track(track).unwrap().clips();
        let id = ids[rng.below(ids.len())];
        let clip = doc.clip(id).unwrap();
        match mutation {
            Mutation::AddClip => {
                let end = doc
                    .clip(*ids.last().unwrap())
                    .unwrap()
                    .range()
                    .unwrap()
                    .end()
                    .0;
                let mode = [ClipLoopMode::Loop, ClipLoopMode::PingPong][rng.below(2)];
                let new_clip = loop_clip(
                    end + 1 + rng.below(8) as i64,
                    32 + rng.below(32) as i64,
                    PayloadId(10 + step as u64),
                    mode,
                );
                let mut ops: Vec<_> = ids
                    .iter()
                    .take(ids.len().saturating_sub(15))
                    .map(|&id| EditOp::RemoveClip { track, id })
                    .collect();
                ops.push(EditOp::AddClip {
                    track,
                    clip: new_clip,
                });
                Some(EditDelta::new(doc, ops))
            }
            Mutation::ReplaceClip => {
                let mut clip = clip.clone();
                clip.loop_mode = if clip.loop_mode == ClipLoopMode::Loop {
                    ClipLoopMode::PingPong
                } else {
                    ClipLoopMode::Loop
                };
                clip.time_warp = ClipTimeWarp::Linear([0.5, 1.0, -1.0, 2.0][rng.below(4)]);
                Some(EditDelta::new(
                    doc,
                    vec![EditOp::ReplaceClip { track, id, clip }],
                ))
            }
            Mutation::SplitClip if clip.duration.0 > 1 => {
                let cut = clip.start.0 + 1 + rng.below(clip.duration.0 as usize - 1) as i64;
                Some(
                    plan_split(doc, id, Tick(cut))
                        .unwrap()
                        .into_inner()
                        .unwrap()
                        .delta,
                )
            }
            Mutation::SplitClip => None,
            Mutation::Ripple => Some(
                plan_ripple(
                    doc,
                    &[track],
                    clip.start,
                    1 + rng.below(8) as i64,
                    RippleOptions::default(),
                )
                .unwrap()
                .into_inner()
                .unwrap()
                .delta,
            ),
            _ => unreachable!("not a clip edit"),
        }
    }

    fn check_archives(&self, step: usize, rng: &mut Xorshift64) {
        let doc = &self.doc;
        let binary = encode_doc(doc).unwrap();
        let from_binary = decode_doc(&binary).unwrap();
        // Parse the actual JSON text through serde_json's arbitrary-precision Value so the
        // subsequent typed deserialization converts the original decimal lexemes to f64.
        let json = serde_json::to_string(doc).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let from_json: TimelineDoc = serde_json::from_value(value).unwrap();
        let mut ticks = vec![-1, 0, 32, 144, 160];
        ticks.extend((0..16).map(|_| rng.below(145) as i64));
        for &id in doc.clip_track(self.clips).unwrap().clips() {
            let clip = doc.clip(id).unwrap();
            let end = clip.range().unwrap().end().0;
            ticks.extend([
                clip.start.0,
                clip.start.0 + clip.duration.0 / 2,
                end - 1,
                end,
            ]);
        }
        let (mut actual_clips, mut expected_clips) = (Vec::new(), Vec::new());
        let (mut scalar_cursor, mut quat_cursor) = (EvalCursor::new(), EvalCursor::new());
        for (format, restored) in [("dsbin", &from_binary), ("JSON", &from_json)] {
            assert_ne!(restored.instance_id(), doc.instance_id());
            assert!(restored.preview().active_lease().is_none());
            assert_eq!(restored.history_head(), doc.history_head());
            for &sample_tick in &ticks {
                let time = tick(sample_tick);
                let expected =
                    evaluate_curve_at(doc, self.curve, time, Some(&mut scalar_cursor)).unwrap();
                let actual =
                    evaluate_curve_at(restored, self.curve, time, Some(&mut scalar_cursor))
                        .unwrap();
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "{format} curve at step={step}, tick={sample_tick}"
                );
                let expected =
                    evaluate_quat_at(doc, self.quat, time, Some(&mut quat_cursor)).unwrap();
                let actual =
                    evaluate_quat_at(restored, self.quat, time, Some(&mut quat_cursor)).unwrap();
                assert_eq!(
                    actual.map(f64::to_bits),
                    expected.map(f64::to_bits),
                    "{format} quat at step={step}, tick={sample_tick}"
                );
                sample_clips(doc, self.clips, time, &mut expected_clips).unwrap();
                sample_clips(restored, self.clips, time, &mut actual_clips).unwrap();
                assert_eq!(
                    actual_clips, expected_clips,
                    "{format} clips at step={step}, tick={sample_tick}"
                );
                for (actual, expected) in actual_clips.iter().zip(&expected_clips) {
                    assert_eq!(
                        actual.blend_weight.to_bits(),
                        expected.blend_weight.to_bits()
                    );
                    assert_eq!(actual.source_uv.0.to_bits(), expected.source_uv.0.to_bits());
                    assert_eq!(actual.source_uv.1.to_bits(), expected.source_uv.1.to_bits());
                }
            }
            assert!(
                encode_doc(restored).unwrap() == binary,
                "{format} canonical archive mismatch at step={step}"
            );
        }
    }
}

fn assert_commit(applied: &AppliedDelta, doc: &TimelineDoc) {
    let scope = applied.receipt.change_scope();
    assert_eq!(scope.before.document, applied.delta().stamp);
    assert_eq!(scope.after, doc.publication_stamp());
    assert_eq!(scope.changes.selection, applied.receipt.selection);
    assert!(
        scope
            .changes
            .tracks
            .iter()
            .map(|change| change.track)
            .eq(applied.receipt.dirty_tracks.iter().copied())
    );
    assert!(applied.receipt.new_head.0 > applied.receipt.old_head.0);
    assert_eq!(applied.receipt.new_head, doc.history_head());
    assert_eq!(applied.receipt.publish_rev, doc.publish_rev());
}

fn free_key_tick(times: &[Tick], rng: &mut Xorshift64) -> Tick {
    let mut candidate = rng.below(145) as i64;
    while times.binary_search(&Tick(candidate)).is_ok() {
        candidate += 1;
    }
    Tick(candidate)
}

fn loop_clip(start: i64, duration: i64, payload: PayloadId, mode: ClipLoopMode) -> Clip {
    let mut clip = Clip::new(
        range(start, duration),
        Tick::ZERO,
        FrameRate::NTSC_29_97,
        payload,
    )
    .unwrap();
    clip.available_range = Some(range(0, 8));
    clip.loop_mode = mode;
    clip
}

fn check_expired_preview(doc: &mut TimelineDoc, track: TrackId, lease: LeaseId) {
    assert!(doc.preview().active_lease().is_none());
    assert_eq!(
        doc.update_lease_curve(lease, track, |key| Ok(key.begin)),
        Err(CoreError::InvalidLease { lease })
    );
    assert_eq!(
        evaluate_curve_at_view(doc, track, ReadView::Preview(lease), tick(32), None),
        Err(CoreError::InvalidLease { lease })
    );
    assert!(
        matches!(doc.commit_lease(lease), Err(CoreError::InvalidLease { lease: stale }) if stale == lease)
    );
}

fn state_machine(steps: usize, checkpoint_interval: usize) {
    let start = Instant::now();
    let mut scene = EditScene::new();
    let mut rng = Xorshift64(STATE_SEED);
    let mut sampling_rng = Xorshift64(STATE_SEED ^ 0x1482_6731_9f03_f128);
    let mut deck = Mutation::ALL;
    let mut coverage = [0; Mutation::ALL.len()];
    let mut invalidations = 0;
    for step in 1..=steps {
        let index = (step - 1) % deck.len();
        if index == 0 {
            for slot in (1..deck.len()).rev() {
                deck.swap(slot, rng.below(slot + 1));
            }
        }
        let mutation = deck[index];
        let old_head = scene.doc.history_head();
        let old_rev = scene.doc.publish_rev();
        let lease = scene.doc.preview().active_lease();
        scene.step(mutation, &mut rng, step);
        let new_head = scene.doc.history_head();
        if old_head == new_head {
            assert_eq!(
                scene.doc.publish_rev(),
                old_rev,
                "preview or no-op published at step {step}"
            );
            if matches!(mutation, Mutation::Live) {
                coverage[mutation as usize] += 1;
            }
        } else {
            assert!(
                new_head.0 > old_head.0 && scene.doc.publish_rev() > old_rev,
                "seed={STATE_SEED:#x} step={step} op={mutation:?}"
            );
            assert_eq!(scene.history.current_head(), Some(scene.doc.stamp()));
            coverage[mutation as usize] += 1;
            if let Some(lease) = lease {
                check_expired_preview(&mut scene.doc, scene.preview_curve, lease);
                invalidations += 1;
            }
        }
        let curve = scene.doc.curve_track(scene.curve).unwrap();
        let TrackKind::Quat(quat) = scene.doc.track(scene.quat).unwrap().kind() else {
            unreachable!()
        };
        for times in [curve.times(), quat.times()] {
            assert!(
                times.windows(2).all(|pair| pair[0] < pair[1]),
                "key order at step {step}"
            );
        }
        if step % checkpoint_interval == 0 {
            scene.check_archives(step, &mut sampling_rng);
        }
    }
    for mutation in Mutation::ALL {
        assert!(
            coverage[mutation as usize] > 0,
            "seed {STATE_SEED:#x} never exercised {mutation:?}"
        );
    }
    assert!(
        invalidations >= steps / 40,
        "expected repeated interruptions during live editing"
    );
    let elapsed = start.elapsed();
    println!(
        "case=edit_state_machine seed={STATE_SEED:#x} steps={steps} checkpoints={} lease_invalidations={invalidations} final_head={} elapsed_ms={:.3} steps_per_sec={:.0} parity=bit_exact",
        steps / checkpoint_interval,
        scene.doc.history_head().0,
        ms(elapsed),
        steps as f64 / elapsed.as_secs_f64()
    );
}

const CHILD: PayloadId = PayloadId(17);

struct SequenceChain(Vec<TimelineDoc>);

impl SubSequenceResolver for SequenceChain {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&TimelineDoc> {
        if reference.target_key != CHILD {
            return None;
        }
        let parent = self
            .0
            .iter()
            .position(|doc| doc.doc_id() == reference.scope_doc_id)?;
        self.0.get(parent + 1)
    }
}

fn add_discrete(doc: &mut TimelineDoc, times: &[i64]) -> TrackId {
    let mut track = DiscreteTrack::default();
    for &time in times {
        track
            .insert_key(Tick(time), PayloadId(time as u64))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Discrete(track)).unwrap()
}

fn interval(start: i64, delta: i64) -> EvalInterval {
    EvalInterval {
        start: tick(start),
        delta: tick(delta),
        ..EvalInterval::default()
    }
}

fn discrete_tick(hit: &EventHit) -> Tick {
    let EventHitKind::Discrete { tick, .. } = hit.kind else {
        panic!("expected a discrete event")
    };
    tick
}

fn check_deep_crossfade() {
    const DEPTH: usize = 12;
    let timebases = [
        (24, FrameRate::FPS_24),
        (30, FrameRate::FPS_30),
        (48, FrameRate::try_new(48, 1).unwrap()),
        (60, FrameRate::FPS_60),
        (30_000, FrameRate::NTSC_29_97),
    ];
    let mut chain = SequenceChain(Vec::with_capacity(DEPTH + 1));
    for level in 0..=DEPTH {
        let (rate, frame_rate) = timebases[level % timebases.len()];
        let mut doc = TimelineDoc::new(DocId(400 + level as u64));
        let tempo_map = TempoMap::try_new(rate, TempoMap::default().points().to_vec()).unwrap();
        doc.set_timebase(Timebase {
            ticks_per_second: rate,
            frame_rate,
            tempo_map,
            ..Timebase::default()
        })
        .unwrap();
        if level == DEPTH {
            add_curve(&mut doc, None, &[(0, 0.0), (4 * rate, 4.0)]);
            add_discrete(&mut doc, &[rate, 3 * rate]);
        } else {
            let track = add_clip_track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
            let clip =
                |start| Clip::new(range(start, 4 * rate), Tick::ZERO, frame_rate, CHILD).unwrap();
            let left = doc.add_clip(track, clip(0)).unwrap();
            if level == 0 {
                let right = doc.add_clip(track, clip(2 * rate)).unwrap();
                assert!(doc.crossfade(track, left, right).is_some());
            }
        }
        chain.0.push(doc);
    }

    let root = &chain.0[0];
    let leaf = &chain.0[DEPTH];
    let root_rate = root.timebase().ticks_per_second;
    let root_tracks = root.root_tracks();
    let config = SubSequenceConfig {
        max_depth: DEPTH as u8,
    };
    let binding = SubSequenceBinding {
        child_track: leaf.root_tracks()[0],
        output_slot: 0,
    };
    let mut result = [-1.0];
    evaluate_subsequence_curves(
        root,
        &chain,
        root_tracks,
        &[binding],
        tick(3 * root_rate),
        config,
        &[-1.0],
        &mut result,
    )
    .unwrap();
    assert_eq!(result.map(f64::to_bits), [2.0_f64.to_bits()]);
    let mut clips = Vec::new();
    sample_subsequence_clips(
        root,
        &chain,
        root_tracks,
        tick(3 * root_rate),
        config,
        &mut clips,
    )
    .unwrap();
    assert_eq!(clips.len(), 2 * DEPTH);
    for (branch, elapsed_seconds) in clips.as_chunks::<DEPTH>().0.iter().zip([3, 1]) {
        for (index, sample) in branch.iter().enumerate() {
            let child = &chain.0[index + 1];
            assert_eq!(sample.depth, index + 1);
            assert_eq!(sample.child_doc_id, child.doc_id());
            assert_eq!(
                sample.child_time,
                tick(child.timebase().ticks_per_second * elapsed_seconds)
            );
            assert_eq!(sample.blend_weight.to_bits(), 0.5_f64.to_bits());
        }
    }
    assert_eq!(
        sample_subsequence_clips(
            root,
            &chain,
            root_tracks,
            tick(3 * root_rate),
            SubSequenceConfig {
                max_depth: DEPTH as u8 - 1
            },
            &mut clips
        ),
        Err(CoreError::CapacityExceeded {
            required: DEPTH,
            available: DEPTH - 1
        })
    );

    let mut hits = Vec::new();
    // Stop before the overlap, so only one branch can emit the first leaf event.
    for step in [
        interval(0, root_rate * 3 / 2),
        interval(root_rate * 3 / 2, -root_rate * 3 / 2),
    ] {
        sample_subsequence_events(root, &chain, root_tracks, step, config, &mut hits).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].depth, DEPTH);
        assert_eq!(hits[0].doc_id, leaf.doc_id());
        assert_eq!(hits[0].event.track_id, leaf.root_tracks()[1]);
        assert_eq!(hits[0].event.timeline_time, tick(root_rate));
        assert_eq!(
            discrete_tick(&hits[0].event),
            Tick(leaf.timebase().ticks_per_second)
        );
    }
}

fn check_media_loop(mode: ClipLoopMode, laps: i64) {
    let mut doc = TimelineDoc::new(DocId(420));
    let track = add_clip_track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let duration = laps * 8 + 2;
    let origin = i64::MAX - duration - 100;
    let clip = doc
        .add_clip(track, loop_clip(origin, duration, PayloadId(1), mode))
        .unwrap();
    let states = [add_discrete(&mut doc, &[0, 4, 8])];
    let forward = interval(2, laps * 8);
    let reverse = interval(duration, -laps * 8);
    let mut hits = Vec::with_capacity((laps * 2) as usize);
    for (step, reversed) in [(forward, false), (reverse, true)] {
        sample_warped_clip_events(&doc, clip, step, &states, &mut hits).unwrap();
        assert_eq!(
            hits.len(),
            (laps * 2) as usize,
            "{mode:?} reverse={reversed}"
        );
        for (index, hit) in hits.iter().enumerate() {
            let index = index as i64;
            let j = if reversed {
                2 * laps - 1 - index
            } else {
                index
            };
            let lap = (j + 1) / 2;
            let source = if j % 2 == 0 {
                4
            } else if mode == ClipLoopMode::PingPong && lap % 2 == 1 {
                8
            } else {
                0
            };
            assert_eq!(
                (hit.timeline_time, hit.lap, discrete_tick(hit)),
                (tick(origin + 4 + j * 4), lap, Tick(source)),
                "{mode:?} reverse={reversed} hit={index}"
            );
        }
    }

    sample_warped_clip_events(&doc, clip, forward, &states, &mut hits).unwrap();
    let mut count = 0;
    let truncated = visit_warped_clip_events(&doc, clip, forward, &states, 3, |hit| {
        assert_eq!(hit, hits[count]);
        count += 1;
        ControlFlow::Continue(())
    });
    assert_eq!(
        truncated,
        Err(CoreError::CapacityExceeded {
            required: 4,
            available: 3
        })
    );
    assert_eq!(
        count, 5,
        "the fourth lap's seam is outside the visitor budget"
    );

    let mut count = 0;
    let stopped = visit_warped_clip_events(&doc, clip, forward, &states, 3, |hit| {
        assert_eq!(hit, hits[count]);
        count += 1;
        if count == 4 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    assert_eq!(stopped, Ok(ControlFlow::Break(())));
    assert_eq!(count, 4);
}

fn check_cubic_turn() {
    let mut doc = TimelineDoc::new(DocId(421));
    let mut warp = CurveTrack::default();
    for key in [
        CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                out_dt: 4.0,
                out_dv: 16.0,
                ..KeyTangent::default()
            },
        ),
        CurveKey::new(
            Tick(12),
            0.0,
            KeyTangent {
                in_dt: -4.0,
                in_dv: 16.0,
                ..KeyTangent::default()
            },
        ),
    ] {
        warp.insert_key(key).unwrap();
    }
    let warp = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
    let track = add_clip_track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let mut clip = Clip::new(range(100, 8), Tick::ZERO, FrameRate::FPS_24, PayloadId(1)).unwrap();
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    clip.warp_phase_offset = Tick(2);
    let clip = doc.add_clip(track, clip).unwrap();
    let states = [add_discrete(&mut doc, &[9, 12])];
    let mut hits = Vec::new();
    for (step, expected) in [
        (interval(0, 8), [101, 104, 107]),
        (interval(8, -8), [107, 104, 101]),
    ] {
        sample_warped_clip_events(&doc, clip, step, &states, &mut hits).unwrap();
        assert!(
            hits.iter()
                .map(discrete_tick)
                .eq([Tick(9), Tick(12), Tick(9)])
        );
        for (hit, expected) in hits.iter().zip(expected) {
            assert!(hit.timeline_time.diff_f64(tick(expected)).abs() < 1e-9);
        }
    }
    sample_warped_clip_events(&doc, clip, interval(0, 4), &states, &mut hits).unwrap();
    assert!(hits.iter().map(discrete_tick).eq([Tick(9), Tick(12)]));
    sample_warped_clip_events(&doc, clip, interval(4, 4), &states, &mut hits).unwrap();
    assert!(hits.iter().map(discrete_tick).eq([Tick(9)]));
}

fn assert_rejected<T, E>(
    parser: &str,
    case: usize,
    parse: impl FnOnce() -> Result<T, E> + UnwindSafe,
) -> E {
    match catch_unwind(parse) {
        Ok(Err(error)) => error,
        Ok(Ok(_)) => panic!("{parser} accepted malformed input {case}, seed={PARSER_SEED:#x}"),
        Err(payload) => {
            panic!("{parser} panicked on input {case}, seed={PARSER_SEED:#x}: {payload:?}")
        }
    }
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn reframe_dsbin(bytes: &mut [u8]) {
    // IEEE CRC-32 as specified by ADR-0007. Reframe structural mutations so
    // they have to reach the decoder behind the integrity check.
    let payload = &bytes[DSBIN_HEADER_LEN..];
    let len = u32::try_from(payload.len()).unwrap();
    let mut crc = u32::MAX;
    for &byte in payload {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    write_u32(bytes, 8, len);
    write_u32(bytes, 12, !crc);
}

const WARP_CLIPS: usize = 24;

fn shared_warp_archive(distinct_windows: bool) -> Vec<u8> {
    let mut doc = TimelineDoc::new(DocId(510));
    let keys: Vec<_> = (0..64).map(|i| (i * 4, (i * 4) as f64)).collect();
    let warp = add_curve(&mut doc, None, &keys);
    let track = add_clip_track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    for i in 0..WARP_CLIPS as i64 {
        let mut clip = Clip::new(
            range(i * 192, 128),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(i as u64),
        )
        .unwrap();
        clip.available_range = Some(range(0, 256));
        clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
        if distinct_windows {
            clip.warp_phase_offset = Tick(i);
        }
        doc.add_clip(track, clip).unwrap();
    }
    encode_doc(&doc).unwrap()
}

fn dsbin_corpus(cases: usize, rng: &mut Xorshift64) {
    // Document stamps, one default tempo point, one default meter and one empty root curve.
    const TRACK_COUNT: usize = DSBIN_HEADER_LEN + 32 + 16 + (4 + 17) + (4 + 13);
    const KEY_COUNT: usize = TRACK_COUNT + 4 + 8 + 10 + 8 + 1 + 4 + 1;
    const TRACK_HIGH_WATER: usize = KEY_COUNT + 4 * 4 + 8 + 4 + 4 + 4;
    const CLIP_COUNT: usize = TRACK_HIGH_WATER + 4 + 4 + 8;
    const LIMITS: DecodeLimits = DecodeLimits {
        max_input_bytes: 16 * 1024,
        max_tracks: 8,
        max_total_keys: 80,
        max_total_clips: 32,
        max_total_markers: 0,
        max_modifiers_per_track: 0,
        max_string_bytes: 32,
        max_peak_memory_bytes: 128 * 1024,
        max_validation_work_units: 450,
    };

    const CORE: usize = DSBIN_HEADER_LEN;
    const MANIFEST: usize = CORE + 8;
    const V2_PREFIX: usize = 8 + 1;
    let mut doc = TimelineDoc::new(DocId(500));
    add_curve(&mut doc, None, &[]);
    let tagged = encode_doc(&doc).unwrap();
    assert_eq!(inspect_header(&tagged).unwrap().version, 2);
    assert_eq!(&tagged[CORE..CORE + 4], &[1, 0, 1, 0]);
    assert_eq!(tagged[MANIFEST], 0);
    decode_doc_with_limits(&tagged, LIMITS).unwrap();
    doc.set_layer_order_policy(dopesheet::LayerOrderPolicy::LegacySlotOrder)
        .unwrap();
    let seed = encode_doc_v1_compatible(&doc).unwrap();
    assert_eq!(inspect_header(&seed).unwrap().version, 1);
    assert_eq!(&seed[TRACK_COUNT..TRACK_COUNT + 4], &1_u32.to_le_bytes());
    for offset in [KEY_COUNT, TRACK_HIGH_WATER, CLIP_COUNT] {
        assert_eq!(&seed[offset..offset + 4], &0_u32.to_le_bytes());
    }
    decode_doc_with_limits(&seed, LIMITS).unwrap();
    let shared_windows = shared_warp_archive(false);
    let distinct_windows = shared_warp_archive(true);
    decode_doc_with_limits(&shared_windows, LIMITS).unwrap();
    decode_doc_with_limits(
        &distinct_windows,
        DecodeLimits {
            max_validation_work_units: 2_000,
            ..LIMITS
        },
    )
    .unwrap();

    for case in 0..cases {
        let family = case % 20;
        let mut bytes = match family {
            0..=8 => seed.clone(),
            9 => distinct_windows.clone(),
            _ => tagged.clone(),
        };
        let large = u32::MAX - rng.below(1 << 12) as u32;
        let mask = 1 << rng.below(8);
        let capacity_limit = match family {
            0 => {
                bytes[rng.below(8)] ^= mask;
                None
            }
            1 => {
                write_u32(&mut bytes, 8, large);
                None
            }
            2 => {
                bytes[12 + rng.below(4)] ^= mask;
                None
            }
            3 => {
                bytes[rng.below(seed.len() - DSBIN_HEADER_LEN) + DSBIN_HEADER_LEN] ^= mask;
                None
            }
            4 => {
                bytes.truncate(rng.below(seed.len()));
                None
            }
            5 => {
                write_u32(&mut bytes, TRACK_COUNT, large);
                Some(LIMITS.max_tracks)
            }
            6 => {
                write_u32(&mut bytes, KEY_COUNT, large);
                Some(LIMITS.max_total_keys)
            }
            7 => {
                write_u32(&mut bytes, CLIP_COUNT, large);
                Some(LIMITS.max_total_clips)
            }
            8 => {
                write_u32(&mut bytes, TRACK_HIGH_WATER, 1);
                let pair = [large.to_le_bytes(), u32::MAX.to_le_bytes()].concat();
                bytes.splice(TRACK_HIGH_WATER + 4..TRACK_HIGH_WATER + 4, pair);
                None
            }
            9 => {
                // Vary the document stamp while retaining valid counts and warp references.
                bytes[MANIFEST + 1..MANIFEST + 9].copy_from_slice(&rng.next().to_le_bytes());
                // Core + Fades and one envelope record per clip precede warp validation.
                Some(LIMITS.max_validation_work_units as usize - 2 - WARP_CLIPS)
            }
            10 => {
                bytes[CORE] = 128 | mask; // Unknown required section.
                None
            }
            11 => {
                bytes[CORE + 2] = 0; // Core cannot be optional.
                None
            }
            12 => {
                bytes[CORE + 3] = mask; // Reserved flag.
                None
            }
            13 => {
                write_u32(&mut bytes, CORE + 4, large);
                None
            }
            14 => {
                bytes.truncate(CORE + 1 + rng.below(7));
                None
            }
            15 => {
                bytes[MANIFEST] ^= mask;
                None
            }
            16 => {
                write_u32(&mut bytes, V2_PREFIX + KEY_COUNT, large);
                Some(LIMITS.max_total_keys)
            }
            17 => {
                bytes.extend_from_slice(&tagged[CORE..]);
                None
            }
            18 => {
                // Empty, skippable sections must still consume the section budget.
                bytes.extend_from_slice(&[99, 0, 0, 0, 0, 0, 0, 0].repeat(LIMITS.max_sections()));
                Some(LIMITS.max_sections())
            }
            _ => {
                bytes.extend_from_slice(&[99, 0, 0, 0]);
                bytes.extend_from_slice(&large.to_le_bytes());
                None
            }
        };
        if family >= 5 {
            reframe_dsbin(&mut bytes);
            inspect_header(&bytes).unwrap();
        }
        let mut rejection = None;
        let allocations = allocation_counter::measure(|| {
            rejection = Some(assert_rejected("dsbin", case, || {
                decode_doc_with_limits(&bytes, LIMITS)
            }));
        });
        assert!(
            allocations.bytes_max <= LIMITS.max_peak_memory_bytes as u64,
            "case {case}: {allocations:?}"
        );
        let error = rejection.unwrap();
        if let Some(limit) = capacity_limit {
            assert!(
                matches!(error, CoreError::CapacityExceeded { required, available } if required > limit && available == limit),
                "dsbin case {case} expected capacity limit {limit}, got {error:?}"
            );
        } else {
            assert!(
                matches!(error, CoreError::InvariantViolation(_)),
                "dsbin case {case}: {error:?}"
            );
        }
    }
}

const GLTF_DATA_URI: &str = "data:application/octet-stream;base64,";

fn gltf_uri(bytes: &[u8; 48]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut uri = String::from(GLTF_DATA_URI);
    for triple in bytes.as_chunks::<3>().0 {
        let bits = u32::from_be_bytes([0, triple[0], triple[1], triple[2]]);
        for shift in [18, 12, 6, 0] {
            uri.push(char::from(DIGITS[((bits >> shift) & 63) as usize]));
        }
    }
    uri
}

fn gltf_corpus(cases: usize, rng: &mut Xorshift64) {
    const LIMITS: GltfImportLimits = GltfImportLimits {
        max_buffer_bytes: 128,
        max_keyframes: 16,
        max_channels: 8,
    };
    let mut bytes = [0; 48];
    // Two timestamps, two VEC3 samples, and packed sparse index/value views.
    for (out, value) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([0.0_f32, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0])
    {
        out.copy_from_slice(&value.to_le_bytes());
    }
    let seed = json!({
        "asset": {"version": "2.0"}, "nodes": [{}],
        "buffers": [{"byteLength": bytes.len(), "uri": gltf_uri(&bytes)}],
        "bufferViews": [
            {"buffer": 0, "byteLength": 8},
            {"buffer": 0, "byteOffset": 8, "byteLength": 24},
            {"buffer": 0, "byteOffset": 32, "byteLength": 4},
            {"buffer": 0, "byteOffset": 36, "byteLength": 12},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 2, "type": "SCALAR"},
            {"bufferView": 1, "componentType": 5126, "count": 2, "type": "VEC3"},
        ],
        "animations": [{
            "samplers": [{"input": 0, "output": 1}],
            "channels": [{"sampler": 0, "target": {"node": 0, "path": "translation"}}],
        }],
    });
    let import =
        |text: &str| import_gltf_json_with_resolver(text, DocId(520), &NoExternalBuffers, LIMITS);
    import(&seed.to_string()).unwrap();
    for case in 0..cases {
        let mut asset = seed.clone();
        asset["extras"] = json!({"case": case});
        let expected = match case % 6 {
            0 => {
                let mut uri = gltf_uri(&bytes).into_bytes();
                let index = GLTF_DATA_URI.len() + rng.below(uri.len() - GLTF_DATA_URI.len());
                uri[index] = b'!';
                asset["buffers"][0]["uri"] = json!(String::from_utf8(uri).unwrap());
                "base64"
            }
            1 => {
                asset["bufferViews"][1]["byteStride"] = json!(16);
                asset["accessors"][1]["count"] = json!(usize::MAX - rng.below(4096));
                "range overflows"
            }
            2 => {
                asset["accessors"][1]["sparse"] = json!({
                    "count": 1, "indices": {"bufferView": 2, "componentType": 5121},
                    "values": {"bufferView": 3, "byteOffset": usize::MAX - 3 - 4 * rng.below(8)},
                });
                "offset overflows"
            }
            3 => {
                asset["buffers"][0]["byteLength"] = json!(usize::MAX - rng.below(4096));
                "buffer bytes"
            }
            4 => {
                let mut sample = bytes;
                let index = 8 + 4 * rng.below(6);
                let invalid = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY][rng.below(3)];
                sample[index..index + 4].copy_from_slice(&invalid.to_le_bytes());
                asset["buffers"][0]["uri"] = json!(gltf_uri(&sample));
                "non-finite float"
            }
            _ => {
                let channels = 64 + rng.below(128);
                asset["nodes"] = Value::Array(vec![json!({}); channels]);
                asset["animations"][0]["channels"] = Value::Array((0..channels).map(|node| json!({"sampler": 0, "target": {"node": node, "path": "translation"}})).collect());
                "animation channels"
            }
        };
        let text = asset.to_string();
        let error = assert_rejected("glTF", case, || import(&text));
        match error {
            GltfError::Invalid { reason, .. } => assert!(
                reason.contains(expected),
                "glTF case {case}: {reason:?}, expected {expected:?}"
            ),
            GltfError::LimitExceeded { resource, .. } => {
                assert_eq!(resource, expected, "glTF case {case}");
            }
            other => panic!("glTF case {case}: unexpected {other:?}"),
        }
    }
}

fn otio_stack(item: &Value) -> Value {
    json!({"OTIO_SCHEMA": "Stack.1", "children": [item]})
}

fn otio_timeline(item: &Value) -> Value {
    json!({"OTIO_SCHEMA": "Timeline.1", "tracks": otio_stack(&json!({"OTIO_SCHEMA": "Track.1", "kind": "Video", "children": [item]}))})
}

fn otio_corpus(cases: usize, rng: &mut Xorshift64) {
    let clip = json!({
        "OTIO_SCHEMA": "Clip.2", "source_range": {
            "OTIO_SCHEMA": "TimeRange.1",
            "start_time": {"OTIO_SCHEMA": "RationalTime.1", "value": 0, "rate": 24},
            "duration": {"OTIO_SCHEMA": "RationalTime.1", "value": 24, "rate": 24},
        },
    });
    let seed = otio_timeline(&clip);
    import_otio_bundle(&seed.to_string()).unwrap();
    for case in 0..cases {
        let mut mutated = clip.clone();
        let (mut timeline, expected) = match case % 4 {
            0 => {
                // JSON can represent repeated nested stacks, with no object references.
                for _ in 0..17 + rng.below(8) {
                    mutated = otio_stack(&mutated);
                }
                (otio_timeline(&mutated), "nesting exceeds 16")
            }
            1 => {
                mutated["source_range"]["duration"]["rate"] =
                    serde_json::from_str(&format!("1e{}", 100 + rng.below(200))).unwrap();
                (otio_timeline(&mutated), "RationalTime rate")
            }
            2 => {
                let scalar: Value = if rng.below(2) == 0 {
                    json!("NaN")
                } else {
                    serde_json::from_str("1e999").unwrap()
                };
                mutated["effects"] =
                    json!([{"OTIO_SCHEMA": "LinearTimeWarp.1", "time_scalar": scalar}]);
                (otio_timeline(&mutated), "finite time_scalar")
            }
            _ => {
                mutated["source_range"]["duration"]["OTIO_SCHEMA"] = json!("Track.1");
                (otio_timeline(&mutated), "expected RationalTime")
            }
        };
        timeline["name"] = json!(format!("case {case}"));
        let text = timeline.to_string();
        let error = assert_rejected("OTIO", case, || import_otio_bundle(&text));
        assert!(
            matches!(error, OtioError::Invalid { reason, .. } if reason.contains(expected)),
            "OTIO case {case}: {error:?}, expected {expected:?}"
        );
    }

    // Resolved bundles can express an identity cycle. Exercise that rejection explicitly.
    let (mut bundle, _) =
        import_otio_bundle(&otio_timeline(&otio_stack(&clip)).to_string()).unwrap();
    let root = &bundle.root;
    let clip_id = root.clip_track(root.root_tracks()[0]).unwrap().clips()[0];
    let reference = SubSequenceRef {
        scope_doc_id: root.doc_id(),
        target_key: root.clip(clip_id).unwrap().payload,
    };
    bundle.children.insert(reference, root.clone());
    assert!(matches!(
        export_otio_bundle(&bundle),
        Err(OtioError::Core {
            error: CoreError::CycleDetected,
            ..
        })
    ));
}

fn parser_corpora(dsbin: usize, gltf: usize, otio: usize) {
    let mut rng = Xorshift64(PARSER_SEED);
    let start = Instant::now();
    dsbin_corpus(dsbin, &mut rng);
    let dsbin_ms = ms(start.elapsed());
    let start = Instant::now();
    gltf_corpus(gltf, &mut rng);
    let gltf_ms = ms(start.elapsed());
    let start = Instant::now();
    otio_corpus(otio, &mut rng);
    let otio_ms = ms(start.elapsed());
    let total = dsbin + gltf + otio;
    let total_ms = dsbin_ms + gltf_ms + otio_ms;
    println!(
        "case=parser_corpora seed={PARSER_SEED:#x} dsbin_rejected={dsbin} dsbin_ms={dsbin_ms:.3} gltf_rejected={gltf} gltf_ms={gltf_ms:.3} otio_rejected={otio} otio_ms={otio_ms:.3} cases_per_sec={:.0} panics=0",
        total as f64 * 1_000.0 / total_ms
    );
}

#[test]
fn stress_100k_keys_full_pipeline_and_zero_alloc_snapshot() {
    dense_pipeline(100_000, 2_000);
}

#[test]
fn stress_16k_tracks_sharded_hot_recompile_and_animated_solo() {
    sharded_batches(16_384, 1_024, 12, 2, &[1, 4, 8]);
}

#[test]
fn stress_2k_step_randomized_state_machine_and_preview_invalidation() {
    state_machine(2_000, 250);
}

#[test]
fn stress_deep_subsequence_and_2k_loop_events() {
    check_deep_crossfade();
    check_media_loop(ClipLoopMode::Loop, 2_000);
    check_media_loop(ClipLoopMode::PingPong, 4_000);
    check_cubic_turn();
}

#[test]
fn stress_adversarial_parser_bombs_dsbin_gltf_otio() {
    parser_corpora(1_000, 500, 500);
}

#[test]
#[ignore = "release-only million-key pipeline"]
fn soak_1m_keys_end_to_end_pipeline() {
    dense_pipeline(1_000_000, 50_000);
}

#[test]
#[ignore = "release-only 65,536-track playback and recompile workload"]
fn soak_65k_tracks_sharded_and_hot_recompile() {
    sharded_batches(65_536, 0, 200, 20, &[1, 4, 8, 16]);
}

#[test]
#[ignore = "release-only 10,000-step edit and archive workload"]
fn soak_10k_step_randomized_state_machine() {
    state_machine(10_000, 500);
}

#[test]
#[ignore = "release-only 10,000-input parser corpus"]
fn soak_10k_adversarial_parser_bombs() {
    parser_corpora(5_000, 2_500, 2_500);
}
