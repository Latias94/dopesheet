//! Deterministic scene builders and shared benchmark fixtures for `dopesheet-bench`.

use dopesheet::curve::{
    CurveSmoothMode, EasingDir, EasingKind, EasingSpec, Extrapolation, Interpolation, KeyTangent,
    QuatInterp, TangentMode, TangentScratch, recalc_tangents_with_scratch,
};
use dopesheet::eval::{BlendMode, CurveEvalRequest};
use dopesheet::model::{
    ChannelGroup, Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack,
    DiscreteTrack, Marker, MarkerTrack, QuatTrack, TimelineDoc, TrackKind, TrackProperties,
    TransitionCurve, UnitTag,
};
use dopesheet::time::{
    FLICKS_PER_SECOND, FrameRate, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal,
    TimeSigChange, TimeSigMap, Timebase,
};
use dopesheet::view::{ViewMode, Viewport2D, YAxisMode};
use dopesheet::{ChannelGroupId, ClipId, DocId, KeyId, PayloadId, ScalarCurveRef, TrackId};

/// Canonical 1-second tick duration (`705_600_000` Flicks).
pub const SEC: i64 = FLICKS_PER_SECOND;

/// Builds a multi-segment variable [`TempoMap`] with alternating constant and linear BPM ramps.
pub fn build_tempo_map(segment_count: usize, with_ramps: bool) -> TempoMap {
    let mut points = Vec::with_capacity(segment_count + 1);
    for i in 0..=segment_count {
        let beat = (i as f64) * 4.0;
        let bpm = 90.0 + ((i * 19) % 80) as f64;
        let curve = if with_ramps && i % 2 == 0 {
            TempoCurve::LinearRamp
        } else {
            TempoCurve::Constant
        };
        points.push(TempoPoint::try_new(beat, bpm, curve).expect("valid tempo point"));
    }
    TempoMap::try_new(FLICKS_PER_SECOND, points).expect("valid tempo map")
}

/// Builds a [`TimeSigMap`] with `change_count` mixed meter changes (`4/4`, `7/8`, `5/4`, `3/4`).
pub fn build_time_sig_map(change_count: usize) -> TimeSigMap {
    let meters = [(4_u16, 4_u16), (7, 8), (5, 4), (3, 4)];
    let mut changes = Vec::with_capacity(change_count.max(1));
    for i in 0..change_count.max(1) {
        let (numerator, denominator) = meters[i % meters.len()];
        changes.push(TimeSigChange {
            bar: (i as i64) * 4,
            numerator,
            denominator,
            beat_grouping: None,
        });
    }
    TimeSigMap::try_new(changes).expect("valid time signature map")
}

/// Builds a [`Timebase`] combining a multi-segment variable tempo map and mixed time signatures.
pub fn build_musical_timebase(tempo_segments: usize, meter_changes: usize) -> Timebase {
    Timebase {
        ticks_per_second: FLICKS_PER_SECOND,
        frame_rate: FrameRate::NTSC_29_97,
        tempo_map: build_tempo_map(tempo_segments, true),
        time_sig_map: build_time_sig_map(meter_changes),
    }
}

/// Generates deterministic ordered `(times, values, tangents)` arrays for tangent solver benchmarks.
pub fn build_curve_arrays(
    key_count: usize,
    duration_secs: i64,
    mode: TangentMode,
) -> (Vec<Tick>, Vec<f64>, Vec<KeyTangent>) {
    let mut times = Vec::with_capacity(key_count);
    let mut values = Vec::with_capacity(key_count);
    let mut tangents = Vec::with_capacity(key_count);
    let total_ticks = i128::from(duration_secs.max(1)) * i128::from(SEC);
    let denom = key_count.saturating_sub(1).max(1) as i128;
    for i in 0..key_count {
        let tick = ((total_ticks * i as i128) / denom) as i64;
        let phase = (i as f64) * 0.037;
        let value =
            0.55 * (phase * 1.3).sin() + 0.30 * (phase * 3.7).cos() + 0.15 * (phase * 11.1).sin();
        times.push(Tick(tick));
        values.push(value);
        tangents.push(KeyTangent {
            interpolation: Interpolation::CubicBezier,
            tangent_mode: mode,
            ..KeyTangent::default()
        });
    }
    (times, values, tangents)
}

