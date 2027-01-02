#![allow(clippy::float_cmp)] // Exact authored values and shared media endpoints.

use std::collections::{HashMap, HashSet};

use dopesheet::curve::{Interpolation, KeyTangent, TangentMode};
use dopesheet::interaction::HitTarget;
use dopesheet::model::{
    Clip, ClipLoopMode, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, TimelineDoc, TrackFlags,
    TrackKind, TrackProperties,
};
use dopesheet::nle::{RipplePreviewMode, SpanningClipPolicy};
use dopesheet::time::ruler::RulerMode;
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::view::{
    TrackFilter, ViewMode, Viewport2D, VisibleClip, VisibleClipMediaSegment, YAxisMode,
};
use dopesheet::{
    ClipId, CoreError, DocId, DopesheetWorkspace, FLICKS_PER_SECOND, FrameRate, KeyId,
    MultiViewHost, PayloadId, ScalarCurveRef, Tick, TickRange, TickReal, TrackId,
};
use egui::epaint::{ClippedPrimitive, ClippedShape, ImageData, Primitive, Vertex};
use egui::{
    Color32, Context, Event, FullOutput, Key, Modifiers, MouseWheelSource, MouseWheelUnit, Painter,
    PointerButton, Pos2, RawInput, Rect, Shape, TextureId, TouchPhase, Ui, Vec2, pos2, vec2,
};

use crate::{
    ClipContentPainter, ContextAction, CurveField, CurveFieldConfig, CurvePreset,
    TimelineHistoryPanel, TimelineInspector, TimelineTheme, TimelineWidget, TimelineWidgetOutput,
};

#[path = "../examples/egui_studio.rs"]
mod studio_example;

#[path = "tests/audit.rs"]
mod audit;
mod v08;
mod wave4;
mod wave5;

struct Headless {
    ctx: Context,
    time: f64,
    size: Vec2,
}

impl Headless {
    fn new(size: Vec2) -> Self {
        let ctx = Context::default();
        TimelineTheme::dark_studio().apply_visuals(&ctx);
        Self {
            ctx,
            time: 0.0,
            size,
        }
    }

    fn frame_raw(
        &mut self,
        mut events: Vec<Event>,
        modifiers: Modifiers,
        run: impl FnMut(&mut Ui),
    ) -> FullOutput {
        self.time += 1.0 / 60.0;
        events.insert(0, Event::ModifiersChanged(modifiers));
        self.ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                events,
                focused: true,
                ..RawInput::default()
            },
            run,
        )
    }

    fn frame(
        &mut self,
        events: Vec<Event>,
        modifiers: Modifiers,
        run: impl FnMut(&mut Ui),
    ) -> FullOutput {
        let mut output = self.frame_raw(events, modifiers, run);
        output.textures_delta.clear();
        output
    }

    fn panel(
        &mut self,
        events: Vec<Event>,
        modifiers: Modifiers,
        mut show: impl FnMut(&mut Ui),
    ) -> FullOutput {
        self.frame(events, modifiers, |ui| {
            egui::CentralPanel::default().show(ui, |ui| show(ui));
        })
    }
}

fn press(pos: Pos2, button: PointerButton, pressed: bool, modifiers: Modifiers) -> Vec<Event> {
    vec![
        Event::PointerMoved(pos),
        Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers,
        },
    ]
}

fn key_event(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn widget_frame(
    harness: &mut Headless,
    widget: &mut TimelineWidget,
    workspace: &mut DopesheetWorkspace,
    events: Vec<Event>,
    modifiers: Modifiers,
) -> (FullOutput, TimelineWidgetOutput) {
    let mut out = TimelineWidgetOutput::default();
    let frame = harness.panel(events, modifiers, |ui| {
        out = widget.show(ui, workspace).unwrap();
    });
    (frame, out)
}

fn text_rect(output: &FullOutput, label: &str) -> Rect {
    fn search(shape: &Shape, label: &str) -> Option<Rect> {
        match shape {
            Shape::Text(text) if text.galley.text() == label => {
                Some(text.galley.rect.translate(text.pos.to_vec2()))
            }
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| search(shape, label)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|ClippedShape { shape, .. }| search(shape, label))
        .unwrap_or_else(|| panic!("missing text {label:?}"))
}

fn test_curve(
    doc: &mut TimelineDoc,
    parent: Option<TrackId>,
    name: &str,
    samples: &[(i64, f64)],
) -> (TrackId, Vec<KeyId>) {
    let mut curve = CurveTrack::default();
    let keys = samples
        .iter()
        .map(|&(tick, value)| {
            curve
                .insert_key(CurveKey::new(
                    Tick(tick),
                    value,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        tangent_mode: TangentMode::Free,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap()
        })
        .collect();
    let track = doc.add_track(parent, TrackKind::Curve(curve)).unwrap();
    doc.set_track_properties(
        track,
        TrackProperties {
            name: name.into(),
            ..TrackProperties::default()
        },
    )
    .unwrap();
    (track, keys)
}

fn viewport() -> Viewport2D {
    Viewport2D {
        time_spanned: 1000.0,
        canvas_px: (1000.0, 400.0),
        ..Viewport2D::default()
    }
}

fn key_point(workspace: &DopesheetWorkspace, canvas: Rect, track: TrackId, id: KeyId) -> Pos2 {
    let marker = workspace
        .snapshot()
        .dopesheet_keys
        .iter()
        .find(|key| key.track_id == track && key.key_id == id)
        .unwrap();
    canvas.min + vec2(marker.x_px, marker.row_y_px)
}

#[test]
fn filtered_rows_drive_click_and_marquee_hit_testing() {
    let mut doc = TimelineDoc::new(DocId(1));
    let (hidden, _) = test_curve(&mut doc, None, "Unrelated", &[(200, 0.0), (600, 1.0)]);
    let (a, a_keys) = test_curve(&mut doc, None, "Picked A", &[(200, 0.0), (600, 1.0)]);
    let (b, b_keys) = test_curve(&mut doc, None, "Picked B", &[(200, 2.0), (600, 3.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.set_track_filter(TrackFilter {
        name_query: "picked".into(),
        animated_only: true,
        selected_only: false,
        ..TrackFilter::default()
    })
    .unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960.0, 430.0));
    let (frame, output) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(
        ws.snapshot()
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>(),
        [a, b]
    );
    text_rect(&frame, "Picked A");
    text_rect(&frame, "Picked B");
    let canvas = output.canvas_rect.unwrap();
    let hit = key_point(&ws, canvas, b, b_keys[0]);
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(hit, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert_eq!(ws.session().selection.keys, [(b, b_keys[0])]);
    let rows = &ws.snapshot().visible_rows;
    let from = canvas.min + vec2(canvas.width() * 0.10, rows[0].row_y_px + 1.0);
    let to = canvas.min
        + vec2(
            canvas.width() * 0.78,
            rows[1].row_y_px + rows[1].height_px - 1.0,
        );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(from, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(to)],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(to, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(ws.session().selection.keys.contains(&(a, a_keys[0])));
    assert!(ws.session().selection.keys.contains(&(b, b_keys[1])));
    assert!(
        ws.session()
            .selection
            .keys
            .iter()
            .all(|&(track, _)| track != hidden)
    );
}

#[test]
fn linked_header_click_and_profile_scaled_wheel() {
    let mut doc = TimelineDoc::new(DocId(10));
    let (track, _) = test_curve(&mut doc, None, "Clicked", &[(100, 0.0)]);
    for _ in 0..30 {
        doc.add_track(None, TrackKind::Group).unwrap();
    }
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let [a, b] = core::array::from_fn(|_| host.create_pane(viewport()).unwrap());
    for pane in [a, b] {
        host.set_pane_link(
            pane,
            Some(dopesheet::LinkGroupId::from_raw(1, 1)),
            dopesheet::PaneLinkPolicy::SELECTION,
        )
        .unwrap();
    }
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960., 430.));
    let mut render = |host: &mut MultiViewHost, events| {
        harness.panel(events, Modifiers::NONE, |ui| {
            widget.show_pane(ui, host, a).unwrap();
        })
    };
    let point = text_rect(&render(&mut host, vec![]), "Clicked").center();
    for down in [true, false] {
        render(
            &mut host,
            press(point, PointerButton::Primary, down, Modifiers::NONE),
        );
    }
    assert_eq!(host.pane(b).unwrap().session().selection.tracks, [track]);
    for (scale, expected) in [(0., 0.), (0.5, 20.)] {
        host.pane_mut(a)
            .unwrap()
            .session_mut()
            .profile
            .wheel_pan_px_per_line = scale;
        render(
            &mut host,
            vec![
                Event::PointerMoved(point),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: vec2(0., -1.),
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Wheel,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            host.pane(a).unwrap().session().viewport.scroll_y_px,
            expected
        );
    }
}

#[test]
fn wheel_uses_the_same_pane_rules_as_the_core() {
    let mut doc = TimelineDoc::new(DocId(10));
    for index in 0..16 {
        test_curve(&mut doc, None, &format!("Channel {index}"), &[(100, 0.0)]);
    }
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ..viewport()
        },
    )
    .unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960.0, 430.0));
    let (_, output) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = output.canvas_rect.unwrap();
    let panes = ws.session().viewport.pane_y_ranges();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::NONE
    };
    let (top, bottom) = panes.dopesheet.unwrap();
    let row = canvas.min + vec2(300.0, top.midpoint(bottom));
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![
            Event::PointerMoved(row),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0.0, -40.0),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Wheel,
                modifiers: alt,
            },
        ],
        alt,
    );
    assert_eq!(ws.session().viewport.scroll_y_px, 40.0);

    let before = ws.session().viewport;
    let (top, bottom) = panes.graph.unwrap();
    let graph = canvas.min + vec2(300.0, top.midpoint(bottom));
    let alt_shift = Modifiers { shift: true, ..alt };
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![
            Event::PointerMoved(graph),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0.0, 40.0),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Wheel,
                modifiers: alt_shift,
            },
        ],
        alt_shift,
    );
    let after = ws.session().viewport;
    assert!(after.value_max - after.value_min < before.value_max - before.value_min);
    assert_eq!(after.time_min, before.time_min);
    assert_eq!(after.time_spanned, before.time_spanned);
    assert_eq!(after.scroll_y_px, before.scroll_y_px);
}

