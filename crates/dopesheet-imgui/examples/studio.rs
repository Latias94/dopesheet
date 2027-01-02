//! Flagship Dopesheet v0.8.0 Studio showcase built on `dopesheet-imgui` + `dear-app` (WGPU).
//!
//! Run interactively:
//! `cargo run -p dopesheet-imgui --example studio`
//!
//! Capture a deterministic GPU-rendered offscreen screenshot:
//! `cargo run -p dopesheet-imgui --example studio -- --screenshot studio.png --mode split --ruler musical --context-menu`

#![forbid(unsafe_code)]

use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::time::Instant;

use dear_app::{AppConfig, Theme, wgpu};
use dear_imgui_rs::{
    Color, Condition, Context, DrawListMut, MouseButton, StyleColor, StyleVar, Ui, WindowFlags,
};
use dear_imgui_wgpu::{FramebufferExtent, GammaMode, WgpuInitInfo, WgpuRenderer};
use dopesheet::curve::{
    AngleUnit, CurveSmoothMode, EasingDir, EasingKind, EasingSpec, EulerOrder, Extrapolation,
    Interpolation, KeyTangent, QuatInterp, TangentFlags, TangentMode,
};
use dopesheet::model::{
    ChannelGroup, Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey,
    CurveTrack, DiscreteKind, DiscreteTrack, KeyframeType, Marker, MarkerTrack, PayloadMeta,
    PayloadMetaKey, QuatTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
    TransitionCurve, UnitTag,
};
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{
    FLICKS_PER_SECOND, FrameRate, SmallGrouping, TempoCurve, TempoMap, TempoPoint, Tick, TickRange,
    TickReal, TimeSigChange, TimeSigMap, Timebase,
};
use dopesheet::view::{
    DenseCurveOutput, ExtrapolationVisibility, ViewMode, Viewport2D, VisibleClip,
    VisibleClipMediaSegment, YAxisMode,
};
use dopesheet::{
    DocId, MultiViewHost, PanePlaybackInterval, PayloadId, ScalarCurveRef, SequenceWorkspace,
};
use dopesheet_imgui::{
    ClipContentPainter, CurveField, CurveFieldConfig, CurvePreset, PlaybackDrive,
    TimelineHistoryPanel, TimelineInspector, TimelineTheme, TimelineWidget, TimelineWidgetConfig,
    TimelineWidgetOutput,
};

struct CliOptions {
    screenshot: Option<PathBuf>,
    context_menu: bool,
    mode: ViewMode,
    ruler: RulerMode,
    width: u32,
    height: u32,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            screenshot: None,
            context_menu: false,
            mode: ViewMode::Split {
                split_ratio: dopesheet::studio::DEFAULT_SPLIT_RATIO,
                y_mode: YAxisMode::GroupedByUnit,
            },
            ruler: RulerMode::Seconds,
            width: 1440,
            height: 900,
        }
    }
}

fn parse_args() -> CliOptions {
    let mut opts = CliOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--screenshot" => {
                if let Some(path) = args.next() {
                    opts.screenshot = Some(PathBuf::from(path));
                }
            }
            "--context-menu" => opts.context_menu = true,
            "--mode" => {
                if let Some(mode) = args.next() {
                    opts.mode = match mode.as_str() {
                        "dopesheet" => ViewMode::DopeSheet,
                        "graph" => ViewMode::GraphEditor {
                            y_mode: YAxisMode::GroupedByUnit,
                        },
                        _ => ViewMode::Split {
                            split_ratio: dopesheet::studio::DEFAULT_SPLIT_RATIO,
                            y_mode: YAxisMode::GroupedByUnit,
                        },
                    };
                }
            }
            "--ruler" => {
                if let Some(ruler) = args.next() {
                    opts.ruler = match ruler.as_str() {
                        "frames" => RulerMode::Frames,
                        "smpte" => RulerMode::Smpte { drop_frame: true },
                        "musical" => RulerMode::Musical,
                        _ => RulerMode::Seconds,
                    };
                }
            }
            "--width" => {
                if let Some(w) = args.next().and_then(|v| v.parse().ok()) {
                    opts.width = w;
                }
            }
            "--height" => {
                if let Some(h) = args.next().and_then(|v| v.parse().ok()) {
                    opts.height = h;
                }
            }
            _ => {}
        }
    }
    opts
}

fn payload_label(payload: PayloadId) -> Option<&'static str> {
    match payload.0 {
        101 => Some("Shot 01 - Establishing"),
        102 => Some("Shot 02 - Hero SubSeq"),
        103 => Some("Shot 03 - Ping-Pong"),
        201 => Some("Intro"),
        202 => Some("Tempo Ramp"),
        203 => Some("Impact Peak"),
        204 => Some("Outro"),
        _ => None,
    }
}

struct Waveform;