/// Builds a populated [`CurveTrack`] with precomputed `AutoClamped` cubic Bezier tangents.
pub fn build_dense_curve_track(
    key_count: usize,
    duration_secs: i64,
    extrapolation: Extrapolation,
) -> CurveTrack {
    let (times, values, mut tangents) =
        build_curve_arrays(key_count, duration_secs, TangentMode::AutoClamped);
    let mut scratch = TangentScratch::with_capacity(key_count);
    recalc_tangents_with_scratch(
        &times,
        &values,
        |_| None,
        &mut tangents,
        CurveSmoothMode::LocalAuto,
        false,
        &mut scratch,
    )
    .expect("recalc tangents");

    let mut track = CurveTrack::default();
    track.pre_extrapolation = extrapolation;
    track.post_extrapolation = extrapolation;
    for i in 0..key_count {
        track
            .insert_key(CurveKey::new(times[i], values[i], tangents[i]))
            .expect("insert key");
    }
    track
}

/// Builds a multi-channel batch evaluation document and requests across `slot_count` outputs.
///
/// When `unsorted` is `true`, request slots are deterministically permuted across all
/// `ceil(slot_count / 1024)` output blocks to stress multi-block batch evaluation.
pub fn build_batch_eval_scene(
    track_count: usize,
    slot_count: usize,
    keys_per_track: usize,
    unsorted: bool,
    multi_writer: bool,
) -> (TimelineDoc, Vec<CurveEvalRequest>, Vec<f64>) {
    let mut doc = TimelineDoc::new(DocId(10));
    let mut tracks = Vec::with_capacity(track_count);
    for t in 0..track_count {
        let mut curve = CurveTrack::default();
        for k in 0..keys_per_track {
            let tick = Tick((k as i64) * (SEC / 4));
            let val = ((t * 7 + k * 3) as f64 * 0.25).sin();
            curve
                .insert_key(CurveKey::new(
                    tick,
                    val,
                    KeyTangent {
                        interpolation: Interpolation::CubicBezier,
                        out_dt: (SEC / 12) as f64,
                        out_dv: 0.1,
                        in_dt: -((SEC / 12) as f64),
                        in_dv: -0.1,
                        ..KeyTangent::default()
                    },
                ))
                .expect("insert batch key");
        }
        let id = doc
            .add_track(None, TrackKind::Curve(curve))
            .expect("add batch track");
        tracks.push(id);
    }

    let req_cap = if multi_writer {
        slot_count * 2
    } else {
        slot_count
    };
    let mut requests = Vec::with_capacity(req_cap);
    // Stride coprime with power-of-two slot counts (e.g. 1024, 4096, 16384).
    let stride = 7919_usize;
    for i in 0..slot_count {
        let slot = if unsorted {
            (i.wrapping_mul(stride)) % slot_count
        } else {
            i
        };
        let track = tracks[i % tracks.len()];
        requests.push(CurveEvalRequest {
            track,
            slot,
            weight: 1.0,
            blend: BlendMode::Override,
        });
        if multi_writer {
            let add_track = tracks[(i + 1) % tracks.len()];
            requests.push(CurveEvalRequest {
                track: add_track,
                slot,
                weight: 0.25,
                blend: BlendMode::Additive,
            });
        }
    }
    let base = vec![0.5_f64; slot_count];
    (doc, requests, base)
}

