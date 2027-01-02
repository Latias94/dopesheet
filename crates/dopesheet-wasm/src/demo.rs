use super::{WasmStudio, studio_sequence_workspace, viewport::split_mode};
use dopesheet::curve::{
    AngleUnit, EasingDir, EasingKind, EasingSpec, EulerOrder, Extrapolation, Interpolation,
    KeyTangent, QuatInterp, TangentFlags, TangentMode,
};
use dopesheet::model::{
    ChannelGroup, Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey,
    CurveTrack, DiscreteKind, DiscreteTrack, KeyframeType, Marker, MarkerTrack, PayloadMeta,
    PayloadMetaKey, QuatTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
    TransitionCurve, UnitTag,
};
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{SmallGrouping, TimeSigChange, TimeSigMap, Timebase};
use dopesheet::view::{ExtrapolationVisibility, Viewport2D};
use dopesheet::{
    CoreError, DocId, FLICKS_PER_SECOND, FrameRate, KeyId, PayloadId, TempoCurve, TempoMap,
    TempoPoint, Tick, TickRange, TrackId,
};
use wasm_bindgen::prelude::*;

const MOCAP_KEYS: usize = 100_000;
const SUBSEQ_PAYLOAD: PayloadId = PayloadId(104);

#[wasm_bindgen]
impl WasmStudio {
    /// Builds the v0.7.0 flagship showcase scene (Vec3/Euler curves with semantic `KeyframeType`s
    /// and weighted tangents, HDR `ColorRgba` ramp, `DiscreteKind::Enum` state bands, `QuatTrack`
    /// with `±q` seam, 100k-key M4 mocap track, NLE crossfade + linked clip + `TimeWarp` +
    /// drillable `SubSequence` child doc, and `RULER_PINNED` range markers).
    pub fn new_studio_demo(width_px: f32, height_px: f32) -> Self {
        let mut viewport = Viewport2D::default();
        viewport.canvas_px = (
            positive_dimension(width_px, viewport.canvas_px.0),
            positive_dimension(height_px, viewport.canvas_px.1),
        );
        viewport.layout.row_height_px = 30.0;
        viewport.layout.ruler_height_px = 42.0;
        viewport.ruler_mode = RulerMode::Musical;
        viewport.extrapolation_visibility = ExtrapolationVisibility::NonHoldOnly;
        viewport.mode = split_mode(viewport);

        match studio_demo(viewport) {
            Ok(demo) => {
                let mut sequences = studio_sequence_workspace(demo.doc, "Main Sequence", viewport);
                if let Err(error) = sequences.add_document_named(
                    demo.child_doc,
                    "Hero Stunt SubSeq",
                    demo.child_viewport,
                ) {
                    let mut studio = Self::from_doc(TimelineDoc::new(DocId(1)), viewport);
                    studio.initialization_error = Some(error);
                    return studio;
                }
                sequences.register_subsequence_binding(SUBSEQ_PAYLOAD, DocId(2));

                let mut studio = Self::from_sequence_workspace(sequences);
                studio.modifier_track = Some(demo.position);
                studio.demo_loop = Some((studio.workspace.doc().doc_id(), demo.loop_range));
                let session = studio.workspace.session_mut();
                session.collapsed_tracks.push(demo.rot_group);
                session.collapsed_tracks.push(demo.tint_group);
                session.selection.tracks.push(demo.position);
                session.selection.keys.push((demo.position, demo.key));
                session.show_clip_warp_overlay = true;
                studio.workspace.seek(seconds(3.4).into());
                studio.workspace.set_loop_range(Some(demo.loop_range));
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
    child_doc: TimelineDoc,
    child_viewport: Viewport2D,
    position: TrackId,
    rot_group: TrackId,
    tint_group: TrackId,
    key: KeyId,
    loop_range: TickRange,
}

fn studio_demo(base_viewport: Viewport2D) -> dopesheet::Result<Demo> {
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

    // 1. Hero Rig: Vec3 Pos (with KeyframeTypes, weighted & non-weighted tangents, extrapolation)
    //    + Euler Rot (with deliberate wrap discontinuity for Euler Filter) + Camera FOV
    let hero = add_track(
        &mut doc,
        None,
        TrackKind::Group,
        "Hero Rig",
        UnitTag::Unitless,
    )?;

    let mut pos_x = CurveTrack::default();
    pos_x.pre_extrapolation = Extrapolation::Cycle;
    pos_x.post_extrapolation = Extrapolation::PingPong;
    let pos_x_specs = [
        (
            0.0,
            -0.18,
            0.0,
            0.54,
            TangentFlags::WEIGHTED,
            KeyframeType::Extreme,
        ),
        (
            2.2,
            0.83,
            -0.06,
            0.12,
            TangentFlags::WEIGHTED,
            KeyframeType::Breakdown,
        ),
        (
            4.8,
            -0.32,
            0.05,
            -0.06,
            TangentFlags::empty(),
            KeyframeType::Jitter,
        ),
        (
            7.5,
            0.72,
            -0.04,
            0.11,
            TangentFlags::WEIGHTED,
            KeyframeType::MovingHold,
        ),
        (
            9.6,
            0.25,
            0.23,
            0.0,
            TangentFlags::WEIGHTED,
            KeyframeType::Keyframe,
        ),
    ];
    for (time, value, in_dv, out_dv, flags, kt) in pos_x_specs {
        let kid = pos_x.insert_key(CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                in_dt: -0.56 * FLICKS_PER_SECOND as f64,
                out_dt: 0.74 * FLICKS_PER_SECOND as f64,
                in_dv,
                out_dv,
                flags,
            },
        ))?;
        if kt != KeyframeType::Keyframe {
            pos_x.set_key_type(kid, kt)?;
        }
    }
    let key = pos_x.dense_to_key()[1];
    let pos_x_id = add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(pos_x),
        "Pos.X",
        UnitTag::Meters,
    )?;

