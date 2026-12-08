//! Flagship Dopesheet Studio showcase built on `dopesheet-imgui` + `dear-app` (WGPU).
//!
//! Run interactively:
//! `cargo run -p dopesheet-imgui --example studio`
//!
//! Capture a deterministic GPU-rendered offscreen screenshot:
//! `cargo run -p dopesheet-imgui --example studio -- --screenshot studio.png --mode split --ruler musical`

#![forbid(unsafe_code)]

use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::time::Instant;

use dear_app::{AppConfig, Theme, wgpu};
use dear_imgui_rs::{Condition, Context, StyleVar, Ui, WindowFlags};
use dear_imgui_wgpu::{FramebufferExtent, GammaMode, WgpuInitInfo, WgpuRenderer};
use dopesheet::curve::{
    CurveSmoothMode, EasingDir, EasingKind, EasingSpec, Interpolation, KeyTangent, TangentMode,
};
use dopesheet::interaction::LoopMode;
use dopesheet::model::{
    Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, Marker, MarkerTrack,
    TimelineDoc, TrackKind, TrackProperties, TransitionCurve, UnitTag,
};
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{
    FLICKS_PER_SECOND, FrameRate, SmallGrouping, TempoCurve, TempoMap, TempoPoint, Tick, TickRange,
    TickReal, TimeSigChange, TimeSigMap, Timebase,
};
use dopesheet::view::{ViewMode, Viewport2D, YAxisMode};
use dopesheet::{DocId, DopesheetWorkspace, PayloadId};
use dopesheet_imgui::{
    CurveField, CurveFieldConfig, CurvePreset, TimelineTheme, TimelineWidget, TimelineWidgetConfig,
};

