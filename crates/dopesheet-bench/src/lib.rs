//! Deterministic scene builders and shared benchmark fixtures for `dopesheet-bench`.

#![forbid(unsafe_code)]

pub mod incremental;

use dopesheet::curve::{
    AngleUnit, CurveModifier, CurveSmoothMode, EasingDir, EasingKind, EasingSpec, EulerOrder,
    Extrapolation, Interpolation, KeyTangent, QuatInterp, TangentMode, TangentScratch, WaveBlend,
    WaveShape, normalize_quat, recalc_tangents_with_scratch,
};
use dopesheet::eval::{
    BlendMode, CurveEvalRequest, EvalInterval, GroupEvalRequest, LayerCurveRequest, QuatBlendMode,
    QuatEvalRequest,
};
use dopesheet::interaction::{
    LeaseEvent, Modifiers, PointerButton, SoftSelectionConfig, TimelineInput, TimelineSession,
};
use dopesheet::model::preview::{KeyCollisionPolicy, ReadView};
use dopesheet::model::{
    ChannelGroup, Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey,
    CurveTrack, DiscreteTrack, Marker, MarkerTrack, QuatTrack, TimelineDoc, TrackKind,
    TrackProperties, TransitionCurve, UnitTag,
};
use dopesheet::time::{
    FLICKS_PER_SECOND, FrameRate, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal,
    TimeSigChange, TimeSigMap, Timebase,
};
use dopesheet::view::{TrackFilter, ViewMode, Viewport2D, YAxisMode};
use dopesheet::{
    ChannelGroupId, ClipId, DocId, KeyId, LeaseId, MultiViewHost, PayloadId, ScalarCurveRef,
    SessionId, TrackId,
};
use dopesheet_wasm::WasmStudio;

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
    build_curve_track_with_tangents(
        key_count,
        duration_secs,
        extrapolation,
        TangentMode::AutoClamped,
        CurveSmoothMode::LocalAuto,
    )
}

/// Builds one continuous acceleration chain with unrestricted automatic tangents.
pub fn build_c2_curve_track(key_count: usize, duration_secs: i64) -> CurveTrack {
    build_curve_track_with_tangents(
        key_count,
        duration_secs,
        Extrapolation::Hold,
        TangentMode::Auto,
        CurveSmoothMode::ContinuousAccel,
    )
}

fn build_curve_track_with_tangents(
    key_count: usize,
    duration_secs: i64,
    extrapolation: Extrapolation,
    tangent_mode: TangentMode,
    smooth_mode: CurveSmoothMode,
) -> CurveTrack {
    let (times, values, mut tangents) = build_curve_arrays(key_count, duration_secs, tangent_mode);
    let mut scratch = TangentScratch::with_capacity(key_count);
    recalc_tangents_with_scratch(
        &times,
        &values,
        |_| None,
        &mut tangents,
        smooth_mode,
        false,
        &mut scratch,
    )
    .expect("recalc tangents");

    let mut track = CurveTrack::default();
    track.pre_extrapolation = extrapolation;
    track.post_extrapolation = extrapolation;
    track.smooth_mode = smooth_mode;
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

/// Builds a multi-writer mixer with a shared animated weight curve.
pub fn build_layer_eval_scene(
    slot_count: usize,
) -> (TimelineDoc, Vec<LayerCurveRequest>, Vec<f64>) {
    let (mut doc, requests, base) = build_batch_eval_scene(64, slot_count, 32, true, true);
    let mut control = CurveTrack::default();
    let tangent = KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    };
    for (tick, value) in [(0, 0.2), (3 * SEC, 0.9), (7 * SEC, 0.35)] {
        control
            .insert_key(CurveKey::new(Tick(tick), value, tangent))
            .unwrap();
    }
    let weight_track = doc.add_track(None, TrackKind::Curve(control)).unwrap();
    let layers = requests
        .into_iter()
        .map(|request| LayerCurveRequest {
            track: request.track,
            slot: request.slot,
            weight: request.weight,
            weight_track: Some(weight_track),
            blend: request.blend,
        })
        .collect();
    (doc, layers, base)
}

