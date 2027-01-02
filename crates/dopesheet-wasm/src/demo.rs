use super::{WasmStudio, viewport::split_mode};
use dopesheet::curve::{EasingDir, EasingKind, EasingSpec, Interpolation, KeyTangent, TangentMode};

use dopesheet::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, Marker,
    MarkerTrack, TimelineDoc, TrackKind, TrackProperties, TransitionCurve, UnitTag,
};
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{SmallGrouping, TimeSigChange, TimeSigMap, Timebase};
use dopesheet::view::Viewport2D;
use dopesheet::{
    CoreError, DocId, FLICKS_PER_SECOND, FrameRate, KeyId, PayloadId, TempoCurve, TempoMap,
    TempoPoint, Tick, TickRange, TrackId,
};
use wasm_bindgen::prelude::*;
const MOCAP_KEYS: usize = 100_000;
#[wasm_bindgen]
impl WasmStudio {
    /// Builds the studio scene in a split view using logical CSS pixels.
    pub fn new_studio_demo(width_px: f32, height_px: f32) -> Self {
        let mut viewport = Viewport2D::default();
        viewport.canvas_px = (
            positive_dimension(width_px, viewport.canvas_px.0),
            positive_dimension(height_px, viewport.canvas_px.1),
        );
        viewport.layout.row_height_px = 32.0;
        viewport.layout.ruler_height_px = 38.0;
        viewport.ruler_mode = RulerMode::Musical;
        viewport.mode = split_mode(viewport);

        match studio_demo() {
            Ok(demo) => {
                let mut studio = Self::from_doc(demo.doc, viewport);
                studio.modifier_track = Some(demo.position);
                studio.demo_loop = Some(demo.loop_range);
                let session = studio.workspace.session_mut();
                session.selection.tracks.push(demo.position);
                session.selection.keys.push((demo.position, demo.key));
                session.playback_mut().seek(seconds(3.4).into());
                session.set_loop_range(Some(demo.loop_range));
                if let Err(error) = studio.fit_document() {
                    studio.initialization_error = Some(error);
                }
                studio
            }
            Err(error) => {
                let mut studio = Self::from_doc(TimelineDoc::new(DocId(1)), viewport);
                studio.initialization_error = Some(error);
                studio
            }
        }
    }
}
fn positive_dimension(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}
struct Demo {
    doc: TimelineDoc,
    position: TrackId,
    key: KeyId,
    loop_range: TickRange,
}