/// Builds a clip track with `clip_count` sequential clips, optional crossfades, and optional curve warp.
pub fn build_clip_scene(
    clip_count: usize,
    with_crossfades: bool,
    with_curve_warp: bool,
) -> (TimelineDoc, TrackId, Vec<ClipId>, Option<TrackId>) {
    let mut doc = TimelineDoc::new(DocId(20));
    let warp_track = if with_curve_warp {
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(
                Tick::ZERO,
                0.0,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    out_dt: (SEC / 2) as f64,
                    out_dv: (SEC / 2) as f64,
                    ..KeyTangent::default()
                },
            ))
            .expect("warp k0");
        curve
            .insert_key(CurveKey::new(
                Tick(2 * SEC),
                (2 * SEC) as f64,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    in_dt: -((SEC / 2) as f64),
                    in_dv: -((SEC / 2) as f64),
                    ..KeyTangent::default()
                },
            ))
            .expect("warp k1");
        Some(
            doc.add_track(None, TrackKind::Curve(curve))
                .expect("add warp track"),
        )
    } else {
        None
    };

    let policy = if with_crossfades {
        ClipPlacementPolicy::AllowCrossfadeOverlap
    } else {
        ClipPlacementPolicy::StrictNonOverlapping
    };
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::new(policy)))
        .expect("add clip track");

    let clip_len = 2 * SEC;
    let overlap = if with_crossfades { SEC / 4 } else { 0 };
    let step = clip_len - overlap;
    let mut ids = Vec::with_capacity(clip_count);
    for i in 0..clip_count {
        let start = Tick((i as i64) * step);
        let range = TickRange::try_new(start, Tick(clip_len)).expect("clip range");
        let mut clip =
            Clip::new(range, Tick(SEC), FrameRate::FPS_24, PayloadId(i as u64 + 1)).expect("clip");
        clip.available_range =
            Some(TickRange::try_new(Tick::ZERO, Tick(5 * SEC)).expect("available range"));
        if let Some(warp) = warp_track
            && i % 4 == 0
        {
            clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
        }
        let id = doc.add_clip(track, clip).expect("add clip");
        if with_crossfades
            && let Some(&prev) = ids.last()
            && let Some(edge) = doc.crossfade(track, prev, id)
        {
            doc.set_transition_curve(edge.id, TransitionCurve::SmoothStep)
                .expect("set smoothstep");
        }
        ids.push(id);
    }
    (doc, track, ids, warp_track)
}

/// Builds a multi-track NLE ripple scene with linked A/V clips, a spanning clip, and markers.
pub fn build_nle_ripple_scene(
    clips_per_track: usize,
) -> (TimelineDoc, TrackId, TrackId, TrackId, Tick) {
    let mut doc = TimelineDoc::new(DocId(30));
    let video = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .expect("video track");
    let audio = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .expect("audio track");
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .expect("marker track");

    let step = 2 * SEC;
    for i in 0..clips_per_track {
        let start = Tick((i as i64) * step + SEC);
        let v_clip = Clip::new(
            TickRange::try_new(start, Tick(SEC + SEC / 2)).expect("v range"),
            Tick(SEC),
            FrameRate::FPS_24,
            PayloadId(i as u64 + 1),
        )
        .expect("v clip");
        let a_clip = Clip::new(
            TickRange::try_new(start, Tick(SEC + SEC / 2)).expect("a range"),
            Tick(SEC),
            FrameRate::FPS_24,
            PayloadId(10_000 + i as u64),
        )
        .expect("a clip");
        let v_id = doc.add_clip(video, v_clip).expect("add v");
        let a_id = doc.add_clip(audio, a_clip).expect("add a");
        if i % 3 == 0 {
            doc.add_link_group(&[v_id, a_id]).expect("link group");
        }
        doc.add_marker(
            markers,
            Marker::new(
                TickRange::try_new(start, Tick::ZERO).expect("marker range"),
                PayloadId(i as u64),
                format!("cue_{i}"),
            ),
        )
        .expect("add marker");
    }

    // Add a spanning background music clip on a third track to exercise AutoSplit.
    let bgm = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .expect("bgm track");
    let total = (clips_per_track as i64 + 2) * step;
    doc.add_clip(
        bgm,
        Clip::new(
            TickRange::try_new(Tick::ZERO, Tick(total)).expect("bgm range"),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(99_999),
        )
        .expect("bgm clip"),
    )
    .expect("add bgm");

    let pivot = Tick(((clips_per_track / 2) as i64) * step + SEC);
    (doc, video, bgm, markers, pivot)
}

/// Builds a marker track with `marker_count` point or range markers, plus a discrete track.
pub fn build_event_scene(
    marker_count: usize,
    range_markers: bool,
) -> (TimelineDoc, TrackId, TrackId, Tick) {
    let mut doc = TimelineDoc::new(DocId(40));
    let m_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .expect("marker track");
    let mut discrete = DiscreteTrack::default();
    let step = SEC / 100;
    let dur = if range_markers { step / 2 } else { 0 };
    for i in 0..marker_count {
        let tick = Tick((i as i64) * step);
        doc.add_marker(
            m_track,
            Marker::new(
                TickRange::try_new(tick, Tick(dur)).expect("m range"),
                PayloadId(i as u64),
                String::new(),
            ),
        )
        .expect("add marker");
        discrete
            .insert_key(tick, PayloadId(i as u64))
            .expect("discrete key");
    }
    let d_track = doc
        .add_track(None, TrackKind::Discrete(discrete))
        .expect("discrete track");
    let total_end = Tick((marker_count as i64) * step);
    (doc, m_track, d_track, total_end)
}

