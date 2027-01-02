//! A host-independent v0.7.0 flagship studio scene.
//! Run with `cargo run -p dopesheet-egui --example egui_studio`.
//! An egui backend can call `Studio::ui` from its regular frame loop.

use dopesheet::curve::{
    CurveModifier, EasingDir, EasingKind, EasingSpec, Extrapolation, Interpolation, KeyTangent,
    QuatInterp, TangentFlags, TangentMode, WaveBlend, WaveShape,
};
use dopesheet::model::{
    ChannelGroup, Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey,
    CurveTrack, DiscreteKind, DiscreteTrack, KeyframeType, Marker, MarkerTrack, PayloadMeta,
    PayloadMetaKey, QuatTrack, TimelineDoc, TrackFlags, TrackKind, TrackProperties,
    TransitionCurve, UnitTag,
};
use dopesheet::nle::PlanResult;
use dopesheet::studio::BreadcrumbBarModel;
use dopesheet::time::ruler::RulerMode;
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::view::{
    ExtrapolationVisibility, ViewMode, Viewport2D, VisibleClip, VisibleClipMediaSegment, YAxisMode,
};
use dopesheet::{
    ClipId, DocId, FLICKS_PER_SECOND, FrameRate, PayloadId, Result, ScalarCurveRef,
    SequenceWorkspace, SessionId, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal,
    TimeSigChange, TimeSigMap, Timebase, TrackId,
};
use dopesheet_egui::{
    ClipContentPainter, CurveField, CurveFieldConfig, CurvePreset, TimelineHistoryPanel,
    TimelineInspector, TimelineTheme, TimelineWidget, TimelineWidgetOutput, show_breadcrumb_bar,
};
use egui::{Color32, Context, Painter, Rect, ScrollArea, Stroke, pos2, vec2};

const SUBSEQ_PAYLOAD: PayloadId = PayloadId(900);

fn seconds(value: f64) -> Tick {
    Tick((value * FLICKS_PER_SECOND as f64).round() as i64)
}

fn range(start: f64, duration: f64) -> Result<TickRange> {
    TickRange::try_new(seconds(start), seconds(duration))
}

fn add_track(
    doc: &mut TimelineDoc,
    parent: Option<TrackId>,
    kind: TrackKind,
    name: &str,
    unit: UnitTag,
) -> Result<TrackId> {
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

fn curve(keys: &[(f64, f64)], interpolation: Interpolation) -> Result<CurveTrack> {
    let mut track = CurveTrack::default();
    for &(time, value) in keys {
        track.insert_key(CurveKey::new(
            seconds(time),
            value,
            KeyTangent {
                interpolation,
                tangent_mode: TangentMode::Free,
                flags: TangentFlags::WEIGHTED,
                in_dt: -0.36 * FLICKS_PER_SECOND as f64,
                out_dt: 0.38 * FLICKS_PER_SECOND as f64,
                ..KeyTangent::default()
            },
        ))?;
    }
    Ok(track)
}

fn timebase() -> Result<Timebase> {
    Ok(Timebase {
        frame_rate: FrameRate::NTSC_29_97,
        tempo_map: TempoMap::try_new(
            FLICKS_PER_SECOND,
            vec![
                TempoPoint::try_new(0.0, 120.0, TempoCurve::LinearRamp)?,
                TempoPoint::try_new(16.0, 132.0, TempoCurve::Constant)?,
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
                beat_grouping: None,
            },
        ])?,
        ..Timebase::default()
    })
}

/// Procedural media preview using the projected source map, including ping-pong laps.
#[derive(Debug, Default)]
pub(crate) struct Waveform;