/// Builds a mixed batch with a live projection on one of its shared curves.
pub fn build_preview_batch_scene(
    slot_count: usize,
) -> (TimelineDoc, Vec<CurveEvalRequest>, Vec<f64>, LeaseId) {
    let (mut doc, requests, base) = build_batch_eval_scene(64, slot_count, 32, true, true);
    let track = requests[0].track;
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    doc.update_lease_curve(lease, track, |key| {
        Ok(CurveKey {
            tick: Tick(key.begin.tick.0 + SEC / 120),
            value: key.begin.value + 0.25,
            ..key.begin
        })
    })
    .unwrap();
    (doc, requests, base, lease)
}

/// A proportional time drag with its document lease already open.
#[derive(Debug)]
pub struct SoftSelectionDrag {
    doc: TimelineDoc,
    session: TimelineSession,
    lease: LeaseId,
    origin: (f32, f32),
}

impl SoftSelectionDrag {
    pub fn update(&mut self, offset_px: f32) {
        let result = self
            .session
            .handle_input(
                &mut self.doc,
                TimelineInput::PointerMove {
                    pointer_px: (self.origin.0 + offset_px, self.origin.1),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert_eq!(result.lease_event, Some(LeaseEvent::Updated(self.lease)));
    }
}

/// Begins a soft-selection gesture on the center key of a 10,000-key curve.
pub fn build_soft_selection_drag() -> SoftSelectionDrag {
    let mut doc = TimelineDoc::new(DocId(11));
    let curve = build_dense_curve_track(10_000, 10, Extrapolation::Hold);
    let center = curve.times().len() / 2;
    let key = curve.dense_to_key()[center];
    let anchor = curve.times()[center];
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    // Zoom in to hit the center key unambiguously while the falloff spans the curve.
    let viewport = Viewport2D {
        time_min: Tick(anchor.0 - SEC / 20).into(),
        time_spanned: (SEC / 10) as f64,
        canvas_px: (1000.0, 480.0),
        ..Viewport2D::default()
    };
    let origin = (
        viewport.canvas_px.0 / 2.0,
        viewport.layout.ruler_height_px + viewport.layout.row_height_px / 2.0,
    );
    let mut session = TimelineSession::new(SessionId(1), viewport);
    session.selection.keys.push((track, key));
    session.snap_config.enabled_time = false;
    session.profile.drag_threshold_px = 0.0;
    session.soft_selection = SoftSelectionConfig {
        enabled: true,
        radius_ticks: 6 * SEC,
        ..SoftSelectionConfig::default()
    };
    let outcome = session
        .handle_input(
            &mut doc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: origin,
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    let Some(LeaseEvent::Begun(lease)) = outcome.lease_event else {
        panic!("expected a soft-selection drag lease");
    };
    let mut drag = SoftSelectionDrag {
        doc,
        session,
        lease,
        origin,
    };
    drag.update(3.0);
    let committed = drag.doc.curve_track(track).unwrap().times();
    let preview = drag
        .doc
        .resolve_curve_track(track, ReadView::Preview(lease))
        .unwrap()
        .samples()
        .times();
    let neighbor = center / 2;
    let neighbor_delta = preview[neighbor].diff_i128(committed[neighbor]);
    let anchor_delta = preview[center].diff_i128(anchor);
    assert!(neighbor_delta > 0 && neighbor_delta < anchor_delta);
    drag
}

/// Builds a dense 10-second curve with a time modifier and three value modifiers.
pub fn build_modified_curve_track(key_count: usize) -> CurveTrack {
    let mut curve = build_dense_curve_track(key_count, 10, Extrapolation::Hold);
    curve
        .set_modifiers(vec![
            CurveModifier::Wave {
                shape: WaveShape::Sine,
                blend: WaveBlend::Additive,
                period_ticks: SEC as f64 * 0.65,
                amplitude: 0.18,
                phase: 0.1,
                offset: 0.0,
                range: None,
            },
            CurveModifier::Noise {
                scale_ticks: SEC as f64 / 7.0,
                strength: 0.12,
                phase_ticks: 0.0,
                seed: 42,
                octaves: 3,
                range: None,
            },
            CurveModifier::Stepped {
                step_ticks: Tick(SEC / 240),
                offset_ticks: Tick::ZERO,
                range: None,
            },
            CurveModifier::Limits {
                min_v: Some(-0.85),
                max_v: Some(0.85),
                range: None,
            },
        ])
        .unwrap();
    curve
}

/// A normalized graph covering the dense modifier track's full extent.
pub fn modified_curve_viewport() -> Viewport2D {
    Viewport2D {
        time_spanned: (10 * SEC) as f64,
        canvas_px: (640.0, 480.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        },
        ..Viewport2D::default()
    }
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

/// Two-second repeating clips with a nonuniform cubic time warp and in-range events.
#[derive(Debug)]
pub struct PingPongBenchScene {
    pub doc: TimelineDoc,
    pub clip_track: TrackId,
    pub first_clip: ClipId,
    pub event_tracks: [TrackId; 2],
    pub sample_times: Vec<TickReal>,
    pub clip_interval: EvalInterval,
    pub media_range: TickRange,
}

pub fn build_ping_pong_scene() -> PingPongBenchScene {
    let (mut doc, markers, discrete, media_duration) = build_event_scene(5, true);
    let media_range = TickRange::try_new(Tick::ZERO, media_duration).unwrap();
    let clip_duration = Tick(2 * SEC);
    let mut warp = CurveTrack::default();
    let tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        in_dt: -(SEC as f64 / 3.0),
        out_dt: SEC as f64 / 3.0,
        in_dv: -(SEC as f64 * 0.75),
        out_dv: SEC as f64 * 0.75,
        ..KeyTangent::default()
    };
    // One clip traverses 100 media laps, or 50 complete ping-pong cycles.
    for (tick, value) in [(0, 0), (SEC, 2 * SEC), (clip_duration.0, 5 * SEC)] {
        warp.insert_key(CurveKey::new(Tick(tick), value as f64, tangent))
            .unwrap();
    }
    let warp = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut sample_times = Vec::with_capacity(1000);
    for index in 0..1000_i64 {
        let start = Tick(index * clip_duration.0);
        let mut clip = Clip::new(
            TickRange::try_new(start, clip_duration).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(index as u64 + 1),
        )
        .unwrap();
        clip.available_range = Some(media_range);
        clip.loop_mode = ClipLoopMode::PingPong;
        clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
        doc.add_clip(clip_track, clip).unwrap();
        sample_times.push(Tick(start.0 + SEC / 2 + (index % 100) * (SEC / 100)).into());
    }
    let first_clip = doc.clip_track(clip_track).unwrap().clips()[0];
    PingPongBenchScene {
        doc,
        clip_track,
        first_clip,
        event_tracks: [markers, discrete],
        sample_times,
        clip_interval: EvalInterval {
            delta: clip_duration.into(),
            include_start_closed: true,
            ..EvalInterval::default()
        },
        media_range,
    }
}

/// Builds distinct quaternion tracks and one full-weight request per output slot.
pub fn build_quat_batch_scene(
    track_count: usize,
    key_count: usize,
    duration_secs: i64,
    interp: QuatInterp,
) -> (TimelineDoc, Vec<QuatEvalRequest>) {
    let mut doc = TimelineDoc::new(DocId(10));
    let requests = (0..track_count)
        .map(|slot| QuatEvalRequest {
            track: doc
                .add_track(
                    None,
                    TrackKind::Quat(build_quat_track(key_count, duration_secs, interp)),
                )
                .unwrap(),
            slot,
            weight: 1.0,
            blend: QuatBlendMode::Override,
        })
        .collect();
    (doc, requests)
}

fn build_quat_track(key_count: usize, duration_secs: i64, interp: QuatInterp) -> QuatTrack {
    let mut track = QuatTrack::default();
    let total_ticks = i128::from(duration_secs.max(1)) * i128::from(SEC);
    let denom = key_count.saturating_sub(1).max(1) as i128;
    for index in 0..key_count {
        let tick = Tick(((total_ticks * index as i128) / denom) as i64);
        let phase = (index as f64) * 0.17;
        let quat = normalize_quat([
            (phase * 0.7).sin() * 0.4,
            (phase * 1.1).cos() * 0.35,
            (phase * 0.5).sin() * 0.25,
            0.85,
        ])
        .unwrap();
        if interp == QuatInterp::CubicHermite {
            let tangent = [
                (phase * 0.7).cos() * 0.05,
                -(phase * 1.1).sin() * 0.05,
                (phase * 0.5).cos() * 0.03,
                -0.02,
            ];
            track
                .insert_hermite_key(tick, quat, tangent, tangent)
                .unwrap();
        } else {
            track.insert_key(tick, quat, interp).unwrap();
        }
    }
    track
}

/// Builds Euler groups using either three independent axes each or a shared axis pool.
pub fn build_euler_batch_scene(
    group_count: usize,
    shared_axis_count: Option<usize>,
) -> (TimelineDoc, Vec<GroupEvalRequest>) {
    let mut doc = TimelineDoc::new(DocId(20));
    let add_axis = |doc: &mut TimelineDoc| {
        doc.add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(32, 10, Extrapolation::Hold)),
        )
        .unwrap()
    };
    let shared_axes: Vec<_> = (0..shared_axis_count.unwrap_or(0))
        .map(|_| add_axis(&mut doc))
        .collect();
    let requests = (0..group_count)
        .map(|index| {
            let tracks = std::array::from_fn(|axis| {
                if shared_axes.is_empty() {
                    add_axis(&mut doc)
                } else {
                    shared_axes[(index * 3 + axis) % shared_axes.len()]
                }
            });
            let group = doc
                .add_channel_group(ChannelGroup::Euler {
                    tracks,
                    order: EulerOrder::Zyx,
                    unit: AngleUnit::Degrees,
                })
                .unwrap();
            GroupEvalRequest::new(group)
        })
        .collect();
    (doc, requests)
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

/// Opens two filtered panes on one transport and a Studio document with a 100,000-key track.
pub fn build_filtered_studio_views() -> (MultiViewHost, [SessionId; 2]) {
    let mut studio = build_studio_scene(100_000);
    for (track, name) in [
        (studio.mocap_track, "Mocap capture"),
        (
            studio
                .doc
                .add_track(None, TrackKind::Curve(CurveTrack::default()))
                .unwrap(),
            "Mocap empty take",
        ),
    ] {
        studio
            .doc
            .set_track_properties(
                track,
                TrackProperties {
                    name: name.into(),
                    ..TrackProperties::default()
                },
            )
            .unwrap();
    }
    let mut host = MultiViewHost::from_doc(studio.doc).unwrap();
    host.playback.seek(Tick(3 * SEC).into());
    let panes = [
        ViewMode::DopeSheet,
        ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        },
    ]
    .map(|mode| {
        let pane = host
            .create_pane(Viewport2D {
                mode,
                ..studio.viewport
            })
            .unwrap();
        host.set_track_filter(
            pane,
            TrackFilter {
                name_query: "mocap".into(),
                animated_only: true,
                ..TrackFilter::default()
            },
        )
        .unwrap();
        pane
    });
    (host, panes)
}

/// Warms native snapshot projection and packing for the 100,000-key WASM demo.
pub fn build_warm_wasm_studio() -> WasmStudio {
    let mut studio = WasmStudio::new_studio_demo(1440.0, 900.0);
    assert_eq!(studio.schema_version(), 5);
    assert_eq!(studio.buffer_count(), 88);
    let stats = studio.rebuild_snapshot().expect("native studio snapshot");
    assert_eq!(stats.max_track_keys, 100_000);
    assert!(studio.m4_points_len() > 0);
    studio
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Barrier, Mutex};