/// Builds a quaternion + Euler channel group scene for rotation manifold evaluation benchmarks.
pub fn build_rotation_scene(key_count: usize) -> (TimelineDoc, TrackId, ChannelGroupId) {
    let mut doc = TimelineDoc::new(DocId(50));
    let mut quat = QuatTrack::default();
    let mut rx = CurveTrack::default();
    let mut ry = CurveTrack::default();
    let mut rz = CurveTrack::default();
    let step = SEC / 10;
    for i in 0..key_count {
        let tick = Tick((i as i64) * step);
        let angle = (i as f64) * 0.15;
        let half = angle * 0.5;
        quat.insert_key(
            tick,
            [
                half.sin() * 0.577_35,
                half.sin() * 0.577_35,
                half.sin() * 0.577_35,
                half.cos(),
            ],
            QuatInterp::Squad,
        )
        .expect("quat key");
        let tan = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        rx.insert_key(CurveKey::new(tick, (i as f64) * 12.0, tan))
            .expect("rx");
        ry.insert_key(CurveKey::new(tick, (angle * 2.0).sin() * 45.0, tan))
            .expect("ry");
        rz.insert_key(CurveKey::new(tick, (angle * 0.7).cos() * 30.0, tan))
            .expect("rz");
    }
    let q_track = doc.add_track(None, TrackKind::Quat(quat)).expect("q track");
    let tx = doc.add_track(None, TrackKind::Curve(rx)).expect("rx track");
    let ty = doc.add_track(None, TrackKind::Curve(ry)).expect("ry track");
    let tz = doc.add_track(None, TrackKind::Curve(rz)).expect("rz track");
    let group = doc
        .add_channel_group(ChannelGroup::Euler {
            tracks: [tx, ty, tz],
            order: dopesheet::curve::EulerOrder::Zyx,
            unit: dopesheet::curve::AngleUnit::Degrees,
        })
        .expect("euler group");
    (doc, q_track, group)
}

/// Flagship Studio benchmark scene matching `dopesheet-imgui/examples/studio.rs`.
#[derive(Debug)]
pub struct StudioBenchScene {
    pub doc: TimelineDoc,
    pub viewport: Viewport2D,
    pub mocap_track: TrackId,
    pub hero_curve: TrackId,
    pub hero_key: KeyId,
    pub clip_track: TrackId,
}

