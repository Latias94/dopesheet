use dear_imgui_rs::{Condition, Context, WindowFlags};
use dopesheet::curve::{EasingDir, EasingKind, EasingSpec, Interpolation, KeyTangent};
use dopesheet::model::{
    Clip, ClipPlacementPolicy, ClipTrack, CurveKey, CurveTrack, Marker, MarkerTrack, TimelineDoc,
    TrackKind, TrackProperties, TransitionCurve, UnitTag,
};
use dopesheet::time::ruler::RulerMode;
use dopesheet::time::{
    FLICKS_PER_SECOND, FrameRate, SmallGrouping, TempoCurve, TempoMap, TempoPoint, Tick, TickRange,
    TickReal, TimeSigChange, TimeSigMap, Timebase,
};
use dopesheet::view::{ViewMode, Viewport2D, YAxisMode};
use dopesheet::{DocId, DopesheetWorkspace, PayloadId};

use crate::{
    CurveField, CurveFieldConfig, CurvePreset, StackLabel, TimelineWidget, TimelineWidgetConfig,
    format_axis_value, format_playhead_readout, format_ruler_tick,
};

mod pro;

static IMGUI_CONTEXT: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn demo_timebase() -> Timebase {
    let tempo_map = TempoMap::try_new(
        FLICKS_PER_SECOND,
        vec![
            TempoPoint::try_new(0.0, 120.0, TempoCurve::LinearRamp).unwrap(),
            TempoPoint::try_new(8.0, 148.0, TempoCurve::Constant).unwrap(),
        ],
    )
    .unwrap();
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
            beat_grouping: Some(SmallGrouping::try_new(&[2, 2, 3]).unwrap()),
        },
    ])
    .unwrap();
    Timebase {
        ticks_per_second: FLICKS_PER_SECOND,
        frame_rate: FrameRate::try_new(30_000, 1_001).unwrap(),
        tempo_map,
        time_sig_map,
    }
}

#[test]
fn stack_label_formats_all_ruler_modes_with_zero_heap_allocations() {
    let tb = demo_timebase();
    let mut buf = StackLabel::<64>::new();
    let tick = Tick(FLICKS_PER_SECOND * 3 + FLICKS_PER_SECOND / 2);
    let real = TickReal::from_tick(tick);

    for mode in [
        RulerMode::Seconds,
        RulerMode::Frames,
        RulerMode::Smpte { drop_frame: true },
        RulerMode::Musical,
    ] {
        format_ruler_tick(&tb, mode, tick, &mut buf);
        assert_ne!(buf.as_str().len(), 0);
        format_playhead_readout(&tb, mode, real, &mut buf);
        assert_ne!(buf.as_str().len(), 0);
    }
    format_axis_value(12.5, Some(UnitTag::Degrees), &mut buf);
    assert_ne!(buf.as_str().len(), 0);

    let allocs = allocation_counter::measure(|| {
        for i in 0..32_i64 {
            let t = Tick(i * (FLICKS_PER_SECOND / 4));
            let r = TickReal::from_tick(t);
            for mode in [
                RulerMode::Seconds,
                RulerMode::Frames,
                RulerMode::Smpte { drop_frame: true },
                RulerMode::Musical,
            ] {
                format_ruler_tick(&tb, mode, t, &mut buf);
                format_playhead_readout(&tb, mode, r, &mut buf);
            }
            format_axis_value(i as f64 * 0.25, Some(UnitTag::Meters), &mut buf);
        }
    });
    assert_eq!(allocs.count_total, 0);
    assert_eq!(allocs.bytes_total, 0);
}