fn studio_demo() -> dopesheet::Result<Demo> {
    let mut doc = TimelineDoc::new(DocId(1));
    doc.set_timebase(Timebase {
        ticks_per_second: FLICKS_PER_SECOND,
        frame_rate: FrameRate::NTSC_29_97,
        tempo_map: TempoMap::try_new(
            FLICKS_PER_SECOND,
            vec![
                TempoPoint::try_new(0.0, 120.0, TempoCurve::LinearRamp)?,
                TempoPoint::try_new(8.0, 148.0, TempoCurve::Constant)?,
            ],
        )?,
        time_sig_map: TimeSigMap::try_new(vec![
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
                beat_grouping: Some(SmallGrouping::try_new(&[2, 2, 3])?),
            },
        ])?,
    })?;
    let hero = add_track(
        &mut doc,
        None,
        TrackKind::Group,
        "Hero Rig",
        UnitTag::Unitless,
    )?;
    let mut position = CurveTrack::default();
    for (time, value, in_dv, out_dv) in [
        (0.0, -0.18, 0.0, 0.54),
        (2.2, 0.83, -0.06, 0.12),
        (4.8, -0.32, 0.05, -0.06),
        (7.5, 0.72, -0.04, 0.11),
        (9.6, 0.25, 0.23, 0.0),
    ] {
        position.insert_key(CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                in_dt: -0.56 * FLICKS_PER_SECOND as f64,
                out_dt: 0.74 * FLICKS_PER_SECOND as f64,
                in_dv,
                out_dv,
                flags: dopesheet::TangentFlags::WEIGHTED,
            },
        ))?;
    }
    let key = position.dense_to_key()[1];
    let position = add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(position),
        "Pos.X",
        UnitTag::Meters,
    )?;

    let mut rotation = CurveTrack::default();
    for (time, value, pre_value, interpolation) in [
        (
            0.50,
            -0.88,
            None,
            Interpolation::Easing(EasingSpec {
                kind: EasingKind::Back,
                dir: EasingDir::Out,
            }),
        ),
        (3.00, -0.46, None, Interpolation::Constant),
        (
            5.40,
            -1.02,
            Some(-0.46),
            Interpolation::Easing(EasingSpec {
                kind: EasingKind::Elastic,
                dir: EasingDir::Out,
            }),
        ),
        (8.60, -0.65, None, Interpolation::Linear),
    ] {
        let mut key = CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation,
                ..KeyTangent::default()
            },
        );
        key.pre_value = pre_value;
        rotation.insert_key(key)?;
    }
    add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(rotation),
        "Rot.Z",
        UnitTag::Radians,
    )?;

    let mut fov = CurveTrack::default();
    for (time, degrees, in_dv, out_dv) in [
        (0.0, 48.0_f64, 0.0, 0.24),
        (2.8, 64.0, -0.04, 0.01),
        (6.0, 34.0, 0.05, -0.03),
        (9.5, 66.0, -0.06, 0.0),
    ] {
        fov.insert_key(CurveKey::new(
            seconds(time),
            degrees.to_radians(),
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                in_dt: -0.7 * FLICKS_PER_SECOND as f64,
                out_dt: 0.8 * FLICKS_PER_SECOND as f64,
                in_dv,
                out_dv,
                flags: dopesheet::TangentFlags::WEIGHTED,
            },
        ))?;
    }
    add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(fov),
        "Camera.FOV",
        UnitTag::Radians,
    )?;

    let mut mocap = CurveTrack::default();
    let step = (10 * FLICKS_PER_SECOND) / MOCAP_KEYS as i64;
    for index in 0..MOCAP_KEYS {
        let phase = index as f64 / MOCAP_KEYS as f64;
        let value = match index {
            31_400 => 1.35,
            31_401 => -1.15,
            68_200 => 1.20,
            _ => {
                (phase * 43.0).sin() * 0.30
                    + (phase * 180.0).cos() * 0.085
                    + (phase * 1700.0).sin() * 0.038
                    - 0.08
            }
        };
        mocap.insert_key(CurveKey::new(
            Tick(index as i64 * step),
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        ))?;
    }
    add_track(
        &mut doc,
        None,
        TrackKind::Curve(mocap),
        "Mocap.SpineY",
        UnitTag::Meters,
    )?;

    let shots = add_track(
        &mut doc,
        None,
        TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        "Shots & Audio",
        UnitTag::Unitless,
    )?;
    let left = doc.add_clip(
        shots,
        Clip::new(
            range(0.2, 3.65)?,
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(101),
        )?,
    )?;
    let right = doc.add_clip(
        shots,
        Clip::new(
            range(3.0, 3.6)?,
            seconds(0.5),
            FrameRate::FPS_24,
            PayloadId(102),
        )?,
    )?;
    let fade = doc
        .crossfade(shots, left, right)
        .ok_or(CoreError::InvalidHandle("demo crossfade"))?;
    doc.set_transition_curve(fade.id, TransitionCurve::SmoothStep)?;
    let mut ping_pong = Clip::new(
        range(7.0, 2.8)?,
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(103),
    )?;
    ping_pong.available_range = Some(range(0.0, 1.35)?);
    ping_pong.time_warp = ClipTimeWarp::Linear(1.5);
    ping_pong.loop_mode = ClipLoopMode::PingPong;
    ping_pong.set_legacy_fades(seconds(0.12), seconds(0.20))?;
    doc.add_clip(shots, ping_pong)?;

    let cues = add_track(
        &mut doc,
        None,
        TrackKind::Marker(MarkerTrack::default()),
        "Story Cues",
        UnitTag::Unitless,
    )?;
    for (start, duration, payload, label, color) in [
        (0.2, 1.4, 201, "Intro", 0x0072_D8B9),
        (2.8, 0.0, 202, "Tempo ramp", 0x00F0_B264),
        (4.8, 1.8, 203, "Impact", 0x00DA_9AD9),
        (8.6, 0.0, 204, "Outro", 0x008D_B1FF),
    ] {
        let mut marker = Marker::new(range(start, duration)?, PayloadId(payload), label.into());
        marker.color_token = color;
        doc.add_marker(cues, marker)?;
    }
    Ok(Demo {
        doc,
        position,
        key,
        loop_range: range(0.85, 7.9)?,
    })
}

fn add_track(
    doc: &mut TimelineDoc,
    parent: Option<TrackId>,
    kind: TrackKind,
    name: &str,
    unit: UnitTag,
) -> dopesheet::Result<TrackId> {
    let track = doc.add_track(parent, kind)?;
    doc.set_track_properties(
        track,
        TrackProperties {
            name: name.into(),
            unit,
            ..TrackProperties::default()
        },
    )?;
    Ok(track)
}

fn seconds(value: f64) -> Tick {
    Tick((value * FLICKS_PER_SECOND as f64).round() as i64)
}

fn range(start: f64, duration: f64) -> dopesheet::Result<TickRange> {
    TickRange::try_new(seconds(start), seconds(duration))
}