    let mut pos_y = CurveTrack::default();
    for (time, value, kt) in [
        (0.0, 0.0, KeyframeType::Extreme),
        (2.2, 0.52, KeyframeType::Breakdown),
        (4.8, 0.12, KeyframeType::Keyframe),
        (7.5, 0.64, KeyframeType::Extreme),
        (9.6, 0.08, KeyframeType::Keyframe),
    ] {
        let kid = pos_y.insert_key(CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::AutoClamped,
                ..KeyTangent::default()
            },
        ))?;
        if kt != KeyframeType::Keyframe {
            pos_y.set_key_type(kid, kt)?;
        }
    }
    let pos_y_id = add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(pos_y),
        "Pos.Y",
        UnitTag::Meters,
    )?;

    let mut pos_z = CurveTrack::default();
    for (time, value) in [(0.0, -0.4), (3.1, 0.2), (6.4, -0.15), (9.6, 0.35)] {
        pos_z.insert_key(CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::AutoClamped,
                ..KeyTangent::default()
            },
        ))?;
    }
    let pos_z_id = add_track(
        &mut doc,
        Some(hero),
        TrackKind::Curve(pos_z),
        "Pos.Z",
        UnitTag::Meters,
    )?;
    doc.add_channel_group(ChannelGroup::Vec3([pos_x_id, pos_y_id, pos_z_id]))?;

    // Euler rotation sub-group (collapsed by default; deliberate 360° wrap jump on Rot.Y)
    let rot_group = add_track(
        &mut doc,
        Some(hero),
        TrackKind::Group,
        "Hero Rotation",
        UnitTag::Unitless,
    )?;
    let mut rot_x = CurveTrack::default();
    for (t, deg) in [(0.5, 10.0), (3.0, 28.0), (5.4, -18.0), (8.6, 12.0)] {
        rot_x.insert_key(CurveKey::new(seconds(t), deg, KeyTangent::default()))?;
    }
    let rot_x_id = add_track(
        &mut doc,
        Some(rot_group),
        TrackKind::Curve(rot_x),
        "Rot.X",
        UnitTag::Degrees,
    )?;

    let mut rot_y = CurveTrack::default();
    for (t, deg) in [(0.5, -15.0), (3.0, 42.0), (5.4, 395.0), (8.6, 410.0)] {
        rot_y.insert_key(CurveKey::new(seconds(t), deg, KeyTangent::default()))?;
    }
    let rot_y_id = add_track(
        &mut doc,
        Some(rot_group),
        TrackKind::Curve(rot_y),
        "Rot.Y",
        UnitTag::Degrees,
    )?;

    let mut rot_z = CurveTrack::default();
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
        let mut k = CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation,
                ..KeyTangent::default()
            },
        );
        k.pre_value = pre_value;
        rot_z.insert_key(k)?;
    }
    let rot_z_id = add_track(
        &mut doc,
        Some(rot_group),
        TrackKind::Curve(rot_z),
        "Rot.Z",
        UnitTag::Degrees,
    )?;
    doc.add_channel_group(ChannelGroup::Euler {
        tracks: [rot_x_id, rot_y_id, rot_z_id],
        order: EulerOrder::Xyz,
        unit: AngleUnit::Degrees,
    })?;

    // 2. HDR ColorRgba Group ("Hero Tint") — renders linear gradient strip + HDR peak markers
    let tint_group = add_track(
        &mut doc,
        None,
        TrackKind::Group,
        "Hero Tint",
        UnitTag::Unitless,
    )?;
    let build_color_channel = |keys: [(f64, f64); 4]| -> dopesheet::Result<CurveTrack> {
        let mut c = CurveTrack::default();
        for (t, v) in keys {
            c.insert_key(CurveKey::new(
                seconds(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..KeyTangent::default()
                },
            ))?;
        }
        Ok(c)
    };
    let tint_r = add_track(
        &mut doc,
        Some(tint_group),
        TrackKind::Curve(build_color_channel([
            (0.0, 0.22),
            (3.0, 1.45), // HDR peak!
            (6.5, 0.92),
            (9.6, 0.28),
        ])?),
        "Tint.R",
        UnitTag::Unitless,
    )?;
    let tint_g = add_track(
        &mut doc,
        Some(tint_group),
        TrackKind::Curve(build_color_channel([
            (0.0, 0.58),
            (3.0, 0.72),
            (6.5, 0.34),
            (9.6, 0.84),
        ])?),
        "Tint.G",
        UnitTag::Unitless,
    )?;
    let tint_b = add_track(
        &mut doc,
        Some(tint_group),
        TrackKind::Curve(build_color_channel([
            (0.0, 0.95),
            (3.0, 0.32),
            (6.5, 0.88),
            (9.6, 0.72),
        ])?),
        "Tint.B",
        UnitTag::Unitless,
    )?;
    let tint_a = add_track(
        &mut doc,
        Some(tint_group),
        TrackKind::Curve(build_color_channel([
            (0.0, 1.0),
            (3.0, 1.0),
            (6.5, 0.85),
            (9.6, 1.0),
        ])?),
        "Tint.A",
        UnitTag::Unitless,
    )?;
    doc.add_channel_group(ChannelGroup::ColorRgba([tint_r, tint_g, tint_b, tint_a]))?;

    // 3. Quaternion Track with deliberate ±q hemisphere discontinuity seam
    let mut quat = QuatTrack::default();
    let q0 = [0.0, 0.0, 0.0, 1.0];
    let q1 = [0.0, 0.382_683_43, 0.0, 0.923_879_53];
    // Opposite hemisphere (-q) on CubicHermite produces a real warning badge!
    let q2 = [
        0.0,
        -std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        -std::f64::consts::FRAC_1_SQRT_2,
    ];
    let q3 = [0.0, 0.923_879_53, 0.0, 0.382_683_43];
    quat.insert_key(seconds(0.4), q0, QuatInterp::Slerp)?;
    quat.insert_key(seconds(2.8), q1, QuatInterp::CubicHermite)?;
    quat.insert_key(seconds(5.6), q2, QuatInterp::CubicHermite)?;
    quat.insert_key(seconds(8.8), q3, QuatInterp::Slerp)?;
    add_track(
        &mut doc,
        None,
        TrackKind::Quat(quat),
        "Hero Orientation",
        UnitTag::Unitless,
    )?;

    // 4. Discrete Enum Track ("Anim State") with PayloadMetaTable labels & colors
    let mut discrete = DiscreteTrack::default();
    discrete.set_kind(DiscreteKind::Enum);
    discrete.insert_key(seconds(0.0), PayloadId(1))?;
    discrete.insert_key(seconds(2.1), PayloadId(2))?;
    discrete.insert_key(seconds(5.2), PayloadId(3))?;
    discrete.insert_key(seconds(7.8), PayloadId(4))?;
    let state_track = add_track(
        &mut doc,
        None,
        TrackKind::Discrete(discrete),
        "Anim State",
        UnitTag::Unitless,
    )?;
    for (pid, label, color) in [
        (1, "Idle", 0u32),
        (2, "Sprint", 1u32),
        (3, "Vault", 2u32),
        (4, "Land", 3u32),
    ] {
        doc.upsert_payload_meta(
            PayloadMetaKey::Track(state_track, PayloadId(pid)),
            PayloadMeta {
                label: label.into(),
                color_token: color,
            },
        )?;
    }

    // 5. 100k-key M4 stress curve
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

    // 6. NLE Clip Tracks: Crossfade + TimeWarp Curve + Drillable SubSequence + Linked Foley
    let shots = add_track(
        &mut doc,
        None,
        TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        "Shots & SubSeq",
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
    let mut right_clip = Clip::new(
        range(3.0, 3.4)?,
        seconds(1.0),
        FrameRate::FPS_24,
        SUBSEQ_PAYLOAD,
    )?;
    right_clip.available_range = Some(range(0.0, 5.0)?);
    let right = doc.add_clip(shots, right_clip)?;
    let fade = doc
        .crossfade(shots, left, right)
        .ok_or(CoreError::InvalidHandle("demo crossfade"))?;
    doc.set_transition_curve(fade.id, TransitionCurve::SmoothStep)?;

    // Speed-ramped TimeWarp clip (with hidden warp CurveTrack for on-clip warp overlay!)
    let mut warp_curve = CurveTrack::default();
    warp_curve.insert_key(CurveKey::new(
        Tick::ZERO,
        0.0,
        KeyTangent {
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::AutoClamped,
            ..KeyTangent::default()
        },
    ))?;
    warp_curve.insert_key(CurveKey::new(
        seconds(1.4),
        seconds(1.8).0 as f64,
        KeyTangent {
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::AutoClamped,
            ..KeyTangent::default()
        },
    ))?;
    warp_curve.insert_key(CurveKey::new(
        seconds(2.8),
        seconds(2.7).0 as f64,
        KeyTangent {
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::AutoClamped,
            ..KeyTangent::default()
        },
    ))?;
    let warp_track = doc.add_track(None, TrackKind::Curve(warp_curve))?;
    doc.set_track_properties(
        warp_track,
        TrackProperties {
            name: "Audio Bed.TimeWarp".into(),
            flags: TrackFlags::HIDDEN,
            unit: UnitTag::Unitless,
            ..TrackProperties::default()
        },
    )?;

    let mut ping_pong = Clip::new(
        range(7.0, 2.8)?,
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(103),
    )?;
    ping_pong.available_range = Some(range(0.0, 1.35)?);
    ping_pong.time_warp = ClipTimeWarp::Curve(dopesheet::ScalarCurveRef(warp_track));
    ping_pong.loop_mode = ClipLoopMode::PingPong;
    ping_pong.set_legacy_fades(seconds(0.12), seconds(0.20))?;
    let warp_clip = doc.add_clip(shots, ping_pong)?;

    let audio = add_track(
        &mut doc,
        None,
        TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        "Foley & SFX",
        UnitTag::Unitless,
    )?;
    let linked_foley = doc.add_clip(
        audio,
        Clip::new(
            range(7.0, 2.8)?,
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(105),
        )?,
    )?;
    doc.add_link_group(&[warp_clip, linked_foley])?;

    // 7. RULER_PINNED Range / Section Marker Track ("Story Cues")
    let cues = doc.add_track(None, TrackKind::Marker(MarkerTrack::default()))?;
    doc.set_track_properties(
        cues,
        TrackProperties {
            name: "Story Cues".into(),
            flags: TrackFlags::RULER_PINNED,
            unit: UnitTag::Unitless,
            ..TrackProperties::default()
        },
    )?;
    for (start, duration, payload, label, color) in [
        (0.2, 1.8, 201, "Intro", 1u32),
        (2.8, 1.6, 202, "Action Beat", 2u32),
        (4.8, 2.1, 203, "Impact", 4u32),
        (8.4, 1.2, 204, "Outro", 3u32),
    ] {
        let mut marker = Marker::new(range(start, duration)?, PayloadId(payload), label.into());
        marker.color_token = color;
        doc.add_marker(cues, marker)?;
    }

    // Build nested SubSequence child document (DocId(2)) bound to `SUBSEQ_PAYLOAD` (104)
    let child_doc = build_subsequence_child_doc()?;
    let mut child_viewport = base_viewport;
    child_viewport.ruler_mode = RulerMode::Frames;
    child_viewport.time_min = dopesheet::TickReal::ZERO;
    child_viewport.time_spanned = (4.5 * FLICKS_PER_SECOND as f64).max(1.0);
    child_viewport.value_min = -1.5;
    child_viewport.value_max = 1.5;

    Ok(Demo {
        doc,
        child_doc,
        child_viewport,
        position: pos_x_id,
        rot_group,
        tint_group,
        key,
        loop_range: range(0.85, 7.9)?,
    })
}