    use dopesheet::eval::{
        CompiledCurveBatch, CompiledGroupBatch, CompiledQuatBatch, CurveBatchPlan, EvalCursor,
        EvalPolicy, evaluate_curve_at, evaluate_curves_batch_with_plan, sample_clips,
        sample_events_interval, sample_warped_clip_events,
    };
    use dopesheet::parallel::{ShardedCurveBatch, ShardedQuatBatch};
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
        compiled
            .compile_with_policy(&batch_doc, &requests, base.len(), EvalPolicy::playback())
            .unwrap();
        compiled
            .evaluate(&batch_doc, Tick(SEC).into(), &base, &mut out)
            .unwrap();
        let alloc = allocation_counter::measure(|| {
            compiled
                .evaluate(&batch_doc, Tick(SEC + SEC / 60).into(), &base, &mut out)
                .unwrap();
            compiled
                .compile_with_policy(&batch_doc, &requests, base.len(), EvalPolicy::playback())
                .unwrap();
            compiled
                .evaluate(&batch_doc, Tick(SEC + SEC / 30).into(), &base, &mut out)
                .unwrap();
        });
        assert_eq!(alloc.bytes_total, 0, "CompiledCurveBatch allocated");

        let compat = allocation_counter::measure(|| {
            compiled.compile(&batch_doc, &requests, base.len()).unwrap();
        });
        assert_eq!(compat.bytes_total, 0, "compile allocated");
        let inferred = allocation_counter::measure(|| {
            compiled.compile_into(&batch_doc, &requests).unwrap();
        });
        assert_eq!(inferred.bytes_total, 0, "compile_into allocated");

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