/// Builds the full Studio scene (100k-key M4 mocap + 3 F-Curves + variable `TempoMap` + NLE crossfade + markers).
pub fn build_studio_scene(mocap_keys: usize) -> StudioBenchScene {
    let mut doc = TimelineDoc::new(DocId(99));
    doc.set_timebase(build_musical_timebase(16, 4))
        .expect("set timebase");

    let rig = doc.add_track(None, TrackKind::Group).expect("rig group");
    doc.set_track_properties(
        rig,
        TrackProperties {
            name: "Hero Rig".into(),
            ..TrackProperties::default()
        },
    )
    .expect("rig props");

    let mut pos_x = CurveTrack::default();
    let k0 = pos_x
        .insert_key(CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                out_dt: (SEC / 2) as f64,
                out_dv: 1.2,
                ..KeyTangent::default()
            },
        ))
        .expect("k0");
    for (t, v) in [
        (2 * SEC, 1.5),
        (5 * SEC, -0.8),
        (7 * SEC, 0.9),
        (9 * SEC, 0.1),
    ] {
        pos_x
            .insert_key(CurveKey::new(
                Tick(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    in_dt: -((SEC / 2) as f64),
                    out_dt: (SEC / 2) as f64,
                    ..KeyTangent::default()
                },
            ))
            .expect("pos_x key");
    }
    let hero_curve = doc
        .add_track(Some(rig), TrackKind::Curve(pos_x))
        .expect("hero curve");
    doc.set_track_properties(
        hero_curve,
        TrackProperties {
            name: "Pos.X".into(),
            unit: UnitTag::Meters,
            ..TrackProperties::default()
        },
    )
    .expect("pos_x props");

    let mut rot_z = CurveTrack::default();
    rot_z
        .insert_key(CurveKey::new(
            Tick(SEC / 2),
            -25.0,
            KeyTangent {
                interpolation: Interpolation::Easing(EasingSpec {
                    kind: EasingKind::Bounce,
                    dir: EasingDir::Out,
                }),
                ..KeyTangent::default()
            },
        ))
        .expect("rz0");
    let mut jump = CurveKey::new(Tick(5 * SEC), 18.0, KeyTangent::default());
    jump.pre_value = Some(65.0);
    rot_z.insert_key(jump).expect("rz1");
    rot_z
        .insert_key(CurveKey::new(Tick(8 * SEC), 40.0, KeyTangent::default()))
        .expect("rz2");
    let rot_track = doc
        .add_track(Some(rig), TrackKind::Curve(rot_z))
        .expect("rot track");
    doc.set_track_properties(
        rot_track,
        TrackProperties {
            name: "Rot.Z".into(),
            unit: UnitTag::Degrees,
            ..TrackProperties::default()
        },
    )
    .expect("rot props");

    let mocap = build_dense_curve_track(mocap_keys, 10, Extrapolation::Hold);
    let mocap_track = doc
        .add_track(None, TrackKind::Curve(mocap))
        .expect("mocap track");

    let clip_track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .expect("clip track");
    let c1 = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(Tick(0), Tick(4 * SEC)).expect("c1"),
                Tick(SEC),
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .expect("c1"),
        )
        .expect("add c1");
    let c2 = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(Tick(3 * SEC), Tick(4 * SEC)).expect("c2"),
                Tick(SEC),
                FrameRate::FPS_24,
                PayloadId(2),
            )
            .expect("c2"),
        )
        .expect("add c2");
    if let Some(edge) = doc.crossfade(clip_track, c1, c2) {
        doc.set_transition_curve(edge.id, TransitionCurve::SmoothStep)
            .expect("smoothstep");
    }

    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .expect("markers");
    for i in 0..8 {
        doc.add_marker(
            markers,
            Marker::new(
                TickRange::try_new(Tick(i * SEC), Tick(SEC / 4)).expect("mr"),
                PayloadId(i as u64),
                format!("M{i}"),
            ),
        )
        .expect("add m");
    }

    let viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (10 * SEC) as f64,
        value_min: -1.5,
        value_max: 1.5,
        canvas_px: (1200.0, 820.0),
        mode: ViewMode::Split {
            split_ratio: 0.35,
            y_mode: YAxisMode::Normalized,
        },
        ..Viewport2D::default()
    };

    StudioBenchScene {
        doc,
        viewport,
        mocap_track,
        hero_curve,
        hero_key: k0,
        clip_track,
    }
}

#[cfg(test)]
mod tests {
    use dopesheet::SessionId;
    use dopesheet::eval::{
        CompiledCurveBatch, CurveBatchPlan, EvalCursor, EvalInterval,
        evaluate_curves_batch_with_plan, sample_clips, sample_events_interval,
    };
    use dopesheet::model::preview::{KeyCollisionPolicy, ReadView};
    use dopesheet::time::ruler::{RulerMode, RulerSolver};
    use dopesheet::view::{TimelineViewSnapshot, ViewOverlayInput, build_view_snapshot};

    use super::*;