impl ClipContentPainter for Waveform {
    fn paint_clip_content(
        &mut self,
        painter: &Painter,
        clip: &VisibleClip,
        segments: &[VisibleClipMediaSegment],
        rect: Rect,
    ) {
        let center = rect.top() + rect.height() * 0.70;
        let amplitude = (rect.height() * 0.24).max(1.0);
        let color = Color32::from_rgb(126, 190, 232).gamma_multiply(0.63);
        for segment in segments {
            let width = segment.x1 - segment.x0;
            if width <= 0.0 {
                continue;
            }
            let left = rect.left() + segment.x0 - clip.x0;
            let count = (width / 2.0).ceil().max(1.0) as u32;
            let start =
                segment.source_start_tick.diff_f64(TickReal::ZERO) / FLICKS_PER_SECOND as f64;
            let delta = segment.source_end_tick.diff_f64(segment.source_start_tick)
                / FLICKS_PER_SECOND as f64;
            for index in 0..=count {
                let u = f64::from(index) / f64::from(count);
                let t = delta.mul_add(u, start);
                let envelope = 0.18 + 0.82 * (t * 5.1).sin().abs();
                let sample = (t * 101.0)
                    .sin()
                    .abs()
                    .mul_add(0.65, (t * 37.0).cos().abs() * 0.35);
                let height = amplitude * (envelope * sample) as f32;
                let x = width.mul_add(u as f32, left);
                painter.line_segment(
                    [pos2(x, center - height), pos2(x, center + height)],
                    Stroke::new(1.0_f32, color),
                );
            }
            if segment.x0 > clip.x0 {
                painter.line_segment(
                    [
                        pos2(left, rect.top() + 2.0),
                        pos2(left, rect.bottom() - 2.0),
                    ],
                    Stroke::new(
                        1.0_f32,
                        Color32::from_rgb(170, 207, 255).gamma_multiply(0.4),
                    ),
                );
            }
        }
    }
}

fn build_subsequence_doc() -> Result<TimelineDoc> {
    let mut child = TimelineDoc::new(DocId(44));
    child.set_timebase(timebase()?)?;
    let mut zoom = curve(
        &[(0.0, 0.0), (0.8, 0.9), (1.6, 0.35), (2.4, 1.0)],
        Interpolation::CubicBezier,
    )?;
    let keys: Vec<_> = zoom.dense_to_key().to_vec();
    zoom.set_key_type(keys[1], KeyframeType::Extreme)?;
    zoom.set_key_type(keys[2], KeyframeType::Breakdown)?;
    add_track(
        &mut child,
        None,
        TrackKind::Curve(zoom),
        "Stinger Zoom",
        UnitTag::Normalized01,
    )?;
    let cue_track = add_track(
        &mut child,
        None,
        TrackKind::Marker(MarkerTrack::default()),
        "Stinger Cues",
        UnitTag::Unitless,
    )?;
    let mut props = child.track(cue_track).unwrap().properties().clone();
    props.flags.set(TrackFlags::RULER_PINNED, true);
    child.set_track_properties(cue_track, props)?;
    let mut m = Marker::new(range(0.2, 1.2)?, PayloadId(910), "Flash Hit".into());
    m.color_token = 4;
    child.add_marker(cue_track, m)?;
    Ok(child)
}

#[derive(Debug)]
pub(crate) struct Studio {
    pub sequence: SequenceWorkspace,
    #[cfg_attr(not(test), allow(dead_code))]
    pub subseq_track: TrackId,
    #[cfg_attr(not(test), allow(dead_code))]
    pub subseq_clip: ClipId,
    timeline: TimelineWidget,
    output: TimelineWidgetOutput,
    inspector: TimelineInspector,
    history: TimelineHistoryPanel,
    curve_field: CurveField,
    waveform: Waveform,
}