#[test]
fn drop_frame_ruler_requires_a_compatible_timebase() {
    let mut ws = DopesheetWorkspace::new(
        DocId(11),
        Viewport2D {
            ruler_mode: RulerMode::Smpte { drop_frame: true },
            ..Viewport2D::default()
        },
    );
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960.0, 430.0));
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(
        ws.session().viewport.ruler_mode,
        RulerMode::Smpte { drop_frame: false }
    );
    text_rect(&frame, "00:00:00:00");

    let mut timebase = ws.doc().timebase().clone();
    timebase.frame_rate = FrameRate::NTSC_29_97;
    ws.doc_mut().set_timebase(timebase).unwrap();
    ws.session_mut().viewport.ruler_mode = RulerMode::Smpte { drop_frame: true };
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(
        ws.session().viewport.ruler_mode,
        RulerMode::Smpte { drop_frame: true }
    );
    text_rect(&frame, "00:00:00;00");
}

fn inspector_frame(
    harness: &mut Headless,
    inspector: &mut TimelineInspector,
    ws: &mut DopesheetWorkspace,
    events: Vec<Event>,
    modifiers: Modifiers,
) -> FullOutput {
    harness.panel(events, modifiers, |ui| {
        inspector.show(ui, ws).unwrap();
    })
}

fn edit_text(
    harness: &mut Headless,
    inspector: &mut TimelineInspector,
    ws: &mut DopesheetWorkspace,
    pos: Pos2,
    pieces: &[&str],
) {
    for down in [true, false] {
        inspector_frame(
            harness,
            inspector,
            ws,
            press(pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let command = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    inspector_frame(
        harness,
        inspector,
        ws,
        vec![key_event(Key::A, command)],
        command,
    );
    for &piece in pieces {
        inspector_frame(
            harness,
            inspector,
            ws,
            vec![Event::Text(piece.into())],
            Modifiers::NONE,
        );
    }
}

#[test]
fn inspector_value_activation_preserves_subframe_tick_and_coalesces_undo() {
    let mut doc = TimelineDoc::new(DocId(2));
    let (track, keys) = test_curve(&mut doc, None, "Scalar", &[(1, 2.25), (900, 8.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.keys.push((track, keys[0]));
    let before = ws.doc().curve_track(track).unwrap().key(keys[0]).unwrap();
    let head = ws.doc().history_head();
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(360.0, 260.0));
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "2.25").center(),
        &["3", ".75"],
    );
    assert_eq!(ws.doc().history_head(), head);
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(keys[0]),
        Some(before)
    );
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
    );
    let after = ws.doc().curve_track(track).unwrap().key(keys[0]).unwrap();
    assert_eq!(
        after,
        CurveKey {
            value: 3.75,
            ..before
        }
    );
    assert_eq!(after.tick, Tick(1));
    assert_eq!(ws.history().undo_len(), 1);
    ws.undo().unwrap();
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(keys[0]),
        Some(before)
    );
    ws.redo().unwrap();
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(keys[0]),
        Some(after)
    );

    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "3.75").center(),
        &["9"],
    );
    let head = ws.doc().history_head();
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Escape, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert_eq!(ws.doc().history_head(), head);
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(keys[0]),
        Some(after)
    );

    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "3.75").center(),
        &["8"],
    );
    edit_value(&mut ws, track, keys[0], 5.0, "External edit");
    let head = ws.doc().history_head();
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert_eq!(ws.doc().history_head(), head);
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(keys[0]),
        Some(CurveKey {
            value: 5.0,
            ..after
        })
    );
}

#[test]
fn inspector_curve_warp_requires_explicit_conversion_and_preserves_other_fields() {
    let mut doc = TimelineDoc::new(DocId(3));
    let (warp, _) = test_curve(&mut doc, None, "Source map", &[(0, 0.0), (400, 300.0)]);
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(17), Tick(400)).unwrap(),
        Tick(9),
        FrameRate::FPS_24,
        PayloadId(7),
    )
    .unwrap();
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    clip.set_legacy_fades(Tick(11), Tick(13)).unwrap();
    let id = doc.add_clip(track, clip).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.clips.push(id);
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(360.0, 420.0));
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    text_rect(&frame, "Source map");
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "9").center(),
        &["23"],
    );
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert_eq!(ws.doc().clip(id).unwrap().source_in, Tick(23));
    assert_eq!(
        ws.doc().clip(id).unwrap().time_warp,
        ClipTimeWarp::Curve(ScalarCurveRef(warp))
    );
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let convert = text_rect(&frame, "Convert to linear (1x)").center();
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(convert, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let clip = ws.doc().clip(id).unwrap();
    assert_eq!(clip.time_warp, ClipTimeWarp::Linear(1.0));
    assert_eq!(
        (
            clip.start,
            clip.duration,
            clip.source_in,
            clip.fade_in_duration(),
            clip.fade_out_duration()
        ),
        (Tick(17), Tick(400), Tick(23), Tick(11), Tick(13))
    );
    assert_eq!(ws.history().undo_len(), 2);
    ws.undo().unwrap();
    assert_eq!(
        ws.doc().clip(id).unwrap().time_warp,
        ClipTimeWarp::Curve(ScalarCurveRef(warp))
    );
}