impl ClipContentPainter for Waveform {
    fn paint_clip_content(
        &mut self,
        draw: &DrawListMut<'_>,
        clip: &VisibleClip,
        segments: &[VisibleClipMediaSegment],
        [left, top]: [f32; 2],
        [right, bottom]: [f32; 2],
    ) {
        let to_screen_x =
            |x: f32| ((x - clip.x0) / (clip.x1 - clip.x0)).mul_add(right - left, left);
        let center = top.midpoint(bottom);
        let half_height = (bottom - top) * 0.44;
        let waveform = Color::new(0.50, 0.82, 1.0, 0.56);
        let seam = Color::new(0.67, 0.87, 1.0, 0.32);
        let phase = clip.payload.0 as f64 * 0.71;
        let ticks_per_second = FLICKS_PER_SECOND as f64;
        for (index, segment) in segments.iter().enumerate() {
            let x0 = to_screen_x(segment.x0);
            let x1 = to_screen_x(segment.x1);
            let start = segment.source_start_tick.diff_f64(TickReal::ZERO) / ticks_per_second;
            let duration =
                segment.source_end_tick.diff_f64(segment.source_start_tick) / ticks_per_second;
            if index != 0 {
                draw.add_line([x0, top], [x0, bottom], seam).build();
            }
            let count = ((x1 - x0) / 2.0).ceil().max(1.0) as u32;
            for sample in 0..count {
                let u = (f64::from(sample) + 0.5) / f64::from(count);
                let x = (x1 - x0).mul_add(u as f32, x0);
                let t = duration.mul_add(u, start);
                let beat = 0.24 + 0.76 * (t.mul_add(9.5, phase).sin().abs()).powi(3);
                let signal = t.mul_add(83.0, phase).sin() * 0.55 + (t * 143.0).sin() * 0.45;
                let height = half_height * (beat * (0.16 + 0.84 * signal.abs())) as f32;
                draw.add_line([x, center - height], [x, center + height], waveform)
                    .build();
            }
        }
    }
}

struct StudioState {
    sequence: SequenceWorkspace,
    subseq_clip: (dopesheet::TrackId, dopesheet::ClipId),
    timeline: TimelineWidget,
    output: TimelineWidgetOutput,
    intervals: Vec<PanePlaybackInterval>,
    inspector: TimelineInspector,
    history: TimelineHistoryPanel,
    waveform: Waveform,
    config: TimelineWidgetConfig,
    bloom_curve: CurveField,
    shake_curve: CurveField,
    mocap_key_count: usize,
    snapshot_bytes_last: u64,
    snapshot_allocs_last: u64,
    snapshot_us_last: f64,
    warmup_frames: u32,
    context_key_px: Option<[f32; 2]>,
    status: Option<String>,
}