struct CliOptions {
    screenshot: Option<PathBuf>,
    mode: ViewMode,
    ruler: RulerMode,
    width: u32,
    height: u32,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            screenshot: None,
            mode: ViewMode::Split {
                split_ratio: 0.48,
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
            "--mode" => {
                if let Some(mode) = args.next() {
                    opts.mode = match mode.as_str() {
                        "dopesheet" => ViewMode::DopeSheet,
                        "graph" => ViewMode::GraphEditor {
                            y_mode: YAxisMode::GroupedByUnit,
                        },
                        _ => ViewMode::Split {
                            split_ratio: 0.48,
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
        102 => Some("Shot 02 - Hero Action"),
        103 => Some("Shot 03 - 1.5x Warp"),
        201 => Some("Intro"),
        202 => Some("Tempo Ramp"),
        203 => Some("Impact Peak"),
        204 => Some("Outro"),
        _ => None,
    }
}

struct StudioState {
    workspace: DopesheetWorkspace,
    timeline: TimelineWidget,
    config: TimelineWidgetConfig,
    bloom_curve: CurveField,
    shake_curve: CurveField,
    mocap_key_count: usize,
    snapshot_bytes_last: u64,
    snapshot_allocs_last: u64,
    snapshot_us_last: f64,
    warmup_frames: u32,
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

        // 1. Hero Rig group with 3 distinct interpolation / unit channels.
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
        for (t, v, in_dt, in_dv, out_dt, out_dv) in [
            (0.0, -1.2, -0.3 * sf, 0.0, 0.65 * sf, 1.4),
            (2.2, 2.4, -0.55 * sf, 0.1, 0.55 * sf, -0.2),
            (4.8, -0.6, -0.5 * sf, -0.5, 0.6 * sf, 0.9),
            (7.5, 1.8, -0.55 * sf, 0.35, 0.45 * sf, 0.0),
            (9.6, 0.4, -0.4 * sf, 0.0, 0.3 * sf, 0.0),
        ] {
            pos_x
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
                    },
                ))
                .unwrap();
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

        let mut rot_z = CurveTrack::default();
        rot_z
            .insert_key(CurveKey::new(
                sec(0.5),
                -35.0,
                KeyTangent {
                    interpolation: Interpolation::Easing(EasingSpec {
                        kind: EasingKind::Back,
                        dir: EasingDir::Out,
                    }),
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        rot_z
            .insert_key(CurveKey::new(
                sec(3.0),
                65.0,
                KeyTangent {
                    interpolation: Interpolation::Constant,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        rot_z
            .insert_key(CurveKey::new(
                sec(5.4),
                15.0,
                KeyTangent {
                    interpolation: Interpolation::Easing(EasingSpec {
                        kind: EasingKind::Elastic,
                        dir: EasingDir::Out,
                    }),
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        rot_z
            .insert_key(CurveKey::new(
                sec(8.6),
                45.0,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        let rot_track = doc.add_track(Some(hero), TrackKind::Curve(rot_z)).unwrap();
        doc.set_track_properties(
            rot_track,
            TrackProperties {
                name: "Rot.Z".into(),
                unit: UnitTag::Degrees,
                ..TrackProperties::default()
            },
        )
        .unwrap();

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

        // 2. Dense 100,000-key mocap curve demonstrating smooth M4 octave envelopes.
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

        // 3. NLE ClipTrack with crossfade + warped clip.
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
        c3.time_warp = ClipTimeWarp::Linear(1.5);
        doc.add_clip(clip_track, c3).unwrap();

        // 4. Story Cues MarkerTrack.
        let marker_track = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.set_track_properties(
            marker_track,
            TrackProperties {
                name: "Story Cues".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();
        for (start, dur, pid, label, color) in [
            (0.2, 1.4, 201, "Intro", 0x006B_D7B5),
            (2.8, 0.0, 202, "Tempo Ramp", 0x00FF_9E3D),
            (4.8, 1.8, 203, "Impact Peak", 0x00DE_9CF1),
            (8.6, 0.0, 204, "Outro", 0x007A_AFFF),
        ] {
            let mut m = Marker::new(
                TickRange::try_new(sec(start), sec(dur)).unwrap(),
                PayloadId(pid),
                label.into(),
            );
            m.color_token = color;
            doc.add_marker(marker_track, m).unwrap();
        }

        let selected_key = doc.curve_track(pos_track).unwrap().dense_to_key()[1];
        let viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 10.0 * sf,
            value_min: -2.0,
            value_max: 3.0,
            canvas_px: (900.0, 720.0),
            mode,
            ruler_mode: ruler,
            ..Viewport2D::default()
        };
        let mut workspace = DopesheetWorkspace::from_doc(doc, viewport);
        workspace.session_mut().playback.playhead = TickReal::from_tick(sec(3.4));
        workspace.session_mut().playback.loop_mode =
            LoopMode::Range(TickRange::try_new(sec(1.0), sec(7.0)).unwrap());
        workspace
            .session_mut()
            .selection
            .keys
            .push((pos_track, selected_key));
        workspace.session_mut().selection.tracks.push(pos_track);
        workspace.session_mut().retime_cage_enabled = false;

        let config = TimelineWidgetConfig {
            theme: TimelineTheme::dark_studio(),
            track_header_width: 224.0,
            loop_range: Some(TickRange::try_new(sec(1.0), sec(7.0)).unwrap()),
            payload_label: Some(payload_label),
        };

        Self {
            workspace,
            timeline: TimelineWidget::new(),
            config,
            bloom_curve: CurveField::new(DocId(2), CurvePreset::EaseInOut).unwrap(),
            shake_curve: CurveField::new(DocId(3), CurvePreset::Overshoot).unwrap(),
            mocap_key_count,
            snapshot_bytes_last: 0,
            snapshot_allocs_last: 0,
            snapshot_us_last: 0.0,
            warmup_frames: 0,
        }
    }

    fn draw_ui(&mut self, ui: &Ui) {
        let display = ui.io().display_size();
        let _pad = ui.push_style_var(StyleVar::WindowPadding([10.0, 10.0]));
        let _rounding = ui.push_style_var(StyleVar::WindowRounding(0.0));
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
                let inspector_w = 276.0_f32.min(avail[0] * 0.30).max(200.0);
                let timeline_w = (avail[0] - inspector_w - 10.0).max(320.0);

                ui.child_window("##TimelinePane")
                    .size([timeline_w, avail[1]])
                    .build(ui, || {
                        let _ = self.timeline.show(
                            ui,
                            "main_timeline",
                            &mut self.workspace,
                            &self.config,
                        );
                    });

                // Measure warm steady-state snapshot rebuild after first two layout frames.
                self.warmup_frames = self.warmup_frames.saturating_add(1);
                if self.warmup_frames >= 3 {
                    let t0 = Instant::now();
                    let allocs = allocation_counter::measure(|| {
                        let _ = self.workspace.rebuild_snapshot();
                    });
                    self.snapshot_us_last = t0.elapsed().as_secs_f64() * 1_000_000.0;
                    self.snapshot_bytes_last = allocs.bytes_total;
                    self.snapshot_allocs_last = allocs.count_total;
                }

                ui.same_line_with_spacing(0.0, 10.0);

                ui.child_window("##InspectorPane")
                    .size([inspector_w, avail[1]])
                    .border(true)
                    .build(ui, || {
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

        ui.text_colored(accent, "DOPESHEET STUDIO");
        ui.text_colored(muted, "no_std Core + Dear ImGui WGPU");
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
        let snap = self.workspace.snapshot();
        ui.text_colored(
            muted,
            format!(
                "Primitives:     {} segs, {} M4 strips",
                snap.curve_segments.len(),
                snap.m4_strips.len()
            ),
        );
        ui.text_colored(
            muted,
            format!(
                "Clips / Xfades: {} / {}  (Markers: {})",
                snap.clips.len(),
                snap.crossfades.len(),
                snap.markers.len()
            ),
        );
        ui.separator();

        ui.text("Scene Overview");
        ui.text_colored(
            muted,
            format!("Dense Mocap:    {} keys", self.mocap_key_count),
        );
        ui.text_colored(muted, "TempoMap:       120 -> 148 BPM ramp");
        ui.text_colored(muted, "TimeSigMap:     4/4 -> 7/8 @ Bar 3");
        ui.text_colored(muted, "Timebase:       705.6M Flicks/s");
        ui.text_colored(
            muted,
            format!(
                "Selected Keys:  {}  (Undo: {})",
                self.workspace.session().selection.keys.len(),
                if self.workspace.can_undo() {
                    "yes"
                } else {
                    "no"
                }
            ),
        );
        ui.separator();

        ui.text("Inline CurveField Widgets");
        ui.text_colored(muted, "Click preview to open curve popup:");
        let field_cfg = CurveFieldConfig {
            preview_size: [inner_w.max(120.0), 68.0],
            editor_size: [420.0, 240.0],
            theme,
        };
        let _ = self.bloom_curve.show(ui, "Bloom Falloff", &field_cfg);
        ui.spacing();
        let _ = self.shake_curve.show(ui, "Camera Shake", &field_cfg);
        ui.separator();

        ui.text("Controls");
        ui.text_colored(muted, "Wheel: Zoom X | Shift+Wheel: Y");
        ui.text_colored(muted, "Middle Drag: Pan | LMB: Edit/Box");
        ui.text_colored(muted, "Alt+Drag Clip: Ripple | Space: Play");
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

    // Run 4 frames so layout, lazy M4 envelope caches, and steady-state 0-B telemetry stabilize.
    for _ in 0..4 {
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
        window_title: "Dopesheet Studio - Pure-Rust Timeline Engine".to_owned(),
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