    #[test]
    fn all_composition_and_parallel_hot_paths_allocate_zero_bytes_in_steady_state() {
        check_compiled_rotations_and_groups();
        check_animated_layers_and_compiled_preview();
        check_soft_selection_drag();
        check_modifier_evaluation_and_snapshot();
        check_ping_pong_clips_and_events();
        check_filtered_multiview_snapshots();
        check_sharded_batches();
        check_native_wasm_snapshot_packing();
    }

    fn check_compiled_rotations_and_groups() {
        for interp in [QuatInterp::Squad, QuatInterp::CubicHermite] {
            let (doc, requests) = build_quat_batch_scene(1024, 32, 10, interp);
            let mut batch = CompiledQuatBatch::new();
            batch
                .compile_with_policy(&doc, &requests, EvalPolicy::playback())
                .unwrap();
            let mut out = vec![[0.0, 0.0, 0.0, 1.0]; requests.len()];
            batch
                .evaluate(&doc, Tick(SEC / 2).into(), &mut out)
                .unwrap();
            let allocations = allocation_counter::measure(|| {
                for frame in 31..=60 {
                    batch
                        .evaluate(&doc, Tick(frame * (SEC / 60)).into(), &mut out)
                        .unwrap();
                }
                black_box(&out);
            });
            assert_eq!(allocations.bytes_total, 0, "{interp:?} batch allocated");
        }

        for shared_axes in [None, Some(64)] {
            let (doc, requests) = build_euler_batch_scene(1024, shared_axes);
            let mut batch = CompiledGroupBatch::new();
            batch
                .compile_with_policy(&doc, &requests, EvalPolicy::playback())
                .unwrap();
            let mut out = vec![0.0; batch.output_len()];
            batch
                .evaluate_flat(&doc, Tick(SEC / 2).into(), &mut out)
                .unwrap();
            let allocations = allocation_counter::measure(|| {
                for frame in 31..=60 {
                    batch
                        .evaluate_flat(&doc, Tick(frame * (SEC / 60)).into(), &mut out)
                        .unwrap();
                }
                black_box(&out);
            });
            assert_eq!(
                allocations.bytes_total, 0,
                "Euler batch allocated with shared axes {shared_axes:?}"
            );
        }
    }