#[test]
fn context_menu_uses_right_clicked_key_and_rejects_stale_or_locked_target() {
    let mut doc = TimelineDoc::new(DocId(4));
    let parent = doc.add_track(None, TrackKind::Group).unwrap();
    let (track, keys) = test_curve(&mut doc, Some(parent), "Curve", &[(200, 1.0), (600, 2.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.keys.push((track, keys[0]));
    let a = ws.doc().curve_track(track).unwrap().key(keys[0]).unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(940.0, 460.0));
    let (_, output) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = output.canvas_rect.unwrap();
    let point = key_point(&ws, canvas, track, keys[1]);
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(point, PointerButton::Secondary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert!(
        matches!(widget.context_menu().hit(), Some(HitTarget::Key { track: t, keys: hit }) if t == track && hit.primary == keys[1])
    );
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let submenu = text_rect(&frame, "Interpolation").center();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(submenu)],
        Modifiers::NONE,
    );
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let constant = text_rect(&frame, "Constant").center();
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(constant, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert_eq!(ws.session().selection.keys, [(track, keys[0])]);
    let curve = ws.doc().curve_track(track).unwrap();
    assert_eq!(curve.key(keys[0]), Some(a));
    assert_eq!(
        curve.key(keys[1]).unwrap().tangent.interpolation,
        Interpolation::Constant
    );
    assert!(widget.context_menu().hit().is_none());
    let local = point - canvas.min;
    let mut menu = crate::ContextMenuState::new();
    menu.lock_target(ws.doc(), ws.session(), (local.x, local.y))
        .unwrap();
    let mut properties = ws.doc().track(parent).unwrap().properties().clone();
    properties.flags.set(TrackFlags::LOCKED, true);
    let delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::SetTrackProperties {
            track: parent,
            properties,
        }],
    );
    ws.apply_edit(&delta, "Lock group").unwrap();
    assert!(matches!(
        menu.execute(&mut ws, ContextAction::Interpolation(Interpolation::Linear)),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    menu.lock_target(ws.doc(), ws.session(), (local.x, local.y))
        .unwrap();
    let head = ws.doc().history_head();
    assert!(matches!(
        menu.execute(&mut ws, ContextAction::Interpolation(Interpolation::Linear)),
        Err(CoreError::LockedTrack(id)) if id==parent
    ));
    assert_eq!(ws.doc().history_head(), head);
}

#[test]
fn outliner_sibling_drag_reorders_snapshot_and_round_trips_history() {
    let mut doc = TimelineDoc::new(DocId(5));
    let parent = doc.add_track(None, TrackKind::Group).unwrap();
    let (a, _) = test_curve(&mut doc, Some(parent), "First", &[(200, 1.0)]);
    let (b, _) = test_curve(&mut doc, Some(parent), "Second", &[(400, 2.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(920.0, 420.0));
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let from = text_rect(&frame, "Second").center();
    let to = text_rect(&frame, "First").center() - vec2(0.0, 5.0);
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(from, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(to)],
        Modifiers::NONE,
    );
    let (frame, moved) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(to, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(moved.committed.as_ref(), ws.last_commit());
    assert_eq!(moved.committed.unwrap().label, "Move track");
    assert_eq!(ws.doc().track(parent).unwrap().children(), &[b, a]);
    assert_eq!(
        ws.snapshot()
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>(),
        [parent, b, a]
    );
    assert_eq!(ws.history().undo_len(), 1);
    let undo = text_rect(&frame, "Undo").center();
    let (_, idle) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert!(idle.committed.is_none());
    for down in [true, false] {
        let (_, out) = widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(undo, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
        if !down {
            assert_eq!(out.committed.unwrap().kind, dopesheet::CommitKind::Undo);
        }
    }
    assert_eq!(
        ws.snapshot()
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>(),
        [parent, a, b]
    );
    ws.redo().unwrap();
    widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(
        ws.snapshot()
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>(),
        [parent, b, a]
    );
}

fn edit_value(ws: &mut DopesheetWorkspace, track: TrackId, id: KeyId, value: f64, label: &str) {
    let mut key = ws.doc().curve_track(track).unwrap().key(id).unwrap();
    key.value = value;
    let delta = EditDelta::new(ws.doc(), vec![EditOp::UpdateCurveKey { track, id, key }]);
    ws.apply_edit(&delta, label).unwrap();
}

#[test]
fn history_panel_rejects_evicted_positions_at_same_head() {
    let mut doc = TimelineDoc::new(DocId(6));
    let (track, keys) = test_curve(&mut doc, None, "Curve", &[(200, 1.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    edit_value(&mut ws, track, keys[0], 2.0, "First edit");
    edit_value(&mut ws, track, keys[0], 3.0, "Second edit");
    let mut panel = TimelineHistoryPanel::new();
    Headless::new(vec2(340., 300.)).panel(vec![], Modifiers::NONE, |ui| {
        panel.show(ui, &mut ws).unwrap();
    });
    let head = ws.stamp();
    ws.set_history_limits(dopesheet::HistoryLimits {
        max_entries: 1,
        ..Default::default()
    });
    assert!(panel.jump_to(&mut ws, 0).is_err());
    assert_eq!(ws.stamp(), head);
}

#[test]
fn history_panel_click_jumps_and_deferred_stale_click_is_rejected() {
    let mut doc = TimelineDoc::new(DocId(6));
    let (track, keys) = test_curve(&mut doc, None, "Curve", &[(200, 1.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    edit_value(&mut ws, track, keys[0], 2.0, "First edit");
    edit_value(&mut ws, track, keys[0], 3.0, "Second edit");
    let mut history = TimelineHistoryPanel::new();
    let mut harness = Headless::new(vec2(340.0, 300.0));
    let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
        history.show(ui, &mut ws).unwrap();
    });
    let first = text_rect(&frame, "First edit").center();
    for down in [true, false] {
        harness.panel(
            press(first, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                history.show(ui, &mut ws).unwrap();
            },
        );
    }
    assert_eq!(ws.history().current_position(), 1);
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(keys[0])
            .unwrap()
            .value,
        2.0
    );
    let head = ws.doc().history_head();
    assert!(matches!(
        history.jump_to(&mut ws, 0),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert_eq!(ws.doc().history_head(), head);
    let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
        history.show(ui, &mut ws).unwrap();
    });
    let redo = text_rect(&frame, "Second edit").center();
    for down in [true, false] {
        harness.panel(
            press(redo, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                history.show(ui, &mut ws).unwrap();
            },
        );
    }
    assert_eq!(ws.history().current_position(), 2);
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(keys[0])
            .unwrap()
            .value,
        3.0
    );

    for change_before_press in [true, false] {
        let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
            history.show(ui, &mut ws).unwrap();
        });
        let first = text_rect(&frame, "First edit").center();
        if change_before_press {
            edit_value(&mut ws, track, keys[0], 4.0, "Edit after render");
        }
        harness.panel(
            press(first, PointerButton::Primary, true, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                history.show(ui, &mut ws).unwrap();
            },
        );
        if !change_before_press {
            edit_value(&mut ws, track, keys[0], 5.0, "Edit after press");
        }
        let head = ws.doc().history_head();
        let position = ws.history().current_position();
        let mut result = Ok(false);
        harness.panel(
            press(first, PointerButton::Primary, false, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                result = history.show(ui, &mut ws);
            },
        );
        assert!(matches!(result, Err(CoreError::HistoryHeadMismatch { .. })));
        assert_eq!(ws.doc().history_head(), head);
        assert_eq!(ws.history().current_position(), position);
    }
}

#[test]
fn single_view_steps_playback_once_across_egui_layout_passes() {
    let mut ws = DopesheetWorkspace::new(DocId(12), Viewport2D::default());
    ws.editor().play();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(940.0, 450.0));
    let mut passes = 0;
    let mut expected = TickReal::ZERO;
    let mut interval = None;
    let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
        if passes == 0 {
            let dt = f64::from(ui.input(|input| input.stable_dt));
            expected = TickReal::try_from_f64(dt * FLICKS_PER_SECOND as f64).unwrap();
        }
        let output = widget.show(ui, &mut ws).unwrap();
        assert_eq!(ws.session().playback().playhead(), expected);
        assert!(output.needs_tick);
        if passes == 0 {
            interval = output.playback_interval;
            assert_eq!(interval.unwrap().delta, expected);
            ui.ctx().request_discard("Exercise a second layout pass");
        } else {
            assert_eq!(output.playback_interval, interval);
        }
        passes += 1;
    });
    assert_eq!(passes, 2);
    assert_eq!(frame.platform_output.num_completed_passes, 2);
    assert!(expected > TickReal::ZERO);
}

#[test]
fn two_controlled_panes_render_one_host_playback_step() {
    let mut doc = TimelineDoc::new(DocId(7));
    test_curve(
        &mut doc,
        None,
        "Camera",
        &[(0, 0.0), (4 * FLICKS_PER_SECOND, 1.0)],
    );
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let mut playback = host.playback();
    playback.play();
    host.set_playback(playback);
    let a = host.create_pane(Viewport2D::default()).unwrap();
    let b = host
        .create_pane(Viewport2D {
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        })
        .unwrap();
    let mut first = TimelineWidget::new();
    let mut second = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1280.0, 500.0));
    host.step_playback(0.125).unwrap();
    let expected = Tick(FLICKS_PER_SECOND / 8).into();
    let mut output = [
        TimelineWidgetOutput::default(),
        TimelineWidgetOutput::default(),
    ];
    harness.panel(vec![], Modifiers::NONE, |ui| {
        ui.columns(2, |columns| {
            output[0] = first.show_pane(&mut columns[0], &mut host, a).unwrap();
            output[1] = second.show_pane(&mut columns[1], &mut host, b).unwrap();
        });
    });
    assert_eq!(host.playback().playhead(), expected);
    let a = host.pane(a).unwrap();
    let b = host.pane(b).unwrap();
    assert_eq!(a.session().playback().playhead(), expected);
    assert_eq!(b.session().playback().playhead(), expected);
    assert!(a.snapshot().identity.is_some() && b.snapshot().identity.is_some());
    assert_ne!(a.snapshot().dopesheet_keys.as_slice(), []);
    assert_ne!(b.snapshot().curve_segments.as_slice(), []);
    for result in output {
        assert!(result.needs_tick && result.playback_interval.is_none());
    }
}