fn build_subsequence_child_doc() -> dopesheet::Result<TimelineDoc> {
    let mut child = TimelineDoc::new(DocId(2));
    let mut stunt = CurveTrack::default();
    for (t, v) in [
        (0.0, 0.0),
        (1.0, 0.95),
        (2.2, -0.4),
        (3.4, 0.72),
        (4.5, 0.0),
    ] {
        stunt.insert_key(CurveKey::new(
            seconds(t),
            v,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::AutoClamped,
                ..KeyTangent::default()
            },
        ))?;
    }
    add_track(
        &mut child,
        None,
        TrackKind::Curve(stunt),
        "Stunt.JumpHeight",
        UnitTag::Meters,
    )?;

    let cues = child.add_track(None, TrackKind::Marker(MarkerTrack::default()))?;
    child.set_track_properties(
        cues,
        TrackProperties {
            name: "Stunt Beats".into(),
            flags: TrackFlags::RULER_PINNED,
            unit: UnitTag::Unitless,
            ..TrackProperties::default()
        },
    )?;
    let mut m1 = Marker::new(range(0.5, 1.5)?, PayloadId(301), "Takeoff".into());
    m1.color_token = 5;
    child.add_marker(cues, m1)?;
    let mut m2 = Marker::new(range(2.4, 1.4)?, PayloadId(302), "Landing".into());
    m2.color_token = 3;
    child.add_marker(cues, m2)?;
    Ok(child)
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