    fn check_animated_layers_and_compiled_preview() {
        let (doc, layers, base) = build_layer_eval_scene(4096);
        let mut batch = CompiledCurveBatch::new();
        batch
            .compile_layers_with_policy(&doc, &layers, EvalPolicy::playback())
            .unwrap();
        let mut out = vec![0.0; base.len()];
        batch
            .evaluate(&doc, Tick(SEC).into(), &base, &mut out)
            .unwrap();
        let allocations = allocation_counter::measure(|| {
            // The initial compile builds storage once. Subsequent compiles refill it in place.
            batch
                .compile_layers_with_policy(&doc, &layers, EvalPolicy::playback())
                .unwrap();
            for frame in 61..=72 {
                batch
                    .evaluate(&doc, Tick(frame * (SEC / 60)).into(), &base, &mut out)
                    .unwrap();
            }
            black_box(&out);
        });
        assert_eq!(
            allocations.bytes_total, 0,
            "animated layer compile and evaluation allocated"
        );

        let compat = allocation_counter::measure(|| {
            batch.compile_layers_into(&doc, &layers).unwrap();
        });
        assert_eq!(compat.bytes_total, 0, "compile_layers_into allocated");

        let (doc, requests, base, lease) = build_preview_batch_scene(4096);
        batch
            .compile_with_policy(&doc, &requests, base.len(), EvalPolicy::playback())
            .unwrap();
        let view = ReadView::Preview(lease);
        let time = Tick(SEC).into();
        batch.evaluate(&doc, time, &base, &mut out).unwrap();
        let committed = out[0];
        batch
            .evaluate_view(&doc, view, time, &base, &mut out)
            .unwrap();
        assert_ne!(out[0].to_bits(), committed.to_bits());
        let allocations = allocation_counter::measure(|| {
            for frame in 61..=72 {
                batch
                    .evaluate_view(&doc, view, Tick(frame * (SEC / 60)).into(), &base, &mut out)
                    .unwrap();
            }
            black_box(&out);
        });
        assert_eq!(
            allocations.bytes_total, 0,
            "compiled evaluation of a live preview allocated"
        );
    }