#[derive(Debug, Default)]
struct MediaRecorder {
    calls: Vec<(VisibleClip, Vec<VisibleClipMediaSegment>)>,
}

impl ClipContentPainter for MediaRecorder {
    fn paint_clip_content(
        &mut self,
        painter: &Painter,
        clip: &VisibleClip,
        segments: &[VisibleClipMediaSegment],
        rect: Rect,
    ) {
        // The callback receives precisely the visible media span slice and its own clip bounds.
        assert_eq!(painter.clip_rect(), rect);
        assert!((rect.width() - (clip.x1 - clip.x0)).abs() < 0.001);
        self.calls.push((*clip, segments.to_vec()));
    }
}

fn media_frame(
    harness: &mut Headless,
    widget: &mut TimelineWidget,
    ws: &mut DopesheetWorkspace,
    recorder: &mut MediaRecorder,
    events: Vec<Event>,
    modifiers: Modifiers,
) -> Rect {
    recorder.calls.clear();
    let mut canvas = Rect::NOTHING;
    harness.panel(events, modifiers, |ui| {
        canvas = widget
            .show_with_painter(ui, ws, recorder)
            .unwrap()
            .canvas_rect
            .unwrap();
    });
    for (clip, segments) in &recorder.calls {
        assert_eq!(segments, ws.snapshot().clip_media_segments(clip));
        assert_ne!(segments.as_slice(), []);
        assert!((segments.first().unwrap().x0 - clip.x0).abs() < 0.001);
        assert!((segments.last().unwrap().x1 - clip.x1).abs() < 0.001);
        for pair in segments.windows(2) {
            assert!((pair[0].x1 - pair[1].x0).abs() < 0.001);
            if clip.loop_mode == ClipLoopMode::PingPong {
                assert_eq!(pair[0].source_end_tick, pair[1].source_start_tick);
                assert_ne!(pair[0].reversed, pair[1].reversed);
            }
        }
    }
    canvas
}

fn raw_clip(
    doc: &mut TimelineDoc,
    track: TrackId,
    start: i64,
    duration: i64,
    payload: u64,
) -> ClipId {
    doc.add_clip(
        track,
        Clip::new(
            TickRange::try_new(Tick(start), Tick(duration)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(payload),
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn clip_painter_receives_loop_seams_and_live_autosplit_media() {
    let mut doc = TimelineDoc::new(DocId(8));
    let main = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let spans = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let loops = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let lead = raw_clip(&mut doc, main, 100, 200, 1);
    raw_clip(&mut doc, main, 400, 200, 2);
    let mut span = Clip::new(
        TickRange::try_new(Tick::ZERO, Tick(600)).unwrap(),
        Tick(1040),
        FrameRate::FPS_24,
        PayloadId(3),
    )
    .unwrap();
    span.available_range = Some(TickRange::try_new(Tick(1000), Tick(200)).unwrap());
    span.warp_phase_offset = Tick(10);
    span.loop_mode = ClipLoopMode::PingPong;
    let spanning = doc.add_clip(spans, span).unwrap();
    let mut loop_clip = Clip::new(
        TickRange::try_new(Tick(150), Tick(500)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(4),
    )
    .unwrap();
    loop_clip.available_range = Some(TickRange::try_new(Tick::ZERO, Tick(200)).unwrap());
    loop_clip.loop_mode = ClipLoopMode::Loop;
    let looping = doc.add_clip(loops, loop_clip).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().snap_config.enabled_time = false;
    ws.session_mut().ripple_options.preview = RipplePreviewMode::LiveReflow;
    ws.session_mut().ripple_options.spanning = SpanningClipPolicy::AutoSplit;
    *ws.session_mut().ripple_tracks = vec![main, spans];
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1240.0, 460.0));
    let mut recorder = MediaRecorder::default();
    let canvas = media_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        &mut recorder,
        vec![],
        Modifiers::NONE,
    );
    let loop_segments = &recorder
        .calls
        .iter()
        .find(|(clip, _)| clip.clip_id == looping)
        .unwrap()
        .1;
    assert!(loop_segments.len() >= 3);
    assert_eq!(loop_segments[0].source_end_tick, Tick(200).into());
    assert_eq!(loop_segments[1].source_start_tick, Tick::ZERO.into());
    let lead_bar = recorder
        .calls
        .iter()
        .find(|(clip, _)| clip.clip_id == lead)
        .unwrap()
        .0;
    let from = canvas.min
        + vec2(
            lead_bar.x0.midpoint(lead_bar.x1),
            lead_bar.row_y + lead_bar.height * 0.5,
        );
    let to = from + vec2(canvas.width() / 10.0, 0.0);
    ws.session_mut().tool_mode = dopesheet::EditToolMode::Ripple;
    let none = Modifiers::NONE;
    media_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        &mut recorder,
        press(from, PointerButton::Primary, true, none),
        none,
    );
    media_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        &mut recorder,
        vec![Event::PointerMoved(to)],
        none,
    );
    let fragments: Vec<_> = recorder
        .calls
        .iter()
        .filter(|(clip, _)| clip.track_id == spans)
        .collect();
    assert_eq!(fragments.len(), 2);
    assert!(ws.doc().clip(fragments[1].0.clip_id).is_none());
    assert_eq!(fragments[0].0.clip_id, spanning);
    assert_eq!(
        fragments[0].1.last().unwrap().source_end_tick,
        fragments[1].1.first().unwrap().source_start_tick
    );
    assert_eq!(fragments[1].0.payload, PayloadId(3));
    let right_id = fragments[1].0.clip_id;
    let live_segments = fragments[1].1.clone();
    media_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        &mut recorder,
        press(to, PointerButton::Primary, false, none),
        none,
    );
    assert!(ws.doc().clip(right_id).is_some());
    assert_eq!(
        recorder
            .calls
            .iter()
            .find(|(clip, _)| clip.clip_id == right_id)
            .unwrap()
            .1,
        live_segments
    );
}

#[test]
fn warmed_core_snapshot_rebuild_allocates_zero_bytes_inside_egui_frame() {
    let mut studio = studio_example::Studio::new().unwrap();
    let mut harness = Headless::new(vec2(1280.0, 760.0));
    harness.frame(vec![], Modifiers::NONE, |ctx| studio.ui(ctx).unwrap());
    harness.frame(vec![], Modifiers::NONE, |ctx| {
        studio.ui(ctx).unwrap();
        let pane = studio.active_pane();
        let host = studio.sequence.active_host_mut();
        assert_ne!(host.pane(pane).unwrap().snapshot().m4_strips.as_slice(), []);
        host.rebuild_snapshot(pane).unwrap();
        let allocations = allocation_counter::measure(|| {
            for _ in 0..8 {
                host.rebuild_snapshot(pane).unwrap();
            }
        });
        assert_eq!(allocations.bytes_total, 0);
        assert_eq!(allocations.count_total, 0);
    });
}