impl StudioState {
    fn new(mode: ViewMode, ruler: RulerMode) -> Self {
        let mut doc = TimelineDoc::new(DocId(1));

        // Variable TempoMap (120 -> 148 BPM ramp) + 4/4 -> 7/8 TimeSigMap.
        let tempo_map = TempoMap::try_new(
            FLICKS_PER_SECOND,
            vec![
                TempoPoint::try_new(0.0, 120.0, TempoCurve::LinearRamp).expect("valid tempo ramp"),
                TempoPoint::try_new(8.0, 148.0, TempoCurve::Constant).expect("valid tempo point"),
            ],
        )
        .expect("valid tempo map");
        let time_sig_map = TimeSigMap::try_new(vec![
            TimeSigChange {
                bar: 0,
                numerator: 4,
                denominator: 4,
                beat_grouping: None,
            },
            TimeSigChange {
                bar: 2,
                numerator: 7,
                denominator: 8,
                beat_grouping: Some(SmallGrouping::try_new(&[2, 2, 3]).expect("7/8 grouping")),
            },
        ])
        .expect("valid time sig map");
        doc.set_timebase(Timebase {
            ticks_per_second: FLICKS_PER_SECOND,
            frame_rate: FrameRate::try_new(30_000, 1_001).expect("29.97 drop"),
            tempo_map,
            time_sig_map,
        })
        .expect("valid timebase");

        let sec = |s: f64| Tick((s * FLICKS_PER_SECOND as f64).round() as i64);
        let sf = FLICKS_PER_SECOND as f64;

        // 1. Hero Rig group showcasing KeyframeTypes, Weighted tangents, Extrapolation, Euler, Quat.
        let hero = doc.add_track(None, TrackKind::Group).expect("group");
        doc.set_track_properties(
            hero,
            TrackProperties {
                name: "Hero Rig".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();

        let mut pos_x = CurveTrack::default();
        pos_x.pre_extrapolation = Extrapolation::Linear;
        pos_x.post_extrapolation = Extrapolation::Cycle;
        let key_specs = [
            (
                0.8,
                -1.2,
                -0.3 * sf,
                0.0,
                0.65 * sf,
                1.4,
                KeyframeType::Keyframe,
            ),
            (
                2.4,
                2.4,
                -0.55 * sf,
                0.1,
                0.55 * sf,
                -0.2,
                KeyframeType::Extreme,
            ),
            (
                4.4,
                -0.6,
                -0.5 * sf,
                -0.5,
                0.6 * sf,
                0.9,
                KeyframeType::Breakdown,
            ),
            (
                6.4,
                1.8,
                -0.55 * sf,
                0.35,
                0.45 * sf,
                0.0,
                KeyframeType::Jitter,
            ),
            (
                7.8,
                0.4,
                -0.4 * sf,
                0.0,
                0.3 * sf,
                0.0,
                KeyframeType::MovingHold,
            ),
        ];
        let mut pos_key_ids = Vec::new();
        for (t, v, in_dt, in_dv, out_dt, out_dv, kt) in key_specs {
            let kid = pos_x
                .insert_key(CurveKey::new(
                    sec(t),
                    v,
                    KeyTangent {
                        interpolation: Interpolation::CubicBezier,
                        tangent_mode: TangentMode::Aligned,
                        in_dt,
                        in_dv,
                        out_dt,
                        out_dv,
                        flags: TangentFlags::WEIGHTED,
                    },
                ))
                .unwrap();
            pos_x.set_key_type(kid, kt).unwrap();
            pos_key_ids.push(kid);
        }
        let pos_track = doc.add_track(Some(hero), TrackKind::Curve(pos_x)).unwrap();
        doc.set_track_properties(
            pos_track,
            TrackProperties {
                name: "Pos.X".into(),
                unit: UnitTag::Meters,
                ..TrackProperties::default()
            },
        )
        .unwrap();

        // Euler XYZ group with an intentional 360-degree wrap for Euler Filter demo.
        let mut euler_ids = Vec::new();
        for (name, vals) in [
            ("Euler.X", [(0.5, -20.0), (3.5, 35.0), (7.0, 395.0)]),
            ("Euler.Y", [(0.5, 10.0), (3.5, 70.0), (7.0, 45.0)]),
            ("Euler.Z", [(0.5, -35.0), (3.5, 65.0), (7.0, 20.0)]),
        ] {
            let mut tr = CurveTrack::default();
            for (t, v) in vals {
                tr.insert_key(CurveKey::new(
                    sec(t),
                    v,
                    KeyTangent {
                        interpolation: Interpolation::CubicBezier,
                        tangent_mode: TangentMode::AutoClamped,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
            }
            let tid = doc.add_track(Some(hero), TrackKind::Curve(tr)).unwrap();
            doc.set_track_properties(
                tid,
                TrackProperties {
                    name: name.into(),
                    unit: UnitTag::Degrees,
                    ..TrackProperties::default()
                },
            )
            .unwrap();
            euler_ids.push(tid);
        }
        doc.add_channel_group(ChannelGroup::Euler {
            tracks: [euler_ids[0], euler_ids[1], euler_ids[2]],
            order: EulerOrder::Xyz,
            unit: AngleUnit::Degrees,
        })
        .unwrap();

        // Quaternion rotation track with a ±q double-cover flip seam.
        let mut quat = QuatTrack::default();
        quat.insert_key(sec(0.5), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
        quat.insert_key(
            sec(3.2),
            [
                0.0,
                core::f64::consts::FRAC_1_SQRT_2,
                0.0,
                core::f64::consts::FRAC_1_SQRT_2,
            ],
            QuatInterp::CubicHermite,
        )
        .unwrap();
        // Deliberate negated hemisphere to show ±q warning badge and Fixup button.
        quat.insert_key(sec(6.2), [0.0, -0.3827, 0.0, -0.9239], QuatInterp::Slerp)
            .unwrap();
        quat.insert_key(sec(9.0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
        let quat_track = doc.add_track(Some(hero), TrackKind::Quat(quat)).unwrap();
        doc.set_track_properties(
            quat_track,
            TrackProperties {
                name: "Head.Quat".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();

        // 2. HDR ColorRgba group projecting a live gradient ramp strip on the parent group row.
        let color_grp = doc.add_track(None, TrackKind::Group).unwrap();
        doc.set_track_properties(
            color_grp,
            TrackProperties {
                name: "Hero.Emissive".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();
        let mut rgba_ids = Vec::new();
        for (name, keys) in [
            (
                "Color.R",
                [(0.2, 0.15), (3.8, 1.65), (7.5, 0.25), (9.6, 0.95)],
            ),
            (
                "Color.G",
                [(0.2, 0.45), (3.8, 0.72), (7.5, 0.85), (9.6, 0.35)],
            ),
            (
                "Color.B",
                [(0.2, 0.95), (3.8, 0.22), (7.5, 0.92), (9.6, 0.55)],
            ),
            (
                "Color.A",
                [(0.2, 1.00), (3.8, 1.00), (7.5, 0.90), (9.6, 1.00)],
            ),
        ] {
            let mut ch = CurveTrack::default();
            for (t, v) in keys {
                ch.insert_key(CurveKey::new(
                    sec(t),
                    v,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
            }
            let tid = doc
                .add_track(Some(color_grp), TrackKind::Curve(ch))
                .unwrap();
            doc.set_track_properties(
                tid,
                TrackProperties {
                    name: name.into(),
                    unit: UnitTag::Normalized01,
                    ..TrackProperties::default()
                },
            )
            .unwrap();
            rgba_ids.push(tid);
        }
        doc.add_channel_group(ChannelGroup::ColorRgba([
            rgba_ids[0],
            rgba_ids[1],
            rgba_ids[2],
            rgba_ids[3],
        ]))
        .unwrap();

        // 3. Discrete Enum & Bool state tracks with PayloadMetaTable labels & colors.
        let mut state_disc = DiscreteTrack::default();
        state_disc.set_kind(DiscreteKind::Enum);
        state_disc.insert_key(sec(0.2), PayloadId(1)).unwrap();
        state_disc.insert_key(sec(2.4), PayloadId(2)).unwrap();
        state_disc.insert_key(sec(5.0), PayloadId(3)).unwrap();
        state_disc.insert_key(sec(7.4), PayloadId(4)).unwrap();
        let state_track = doc
            .add_track(None, TrackKind::Discrete(state_disc))
            .unwrap();
        doc.set_track_properties(
            state_track,
            TrackProperties {
                name: "Character.State".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();
        for (pid, label, col) in [
            (1, "Idle", 0),
            (2, "Sprint", 1),
            (3, "Dash", 2),
            (4, "Impact", 4),
        ] {
            doc.upsert_payload_meta(
                PayloadMetaKey::Track(state_track, PayloadId(pid)),
                PayloadMeta {
                    label: label.into(),
                    color_token: col,
                },
            )
            .unwrap();
        }

        // 4. Camera FOV smooth ContinuousAccel curve.
        let mut fov = CurveTrack::default();
        fov.smooth_mode = CurveSmoothMode::ContinuousAccel;
        for (t, v, in_dt, out_dt) in [
            (0.0, 50.0, -0.3 * sf, 0.9 * sf),
            (2.8, 34.0, -0.9 * sf, 1.0 * sf),
            (6.0, 62.0, -sf, 1.1 * sf),
            (9.5, 48.0, -sf, 0.3 * sf),
        ] {
            fov.insert_key(CurveKey::new(
                sec(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::AutoClamped,
                    in_dt,
                    in_dv: 0.0,
                    out_dt,
                    out_dv: 0.0,
                    flags: TangentFlags::empty(),
                },
            ))
            .unwrap();
        }
        let fov_track = doc.add_track(Some(hero), TrackKind::Curve(fov)).unwrap();
        doc.set_track_properties(
            fov_track,
            TrackProperties {
                name: "Camera.FOV".into(),
                unit: UnitTag::Degrees,
                ..TrackProperties::default()
            },
        )
        .unwrap();

        // 5. Dense 100,000-key mocap curve demonstrating smooth M4 octave envelopes.
        let mocap_key_count = 100_000_usize;
        let mut mocap = CurveTrack::default();
        let step = (10 * FLICKS_PER_SECOND) / mocap_key_count as i64;
        for i in 0..mocap_key_count {
            let phase = i as f64 / mocap_key_count as f64;
            let base = (phase * 38.0).sin() * 0.45 + (phase * 140.0).cos() * 0.16;
            let value = if i == 31_400 {
                1.35
            } else if i == 31_401 {
                -1.15
            } else if i == 68_200 {
                1.20
            } else {
                base
            };
            mocap
                .insert_key(CurveKey::new(
                    Tick(i as i64 * step),
                    value,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
        }
        let mocap_track = doc.add_track(None, TrackKind::Curve(mocap)).unwrap();
        doc.set_track_properties(
            mocap_track,
            TrackProperties {
                name: "Mocap.SpineY".into(),
                unit: UnitTag::Meters,
                ..TrackProperties::default()
            },
        )
        .unwrap();

        // 6. NLE ClipTrack with crossfade, TimeWarp curve overlay, and SubSequence clip.
        let mut warp_curve = CurveTrack::default();
        warp_curve
            .insert_key(CurveKey::new(Tick::ZERO, 0.0, KeyTangent::default()))
            .unwrap();
        warp_curve
            .insert_key(CurveKey::new(
                sec(1.4),
                2.0 * sf,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::AutoClamped,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        warp_curve
            .insert_key(CurveKey::new(sec(2.8), 2.8 * sf, KeyTangent::default()))
            .unwrap();
        let warp_track = doc.add_track(None, TrackKind::Curve(warp_curve)).unwrap();
        doc.set_track_properties(
            warp_track,
            TrackProperties {
                name: "Shot03.TimeWarp".into(),
                flags: TrackFlags::HIDDEN,
                ..TrackProperties::default()
            },
        )
        .unwrap();

        let clip_track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            )
            .unwrap();
        doc.set_track_properties(
            clip_track,
            TrackProperties {
                name: "Shots & Audio".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();
        let c1 = doc
            .add_clip(
                clip_track,
                Clip::new(
                    TickRange::try_new(sec(0.2), sec(3.6)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(101),
                )
                .unwrap(),
            )
            .unwrap();
        let c2 = doc
            .add_clip(
                clip_track,
                Clip::new(
                    TickRange::try_new(sec(3.0), sec(3.6)).unwrap(),
                    sec(0.5),
                    FrameRate::FPS_24,
                    PayloadId(102),
                )
                .unwrap(),
            )
            .unwrap();
        let tid = doc.crossfade(clip_track, c1, c2).unwrap().id;
        doc.set_transition_curve(tid, TransitionCurve::SmoothStep)
            .unwrap();
        let mut c3 = Clip::new(
            TickRange::try_new(sec(7.0), sec(2.8)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(103),
        )
        .unwrap();
        c3.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_track));
        c3.available_range = Some(TickRange::try_new(Tick::ZERO, sec(2.8)).unwrap());
        c3.loop_mode = ClipLoopMode::PingPong;
        let loop_clip = doc.add_clip(clip_track, c3).unwrap();

        // 7. Ruler-Pinned Story Cues MarkerTrack with curated color_tokens.
        let marker_track = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.set_track_properties(
            marker_track,
            TrackProperties {
                name: "Story Cues".into(),
                flags: TrackFlags::RULER_PINNED,
                ..TrackProperties::default()
            },
        )
        .unwrap();
        for (start, dur, pid, label, color) in [
            (0.2, 1.8, 201, "Intro", 3),
            (2.8, 1.4, 202, "Tempo Ramp", 4),
            (4.8, 2.0, 203, "Impact Peak", 1),
            (8.2, 1.2, 204, "Outro", 2),
        ] {
            let mut m = Marker::new(
                TickRange::try_new(sec(start), sec(dur)).unwrap(),
                PayloadId(pid),
                label.into(),
            );
            m.color_token = color;
            doc.add_marker(marker_track, m).unwrap();
        }

        let selected_key = pos_key_ids[1];
        let mut viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 10.0 * sf,
            value_min: -2.0,
            value_max: 3.0,
            canvas_px: (900.0, 720.0),
            mode,
            ruler_mode: ruler,
            dense_curve_output: DenseCurveOutput::Both,
            extrapolation_visibility: ExtrapolationVisibility::NonHoldOnly,
            ..Viewport2D::default()
        };
        viewport.layout.row_height_px = 31.0;
        viewport.layout.ruler_height_px = 42.0;

        let mut host = MultiViewHost::from_doc(doc).unwrap();
        let pane = host.create_pane(viewport).unwrap();
        {
            let mut editor = host.editor(pane).unwrap();
            editor.seek(TickReal::from_tick(sec(3.4)));
            editor.set_loop_range(Some(TickRange::try_new(sec(1.0), sec(7.0)).unwrap()));
            let _ = editor.capture_ghost_curves(&[pos_track]);
        }
        let session = host.pane_mut(pane).unwrap().session_mut();
        session.ghost_curves_visible = true;
        session.show_clip_warp_overlay = true;
        session.selection.keys.push((pos_track, selected_key));
        session.selection.tracks.push(pos_track);
        session.selection.clips.push(loop_clip);
        session.retime_cage_enabled = false;
        // Collapse the RGBA child channels so the gradient ramp strip shines cleanly on Hero.Emissive.
        session.collapsed_tracks.push(color_grp);

        let mut clip = host.doc().clip(loop_clip).unwrap().clone();
        clip.set_legacy_fades(sec(0.12), sec(0.20)).unwrap();
        host.apply_outcome(
            dopesheet::interaction::plan_update_clip(host.doc(), loop_clip, clip).unwrap(),
            "Set loop fades",
        )
        .unwrap();

        // Build a nested child sub-sequence bound to Shot 02 (PayloadId(102)).
        let mut child_doc = TimelineDoc::new(DocId(10));
        let mut child_curve = CurveTrack::default();
        for (t, v) in [(0.0, 0.0), (1.2, 1.5), (2.4, -0.4), (3.6, 0.8)] {
            child_curve
                .insert_key(CurveKey::new(
                    sec(t),
                    v,
                    KeyTangent {
                        interpolation: Interpolation::Easing(EasingSpec {
                            kind: EasingKind::Back,
                            dir: EasingDir::Out,
                        }),
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
        }
        let child_tid = child_doc
            .add_track(None, TrackKind::Curve(child_curve))
            .unwrap();
        child_doc
            .set_track_properties(
                child_tid,
                TrackProperties {
                    name: "SubSeq.HeroLift".into(),
                    unit: UnitTag::Meters,
                    ..TrackProperties::default()
                },
            )
            .unwrap();

        let mut sequence = SequenceWorkspace::from_root_host(host, "Main Cut").unwrap();
        let child_vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 4.0 * sf,
            value_min: -1.0,
            value_max: 2.0,
            mode,
            ruler_mode: ruler,
            ..Viewport2D::default()
        };
        let child_id = sequence
            .add_document_named(child_doc, "Shot 02 - Hero SubSeq", child_vp)
            .unwrap();
        sequence.register_subsequence_binding(PayloadId(102), child_id);

        let config = TimelineWidgetConfig {
            theme: TimelineTheme::dark_studio(),
            track_header_width: 245.0,
            playback_drive: PlaybackDrive::Host,
            loop_range: Some(TickRange::try_new(sec(1.0), sec(7.0)).unwrap()),
            payload_label: Some(payload_label),
            show_range_bars: true,
        };

        Self {
            sequence,
            subseq_clip: (clip_track, c2),
            timeline: TimelineWidget::new(),
            output: TimelineWidgetOutput::default(),
            intervals: Vec::new(),
            inspector: TimelineInspector::new(),
            history: TimelineHistoryPanel,
            waveform: Waveform,
            config,
            bloom_curve: CurveField::new(DocId(2), CurvePreset::EaseInOut).unwrap(),
            shake_curve: CurveField::new(DocId(3), CurvePreset::Overshoot).unwrap(),
            mocap_key_count,
            snapshot_bytes_last: 0,
            snapshot_allocs_last: 0,
            snapshot_us_last: 0.0,
            warmup_frames: 0,
            context_key_px: None,
            status: None,
        }
    }

    fn draw_ui(&mut self, ui: &Ui) {
        self.intervals.clear();
        if let Err(error) = self
            .sequence
            .active_host_mut()
            .advance_frame_into(f64::from(ui.io().delta_time()), &mut self.intervals)
        {
            self.status = Some(error.to_string());
        }
        let display = ui.io().display_size();
        let _pad = ui.push_style_var(StyleVar::WindowPadding([10.0, 10.0]));
        let _rounding = ui.push_style_var(StyleVar::WindowRounding(0.0));
        let _frame_rounding = ui.push_style_var(StyleVar::FrameRounding(4.0));
        let _window_bg = ui.push_style_color(StyleColor::WindowBg, [0.086, 0.094, 0.114, 1.0]);
        let _child_bg = ui.push_style_color(StyleColor::ChildBg, [0.098, 0.106, 0.130, 1.0]);
        let _border = ui.push_style_color(StyleColor::Border, [0.20, 0.23, 0.28, 0.85]);
        let _popup = ui.push_style_color(StyleColor::PopupBg, [0.08, 0.10, 0.14, 1.0]);
        // Subtle neutral surface for inactive toolbar/filter buttons so bright accent fill is
        // reserved strictly for toggled-on controls (Select/Snap/Warp/Loop/etc.).
        let _btn = ui.push_style_color(StyleColor::Button, [0.15, 0.17, 0.21, 1.0]);
        let _btn_hover = ui.push_style_color(StyleColor::ButtonHovered, [0.21, 0.24, 0.29, 1.0]);
        let _btn_active = ui.push_style_color(StyleColor::ButtonActive, [0.25, 0.29, 0.36, 1.0]);
        let _frame_bg = ui.push_style_color(StyleColor::FrameBg, [0.13, 0.15, 0.19, 1.0]);
        let _frame_hover = ui.push_style_color(StyleColor::FrameBgHovered, [0.18, 0.21, 0.26, 1.0]);
        let _frame_active = ui.push_style_color(StyleColor::FrameBgActive, [0.22, 0.26, 0.33, 1.0]);
        let _header = ui.push_style_color(StyleColor::Header, [0.20, 0.26, 0.34, 1.0]);
        let _header_hover = ui.push_style_color(StyleColor::HeaderHovered, [0.24, 0.34, 0.46, 1.0]);
        let _header_active = ui.push_style_color(StyleColor::HeaderActive, [0.26, 0.40, 0.56, 1.0]);
        ui.window("##DopesheetStudioRoot")
            .position([0.0, 0.0], Condition::Always)
            .size(display, Condition::Always)
            .flags(
                WindowFlags::NO_TITLE_BAR
                    | WindowFlags::NO_RESIZE
                    | WindowFlags::NO_MOVE
                    | WindowFlags::NO_COLLAPSE
                    | WindowFlags::NO_BRING_TO_FRONT_ON_FOCUS,
            )
            .build(|| {
                let avail = ui.content_region_avail();
                let inspector_w = 290.0_f32.min(avail[0] * 0.30).max(210.0);
                let timeline_w = (avail[0] - inspector_w - 10.0).max(320.0);

                ui.child_window("##TimelinePane")
                    .size([timeline_w, avail[1]])
                    .build(|| {
                        let result = self.timeline.show_sequence_with_painter_into(
                            ui,
                            "main_timeline",
                            &mut self.sequence,
                            &self.config,
                            Some(&mut self.waveform),
                            &mut self.output,
                        );
                        if let Err(error) = result {
                            self.status = Some(error.to_string());
                        }
                        // The final layout item in this pane anchors `item_rect_min()` at canvas bottom.
                        let [left, bottom] = ui.item_rect_min();
                        if let Some(pane_id) = self.sequence.active_primary_pane()
                            && let Some(pane) = self.sequence.active_host().pane(pane_id)
                        {
                            let viewport = &pane.session().viewport;
                            self.context_key_px = pane
                                .snapshot()
                                .dopesheet_keys
                                .iter()
                                .filter(|key| {
                                    key.x_px > viewport.canvas_px.0 * 0.40
                                        && key.x_px < viewport.canvas_px.0 * 0.70
                                })
                                .min_by(|a, b| a.row_y_px.total_cmp(&b.row_y_px))
                                .map(|key| {
                                    [
                                        left + viewport.layout.header_width_px + key.x_px,
                                        bottom - viewport.canvas_px.1 + key.row_y_px,
                                    ]
                                });
                        }
                    });

                // Measure warm steady-state snapshot rebuild after first two layout frames.
                self.warmup_frames = self.warmup_frames.saturating_add(1);
                if self.warmup_frames >= 3
                    && let Some(pane_id) = self.sequence.active_primary_pane()
                {
                    let host = self.sequence.active_host_mut();
                    let t0 = Instant::now();
                    let allocs = allocation_counter::measure(|| {
                        host.rebuild_snapshot(pane_id)
                            .expect("valid studio snapshot");
                    });
                    self.snapshot_us_last = t0.elapsed().as_secs_f64() * 1_000_000.0;
                    self.snapshot_bytes_last = allocs.bytes_total;
                    self.snapshot_allocs_last = allocs.count_total;
                }

                ui.same_line_with_spacing(0.0, 10.0);

                ui.child_window("##InspectorPane")
                    .size([inspector_w, avail[1]])
                    .border(true)
                    .build(|| {
                        self.draw_inspector(ui, inspector_w - 18.0);
                    });
            });
    }

    fn draw_inspector(&mut self, ui: &Ui, inner_w: f32) {
        let theme = self.config.theme;
        let accent = [theme.playhead.r, theme.playhead.g, theme.playhead.b, 1.0];
        let muted = [
            theme.muted_text.r,
            theme.muted_text.g,
            theme.muted_text.b,
            1.0,
        ];
        let mint = [
            theme.curve_colors[0].r,
            theme.curve_colors[0].g,
            theme.curve_colors[0].b,
            1.0,
        ];

        ui.text_colored(accent, "DOPESHEET STUDIO v0.7");
        ui.text_colored(muted, format!("Focus: {:?}", self.output.focused_region));
        if self.sequence.depth() == 0 {
            if ui.small_button("Drill Into Shot 02 SubSeq")
                && let Some(pane_id) = self.sequence.active_primary_pane()
            {
                let (track, clip) = self.subseq_clip;
                if let Err(err) = self.sequence.drill_into_clip(pane_id, track, clip) {
                    self.status = Some(err.to_string());
                }
            }
        } else if ui.small_button("Pop To Main Cut") {
            let _ = self.sequence.pop_to_depth(0);
        }
        ui.separator();

        if let Some(pane_id) = self.sequence.active_primary_pane() {
            let host = self.sequence.active_host_mut();
            if let Err(error) = self.inspector.show_pane(ui, "selection", host, pane_id) {
                self.status = Some(error.to_string());
            }
            ui.spacing();
            ui.child_window("##History").size([0.0, 94.0]).build(|| {
                if let Err(error) = self.history.show_host(ui, "edits", host) {
                    self.status = Some(error.to_string());
                }
            });
        }
        if let Some(status) = &self.status {
            ui.text_wrapped(status);
        }
        ui.separator();

        ui.text("Hot-Path Telemetry");
        let zero_alloc_ok = self.snapshot_bytes_last == 0 && self.snapshot_allocs_last == 0;
        ui.text_colored(
            if zero_alloc_ok { mint } else { accent },
            format!(
                "Snapshot Alloc: {} B ({} calls)",
                self.snapshot_bytes_last, self.snapshot_allocs_last
            ),
        );
        ui.text_colored(
            muted,
            format!("Rebuild Time:   {:.0} us", self.snapshot_us_last),
        );
        ui.separator();

        ui.text_colored(
            muted,
            format!("Dense Mocap:    {} keys", self.mocap_key_count),
        );

        ui.text("Curve Previews");
        let field_cfg = CurveFieldConfig {
            preview_size: [inner_w.max(120.0), 64.0],
            editor_size: [420.0, 240.0],
            theme,
            unit: UnitTag::Normalized01,
        };
        let _ = self.bloom_curve.show(ui, "Bloom Falloff", &field_cfg);
        ui.spacing();
        let _ = self.shake_curve.show(ui, "Camera Shake", &field_cfg);
        ui.separator();

        ui.text("Controls");
        ui.text_colored(muted, "Wheel: Zoom X | Shift+Wheel: Y");
        ui.text_colored(muted, "F2 / DblClick: Inline Rename");
        ui.text_colored(muted, "Tab: Panel Focus | RMB: Context Menu");
        ui.text_colored(muted, "Ctrl+Z / Ctrl+Y: Atomic Undo/Redo");
    }
}

fn render_offscreen_screenshot(
    opts: &CliOptions,
    output_path: &PathBuf,
) -> Result<(), Box<dyn Error>> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        apply_limit_buckets: false,
        force_fallback_adapter: false,
    }))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;

    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("dopesheet-studio-offscreen"),
        size: wgpu::Extent3d {
            width: opts.width,
            height: opts.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    let mut context = Context::create();
    context.set_ini_filename(None::<String>)?;
    {
        let io = context.io_mut();
        io.set_display_size([opts.width as f32, opts.height as f32]);
        io.set_delta_time(1.0 / 60.0);
    }

    let init_info = WgpuInitInfo::new(device.clone(), queue.clone(), format);
    let mut renderer = WgpuRenderer::new(init_info, &mut context)?;
    renderer.set_gamma_mode(GammaMode::Auto);

    let mut state = StudioState::new(opts.mode, opts.ruler);

    // Run 5 frames so layout, lazy M4 envelope caches, and steady-state 0-B telemetry stabilize.
    for index in 0..5 {
        if opts.context_menu
            && let Some(point) = state.context_key_px
        {
            let io = context.io_mut();
            if index == 2 {
                io.add_mouse_pos_event(point);
                io.add_mouse_button_event(MouseButton::Right, true);
            } else if index == 3 {
                io.add_mouse_button_event(MouseButton::Right, false);
            }
        }
        let ui = context.frame();
        state.draw_ui(ui);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("dopesheet-studio-frame"),
        });
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("dopesheet-studio-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.086,
                            g: 0.094,
                            b: 0.114,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let pending = context.try_render(renderer.renderer_consumer()?)?;
            renderer.render(
                pending,
                &mut rpass,
                FramebufferExtent::from_texture(&texture),
            )?;
        }
        queue.submit(Some(encoder.finish()));
    }

    // Read back RGBA8 framebuffer to CPU staging buffer.
    let bytes_per_pixel = 4_u32;
    let unpadded_row = opts.width * bytes_per_pixel;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_row = unpadded_row.div_ceil(align) * align;
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("dopesheet-studio-readback"),
        size: u64::from(padded_row) * u64::from(opts.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("dopesheet-studio-copy"),
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(opts.height),
            },
        },
        wgpu::Extent3d {
            width: opts.width,
            height: opts.height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));

    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv()??;

    let mapped = slice.get_mapped_range()?;
    let mut pixels = Vec::with_capacity((unpadded_row * opts.height) as usize);
    for row in 0..opts.height as usize {
        let start = row * padded_row as usize;
        pixels.extend_from_slice(&mapped[start..start + unpadded_row as usize]);
    }
    drop(mapped);
    staging.unmap();
    drop(renderer);
    drop(context);

    if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(output_path)?;
    let mut png_encoder = png::Encoder::new(BufWriter::new(file), opts.width, opts.height);
    png_encoder.set_color(png::ColorType::Rgba);
    png_encoder.set_depth(png::BitDepth::Eight);
    let mut writer = png_encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;

    println!(
        "Saved {}x{} GPU screenshot to {} (steady-state snapshot alloc: {} B, {} calls, {:.0} us)",
        opts.width,
        opts.height,
        output_path.display(),
        state.snapshot_bytes_last,
        state.snapshot_allocs_last,
        state.snapshot_us_last
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let opts = parse_args();
    if let Some(path) = &opts.screenshot {
        return render_offscreen_screenshot(&opts, path);
    }

    let config = AppConfig {
        window_title: "Dopesheet Studio v0.7".to_owned(),
        window_size: (f64::from(opts.width), f64::from(opts.height)),
        clear_color: [0.086, 0.094, 0.114, 1.0],
        theme: Some(Theme::Dark),
        ..Default::default()
    };
    let mut state = StudioState::new(opts.mode, opts.ruler);
    dear_app::run_frame(config, move |frame| {
        state.draw_ui(frame.ui());
        Ok::<(), std::convert::Infallible>(())
    })?;
    Ok(())
}