    fn check_soft_selection_drag() {
        let mut drag = build_soft_selection_drag();
        let allocations = allocation_counter::measure(|| {
            for _ in 0..4 {
                drag.update(-3.0);
                drag.update(3.0);
            }
        });
        assert_eq!(
            allocations.bytes_total, 0,
            "soft-selection preview update allocated"
        );
    }

    fn check_modifier_evaluation_and_snapshot() {
        let mut doc = TimelineDoc::new(DocId(16));
        let track = doc
            .add_track(None, TrackKind::Curve(build_modified_curve_track(10_000)))
            .unwrap();
        let mut cursor = EvalCursor::new();
        evaluate_curve_at(&doc, track, TickReal::ZERO, Some(&mut cursor)).unwrap();
        let allocations = allocation_counter::measure(|| {
            for index in 0..10_000 {
                let time = Tick(index * (SEC / 1000)).into();
                black_box(evaluate_curve_at(&doc, track, time, Some(&mut cursor)).unwrap());
            }
        });
        assert_eq!(
            allocations.bytes_total, 0,
            "modifier stack evaluation allocated"
        );

        let mut doc = TimelineDoc::new(DocId(17));
        doc.add_track(None, TrackKind::Curve(build_modified_curve_track(100_000)))
            .unwrap();
        let viewport = modified_curve_viewport();
        let mut snapshot = TimelineViewSnapshot::default();
        let mut rebuild = || {
            build_view_snapshot(
                &mut doc,
                ReadView::Committed,
                &viewport,
                &ViewOverlayInput::default(),
                &mut snapshot,
            )
            .unwrap();
            assert_ne!(snapshot.polyline_points.len(), 0);
        };
        rebuild();
        let allocations = allocation_counter::measure(rebuild);
        assert_eq!(allocations.bytes_total, 0, "modifier snapshot allocated");
    }

    fn check_ping_pong_clips_and_events() {
        let scene = build_ping_pong_scene();
        let mut clips = Vec::with_capacity(2);
        let mut events = Vec::new();
        let playback_interval = EvalInterval {
            loop_window: Some(scene.media_range),
            ..scene.clip_interval
        };
        let mut sample_clips_across_track = || {
            for &time in &scene.sample_times {
                sample_clips(&scene.doc, scene.clip_track, time, &mut clips).unwrap();
                assert_eq!(clips.len(), 1);
                assert!(clips[0].cycle_index > 0);
            }
        };
        let mut sample_playback = || {
            sample_events_interval(
                &scene.doc,
                &scene.event_tracks,
                playback_interval,
                &mut events,
            )
            .unwrap();
            assert!(events.last().unwrap().lap > 0);
        };
        sample_clips_across_track();
        sample_playback();
        let allocations = allocation_counter::measure(sample_clips_across_track);
        assert_eq!(
            allocations.bytes_total, 0,
            "ping-pong clip sampling allocated"
        );
        let allocations = allocation_counter::measure(sample_playback);
        assert_eq!(
            allocations.bytes_total, 0,
            "looped playback event sampling allocated"
        );

        let mut sample_warped = || {
            sample_warped_clip_events(
                &scene.doc,
                scene.first_clip,
                scene.clip_interval,
                &scene.event_tracks,
                &mut events,
            )
            .unwrap();
            assert!(events.iter().any(|hit| hit.lap == 99));
        };
        sample_warped();
        let allocations = allocation_counter::measure(sample_warped);
        assert_eq!(
            allocations.bytes_total, 0,
            "warped ping-pong event sampling allocated"
        );
    }