#[test]
fn curve_field_preset_editor_commits_a_curve() {
    let original_times = [Tick(5 * FLICKS_PER_SECOND), Tick(6 * FLICKS_PER_SECOND)];
    let mut curve = CurveTrack::default();
    for (tick, value) in original_times.into_iter().zip([0.0, 1.0]) {
        curve
            .insert_key(CurveKey::new(
                tick,
                value,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Free,
                    in_dt: -(FLICKS_PER_SECOND as f64) / 3.0,
                    out_dt: FLICKS_PER_SECOND as f64 / 3.0,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    let mut field = CurveField::from_curve(DocId(9), curve).unwrap();
    let mut harness = Headless::new(vec2(700.0, 500.0));
    let config = CurveFieldConfig::default();
    let first = harness.panel(vec![], Modifiers::NONE, |ui| {
        field.show(ui, "Ease", &config).unwrap();
    });
    let preview_clip = first
        .shapes
        .iter()
        .find(|shape| matches!(shape.shape, Shape::CubicBezier(_)))
        .unwrap()
        .clip_rect;
    let label = text_rect(&first, "Ease");
    let preview = pos2(
        label.left() + config.preview_size[0] / 2.0,
        label.bottom() + 28.0,
    );
    for down in [true, false] {
        harness.panel(
            press(preview, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                field.show(ui, "Ease", &config).unwrap();
            },
        );
    }
    // A new floating window may perform a sizing pass before its widgets are painted.
    harness.panel(vec![], Modifiers::NONE, |ui| {
        field.show(ui, "Ease", &config).unwrap();
    });
    let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
        field.show(ui, "Ease", &config).unwrap();
    });
    let linear = text_rect(&frame, "Linear").center();
    for down in [true, false] {
        harness.panel(
            press(linear, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                field.show(ui, "Ease", &config).unwrap();
            },
        );
    }
    assert_eq!(
        field.curve().unwrap().tangents()[0].interpolation,
        Interpolation::Linear
    );
    assert_eq!(
        field.curve().unwrap().times(),
        &[Tick::ZERO, Tick(FLICKS_PER_SECOND)]
    );

    for (label, times) in [
        ("Undo", original_times),
        ("Redo", [Tick::ZERO, Tick(FLICKS_PER_SECOND)]),
    ] {
        let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
            field.show(ui, "Ease", &config).unwrap();
        });
        let point = text_rect(&frame, label).center();
        for down in [true, false] {
            harness.panel(
                press(point, PointerButton::Primary, down, Modifiers::NONE),
                Modifiers::NONE,
                |ui| {
                    field.show(ui, "Ease", &config).unwrap();
                },
            );
        }
        assert_eq!(field.curve().unwrap().times(), &times);
        if label == "Undo" {
            let restored = harness.panel(vec![], Modifiers::NONE, |ui| {
                field.show(ui, "Ease", &config).unwrap();
            });
            assert!(restored.shapes.iter().any(|shape| {
                shape.clip_rect == preview_clip && matches!(shape.shape, Shape::CubicBezier(_))
            }));
        }
    }
    field.apply_preset(CurvePreset::Reset).unwrap();
    assert_eq!(field.curve().unwrap().times(), &original_times);
}

// The software backend implements egui's premultiplied vertex and texture colors, alpha
// coverage, partial texture uploads, triangle coverage and primitive clipping. The studio
// test exercises the same meshes a windowed backend would consume, including font glyphs.
struct SoftwareTexture {
    size: [usize; 2],
    pixels: Vec<Color32>,
}

impl SoftwareTexture {
    fn sample(&self, uv: Pos2) -> [f32; 4] {
        let coordinate =
            |u: f32, extent: usize| (u * extent as f32 - 0.5).clamp(0.0, (extent - 1) as f32);
        let x = coordinate(uv.x, self.size[0]);
        let y = coordinate(uv.y, self.size[1]);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(self.size[0] - 1);
        let y1 = (y0 + 1).min(self.size[1] - 1);
        let (tx, ty) = (x.fract(), y.fract());
        let texel = |x, y| rgba(self.pixels[y * self.size[0] + x]);
        let upper_left = texel(x0, y0);
        let upper_right = texel(x1, y0);
        let lower_left = texel(x0, y1);
        let lower_right = texel(x1, y1);
        std::array::from_fn(|i| {
            let top = (upper_right[i] - upper_left[i]).mul_add(tx, upper_left[i]);
            let bottom = (lower_right[i] - lower_left[i]).mul_add(tx, lower_left[i]);
            (bottom - top).mul_add(ty, top)
        })
    }
}

fn rgba(color: Color32) -> [f32; 4] {
    color
        .to_array()
        .map(|component| f32::from(component) / 255.0)
}

struct SoftwareRasterizer {
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
    textures: HashMap<TextureId, SoftwareTexture>,
}

impl SoftwareRasterizer {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0.0, 0.0, 0.0, 1.0]; width * height],
            textures: HashMap::new(),
        }
    }

    fn render(&mut self, ctx: &Context, mut output: FullOutput) {
        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                let size = delta.image.resolution();
                let pixels = match delta.image {
                    ImageData::Color(image) => image.pixels().to_vec(),
                };
                if let Some([x, y]) = delta.pos {
                    let texture = self
                        .textures
                        .get_mut(&id)
                        .expect("partial update follows full texture upload");
                    assert!(x + size[0] <= texture.size[0] && y + size[1] <= texture.size[1]);
                    for (row, source) in pixels.chunks_exact(size[0]).enumerate() {
                        let offset = (y + row) * texture.size[0] + x;
                        texture.pixels[offset..offset + size[0]].copy_from_slice(source);
                    }
                } else {
                    self.textures.insert(id, SoftwareTexture { size, pixels });
                }
            }
        }
        self.pixels.fill([0.0, 0.0, 0.0, 1.0]);
        let ppp = output.pixels_per_point;
        let primitives = ctx.tessellate(output.shapes, ppp);
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let Primitive::Mesh(mesh) = primitive else {
                panic!("unexpected backend-specific callback");
            };
            let texture = self
                .textures
                .get(&mesh.texture_id)
                .expect("mesh references uploaded texture");
            let clip = Rect::from_min_max(
                pos2(clip_rect.min.x * ppp, clip_rect.min.y * ppp),
                pos2(clip_rect.max.x * ppp, clip_rect.max.y * ppp),
            );
            let screen =
                Rect::from_min_size(Pos2::ZERO, vec2(self.width as f32, self.height as f32));
            let clip = clip.intersect(screen);
            for triangle in mesh.indices.as_chunks::<3>().0 {
                let vertices = triangle.map(|index| {
                    let mut vertex = mesh.vertices[index as usize];
                    vertex.pos = Pos2::ZERO + vertex.pos.to_vec2() * ppp;
                    vertex
                });
                raster_triangle(&mut self.pixels, self.width, texture, clip, vertices);
            }
        }
        for id in output.textures_delta.free.drain() {
            self.textures.remove(&id);
        }
    }

    fn rgba8(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .flat_map(|pixel| {
                let alpha = pixel[3];
                let unpremultiply = |channel: f32| if alpha > 0.0 { channel / alpha } else { 0.0 };
                [
                    unpremultiply(pixel[0]),
                    unpremultiply(pixel[1]),
                    unpremultiply(pixel[2]),
                    alpha,
                ]
                .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
            })
            .collect()
    }
}

fn edge(a: Pos2, b: Pos2, p: Pos2) -> f32 {
    (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)
}

fn top_left(a: Pos2, b: Pos2) -> bool {
    (b.y - a.y) < 0.0 || ((b.y - a.y) == 0.0 && b.x > a.x)
}

fn raster_triangle(
    pixels: &mut [[f32; 4]],
    width: usize,
    texture: &SoftwareTexture,
    clip: Rect,
    mut vertices: [Vertex; 3],
) {
    let mut area = edge(vertices[0].pos, vertices[1].pos, vertices[2].pos);
    if area < 0.0 {
        vertices.swap(1, 2);
        area = -area;
    }
    if !area.is_finite() || area <= 1e-9 {
        return;
    }
    let [a, b, c] = vertices.map(|vertex| vertex.pos);
    let bounds = Rect::from_min_max(
        pos2(a.x.min(b.x).min(c.x), a.y.min(b.y).min(c.y)),
        pos2(a.x.max(b.x).max(c.x), a.y.max(b.y).max(c.y)),
    )
    .intersect(clip);
    if !bounds.is_positive() {
        return;
    }
    let min_x = bounds.left().floor() as usize;
    let max_x = (bounds.right().ceil() as usize).min(width);
    let min_y = bounds.top().floor() as usize;
    let max_y = (bounds.bottom().ceil() as usize).min(pixels.len() / width);
    let colors = vertices.map(|vertex| rgba(vertex.color));
    let inclusive = [top_left(b, c), top_left(c, a), top_left(a, b)];
    for y in min_y..max_y {
        for x in min_x..max_x {
            let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
            if p.x < clip.left() || p.x >= clip.right() || p.y < clip.top() || p.y >= clip.bottom()
            {
                continue;
            }
            let edges = [edge(b, c, p), edge(c, a, p), edge(a, b, p)];
            if edges
                .iter()
                .zip(inclusive)
                .any(|(&distance, inclusive)| distance < 0.0 || (distance == 0.0 && !inclusive))
            {
                continue;
            }
            let weights = edges.map(|distance| distance / area);
            let uv = Pos2::ZERO
                + vertices
                    .iter()
                    .zip(weights)
                    .map(|(vertex, w)| vertex.uv.to_vec2() * w)
                    .fold(Vec2::ZERO, |sum, vector| sum + vector);
            let sample = texture.sample(uv);
            let source: [f32; 4] = std::array::from_fn(|channel| {
                sample[channel]
                    * colors
                        .iter()
                        .zip(weights)
                        .map(|(color, w)| color[channel] * w)
                        .sum::<f32>()
            });
            let destination = &mut pixels[y * width + x];
            let remaining = 1.0 - source[3];
            for channel in 0..4 {
                destination[channel] = destination[channel].mul_add(remaining, source[channel]);
            }
        }
    }
}