    #[test]
    fn all_hot_path_benchmarks_allocate_zero_bytes_in_steady_state() {
        // 1. RulerSolver across all 4 modes
        let timebase = build_musical_timebase(16, 4);
        let solver = RulerSolver;
        let mut ticks = Vec::with_capacity(512);
        for mode in [
            RulerMode::Seconds,
            RulerMode::Frames,
            RulerMode::Smpte { drop_frame: true },
            RulerMode::Musical,
        ] {
            solver
                .solve(
                    &timebase,
                    mode,
                    TickReal::ZERO,
                    Tick(10 * SEC).into(),
                    1440.0,
                    &mut ticks,
                )
                .unwrap();
        }
        let alloc = allocation_counter::measure(|| {
            for mode in [
                RulerMode::Seconds,
                RulerMode::Frames,
                RulerMode::Smpte { drop_frame: true },
                RulerMode::Musical,
            ] {
                solver
                    .solve(
                        &timebase,
                        mode,
                        TickReal::ZERO,
                        Tick(10 * SEC).into(),
                        1440.0,
                        &mut ticks,
                    )
                    .unwrap();
            }
        });
        assert_eq!(alloc.bytes_total, 0, "RulerSolver allocated");

        // 2. CurveBatchPlan evaluation across 4,096 unsorted slots
        let (batch_doc, requests, base) = build_batch_eval_scene(64, 4096, 16, true, true);
        let mut plan = CurveBatchPlan::new();
        plan.build(&requests, base.len()).unwrap();
        let mut out = vec![0.0; base.len()];
        let mut cursors = vec![EvalCursor::new(); requests.len()];
        evaluate_curves_batch_with_plan(
            &batch_doc,
            &requests,
            &plan,
            Tick(SEC).into(),
            &base,
            Some(&mut cursors),
            &mut out,
        )
        .unwrap();
        let alloc = allocation_counter::measure(|| {
            evaluate_curves_batch_with_plan(
                &batch_doc,
                &requests,
                &plan,
                Tick(SEC + SEC / 60).into(),
                &base,
                Some(&mut cursors),
                &mut out,
            )
            .unwrap();
        });
        assert_eq!(alloc.bytes_total, 0, "CurveBatchPlan eval allocated");

        // 2b. CompiledCurveBatch evaluate + warm recompile (4,096 unsorted multi-writer slots)
        let mut compiled = CompiledCurveBatch::new();
        compiled.compile(&batch_doc, &requests, base.len()).unwrap();
        compiled
            .evaluate(&batch_doc, Tick(SEC).into(), &base, &mut out)
            .unwrap();
        let alloc = allocation_counter::measure(|| {
            compiled
                .evaluate(&batch_doc, Tick(SEC + SEC / 60).into(), &base, &mut out)
                .unwrap();
            compiled.compile(&batch_doc, &requests, base.len()).unwrap();
            compiled
                .evaluate(&batch_doc, Tick(SEC + SEC / 30).into(), &base, &mut out)
                .unwrap();
        });
        assert_eq!(alloc.bytes_total, 0, "CompiledCurveBatch allocated");

        // 3. sample_clips & sample_events_interval
        let (clip_doc, c_track, _, _) = build_clip_scene(200, true, true);
        let mut clip_hits = Vec::with_capacity(4);
        sample_clips(&clip_doc, c_track, Tick(2 * SEC).into(), &mut clip_hits).unwrap();
        let (ev_doc, m_track, _, ev_end) = build_event_scene(1000, false);
        let mut ev_hits = Vec::with_capacity(1024);
        let interval = EvalInterval {
            start: TickReal::ZERO,
            delta: ev_end.into(),
            include_start_closed: true,
            ..EvalInterval::default()
        };
        sample_events_interval(&ev_doc, &[m_track], interval, &mut ev_hits).unwrap();
        let alloc = allocation_counter::measure(|| {
            sample_clips(&clip_doc, c_track, Tick(3 * SEC).into(), &mut clip_hits).unwrap();
            sample_events_interval(&ev_doc, &[m_track], interval, &mut ev_hits).unwrap();
        });
        assert_eq!(alloc.bytes_total, 0, "clips/events eval allocated");

        // 4. Studio Split view snapshot + live preview drag (10k mocap)
        let mut studio = build_studio_scene(10_000);
        let mut snapshot = TimelineViewSnapshot::default();
        let overlay = ViewOverlayInput::default();
        let lease = studio
            .doc
            .begin_lease(
                SessionId(1),
                &[studio.hero_curve],
                KeyCollisionPolicy::OverwriteExisting,
            )
            .unwrap();
        for step in 0..3_i64 {
            studio
                .doc
                .update_lease_curve(lease, studio.hero_curve, |k| {
                    let mut next = k.begin;
                    if k.id == studio.hero_key {
                        next.tick = Tick(k.begin.tick.0 + step * 50_000);
                    }
                    Ok(next)
                })
                .unwrap();
            build_view_snapshot(
                &mut studio.doc,
                ReadView::Preview(lease),
                &studio.viewport,
                &overlay,
                &mut snapshot,
            )
            .unwrap();
        }
        let alloc = allocation_counter::measure(|| {
            for step in 3..6_i64 {
                studio
                    .doc
                    .update_lease_curve(lease, studio.hero_curve, |k| {
                        let mut next = k.begin;
                        if k.id == studio.hero_key {
                            next.tick = Tick(k.begin.tick.0 + step * 50_000);
                        }
                        Ok(next)
                    })
                    .unwrap();
                build_view_snapshot(
                    &mut studio.doc,
                    ReadView::Preview(lease),
                    &studio.viewport,
                    &overlay,
                    &mut snapshot,
                )
                .unwrap();
            }
        });
        assert_eq!(alloc.bytes_total, 0, "Studio live snapshot allocated");
    }
}