    #[test]
    fn pure_playback_updates_only_the_playhead_without_allocating() {
        use dopesheet::view::{UpdatedLayers, update_view_snapshot};
        let mut studio = build_studio_scene(100_000);
        let mut session = TimelineSession::new(SessionId::next(), studio.viewport);
        session.sync_document(&mut studio.doc).unwrap();
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot(&mut studio.doc, &session, &mut snapshot).unwrap();
        assert_ne!(snapshot.m4_strips.len(), 0);
        let allocs = allocation_counter::measure(|| {
            for frame in 1..=120 {
                session.playback_mut().seek(Tick(frame * SEC / 120).into());
                let layers =
                    update_view_snapshot(&mut studio.doc, &session, &mut snapshot).unwrap();
                assert_eq!(
                    layers,
                    UpdatedLayers {
                        playhead: true,
                        ..Default::default()
                    }
                );
            }
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
    }
    fn check_filtered_multiview_snapshots() {
        let (mut host, [dope_sheet, graph]) = build_filtered_studio_views();
        let mut rebuild = || {
            let sheet = host.rebuild_snapshot(dope_sheet).unwrap();
            assert_eq!(sheet.visible_rows.len(), 1);
            assert_ne!(sheet.density_spans.len(), 0);
            let x = sheet.playhead_x_px;
            let track = sheet.visible_rows[0].track_id;
            let graph = host.rebuild_snapshot(graph).unwrap();
            assert_eq!(graph.playhead_x_px.to_bits(), x.to_bits());
            assert_eq!(graph.m4_strips[0].track_id, track);
        };
        rebuild();
        let allocations = allocation_counter::measure(rebuild);
        assert_eq!(
            allocations.bytes_total, 0,
            "filtered linked panes allocated"
        );
    }

    fn check_native_wasm_snapshot_packing() {
        let mut studio = build_warm_wasm_studio();
        let allocations = allocation_counter::measure(|| {
            for _ in 0..4 {
                black_box(studio.rebuild_snapshot().expect("native studio snapshot"));
            }
        });
        assert_eq!(
            allocations.bytes_total, 0,
            "native WASM snapshot packing allocated"
        );
    }

    fn assert_pool_allocates_zero_bytes(label: &str, mut evaluate: impl FnMut() + Send) {
        const WORKERS: usize = 4;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WORKERS)
            .build()
            .unwrap();
        let ready = Barrier::new(WORKERS);
        let done = AtomicBool::new(false);
        let evaluate = Mutex::new(&mut evaluate);

        // Allocation counters are thread-local. Mirror the parallel facade's test by
        // starting a counter on every worker before allowing Rayon to run or steal jobs.
        let measure_worker = |worker: rayon::BroadcastContext<'_>| {
            if worker.index() == 0 {
                let mut evaluate = evaluate.lock().unwrap();
                let result = catch_unwind(AssertUnwindSafe(|| {
                    allocation_counter::measure(|| {
                        ready.wait();
                        evaluate();
                    })
                }));
                done.store(true, Ordering::Release);
                result.unwrap_or_else(|panic| resume_unwind(panic))
            } else {
                allocation_counter::measure(|| {
                    ready.wait();
                    while !done.load(Ordering::Acquire) {
                        if rayon::yield_now() == Some(rayon::Yield::Idle) {
                            std::thread::yield_now();
                        }
                    }
                })
            }
        };
        let run = || {
            done.store(false, Ordering::Relaxed);
            pool.install(|| pool.broadcast(measure_worker))
        };
        drop(run());
        let mut workers = Vec::new();
        let caller = allocation_counter::measure(|| workers = run());
        assert_eq!(workers.len(), WORKERS);
        assert_eq!(
            caller.bytes_total, 0,
            "{label} allocated on the calling thread"
        );
        for (index, worker) in workers.iter().enumerate() {
            assert_eq!(worker.bytes_total, 0, "{label} allocated on worker {index}");
        }
    }

    fn check_sharded_batches() {
        let (doc, requests, base) = build_batch_eval_scene(1024, 1024, 16, true, false);
        let mut curves =
            ShardedCurveBatch::compile_with_policy(&doc, &requests, 8, EvalPolicy::playback())
                .unwrap();
        let mut out = vec![0.0; base.len()];
        assert_pool_allocates_zero_bytes("ShardedCurveBatch", || {
            for frame in 1..=24 {
                curves
                    .evaluate(&doc, Tick(frame * (SEC / 60)).into(), &base, &mut out)
                    .unwrap();
            }
            black_box(&out);
        });

        let (doc, requests) = build_quat_batch_scene(1024, 8, 7, QuatInterp::Squad);
        let mut quats = ShardedQuatBatch::compile(&doc, &requests, 8).unwrap();
        let base = vec![[0.0, 0.0, 0.0, 1.0]; requests.len()];
        let mut out = base.clone();
        assert_pool_allocates_zero_bytes("ShardedQuatBatch", || {
            for frame in 1..=24 {
                quats
                    .evaluate(&doc, Tick(frame * (SEC / 60)).into(), &base, &mut out)
                    .unwrap();
            }
            black_box(&out);
        });
    }
}