#[test]
fn studio_software_offscreen_screenshot() {
    const WIDTH: usize = 1280;
    const HEIGHT: usize = 760;
    let mut studio = studio_example::Studio::new().unwrap();
    let mut harness = Headless::new(vec2(WIDTH as f32, HEIGHT as f32));
    let mut rasterizer = SoftwareRasterizer::new(WIDTH, HEIGHT);
    let light = std::env::var_os("DOPESHEET_EGUI_LIGHT_SCREENSHOT_OUT");
    let mut timeline = TimelineWidget::new();
    if light.is_some() {
        timeline.config.theme = TimelineTheme::light_studio();
        timeline.config.theme.apply_visuals(&harness.ctx);
    }
    // Retain incremental font uploads across layout warm-up passes.
    let mut output = FullOutput::default();
    for _ in 0..3 {
        output.append(harness.frame_raw(vec![], Modifiers::NONE, |ui| {
            if light.is_some() {
                egui::CentralPanel::default().show(ui, |ui| {
                    let pane = studio.active_pane();
                    timeline
                        .show_pane_with_painter(
                            ui,
                            studio.sequence.active_host_mut(),
                            pane,
                            &mut studio_example::Waveform,
                        )
                        .unwrap();
                });
            } else {
                studio.ui(ui).unwrap();
            }
        }));
    }
    rasterizer.render(&harness.ctx, output);
    let pane = studio.active_pane();
    let snapshot = studio.sequence.active_host().pane(pane).unwrap().snapshot();
    assert_ne!(snapshot.m4_strips.as_slice(), []);
    assert_ne!(snapshot.curve_segments.as_slice(), []);
    assert_ne!(snapshot.interaction.tangent_handles.as_slice(), []);
    assert_ne!(snapshot.crossfades.as_slice(), []);
    assert_ne!(snapshot.ruler_markers.as_slice(), []);
    assert_ne!(snapshot.color_ramp_strips.as_slice(), []);
    assert_ne!(snapshot.discrete_spans.as_slice(), []);
    assert_ne!(snapshot.quat_discontinuities.as_slice(), []);
    assert!(
        snapshot
            .clips
            .iter()
            .any(|clip| snapshot.clip_media_segments(clip).len() > 1)
    );
    let pixels = rasterizer.rgba8();
    let samples = pixels.as_chunks::<4>().0;
    let colors: HashSet<_> = samples
        .iter()
        .map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    let bright = samples
        .iter()
        .filter(|pixel| pixel[0] > 130 && pixel[1] > 130 && pixel[2] > 130)
        .count();
    let colorful = samples
        .iter()
        .filter(|pixel| {
            let channels = &pixel[..3];
            channels.iter().max().unwrap() - channels.iter().min().unwrap() > 45
        })
        .count();
    assert!(colors.len() > 250, "only {} distinct colors", colors.len());
    assert!(bright > 2500, "labels and strokes too sparse: {bright}");
    assert!(colorful > 5000, "color accents too sparse: {colorful}");
    if let Some(path) = light.or_else(|| std::env::var_os("DOPESHEET_EGUI_SCREENSHOT_OUT")) {
        let path = std::path::Path::new(&path);
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
        let mut encoder = png::Encoder::new(file, WIDTH as u32, HEIGHT as u32);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
}

#[test]
fn playback_then_ruler_seek_preserves_both_intervals_in_read_only_mode() {
    let mut ws = DopesheetWorkspace::new(DocId(122), Viewport2D::default());
    ws.set_edit_policy(dopesheet::interaction::EditPolicy::ReadOnly)
        .unwrap();
    let mut widget = TimelineWidget::new();
    let mut ui = Headless::new(vec2(940., 450.));
    let (_, first) = widget_frame(&mut ui, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let rect = first.canvas_rect.unwrap();
    let point = pos2(rect.center().x, rect.top() + 6.);
    ws.editor().play();
    let (_, out) = widget_frame(
        &mut ui,
        &mut widget,
        &mut ws,
        press(point, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(out.updated_layers.playhead);
    assert_eq!(out.view_stamp, ws.snapshot().view_stamp);
    assert_eq!(out.snapshot_identity, ws.snapshot().identity);
    assert_eq!(out.change_cursor, ws.doc().publish_rev());
    assert_eq!(out.playback_intervals.len(), 2);
    let advance = out.playback_intervals[0];
    let seek = out.playback_intervals[1];
    assert!(advance.delta > TickReal::ZERO);
    assert_eq!(seek.start, advance.delta);
    assert_eq!(Some(seek), out.playback_interval);
    assert!(out.changes.playhead_changed && !out.changes.document_changed);
    assert_eq!(
        out.captured_button,
        Some(dopesheet::interaction::PointerButton::Primary)
    );
    let button = dopesheet::interaction::PointerButton::Primary;
    assert_eq!(out.capture, dopesheet::CaptureEffect::Acquire(button));
    let (_, released) = widget_frame(
        &mut ui,
        &mut widget,
        &mut ws,
        press(point, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(released.capture, dopesheet::CaptureEffect::Release(button));
    assert_eq!(released.captured_button, None);
}

#[test]
fn outliner_modifiers_and_playhead_only_revisions() {
    let mut doc = TimelineDoc::new(DocId(151));
    let (a, _) = test_curve(&mut doc, None, "First", &[]);
    let (b, _) = test_curve(&mut doc, None, "Second", &[]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    let mut ui = Headless::new(vec2(1000., 480.));
    let (frame, first) = widget_frame(&mut ui, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(first.row_metrics.total_rows, 2);
    ws.editor().seek(Tick(300).into());
    let (_, seek) = widget_frame(&mut ui, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(seek.layer_revisions, ws.snapshot().layer_revisions);
    assert!(seek.layer_revisions.playhead > first.layer_revisions.playhead);
    assert_eq!(
        seek.layer_revisions.static_content,
        first.layer_revisions.static_content
    );
    assert_eq!(seek.header_rows_revision, first.header_rows_revision);
    assert_eq!(seek.row_metrics, ws.header_row_metrics());
    let mut previous = seek;
    for (name, mods, expected) in [
        ("First", Modifiers::NONE, &[a][..]),
        ("Second", Modifiers::SHIFT, &[a, b][..]),
        ("First", Modifiers::CTRL, &[b][..]),
        ("First", Modifiers::NONE, &[a][..]),
    ] {
        let point = text_rect(&frame, name).center();
        for down in [true, false] {
            let (_, out) = widget_frame(
                &mut ui,
                &mut widget,
                &mut ws,
                press(point, PointerButton::Primary, down, mods),
                mods,
            );
            assert_eq!(out.header_rows_revision, ws.header_rows_revision());
            assert!(out.header_rows_revision >= previous.header_rows_revision);
            assert!(out.layer_revisions.static_content >= previous.layer_revisions.static_content);
            assert!(out.committed.is_none());
            previous = out;
        }
        assert_eq!(ws.session().selection.tracks, expected);
        assert!(previous.changes.selection_changed);
    }
    assert_eq!(previous.header_rows_revision, first.header_rows_revision);
    assert_eq!(
        previous.layer_revisions.static_content,
        first.layer_revisions.static_content
    );
    assert!(previous.layer_revisions.selection > first.layer_revisions.selection);
    assert_eq!(ws.snapshot().interaction.selected_rows, [0]);
}

#[test]
fn sheet_cage_handles_follow_selected_row_and_split_is_clamped() {
    let mut doc = TimelineDoc::new(DocId(152));
    let parent = doc.add_track(None, TrackKind::Group).unwrap();
    let (track, keys) = test_curve(&mut doc, Some(parent), "Keys", &[(100, 0.), (500, 1.)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().retime_cage_enabled = true;
    ws.session_mut()
        .selection
        .keys
        .extend(keys.into_iter().map(|id| (track, id)));
    let mut widget = TimelineWidget::new();
    let mut ui = Headless::new(vec2(1000., 480.));
    let (frame, out) = widget_frame(&mut ui, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let (top, bottom) = ws
        .snapshot()
        .retime_cage_px
        .unwrap()
        .sheet_y_range_px
        .unwrap();
    let origin = out.canvas_rect.unwrap().top();
    let handles: Vec<_> = frame
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Rect(r) if r.fill == widget.config.theme.retime => {
                Some(r.rect.center().y - origin)
            }
            _ => None,
        })
        .collect();
    assert_eq!(handles, [top, bottom, top, bottom]);
    for (split_ratio, expected) in [(0., 0.1), (1., 0.9), (f32::NAN, 0.5)] {
        ws.session_mut().viewport.mode = ViewMode::Split {
            split_ratio,
            y_mode: YAxisMode::Raw,
        };
        widget_frame(&mut ui, &mut widget, &mut ws, vec![], Modifiers::NONE);
        assert_eq!(
            ws.session().viewport.mode,
            ViewMode::Split {
                split_ratio: expected,
                y_mode: YAxisMode::Raw
            }
        );
    }
}

#[test]
fn retime_cage_clips_to_owning_pane_and_draws_degenerate_cages() {
    let mut doc = TimelineDoc::new(DocId(157));
    // Equal-value keys produce a zero-height Graph cage (top == bottom) while
    // scrolling the sheet pushes the sheet cage near the pane boundaries.
    let (track, keys) = test_curve(&mut doc, None, "Flat", &[(100, 0.5), (500, 0.5)]);
    let mut vp = viewport();
    vp.mode = ViewMode::Split {
        split_ratio: 0.45,
        y_mode: YAxisMode::Raw,
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, vp).unwrap();
    ws.session_mut().retime_cage_enabled = true;
    ws.session_mut()
        .selection
        .keys
        .extend(keys.into_iter().map(|id| (track, id)));
    let mut widget = TimelineWidget::new();
    let mut ui = Headless::new(vec2(1000., 480.));
    let (frame, out) = widget_frame(&mut ui, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let cage = ws.snapshot().retime_cage_px.unwrap();
    let (gy0, gy1) = cage.y_range_px.unwrap();
    assert_eq!(gy0, gy1);
    let origin = out.canvas_rect.unwrap().min;
    let panes = ws.session().viewport.pane_y_ranges();
    let (sheet_top, sheet_bottom) = panes.dopesheet.unwrap();
    let (graph_top, graph_bottom) = panes.graph.unwrap();

    let mut sheet_handles = 0usize;
    let mut graph_handles = 0usize;
    for clipped in &frame.shapes {
        let Shape::Rect(r) = &clipped.shape else {
            continue;
        };
        if r.fill != widget.config.theme.retime {
            continue;
        }
        let clip_top = clipped.clip_rect.top() - origin.y;
        let clip_bottom = clipped.clip_rect.bottom() - origin.y;
        if (clip_top - sheet_top).abs() <= 0.5 && (clip_bottom - sheet_bottom).abs() <= 0.5 {
            sheet_handles += 1;
        } else if (clip_top - graph_top).abs() <= 0.5 && (clip_bottom - graph_bottom).abs() <= 0.5 {
            graph_handles += 1;
        } else {
            panic!(
                "retime handle clip [{clip_top}, {clip_bottom}] escaped pane bounds \
                 sheet=[{sheet_top}, {sheet_bottom}] graph=[{graph_top}, {graph_bottom}]"
            );
        }
    }
    assert_eq!(sheet_handles, 4);
    assert_eq!(graph_handles, 4);
}

#[test]
fn collapse_at_zero_scroll_reports_visibility_change() {
    let mut doc = TimelineDoc::new(DocId(77));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    test_curve(&mut doc, Some(group), "Child", &[(50, 1.)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960., 430.));
    let (_, frame) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let header = crate::draw::header_rect(frame.canvas_rect.unwrap(), &ws.session().viewport);
    let point = crate::draw::header_row_layout(header, ws.snapshot().visible_rows[0])
        .collapse
        .unwrap()
        .center();
    let mut changed = false;
    for down in [true, false] {
        let (_, out) = widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(point, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
        changed |= out.changes.visibility_changed;
        assert!(!out.changes.document_changed && !out.changes.preview_changed);
    }
    assert!(changed);
    assert!(ws.session().collapsed_tracks.contains(&group));
    assert_eq!(ws.session().viewport.scroll_y_px, 0.);
}

#[test]
fn history_panel_iterates_undo_and_redo_without_allocating() {
    use dopesheet::OutlinerCommand;
    let mut doc = TimelineDoc::new(DocId(156));
    let track = doc.add_track(None, TrackKind::Group).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    for flag in [TrackFlags::MUTE, TrackFlags::SOLO] {
        ws.execute_outliner_command(OutlinerCommand::ToggleFlag { track, flag })
            .unwrap();
    }
    ws.undo().unwrap();
    let history = ws.history();
    let model = dopesheet::studio::HistoryPanelModel::from_history(history, 0);
    assert_eq!(model.entries.len(), 3);
    assert_eq!(
        (
            model.entries[0].index,
            model.entries[0].label.as_str(),
            !model.entries[0].is_redo
        ),
        (0, "Start of history", true)
    );
    assert_eq!(
        (
            model.entries[1].index,
            model.entries[1].label.as_str(),
            !model.entries[1].is_redo
        ),
        (1, "Toggle track flag", true)
    );
    assert_eq!(
        (
            model.entries[2].index,
            model.entries[2].label.as_str(),
            !model.entries[2].is_redo
        ),
        (2, "Toggle track flag", false)
    );
    let allocations = allocation_counter::measure(|| {
        let mut items = history
            .entries_iter()
            .map(|e| (e.position, e.label, e.applied));
        assert_eq!(items.next(), Some((1, "Toggle track flag", true)));
        assert_eq!(items.next(), Some((2, "Toggle track flag", false)));
        assert_eq!(items.next(), None);
    });
    assert_eq!(allocations.bytes_total, 0);
}

#[test]
fn split_and_header_resize_are_anchored_and_exclusive() {
    let mut ws = DopesheetWorkspace::new(DocId(901), viewport());
    ws.set_view_mode(ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    })
    .unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1280.0, 640.0));
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let split = canvas.top() + ws.session().viewport.pane_y_ranges().graph.unwrap().0;
    let header = widget.config.track_header_width;
    for (start, delta, cursor) in [
        (
            pos2(canvas.center().x, split + 3.0),
            vec2(0.0, 40.0),
            egui::CursorIcon::ResizeVertical,
        ),
        (
            pos2(canvas.left() - 3.0, canvas.center().y),
            vec2(45.0, 0.0),
            egui::CursorIcon::ResizeHorizontal,
        ),
    ] {
        for events in [
            press(start, PointerButton::Primary, true, Modifiers::NONE),
            vec![Event::PointerMoved(start + delta)],
            press(
                start + delta,
                PointerButton::Primary,
                false,
                Modifiers::NONE,
            ),
        ] {
            let (frame, out) =
                widget_frame(&mut harness, &mut widget, &mut ws, events, Modifiers::NONE);
            assert_eq!(frame.platform_output.cursor_icon, cursor);
            assert!(out.captured_button.is_none());
            assert!(!out.changes.document_changed && !out.changes.selection_changed);
        }
    }
    let view = ws.session().viewport;
    assert!((view.pane_y_ranges().graph.unwrap().0 + canvas.top() - split - 40.0).abs() < 0.01);
    assert_eq!(view.layout.header_width_px, header + 45.0);
}

fn mixed_rows() -> (
    DopesheetWorkspace,
    TrackId,
    KeyId,
    ClipId,
    dopesheet::MarkerId,
) {
    use dopesheet::model::{Marker, MarkerTrack};
    use dopesheet::view::{RowHeightPolicy, TrackKindHeights};
    let mut doc = TimelineDoc::new(DocId(902));
    let mut curve = CurveTrack::default();
    let key = curve
        .insert_key(CurveKey::new(Tick(300), 1.0, KeyTangent::default()))
        .unwrap();
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    for (id, name) in [
        (clips, "X".repeat(120)),
        (track, "角色主骨骼_右手腕_旋转X".to_owned()),
    ] {
        doc.set_track_properties(
            id,
            TrackProperties {
                name,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let range = TickRange::try_new(Tick(100), Tick(100)).unwrap();
    let clip = doc
        .add_clip(
            clips,
            Clip::new(range, Tick::ZERO, FrameRate::FPS_24, PayloadId(1)).unwrap(),
        )
        .unwrap();
    let marker = doc
        .add_marker(markers, Marker::new(range, PayloadId(2), "Cue".to_owned()))
        .unwrap();
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            time_spanned: 1000.0,
            canvas_px: (800.0, 500.0),
            ..Default::default()
        },
    )
    .unwrap();
    ws.set_row_height_policy(
        RowHeightPolicy::ByKind(TrackKindHeights {
            clip: 48.0,
            marker: 36.0,
            ..TrackKindHeights::uniform(24.0)
        }),
        None,
    )
    .unwrap();
    (ws, track, key, clip, marker)
}

#[test]
fn by_kind_stripes_and_key_hits_follow_projected_rows() {
    let (mut ws, track, key, ..) = mixed_rows();
    let snapshot = ws.rebuild_snapshot().unwrap();
    let theme = crate::TimelineTheme::default();
    let rows = &snapshot.visible_rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        theme.row_color(rows[0], 0, &snapshot.interaction),
        theme.row
    );
    assert_eq!(
        theme.row_color(rows[1], 1, &snapshot.interaction),
        theme.alternate_row
    );
    assert_eq!(
        theme.row_color(rows[2], 2, &snapshot.interaction),
        theme.row
    );
    let x = snapshot
        .dopesheet_keys
        .iter()
        .find(|k| k.track_id == track)
        .unwrap()
        .x_px;
    let y = rows[1].row_y_px + rows[1].height_px * 0.5;
    assert!(
        matches!(ws.hit_test_point((x,y)).unwrap(), Some(HitTarget::Key {track:id,keys}) if id == track && keys.primary == key)
    );
}

#[test]
fn inspector_scrubs_restore_all_three_original_fields_in_three_undos() {
    use crate::{ClipFieldEdit, KeyFieldEdit, MarkerFieldEdit};
    use dopesheet::CoalesceKey;
    let (mut ws, track, key, clip, marker) = mixed_rows();
    let mut target = ws.editor();
    let coalesce = Some(CoalesceKey(902));
    for step in 2..=5 {
        target
            .apply_key_field_edit(track, key, KeyFieldEdit::Value(f64::from(step)), coalesce)
            .unwrap();
    }
    target.break_history_coalescing();
    for step in 101..=105 {
        target
            .apply_clip_field_edit(clip, ClipFieldEdit::Start(Tick(step)), coalesce)
            .unwrap();
    }
    target.break_history_coalescing();
    for step in 101..=105 {
        target
            .apply_marker_field_edit(marker, MarkerFieldEdit::Start(Tick(step)), coalesce)
            .unwrap();
    }
    target.break_history_coalescing();
    assert_eq!(ws.history().undo_len(), 3);
    assert_eq!(ws.doc().marker(marker).unwrap().range.start(), Tick(105));
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().marker(marker).unwrap().range.start(), Tick(100));
    assert_eq!(ws.doc().clip(clip).unwrap().start, Tick(105));
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().clip(clip).unwrap().start, Tick(100));
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(key)
            .unwrap()
            .value
            .to_bits(),
        5.0_f64.to_bits()
    );
    ws.undo().unwrap().unwrap();
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(key)
            .unwrap()
            .value
            .to_bits(),
        1.0_f64.to_bits()
    );
}

#[test]
fn narrow_presets_render_empty_long_and_cjk_rows() {
    for (theme, dark) in [
        (TimelineTheme::light_studio(), false),
        (TimelineTheme::high_contrast(), true),
    ] {
        let mut harness = Headless::new(vec2(420.0, 220.0));
        theme.apply_visuals(&harness.ctx);
        assert_eq!(harness.ctx.global_style().visuals.dark_mode, dark);
        let mut widget = TimelineWidget::new();
        widget.config.theme = theme;
        let mut empty = DopesheetWorkspace::new(DocId(903), viewport());
        let (frame, out) = widget_frame(
            &mut harness,
            &mut widget,
            &mut empty,
            vec![],
            Modifiers::NONE,
        );
        let canvas = out.canvas_rect.unwrap();
        assert!(canvas.contains(text_rect(&frame, "No tracks in timeline").center()));
        let (mut ws, ..) = mixed_rows();
        let (frame, out) =
            widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
        assert!(out.canvas_rect.unwrap().width() > 200.0);
        for label in ["X".repeat(120), "角色主骨骼_右手腕_旋转X".to_owned()] {
            let rect = text_rect(&frame, &label);
            assert!(rect.left() < canvas.left());
        }
    }
}

#[test]
fn nice_axis_tick_labels_land_at_the_projected_values() {
    let (mut ws, ..) = mixed_rows();
    ws.mutate_viewport(|v| {
        v.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        };
        v.value_min = -0.817;
        v.value_max = 0.917;
    })
    .unwrap();
    let mut harness = Headless::new(vec2(1080.0, 660.0));
    let (frame, out) = widget_frame(
        &mut harness,
        &mut TimelineWidget::new(),
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let origin = out.canvas_rect.unwrap().top();
    let axis = ws.snapshot().value_axis(&ws.session().viewport).unwrap();
    let mut labels = 0;
    for tick in axis.ticks_iter(56.0).filter(|t| t.value.abs() <= 0.61) {
        let mut label = crate::StackLabel::<64>::new();
        crate::format_axis_value(tick.value, None, &mut label);
        assert!(!matches!(
            label.as_str(),
            "0.917" | "0.483" | "-0.383" | "-0.817"
        ));
        let y = text_rect(&frame, label.as_str()).center().y;
        assert!((y - origin - tick.y_px).abs() < 1.5);
        labels += 1;
    }
    assert!(labels >= 3);
}

#[test]
fn marker_label_draft_commits_once() {
    let (mut ws, _, _, _, marker) = mixed_rows();
    ws.session_mut().selection.markers.push(marker);
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(360.0, 260.0));
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "Cue").center(),
        &["New", " cue"],
    );
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert_eq!(ws.doc().marker(marker).unwrap().label, "New cue");
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().marker(marker).unwrap().label, "Cue");
}

#[test]
fn peer_publication_releases_capture_exactly_once_without_input() {
    use dopesheet::CaptureEffect;
    use dopesheet::interaction::{PointerButton as Button, TimelineInput};
    let mut doc = TimelineDoc::new(DocId(904));
    let mut curve = CurveTrack::default();
    let key = curve
        .insert_key(CurveKey::new(Tick(300), 1.0, KeyTangent::default()))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let view = Viewport2D {
        time_spanned: 1000.0,
        canvas_px: (800.0, 500.0),
        ..Default::default()
    };
    let pane = host.create_pane(view).unwrap();
    let peer = host.create_pane(view).unwrap();
    host.update_snapshot(pane).unwrap();
    let point = host.pane(pane).unwrap().snapshot().dopesheet_keys[0];
    let press = host
        .dispatch_input(
            pane,
            TimelineInput::PointerDown {
                button: Button::Primary,
                pointer_px: (point.x_px, point.row_y_px),
                modifiers: dopesheet::interaction::Modifiers::default(),
            },
        )
        .unwrap();
    assert_eq!(press.capture, CaptureEffect::Acquire(Button::Primary));
    host.apply_key_field_edit(peer, track, key, crate::KeyFieldEdit::Value(2.0), None)
        .unwrap();
    assert!(host.editor(pane).unwrap().captured_button().is_none());
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1080.0, 660.0));
    for expected in [
        CaptureEffect::Release(Button::Primary),
        CaptureEffect::NoChange,
    ] {
        harness.panel(vec![], Modifiers::NONE, |ui| {
            assert_eq!(
                widget.show_pane(ui, &mut host, pane).unwrap().capture,
                expected
            );
        });
    }
}