impl Studio {
    pub(crate) fn new() -> Result<Self> {
        let mut doc = TimelineDoc::new(DocId(42));
        doc.set_timebase(timebase()?)?;

        // 1. Character / Camera Vec3 group with KeyframeTypes, weighted tangents & extrapolation
        let group = add_track(
            &mut doc,
            None,
            TrackKind::Group,
            "Camera rig",
            UnitTag::Unitless,
        )?;
        let mut translate = curve(
            &[
                (0.65, -0.2),
                (1.7, 0.85),
                (3.1, 0.32),
                (4.65, 1.02),
                (6.0, 0.24),
                (6.95, 0.7),
            ],
            Interpolation::CubicBezier,
        )?;
        translate.pre_extrapolation = Extrapolation::Linear;
        translate.post_extrapolation = Extrapolation::Cycle;
        let tkeys: Vec<_> = translate.dense_to_key().to_vec();
        translate.set_key_type(tkeys[1], KeyframeType::Extreme)?;
        translate.set_key_type(tkeys[2], KeyframeType::Breakdown)?;
        translate.set_key_type(tkeys[4], KeyframeType::MovingHold)?;
        let selected = tkeys[2];
        let mut selected_data = translate.key(selected).expect("authored key");
        selected_data.tangent.in_dv = 0.18;
        selected_data.tangent.out_dv = 0.28;
        translate.update_key(selected, selected_data)?;
        let x = add_track(
            &mut doc,
            Some(group),
            TrackKind::Curve(translate),
            "Translate X",
            UnitTag::Meters,
        )?;
        let y_curve = curve(
            &[
                (0.5, 0.15),
                (2.0, -0.35),
                (3.6, 0.42),
                (5.4, -0.18),
                (7.2, 0.55),
            ],
            Interpolation::CubicBezier,
        )?;
        let y_track = add_track(
            &mut doc,
            Some(group),
            TrackKind::Curve(y_curve),
            "Translate Y",
            UnitTag::Meters,
        )?;
        let roll = curve(
            &[
                (0.6, -0.04),
                (2.2, 0.48),
                (3.9, -0.10),
                (5.6, 0.70),
                (7.5, 0.18),
            ],
            Interpolation::Easing(EasingSpec {
                kind: EasingKind::Sine,
                dir: EasingDir::InOut,
            }),
        )?;
        let z_track = add_track(
            &mut doc,
            Some(group),
            TrackKind::Curve(roll),
            "Camera roll",
            UnitTag::Radians,
        )?;
        doc.add_channel_group(ChannelGroup::Vec3([x, y_track, z_track]))?;

        // 2. ColorRgba group with an HDR key (R = 1.65) -> gradient ramp strip + HDR tick
        let color_group = add_track(
            &mut doc,
            None,
            TrackKind::Group,
            "Key Light Color",
            UnitTag::Unitless,
        )?;
        let cr = add_track(
            &mut doc,
            Some(color_group),
            TrackKind::Curve(curve(
                &[(0.4, 0.18), (2.8, 1.65), (5.5, 0.32), (7.6, 0.92)],
                Interpolation::Linear,
            )?),
            "Light R",
            UnitTag::Normalized01,
        )?;
        let cg = add_track(
            &mut doc,
            Some(color_group),
            TrackKind::Curve(curve(
                &[(0.4, 0.42), (2.8, 0.72), (5.5, 0.85), (7.6, 0.48)],
                Interpolation::Linear,
            )?),
            "Light G",
            UnitTag::Normalized01,
        )?;
        let cb = add_track(
            &mut doc,
            Some(color_group),
            TrackKind::Curve(curve(
                &[(0.4, 0.95), (2.8, 0.25), (5.5, 0.76), (7.6, 0.30)],
                Interpolation::Linear,
            )?),
            "Light B",
            UnitTag::Normalized01,
        )?;
        let ca = add_track(
            &mut doc,
            Some(color_group),
            TrackKind::Curve(curve(
                &[(0.4, 1.0), (2.8, 1.0), (5.5, 0.85), (7.6, 1.0)],
                Interpolation::Linear,
            )?),
            "Light A",
            UnitTag::Normalized01,
        )?;
        doc.add_channel_group(ChannelGroup::ColorRgba([cr, cg, cb, ca]))?;

        // 3. DiscreteTrack (Enum) with PayloadMetaTable labels & colors
        let mut states = DiscreteTrack::default();
        states.set_kind(DiscreteKind::Enum);
        states.insert_key(seconds(0.25), PayloadId(1))?;
        states.insert_key(seconds(2.10), PayloadId(2))?;
        states.insert_key(seconds(4.40), PayloadId(3))?;
        states.insert_key(seconds(6.15), PayloadId(4))?;
        let state_track = add_track(
            &mut doc,
            None,
            TrackKind::Discrete(states),
            "Actor State",
            UnitTag::Unitless,
        )?;
        for (pid, label, token) in [
            (1, "Idle", 0),
            (2, "Sprint", 1),
            (3, "Vault", 2),
            (4, "Recover", 3),
        ] {
            doc.upsert_payload_meta(
                PayloadMetaKey::Track(state_track, PayloadId(pid)),
                PayloadMeta {
                    label: label.into(),
                    color_token: token,
                },
            )?;
        }

        // 4. QuatTrack with deliberate opposite-hemisphere ±q seam
        let mut head_quat = QuatTrack::default();
        let half_45 = (std::f64::consts::FRAC_PI_4 * 0.5).sin();
        let cos_45 = (std::f64::consts::FRAC_PI_4 * 0.5).cos();
        head_quat.insert_key(seconds(0.5), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)?;
        head_quat.insert_key(seconds(2.6), [0.0, half_45, 0.0, cos_45], QuatInterp::Slerp)?;
        // Opposite hemisphere (-q) triggers ±q seam badge in Graph Editor
        head_quat.insert_key(
            seconds(4.8),
            [0.0, -half_45, 0.0, -cos_45],
            QuatInterp::CubicHermite,
        )?;
        head_quat.insert_key(seconds(7.1), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)?;
        add_track(
            &mut doc,
            None,
            TrackKind::Quat(head_quat),
            "Head Rotation",
            UnitTag::Unitless,
        )?;

        // 5. NLE ClipTracks (placed above dense mocap so crossfades & waveforms are visible above fold)
        let warp_curve = curve(
            &[
                (0.0, 0.0),
                (0.85, 0.45 * FLICKS_PER_SECOND as f64),
                (1.65, 1.65 * FLICKS_PER_SECOND as f64),
            ],
            Interpolation::CubicBezier,
        )?;
        let takes = add_track(
            &mut doc,
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            "Action takes",
            UnitTag::Unitless,
        )?;
        let left = doc.add_clip(
            takes,
            Clip::new(
                range(0.35, 3.15)?,
                seconds(1.0),
                FrameRate::FPS_24,
                PayloadId(101),
            )?,
        )?;
        let right = doc.add_clip(
            takes,
            Clip::new(
                range(2.75, 2.85)?,
                seconds(3.0),
                FrameRate::FPS_24,
                PayloadId(102),
            )?,
        )?;
        let audio = add_track(
            &mut doc,
            None,
            TrackKind::Clip(ClipTrack::default()),
            "Audio bed",
            UnitTag::Unitless,
        )?;
        let mut loop_clip = Clip::new(
            range(0.15, 7.55)?,
            seconds(0.3),
            FrameRate::FPS_24,
            PayloadId(201),
        )?;
        loop_clip.available_range = Some(range(0.0, 1.65)?);
        loop_clip.loop_mode = ClipLoopMode::PingPong;
        loop_clip.set_legacy_fades(seconds(0.55), seconds(0.85))?;
        let audio_clip = doc.add_clip(audio, loop_clip)?;
        doc.add_link_group(&[left, audio_clip])?;

        let subseq_track = add_track(
            &mut doc,
            None,
            TrackKind::Clip(ClipTrack::default()),
            "SubSequences",
            UnitTag::Unitless,
        )?;
        let subseq_clip = doc.add_clip(
            subseq_track,
            Clip::new(
                range(1.2, 2.4)?,
                seconds(0.0),
                FrameRate::FPS_24,
                SUBSEQ_PAYLOAD,
            )?,
        )?;

        // 6. 100,000-key Mocap curve + Wave modifier + Constant gate + TimeWarp curve track
        let mut mocap = CurveTrack::default();
        for i in 0..100_000_i64 {
            let tick = Tick(i * (8 * FLICKS_PER_SECOND / 100_000));
            let value = -0.53 + 0.23 * (i as f64 * 0.0041).sin() + 0.045 * (i as f64 * 0.29).sin();
            mocap.insert_key(CurveKey::new(
                tick,
                value,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    tangent_mode: TangentMode::Free,
                    ..KeyTangent::default()
                },
            ))?;
        }
        add_track(
            &mut doc,
            None,
            TrackKind::Curve(mocap),
            "Mocap spine",
            UnitTag::Radians,
        )?;
        let mut wave = curve(
            &[
                (0.0, 0.1),
                (2.0, -0.1),
                (4.25, 0.15),
                (6.2, -0.04),
                (8.0, 0.12),
            ],
            Interpolation::Linear,
        )?;
        wave.add_modifier(CurveModifier::Wave {
            shape: WaveShape::Sine,
            blend: WaveBlend::Additive,
            period_ticks: FLICKS_PER_SECOND as f64 * 0.65,
            amplitude: 0.12,
            phase: 0.0,
            offset: 0.0,
            range: None,
        })?;
        add_track(
            &mut doc,
            None,
            TrackKind::Curve(wave),
            "Wave modulation",
            UnitTag::Normalized01,
        )?;
        let gate = curve(
            &[(0.0, -0.95), (2.8, -0.80), (5.1, -0.95), (7.6, -0.85)],
            Interpolation::Constant,
        )?;
        add_track(
            &mut doc,
            None,
            TrackKind::Curve(gate),
            "Playback gate",
            UnitTag::Unitless,
        )?;
        let warp_track = add_track(
            &mut doc,
            None,
            TrackKind::Curve(warp_curve),
            "Take 03 TimeWarp",
            UnitTag::Unitless,
        )?;
        let mut warped_clip = Clip::new(
            range(5.85, 1.65)?,
            seconds(0.0),
            FrameRate::FPS_24,
            PayloadId(103),
        )?;
        warped_clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_track));
        doc.add_clip(takes, warped_clip)?;

        // 7. Ruler-Pinned Range Markers (`TrackFlags::RULER_PINNED`)
        let markers = add_track(
            &mut doc,
            None,
            TrackKind::Marker(MarkerTrack::default()),
            "Sections",
            UnitTag::Unitless,
        )?;
        let mut mprops = doc.track(markers).unwrap().properties().clone();
        mprops.flags.set(TrackFlags::RULER_PINNED, true);
        doc.set_track_properties(markers, mprops)?;
        for (time, duration, name, payload, color_token) in [
            (0.4, 2.4, "Act I: Intro", 301, 2),
            (3.0, 2.6, "Act II: Chase", 302, 4),
            (5.9, 1.8, "Act III: Finale", 303, 1),
        ] {
            let mut m = Marker::new(range(time, duration)?, PayloadId(payload), name.into());
            m.color_token = color_token;
            doc.add_marker(markers, m)?;
        }

        let viewport = Viewport2D {
            time_spanned: 8.0 * FLICKS_PER_SECOND as f64,
            value_min: -1.25,
            value_max: 1.75,
            ruler_mode: RulerMode::Musical,
            extrapolation_visibility: ExtrapolationVisibility::NonHoldOnly,
            mode: ViewMode::Split {
                split_ratio: 0.56,
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let mut sequence = SequenceWorkspace::with_name(doc, "Master Sequence", viewport)?;
        let child_doc = build_subsequence_doc()?;
        let child_vp = Viewport2D {
            time_spanned: 3.0 * FLICKS_PER_SECOND as f64,
            value_min: -0.2,
            value_max: 1.2,
            ruler_mode: RulerMode::Frames,
            mode: ViewMode::Split {
                split_ratio: 0.50,
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let child_id = sequence.add_document_named(child_doc, "Intro Stinger", child_vp)?;
        sequence.register_subsequence_binding(SUBSEQ_PAYLOAD, child_id);

        let pane = sequence.active_primary_pane().expect("root primary pane");
        {
            let host = sequence.active_host_mut();
            let mut ed = host.editor(pane)?;
            ed.session_mut().viewport.layout.row_height_px = 26.0;
            ed.session_mut().viewport.layout.ruler_height_px = 36.0;
            ed.toggle_collapsed(color_group)?;
            ed.session_mut().show_clip_warp_overlay = true;
            ed.seek(seconds(3.45).into());
            ed.set_work_range(Some(range(0.5, 7.0)?));
            ed.set_loop_range(Some(range(1.0, 5.8)?));
            selected_data.value = 0.58;
            let edit = dopesheet::interaction::plan_update_curve_key(
                ed.doc(),
                x,
                selected,
                selected_data,
            )?;
            ed.apply_outcome(edit, "Adjust camera pose")?;
            let edit = EditDelta::new(
                ed.doc(),
                vec![EditOp::SetCrossfadeCurve {
                    track: takes,
                    left,
                    right,
                    curve: TransitionCurve::SmoothStep,
                }],
            );
            ed.apply_edit(&edit, "Shape crossfade")?;
            selected_data.value = 0.69;
            let edit = dopesheet::interaction::plan_update_curve_key(
                ed.doc(),
                x,
                selected,
                selected_data,
            )?;
            ed.apply_outcome(edit, "Refine translation")?;
            ed.undo()?;
            ed.session_mut().selection.keys.push((x, selected));
        }

        Ok(Self {
            sequence,
            subseq_track,
            subseq_clip,
            timeline: TimelineWidget::new(),
            output: TimelineWidgetOutput::default(),
            inspector: TimelineInspector::new(),
            history: TimelineHistoryPanel::new(),
            curve_field: CurveField::new(DocId(43), CurvePreset::EaseInOut)?,
            waveform: Waveform,
        })
    }

    pub(crate) fn active_pane(&self) -> SessionId {
        self.sequence
            .active_primary_pane()
            .expect("active primary pane")
    }

    pub(crate) fn ui(&mut self, ui: &mut egui::Ui) -> PlanResult<()> {
        let breadcrumbs = BreadcrumbBarModel::from_nav_stack(self.sequence.nav_stack());
        self.timeline.set_has_breadcrumb(breadcrumbs.is_nested());
        let theme = self.timeline.config.theme;

        let mut pop_target = None;
        egui::Panel::top("studio-title").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Dopesheet Studio v0.7");
                ui.separator();
                pop_target = show_breadcrumb_bar(ui, &breadcrumbs, &theme);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.monospace("100,000 mocap keys");
                });
            });
        });
        if let Some(depth) = pop_target {
            let _ = self.sequence.pop_to_depth(depth);
        }

        let pane = self.active_pane();
        egui::Panel::right("studio-inspector")
            .resizable(false)
            .exact_size(276.0)
            .show(ui, |ui| -> PlanResult<()> {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| -> PlanResult<()> {
                        {
                            let host = self.sequence.active_host_mut();
                            self.inspector.show_pane(ui, host, pane)?;
                            ui.add_space(10.0);
                            ui.separator();
                            self.history.show_pane(ui, host, pane)?;
                        }
                        ui.add_space(10.0);
                        ui.separator();
                        ui.heading("Parameters");
                        self.curve_field.show(
                            ui,
                            "Blend response",
                            &CurveFieldConfig {
                                preview_size: [248.0, 80.0],
                                ..CurveFieldConfig::default()
                            },
                        )?;
                        Ok(())
                    })
                    .inner
            })
            .inner?;

        let drill_clip = egui::CentralPanel::default()
            .show(ui, |ui| -> PlanResult<Option<ClipId>> {
                let host = self.sequence.active_host_mut();
                self.timeline.show_pane_with_painter_into(
                    ui,
                    host,
                    pane,
                    &mut self.waveform,
                    &mut self.output,
                )?;
                Ok(self.output.drill_into_clip)
            })
            .inner?;

        if let Some(clip) = drill_clip
            && let Some(track) = self.sequence.active_host().doc().clip_owner(clip)
        {
            let _ = self.sequence.drill_into_clip(pane, track, clip);
        }
        Ok(())
    }
}

#[cfg_attr(test, allow(dead_code))]
fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let ctx = Context::default();
    TimelineTheme::dark_studio().apply_visuals(&ctx);
    let mut studio = Studio::new()?;
    let mut result = Ok(());
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 760.0))),
            ..egui::RawInput::default()
        },
        |ui| {
            result = studio.ui(ui);
        },
    );
    result?;
    output.textures_delta.clear();
    let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
    let pane = studio.active_pane();
    let snap = studio.sequence.active_host().pane(pane).unwrap().snapshot();
    println!(
        "Rendered {} clipped primitives ({} M4 strips, {} color strips, {} discrete spans, {} ruler markers, {} quat seams)",
        primitives.len(),
        snap.m4_strips.len(),
        snap.color_ramp_strips.len(),
        snap.discrete_spans.len(),
        snap.ruler_markers.len(),
        snap.quat_discontinuities.len(),
    );
    Ok(())
}