#[test]
fn headless_imgui_context_renders_timeline_widget_and_curve_field() {
    let mut doc = TimelineDoc::new(DocId(7));
    doc.set_timebase(demo_timebase()).unwrap();

    let group = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        group,
        TrackProperties {
            name: "Rig".into(),
            ..TrackProperties::default()
        },
    )
    .unwrap();

    let mut curve = CurveTrack::default();
    let s = FLICKS_PER_SECOND as f64;
    curve
        .insert_key(CurveKey::new(
            Tick::ZERO,
            0.0,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                out_dt: 0.4 * s,
                out_dv: 0.9,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    curve
        .insert_key(CurveKey::new(
            Tick(2 * FLICKS_PER_SECOND),
            1.0,
            KeyTangent {
                interpolation: Interpolation::Easing(EasingSpec {
                    kind: EasingKind::Back,
                    dir: EasingDir::Out,
                }),
                in_dt: -0.4 * s,
                in_dv: -0.5,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    curve
        .insert_key(CurveKey::new(
            Tick(4 * FLICKS_PER_SECOND),
            -0.25,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let curve_id = doc.add_track(Some(group), TrackKind::Curve(curve)).unwrap();
    doc.set_track_properties(
        curve_id,
        TrackProperties {
            name: "Pos.X".into(),
            unit: UnitTag::Meters,
            ..TrackProperties::default()
        },
    )
    .unwrap();

    let mut dense = CurveTrack::default();
    let step = FLICKS_PER_SECOND / 1000;
    for i in 0..5_000_i64 {
        dense
            .insert_key(CurveKey::new(
                Tick(i * step),
                (i as f64 * 0.03).sin(),
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(dense)).unwrap();

    let clip_track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(Tick::ZERO, Tick(3 * FLICKS_PER_SECOND)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let b = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(Tick(2 * FLICKS_PER_SECOND), Tick(3 * FLICKS_PER_SECOND))
                    .unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();
    let tid = doc.crossfade(clip_track, a, b).unwrap().id;
    doc.set_transition_curve(tid, TransitionCurve::SmoothStep)
        .unwrap();

    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        markers,
        Marker::new(
            TickRange::try_new(Tick(FLICKS_PER_SECOND), Tick::ZERO).unwrap(),
            PayloadId(9),
            "Cue".into(),
        ),
    )
    .unwrap();

    let viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (FLICKS_PER_SECOND * 5) as f64,
        value_min: -1.5,
        value_max: 1.5,
        canvas_px: (960.0, 520.0),
        mode: ViewMode::Split {
            split_ratio: 0.48,
            y_mode: YAxisMode::GroupedByUnit,
        },
        ..Viewport2D::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport).unwrap();
    ws.session_mut().selection.tracks.push(curve_id);
    let mut widget = TimelineWidget::new();
    let mut curve_field = CurveField::new(DocId(8), CurvePreset::EaseInOut).unwrap();

    let _context = IMGUI_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut ctx = Context::create();
    ctx.set_ini_filename(None::<String>).unwrap();
    {
        let io = ctx.io_mut();
        io.set_display_size([1280.0, 720.0]);
        io.set_delta_time(1.0 / 60.0);
    }
    {
        let legacy_atlas = ctx.font_atlas().try_claim_legacy_renderer().unwrap();
        legacy_atlas.build();
    }

    let ui = ctx.frame();
    ui.window("StudioTest")
        .position([0.0, 0.0], Condition::Always)
        .size([1280.0, 720.0], Condition::Always)
        .flags(WindowFlags::NO_DECORATION)
        .build(|| {
            widget
                .show(ui, "timeline", &mut ws, &TimelineWidgetConfig::default())
                .unwrap();
            let _ = curve_field
                .show(ui, "Falloff", &CurveFieldConfig::default())
                .unwrap();
        });
    let snapshot = ws.snapshot();
    let index = snapshot
        .visible_rows
        .iter()
        .position(|r| r.track_id == curve_id)
        .unwrap();
    assert!(snapshot.interaction.is_row_selected(index));
    let frame = ctx.render_legacy();
    let draw_data = frame.draw_data();
    assert!(draw_data.total_vtx_count() > 0);
    assert!(draw_data.total_idx_count() > 0);
}
