use dear_imgui_rs::{Color, Condition, Context, DrawListMut, Key, MouseButton, Ui, WindowFlags};
use dopesheet::curve::{Interpolation, KeyTangent, TangentMode};
use dopesheet::error::CoreError;
use dopesheet::interaction::HitTarget;
use dopesheet::model::{
    Clip, ClipLoopMode, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, TimelineDoc, TrackFlags,
    TrackKind, TrackProperties,
};
use dopesheet::nle::{RipplePreviewMode, SpanningClipPolicy};
use dopesheet::time::{FLICKS_PER_SECOND, FrameRate, Tick, TickRange, TickReal};
use dopesheet::view::{Viewport2D, VisibleClip, VisibleClipMediaSegment};
use dopesheet::{
    ClipId, DocId, DopesheetWorkspace, KeyId, MultiViewHost, PayloadId, ScalarCurveRef, TrackId,
};

use crate::{
    ClipContentPainter, ClipFieldEdit, ContextMenuAction, ContextMenuState, KeyFieldEdit,
    TimelineHistoryPanel, TimelineInspector, TimelineWidget, TimelineWidgetConfig,
    apply_clip_field_edit, apply_key_field_edit, render_snapshot_to_draw_list_with_painter,
};

#[path = "audit.rs"]
mod audit;
#[path = "render.rs"]
mod render;
#[path = "w4b.rs"]
mod w4b;

struct Headless {
    context: Context,
    size: [f32; 2],
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Headless {
    const SIZE: [f32; 2] = [1060.0, 660.0];

    fn new() -> Self {
        let guard = super::IMGUI_CONTEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut context = Context::create();
        context.set_ini_filename(None::<String>).unwrap();
        let io = context.io_mut();
        io.set_display_size(Self::SIZE);
        io.set_delta_time(1.0 / 60.0);
        context
            .font_atlas()
            .try_claim_legacy_renderer()
            .unwrap()
            .build();
        Self {
            context,
            _guard: guard,
            size: Self::SIZE,
        }
    }

    fn frame(&mut self, draw: impl FnOnce(&Ui)) {
        let ui = self.context.frame();
        ui.window("Headless Studio")
            .position([0.0, 0.0], Condition::Always)
            .size(self.size, Condition::Always)
            .flags(WindowFlags::NO_DECORATION | WindowFlags::NO_SCROLLBAR)
            .build(|| draw(ui));
        assert!(self.context.render_legacy().draw_data().total_vtx_count() > 0);
    }

    fn mouse(&mut self, point: [f32; 2]) {
        self.context.io_mut().add_mouse_pos_event(point);
    }

    fn button(&mut self, button: MouseButton, down: bool) {
        self.context.io_mut().add_mouse_button_event(button, down);
    }
}

fn authored_keys() -> (DopesheetWorkspace, TrackId, TrackId, KeyId, KeyId) {
    let mut doc = TimelineDoc::new(DocId(21));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut curve = CurveTrack::default();
    let tangent = KeyTangent {
        interpolation: Interpolation::Linear,
        tangent_mode: TangentMode::Free,
        in_dt: -0.5,
        out_dt: 1.25,
        in_dv: -0.125,
        out_dv: 0.25,
        flags: dopesheet::TangentFlags::WEIGHTED,
    };
    let a = curve
        .insert_key(CurveKey {
            pre_value: Some(-0.125),
            ..CurveKey::new(Tick(1), 1.0, tangent)
        })
        .unwrap();
    let b = curve
        .insert_key(CurveKey::new(Tick(190), 2.0, tangent))
        .unwrap();
    let track = doc.add_track(Some(group), TrackKind::Curve(curve)).unwrap();
    let viewport = Viewport2D {
        time_min: Tick(-100).into(),
        time_spanned: 600.0,
        ..Viewport2D::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport).unwrap();
    ws.session_mut().selection.keys.push((track, a));
    ws.session_mut().retime_cage_enabled = false;
    (ws, group, track, a, b)
}

fn key(ws: &DopesheetWorkspace, track: TrackId, key: KeyId) -> CurveKey {
    ws.doc().curve_track(track).unwrap().key(key).unwrap()
}

fn local_key(ws: &DopesheetWorkspace, key_id: KeyId) -> (f32, f32) {
    let key = ws
        .snapshot()
        .dopesheet_keys
        .iter()
        .find(|key| key.key_id == key_id)
        .unwrap();
    (key.x_px, key.row_y_px)
}

fn outliner_origin(ui: &Ui, viewport: &Viewport2D) -> [f32; 2] {
    let [x, bottom] = ui.item_rect_min();
    [x, bottom - viewport.canvas_px.1]
}

#[test]
fn context_menu_locks_the_hit_key_and_rejects_an_old_head_or_locked_ancestor() {
    let (mut ws, group, track, a, b) = authored_keys();
    ws.rebuild_snapshot().unwrap();
    let mut menu = ContextMenuState::default();
    let original_a = key(&ws, track, a);
    let point = local_key(&ws, b);
    assert!(menu.open(ws.doc(), ws.session(), point).unwrap());
    assert!(
        matches!(menu.target(), Some(HitTarget::Key { track: hit, keys }) if hit == track && keys.primary == b)
    );
    assert!(
        menu.dispatch(
            &mut ws,
            ContextMenuAction::Interpolation(Interpolation::Constant)
        )
        .unwrap()
    );
    assert_eq!(key(&ws, track, a), original_a);
    assert_eq!(
        key(&ws, track, b).tangent.interpolation,
        Interpolation::Constant
    );
    assert_eq!(ws.session().selection.keys, [(track, a)]);
    assert_eq!(ws.history().current_position(), 1);

    let current = ws.doc().history_head();
    assert!(
        matches!(menu.dispatch(&mut ws, ContextMenuAction::Copy), Err(CoreError::HistoryHeadMismatch { expected, .. }) if expected == current)
    );
    assert_eq!(ws.doc().history_head(), current);
    let mut other = DopesheetWorkspace::new(DocId(22), ws.session().viewport);
    assert!(matches!(
        menu.dispatch(&mut other, ContextMenuAction::Select),
        Err(CoreError::DocumentMismatch { .. })
    ));

    ws.doc_mut()
        .set_track_properties(
            group,
            TrackProperties {
                flags: TrackFlags::LOCKED,
                ..TrackProperties::default()
            },
        )
        .unwrap();
    ws.rebuild_snapshot().unwrap();
    assert!(
        menu.open(ws.doc(), ws.session(), local_key(&ws, b))
            .unwrap()
    );
    let locked_head = ws.doc().history_head();
    let locked_key = key(&ws, track, b);
    for action in [
        ContextMenuAction::Copy,
        ContextMenuAction::MirrorValue,
        ContextMenuAction::Select,
    ] {
        assert!(matches!(
            menu.dispatch(&mut ws, action),
            Err(CoreError::LockedTrack(id)) if id==group
        ));
    }
    assert_eq!(ws.doc().history_head(), locked_head);
    assert_eq!(key(&ws, track, b), locked_key);
}

#[test]
fn right_mouse_menu_edits_the_hit_key_without_replacing_selection() {
    let (mut ws, _, track, a, b) = authored_keys();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut point = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        let viewport = &ws.session().viewport;
        let [x, y] = outliner_origin(ui, viewport);
        let (px, py) = local_key(&ws, b);
        point = [x + viewport.layout.header_width_px + px, y + py];
    });
    imgui.mouse(point);
    imgui.button(MouseButton::Right, true);
    let mut delete_item = [0.0; 2];
    imgui.frame(|ui| {
        let output = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert!(output.canvas_hovered);
        let _id = ui.push_id("timeline");
        assert!(ui.is_popup_open("##timeline-context"));
        // Declarative ContextMenuModel::build_menu_entries layout for Curve Key:
        // 4 submenus (Interpolation, Tangent Mode, Tangent Handles, Keyframe Type),
        // separator, Copy Keys, Paste Keys, Transform Keys submenu, separator, Delete Keys.
        delete_item = [
            point[0] + 38.0,
            point[1] + 22.0 + 7.5 * ui.text_line_height_with_spacing(),
        ];
    });
    assert_eq!(ws.session().selection.keys, [(track, a)]);
    assert_eq!(ws.history().current_position(), 0);
    imgui.button(MouseButton::Right, false);
    imgui.mouse(delete_item);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    assert_eq!(key(&ws, track, a).value.to_bits(), 1.0_f64.to_bits());
    assert!(ws.doc().curve_track(track).unwrap().key(b).is_none());
    assert_eq!(ws.session().selection.keys, [(track, a)]);
    assert_eq!(ws.history().current_position(), 1);
}

#[test]
fn context_menu_uses_the_key_selection_when_the_hit_key_is_selected() {
    let (mut ws, _, track, a, b) = authored_keys();
    ws.session_mut().selection.keys.push((track, b));
    ws.rebuild_snapshot().unwrap();
    let mut menu = ContextMenuState::default();
    assert!(
        menu.open(ws.doc(), ws.session(), local_key(&ws, b))
            .unwrap()
    );
    assert!(
        menu.dispatch(&mut ws, ContextMenuAction::MirrorValue)
            .unwrap()
    );
    assert_eq!(key(&ws, track, a).value.to_bits(), (-1.0_f64).to_bits());
    assert_eq!(key(&ws, track, b).value.to_bits(), (-2.0_f64).to_bits());
    assert_eq!(ws.history().current_position(), 1);
}

#[test]
fn clip_context_selects_the_hit_clip() {
    let (mut ws, first, second, _) = ripple_workspace();
    ws.session_mut().selection.clips.push(first);
    ws.rebuild_snapshot().unwrap();
    let hit = ws
        .snapshot()
        .clips
        .iter()
        .find(|clip| clip.clip_id == second)
        .unwrap();
    let point = (hit.x0.midpoint(hit.x1), hit.row_y + hit.height * 0.5);
    let mut menu = ContextMenuState::default();
    assert!(menu.open(ws.doc(), ws.session(), point).unwrap());
    assert!(matches!(menu.target(), Some(HitTarget::ClipBody { clip, .. }) if clip == second));
    assert!(menu.dispatch(&mut ws, ContextMenuAction::Select).unwrap());
    assert_eq!(ws.session().selection.clips, [second]);
}

#[test]
fn inspector_field_edits_preserve_raw_ticks_tangents_and_curve_warp() {
    let (mut ws, _, track, a, _) = authored_keys();
    let original = key(&ws, track, a);
    assert!(apply_key_field_edit(&mut ws, track, a, KeyFieldEdit::Value(3.75)).unwrap());
    assert_eq!(
        key(&ws, track, a),
        CurveKey {
            value: 3.75,
            ..original
        }
    );
    assert_eq!(key(&ws, track, a).tick, Tick(1));
    ws.undo().unwrap().unwrap();
    assert_eq!(key(&ws, track, a), original);
    assert!(!apply_key_field_edit(&mut ws, track, a, KeyFieldEdit::Value(original.value)).unwrap());
    ws.redo().unwrap().unwrap();
    assert_eq!(key(&ws, track, a).tick, Tick(1));

    let clip_track = ws
        .doc_mut()
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut raw = clip(301, 139, 13, 7);
    let curve_warp = ClipTimeWarp::Curve(ScalarCurveRef(track));
    raw.time_warp = curve_warp;
    raw.warp_phase_offset = Tick(11);
    let id = ws.doc_mut().add_clip(clip_track, raw).unwrap();
    let phase = dopesheet::FadeEnvelope {
        start: Tick(-5),
        duration: Tick(25),
        curve: dopesheet::FadeCurve::Exponential { exponent: 2. },
    };
    assert!(
        apply_clip_field_edit(
            &mut ws,
            id,
            ClipFieldEdit::FadeEnvelope {
                incoming: true,
                envelope: Some(phase)
            }
        )
        .unwrap()
    );
    assert!(apply_clip_field_edit(&mut ws, id, ClipFieldEdit::FadeIn(Tick(30))).unwrap());
    assert_eq!(
        ws.doc().clip(id).unwrap().fades.incoming,
        Some(dopesheet::FadeEnvelope {
            duration: Tick(30),
            ..phase
        })
    );
    assert!(apply_clip_field_edit(&mut ws, id, ClipFieldEdit::FadeOut(Tick(17))).unwrap());
    let head = ws.doc().history_head();
    assert!(matches!(
        apply_clip_field_edit(&mut ws, id, ClipFieldEdit::LinearSpeed(2.0)),
        Err(CoreError::EditRejected(_))
    ));
    assert_eq!(ws.doc().history_head(), head);
    assert_eq!(ws.doc().clip(id).unwrap().time_warp, curve_warp);
    assert!(apply_clip_field_edit(&mut ws, id, ClipFieldEdit::ConvertToLinear).unwrap());
    let converted = ws.doc().clip(id).unwrap();
    assert_eq!(converted.time_warp, ClipTimeWarp::Linear(1.0));
    assert_eq!(
        (
            converted.start,
            converted.duration,
            converted.source_in,
            converted.warp_phase_offset,
            converted.fade_out_duration()
        ),
        (Tick(301), Tick(139), Tick(13), Tick(11), Tick(17))
    );
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().clip(id).unwrap().time_warp, curve_warp);
    ws.redo().unwrap().unwrap();
    assert_eq!(
        ws.doc().clip(id).unwrap().time_warp,
        ClipTimeWarp::Linear(1.0)
    );
}

#[test]
fn inspector_numeric_drag_commits_once_and_discards_a_stale_draft() {
    let (mut ws, _, track, a, b) = authored_keys();
    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    let mut point = [0.0; 2];
    let before = key(&ws, track, a);
    imgui.frame(|ui| {
        let [x, y] = ui.cursor_screen_pos();
        point = [
            x + 44.0,
            y + ui.text_line_height_with_spacing()
                + ui.frame_height_with_spacing()
                + ui.frame_height() * 0.5,
        ];
        assert!(!inspector.show(ui, "inspector", &mut ws).unwrap());
    });
    imgui.mouse(point);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| assert!(!inspector.show(ui, "inspector", &mut ws).unwrap()));
    for dx in [20.0_f32, 45.0, 70.0] {
        imgui.mouse([point[0] + dx, point[1]]);
        imgui.frame(|ui| assert!(!inspector.show(ui, "inspector", &mut ws).unwrap()));
        assert_eq!(key(&ws, track, a), before);
        assert_eq!(ws.history().current_position(), 0);
    }
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| assert!(inspector.show(ui, "inspector", &mut ws).unwrap()));
    let after = key(&ws, track, a);
    assert!(after.value > before.value);
    assert_eq!(
        after,
        CurveKey {
            value: after.value,
            ..before
        }
    );
    assert_eq!(ws.history().current_position(), 1);
    ws.undo().unwrap().unwrap();
    assert_eq!(key(&ws, track, a), before);

    imgui.mouse(point);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| assert!(!inspector.show(ui, "inspector", &mut ws).unwrap()));
    imgui.mouse([point[0] + 80.0, point[1]]);
    imgui.frame(|ui| assert!(!inspector.show(ui, "inspector", &mut ws).unwrap()));
    apply_key_field_edit(&mut ws, track, b, KeyFieldEdit::Value(4.0)).unwrap();
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| assert!(!inspector.show(ui, "inspector", &mut ws).unwrap()));
    assert_eq!(key(&ws, track, a), before);
    assert_eq!(key(&ws, track, b).value.to_bits(), 4.0_f64.to_bits());
    assert_eq!(ws.history().current_position(), 1);
}

#[test]
fn linked_outliner_click_and_profile_scaled_wheel() {
    let mut doc = TimelineDoc::new(DocId(10));
    let track = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    for _ in 0..40 {
        doc.add_track(None, TrackKind::Group).unwrap();
    }
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let [a, b] = core::array::from_fn(|_| host.create_pane(Viewport2D::default()).unwrap());
    for pane in [a, b] {
        host.set_pane_link(
            pane,
            Some(dopesheet::LinkGroupId::from_raw(1, 1)),
            dopesheet::PaneLinkPolicy::SELECTION,
        )
        .unwrap();
    }
    let mut widget = TimelineWidget::new();
    let mut imgui = Headless::new();
    let mut draw = |host: &mut MultiViewHost, imgui: &mut Headless| {
        let mut point = [0.; 2];
        imgui.frame(|ui| {
            widget
                .show_pane(ui, "timeline", host, a, &TimelineWidgetConfig::default())
                .unwrap();
            let pane = host.pane(a).unwrap();
            let origin = outliner_origin(ui, &pane.session().viewport);
            let row = &pane.header_rows()[0];
            point = [
                origin[0] + 54.,
                origin[1] + row.row_y_px + row.height_px * 0.5,
            ];
        });
        point
    };
    let point = draw(&mut host, &mut imgui);
    imgui.mouse(point);
    draw(&mut host, &mut imgui);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        draw(&mut host, &mut imgui);
    }
    assert_eq!(host.pane(b).unwrap().session().selection.tracks, [track]);
    for (scale, expected) in [(0., 0.), (0.5, 20.)] {
        host.pane_mut(a)
            .unwrap()
            .session_mut()
            .profile
            .wheel_pan_px_per_line = scale;
        imgui.context.io_mut().add_mouse_wheel_event([0., -1.]);
        draw(&mut host, &mut imgui);
        assert_eq!(
            host.pane(a).unwrap().session().viewport.scroll_y_px,
            expected
        );
    }
}

#[test]
fn outliner_context_menu_and_drag_reorder_siblings_with_undo_redo() {
    let (mut ws, group, a, _, _) = authored_keys();
    let b = ws
        .doc_mut()
        .add_track(Some(group), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let c = ws
        .doc_mut()
        .add_track(Some(group), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let y = |ws: &DopesheetWorkspace, track: TrackId| {
        let row = ws
            .snapshot()
            .visible_rows
            .iter()
            .find(|row| row.track_id == track)
            .unwrap();
        origin[1] + row.row_y_px + row.height_px * 0.5
    };
    let proj_order = |ws: &mut DopesheetWorkspace| {
        ws.rebuild_snapshot()
            .unwrap()
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(proj_order(&mut ws), [group, a, b, c]);
    let name = [origin[0] + 61.0, y(&ws, a)];
    imgui.mouse(name);
    for down in [true, false] {
        imgui.button(MouseButton::Right, down);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    // Allow the context menu to size itself before selecting its second entry.
    let mut second = name;
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        second[0] += 30.0;
        second[1] += 8.0 + ui.text_line_height_with_spacing() * 1.5;
    });
    imgui.mouse(second);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
            if !down {
                assert_eq!(out.committed.as_ref(), ws.last_commit());
                assert_eq!(out.committed.unwrap().label, "Move track");
            }
        });
    }
    assert_eq!(ws.doc().children_of(group).unwrap(), [b, a, c]);
    assert_eq!(proj_order(&mut ws), [group, b, a, c]);
    assert_eq!(ws.undo_label(), Some("Move track"));

    let drag_x = origin[0] + 61.0;
    imgui.mouse([drag_x, y(&ws, b)]);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.mouse([drag_x, y(&ws, c) + 4.0]);
    for _ in 0..2 {
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    assert_eq!(ws.doc().children_of(group).unwrap(), [b, a, c]);
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert_eq!(ws.doc().children_of(group).unwrap(), [a, c, b]);
    assert_eq!(proj_order(&mut ws), [group, a, c, b]);
    assert_eq!(ws.history().current_position(), 2);
    imgui.mouse([origin[0] + config.track_header_width + 40., y(&ws, a)]);
    for down in [true, false] {
        imgui.button(MouseButton::Middle, down);
        imgui.frame(|ui| {
            let idle = widget.show(ui, "timeline", &mut ws, &config).unwrap();
            assert!(idle.committed.is_none());
        });
    }
    imgui.context.io_mut().add_key_event(Key::ModCtrl, true);
    imgui.context.io_mut().add_key_event(Key::Z, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(out.committed.unwrap().kind, dopesheet::CommitKind::Undo);
    });
    assert_eq!(proj_order(&mut ws), [group, b, a, c]);
    ws.undo().unwrap().unwrap();
    assert_eq!(proj_order(&mut ws), [group, a, b, c]);
    ws.redo().unwrap().unwrap();
    ws.redo().unwrap().unwrap();
    assert_eq!(proj_order(&mut ws), [group, a, c, b]);
}

#[test]
fn outliner_filter_controls_drive_the_same_rows_as_the_canvas() {
    let (mut ws, group, track, a, _) = authored_keys();
    let mut sibling = CurveTrack::default();
    sibling.insert_key(key(&ws, track, a)).unwrap();
    let animated = ws
        .doc_mut()
        .add_track(Some(group), TrackKind::Curve(sibling))
        .unwrap();
    let empty = ws
        .doc_mut()
        .add_track(Some(group), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    for (id, name) in [
        (track, "Pose.X"),
        (animated, "Pose.Y"),
        (empty, "Pose Guide"),
    ] {
        ws.doc_mut()
            .set_track_properties(
                id,
                TrackProperties {
                    name: name.into(),
                    ..TrackProperties::default()
                },
            )
            .unwrap();
    }
    let outside = ws.doc_mut().add_track(None, TrackKind::Group).unwrap();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut bar = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        let [x, y] = outliner_origin(ui, &ws.session().viewport);
        bar = [
            x,
            y - ui.frame_height_with_spacing() + ui.frame_height() * 0.5,
        ];
    });
    let rows = |ws: &DopesheetWorkspace| {
        ws.snapshot()
            .visible_rows
            .iter()
            .map(|row| row.track_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(&ws), [group, track, animated, empty, outside]);
    let click =
        |imgui: &mut Headless, widget: &mut TimelineWidget, ws: &mut DopesheetWorkspace, x| {
            imgui.mouse([bar[0] + x, bar[1]]);
            for down in [true, false] {
                imgui.button(MouseButton::Left, down);
                imgui.frame(|ui| {
                    widget.show(ui, "timeline", ws, &config).unwrap();
                });
            }
        };
    click(&mut imgui, &mut widget, &mut ws, 48.0);
    for character in "pose".chars() {
        imgui.context.io_mut().add_input_character(character);
    }
    imgui.frame(|ui| {
        let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert!(out.changes.visibility_changed);
        assert_eq!(ws.session().viewport.scroll_y_px, 0.0);
    });
    assert_eq!(ws.session().track_filter.name_query, "pose");
    assert_eq!(rows(&ws), [group, track, animated, empty]);
    click(&mut imgui, &mut widget, &mut ws, 211.0);
    assert!(ws.session().track_filter.animated_only);
    assert_eq!(rows(&ws), [group, track, animated]);
    click(&mut imgui, &mut widget, &mut ws, 260.0);
    assert!(ws.session().track_filter.selected_only);
    assert_eq!(rows(&ws), [group, track]);
    assert!(
        ws.snapshot()
            .dopesheet_keys
            .iter()
            .all(|marker| marker.track_id == track)
    );
}

#[test]
fn history_panel_click_jumps_to_exact_position_and_stale_head_fails() {
    let (mut ws, _, track, a, _) = authored_keys();
    for value in [3.0, 4.0, 5.0] {
        assert!(apply_key_field_edit(&mut ws, track, a, KeyFieldEdit::Value(value)).unwrap());
    }
    let rendered_head = ws.history().jump_stamp().unwrap();
    let mut imgui = Headless::new();
    let panel = TimelineHistoryPanel;
    let mut point = [0.0; 2];
    imgui.frame(|ui| {
        assert!(!panel.show(ui, "history", &mut ws).unwrap());
        let [x, y] = ui.item_rect_min();
        point = [
            x + 36.0,
            y - 2.0 * ui.text_line_height_with_spacing() + ui.text_line_height() * 0.5,
        ];
    });
    imgui.mouse(point);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| assert_eq!(panel.show(ui, "history", &mut ws).unwrap(), !down));
    }
    assert_eq!(ws.history().current_position(), 1);
    assert_eq!(key(&ws, track, a).value.to_bits(), 3.0_f64.to_bits());
    let current = ws.history().jump_stamp().unwrap();
    assert!(
        matches!(TimelineHistoryPanel::jump_to(&mut ws, rendered_head, 3), Err(CoreError::HistoryHeadMismatch { expected, actual }) if expected == current.doc.history_head && actual == rendered_head.doc.history_head)
    );
    assert_eq!(ws.history().current_position(), 1);
    assert!(TimelineHistoryPanel::jump_to(&mut ws, current, 2).unwrap());
    assert_eq!(ws.history().current_position(), 2);
    assert_eq!(key(&ws, track, a).value.to_bits(), 4.0_f64.to_bits());

    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| assert!(!panel.show(ui, "history", &mut ws).unwrap()));
    apply_key_field_edit(&mut ws, track, a, KeyFieldEdit::Value(7.0)).unwrap();
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| assert!(!panel.show(ui, "history", &mut ws).unwrap()));
    assert_eq!(ws.history().current_position(), 3);
    assert_eq!(key(&ws, track, a).value.to_bits(), 7.0_f64.to_bits());
    let stale = ws.history().jump_stamp().unwrap();
    ws.set_history_limits(dopesheet::HistoryLimits {
        max_entries: 1,
        ..Default::default()
    });
    assert!(TimelineHistoryPanel::jump_to(&mut ws, stale, 0).is_err());
    assert_eq!(ws.stamp(), stale.doc);
}

fn clip(start: i64, duration: i64, source: i64, payload: u64) -> Clip {
    Clip::new(
        TickRange::try_new(Tick(start), Tick(duration)).unwrap(),
        Tick(source),
        FrameRate::FPS_24,
        PayloadId(payload),
    )
    .unwrap()
}

fn ripple_workspace() -> (DopesheetWorkspace, ClipId, ClipId, ClipId) {
    let mut doc = TimelineDoc::new(DocId(23));
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let loop_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let lead = doc.add_clip(clips, clip(100, 200, 0, 1)).unwrap();
    let downstream = doc.add_clip(clips, clip(400, 200, 0, 2)).unwrap();
    let mut spanning = clip(0, 600, 1040, 3);
    spanning.available_range = Some(TickRange::try_new(Tick(1000), Tick(200)).unwrap());
    spanning.warp_phase_offset = Tick(10);
    spanning.loop_mode = ClipLoopMode::PingPong;
    let spanning = doc.add_clip(loop_track, spanning).unwrap();
    let repeats = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut repeated = clip(25, 400, 25, 4);
    repeated.available_range = Some(TickRange::try_new(Tick::ZERO, Tick(125)).unwrap());
    repeated.loop_mode = ClipLoopMode::Loop;
    doc.add_clip(repeats, repeated).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            time_spanned: 1000.0,
            ..Viewport2D::default()
        },
    )
    .unwrap();
    let session = ws.session_mut();
    session.snap_config.enabled_time = false;
    session.tool_mode = dopesheet::EditToolMode::Ripple;
    session.ripple_options.preview = RipplePreviewMode::LiveReflow;
    session.ripple_options.spanning = SpanningClipPolicy::AutoSplit;
    *session.ripple_tracks = vec![clips, loop_track];
    (ws, lead, downstream, spanning)
}

#[derive(Debug, PartialEq)]
struct PaintedClip {
    clip: VisibleClip,
    media: Vec<VisibleClipMediaSegment>,
}

#[derive(Default)]
struct PaintRecorder(Vec<PaintedClip>);

impl ClipContentPainter for PaintRecorder {
    fn paint_clip_content(
        &mut self,
        draw: &DrawListMut<'_>,
        clip: &VisibleClip,
        segments: &[VisibleClipMediaSegment],
        min: [f32; 2],
        max: [f32; 2],
    ) {
        for axis in 0..2 {
            assert!(max[axis] > min[axis]);
            assert!(draw.clip_rect_min()[axis] >= min[axis]);
            assert!(draw.clip_rect_max()[axis] <= max[axis]);
        }
        draw.add_line(min, max, Color::WHITE).build();
        self.0.push(PaintedClip {
            clip: *clip,
            media: segments.to_vec(),
        });
    }
}

fn check_spans(painted: &PaintedClip, expected: &[(i64, i64, i64, i64, i64)]) {
    assert_eq!(painted.media.len(), expected.len());
    for (span, &(x0, x1, source_start, source_end, lap)) in painted.media.iter().zip(expected) {
        assert!((span.x0 - x0 as f32).abs() < 0.001, "{span:?}");
        assert!((span.x1 - x1 as f32).abs() < 0.001, "{span:?}");
        assert_eq!(span.source_start_tick, Tick(source_start).into());
        assert_eq!(span.source_end_tick, Tick(source_end).into());
        assert_eq!(span.lap, lap);
        assert_eq!(span.reversed, source_start > source_end);
    }
}

#[test]
fn both_painter_paths_receive_exact_media_through_live_autosplit_and_commit() {
    let (mut ws, lead, downstream, spanning) = ripple_workspace();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        let viewport = &ws.session().viewport;
        origin = outliner_origin(ui, viewport);
        origin[0] += viewport.layout.header_width_px;
    });
    // One pixel per tick makes exact media boundaries straightforward to check.
    let viewport = &mut ws.session_mut().viewport;
    viewport.time_spanned = f64::from(viewport.canvas_px.0);
    let mut render = |imgui: &mut Headless, ws: &mut DopesheetWorkspace| {
        let mut from_widget = PaintRecorder::default();
        let mut from_draw = PaintRecorder::default();
        imgui.frame(|ui| {
            widget
                .show_with_painter(ui, "timeline", ws, &config, Some(&mut from_widget))
                .unwrap();
            ui.with_window_draw_list(|draw| {
                let previous_clip = (draw.clip_rect_min(), draw.clip_rect_max());
                render_snapshot_to_draw_list_with_painter(
                    ui,
                    draw,
                    origin,
                    &ws.session().viewport,
                    ws.doc(),
                    ws.snapshot(),
                    &config.theme,
                    Some(&mut from_draw),
                );
                assert_eq!((draw.clip_rect_min(), draw.clip_rect_max()), previous_clip);
            });
        });
        assert_eq!(from_widget.0, from_draw.0);
        from_widget.0
    };
    let before = render(&mut imgui, &mut ws);
    let before_loop = before
        .iter()
        .find(|item| item.clip.clip_id == spanning)
        .unwrap();
    assert_eq!(before_loop.clip.loop_mode, ClipLoopMode::PingPong);
    check_spans(
        before_loop,
        &[
            (0, 150, 1050, 1200, 0),
            (150, 350, 1200, 1000, 1),
            (350, 550, 1000, 1200, 2),
            (550, 600, 1200, 1150, 3),
        ],
    );
    let repeated = before
        .iter()
        .find(|item| item.clip.loop_mode == ClipLoopMode::Loop)
        .unwrap();
    check_spans(
        repeated,
        &[
            (25, 125, 25, 125, 0),
            (125, 250, 0, 125, 1),
            (250, 375, 0, 125, 2),
            (375, 425, 0, 50, 3),
        ],
    );
    let lead_bar = before
        .iter()
        .find(|item| item.clip.clip_id == lead)
        .unwrap()
        .clip;
    check_spans(
        before
            .iter()
            .find(|item| item.clip.clip_id == lead)
            .unwrap(),
        &[(100, 300, 0, 200, 0)],
    );

    let point = [
        origin[0] + lead_bar.x0.midpoint(lead_bar.x1),
        origin[1] + lead_bar.row_y + lead_bar.height * 0.5,
    ];
    imgui.context.io_mut().add_key_event(Key::ModAlt, true);
    imgui.mouse(point);
    let _ = render(&mut imgui, &mut ws);
    imgui.button(MouseButton::Left, true);
    let _ = render(&mut imgui, &mut ws);
    assert_eq!(ws.session().selection.clips, [lead]);
    imgui.mouse([point[0] + 100.0, point[1]]);
    let live = render(&mut imgui, &mut ws);
    assert_eq!(ws.doc().clip(downstream).unwrap().start, Tick(400));
    let left = live
        .iter()
        .find(|item| item.clip.clip_id == spanning)
        .unwrap();
    let right = live
        .iter()
        .find(|item| item.clip.payload == before_loop.clip.payload && item.clip.clip_id != spanning)
        .expect("AutoSplit right fragment painted during the drag");
    check_spans(left, &[(0, 100, 1050, 1150, 0)]);
    check_spans(
        right,
        &[
            (200, 250, 1150, 1200, 0),
            (250, 450, 1200, 1000, 1),
            (450, 650, 1000, 1200, 2),
            (650, 700, 1200, 1150, 3),
        ],
    );
    assert!(ws.doc().clip(right.clip.clip_id).is_none());
    let allocs = allocation_counter::measure(|| {
        ws.rebuild_snapshot().unwrap();
    });
    assert_eq!(allocs.bytes_total, 0);
    assert_eq!(allocs.count_total, 0);

    imgui.button(MouseButton::Left, false);
    let committed = render(&mut imgui, &mut ws);
    assert_eq!(ws.doc().clip(downstream).unwrap().start, Tick(500));
    assert_eq!(
        ws.doc().clip(right.clip.clip_id).unwrap().warp_phase_offset,
        Tick(110)
    );
    for fragment in [left, right] {
        let post = committed
            .iter()
            .find(|item| item.clip.clip_id == fragment.clip.clip_id)
            .unwrap();
        assert_eq!(post.media, fragment.media);
    }
    assert_eq!(ws.history().current_position(), 1);
}

#[test]
fn controlled_panes_share_one_host_step_and_paint_clip_content() {
    let mut host = MultiViewHost::new(DocId(24));
    let clips = host
        .doc_mut()
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let clip_id = host
        .doc_mut()
        .add_clip(clips, clip(0, FLICKS_PER_SECOND, 0, 7))
        .unwrap();
    let a = host.create_pane(Viewport2D::default()).unwrap();
    let b = host.create_pane(Viewport2D::default()).unwrap();
    let mut widget_a = TimelineWidget::new();
    let mut widget_b = TimelineWidget::new();
    host.editor(a).unwrap().play();
    let expected = TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2));
    assert_eq!(host.step_playback(0.5).unwrap().delta, expected);
    let mut imgui = Headless::new();
    let mut recorder = PaintRecorder::default();
    imgui.frame(|ui| {
        ui.child_window("first").size([0.0, 260.0]).build(|| {
            let output = widget_a
                .show_pane_with_painter(
                    ui,
                    "timeline",
                    &mut host,
                    a,
                    &TimelineWidgetConfig::default(),
                    Some(&mut recorder),
                )
                .unwrap();
            assert!(output.needs_tick);
            assert!(output.playback_interval.is_none());
        });
        ui.child_window("second").size([0.0, 260.0]).build(|| {
            let mut output = crate::TimelineWidgetOutput::default();
            output
                .playback_intervals
                .extend([dopesheet::EvalInterval::default(); 5]);
            let capacity = output.playback_intervals.capacity();
            widget_b
                .show_pane_into(
                    ui,
                    "timeline",
                    &mut host,
                    b,
                    &TimelineWidgetConfig::default(),
                    &mut output,
                )
                .unwrap();
            assert!(output.needs_tick);
            assert!(output.playback_interval.is_none());
            assert!(output.playback_intervals.is_empty());
            assert_eq!(output.playback_intervals.capacity(), capacity);
        });
    });
    assert_eq!(host.playback().playhead(), expected);
    for id in [a, b] {
        let pane = host.pane(id).unwrap();
        assert_eq!(pane.session().playback().playhead(), expected);
        assert!(
            (pane.snapshot().playhead_x_px - pane.session().viewport.canvas_px.0 * 0.1).abs()
                < 0.001
        );
    }
    assert_eq!(recorder.0.len(), 1);
    assert_eq!(recorder.0[0].clip.clip_id, clip_id);
    assert_eq!(
        recorder.0[0].media[0].source_end_tick,
        Tick(FLICKS_PER_SECOND).into()
    );
}

#[test]
fn host_drive_leaves_advancement_to_the_engine_and_still_delivers_seeks() {
    let mut ws = DopesheetWorkspace::new(DocId(104), Viewport2D::default());
    let mut widget = TimelineWidget::new();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig {
        playback_drive: crate::PlaybackDrive::Host,
        ..Default::default()
    };
    ws.editor().play();
    let traversal = ws.step_playback(0.5).unwrap();
    let mut point = [0.0; 2];
    imgui.frame(|ui| {
        let out = widget.show(ui, "transport", &mut ws, &config).unwrap();
        assert!(out.needs_tick);
        assert!(out.playback_intervals.is_empty());
        assert_eq!(out.playback_interval, None);
        assert_eq!(ws.playback().playhead(), traversal.delta);
        let [x, y] = outliner_origin(ui, &ws.session().viewport);
        point = [x + 500., y + 5.];
    });
    imgui.mouse(point);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "transport", &mut ws, &config).unwrap();
        assert_eq!(out.playback_intervals.len(), 1);
        assert_eq!(out.playback_intervals[0].start, traversal.delta);
        assert_ne!(ws.playback().playhead(), traversal.delta);
    });
}

#[test]
fn show_into_reuses_interval_overflow_and_resets_frame_effects() {
    let mut ws = DopesheetWorkspace::new(DocId(105), Viewport2D::default());
    let mut widget = TimelineWidget::new();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut out = crate::TimelineWidgetOutput::default();
    let interval = dopesheet::eval::EvalInterval::default();
    out.playback_intervals.extend([interval; 8]);
    let capacity = out.playback_intervals.capacity();
    // Dear ImGui's binding grows a rotating scratch buffer for labels across frames.
    for i in 0..64 {
        out.playback_interval = Some(interval);
        out.changes.document_changed = true;
        out.needs_tick = true;
        imgui.frame(|ui| {
            let alloc = allocation_counter::measure(|| {
                widget
                    .show_into(ui, "reuse", &mut ws, &config, &mut out)
                    .unwrap();
                assert!(out.playback_intervals.is_empty());
                assert_eq!(out.playback_intervals.capacity(), capacity);
                assert!(out.playback_interval.is_none());
                assert!(!out.changes.document_changed && !out.needs_tick);
                out.playback_intervals.extend([interval; 8]);
            });
            if i >= 32 {
                assert_eq!(alloc.bytes_total, 0, "{alloc:?}");
            }
        });
    }
}

#[test]
fn playback_then_ruler_seek_keeps_both_intervals_in_read_only_mode() {
    let mut ws = DopesheetWorkspace::new(DocId(103), Viewport2D::default());
    ws.set_edit_policy(dopesheet::interaction::EditPolicy::ReadOnly)
        .unwrap();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut imgui = Headless::new();
    let mut point = [0., 0.];
    imgui.frame(|ui| {
        widget.show(ui, "transport", &mut ws, &config).unwrap();
        let [x, y] = outliner_origin(ui, &ws.session().viewport);
        point = [x + 500., y + 5.];
    });
    imgui.mouse(point);
    imgui.button(MouseButton::Left, true);
    ws.editor().play();
    imgui.frame(|ui| {
        let out = widget.show(ui, "transport", &mut ws, &config).unwrap();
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
        assert_eq!(
            out.capture,
            dopesheet::CaptureEffect::Acquire(dopesheet::interaction::PointerButton::Primary)
        );
    });
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        let out = widget.show(ui, "transport", &mut ws, &config).unwrap();
        assert_eq!(
            out.capture,
            dopesheet::CaptureEffect::Release(dopesheet::interaction::PointerButton::Primary)
        );
        assert_eq!(out.captured_button, None);
    });
}

#[test]
fn outliner_modifiers_and_playhead_only_revisions() {
    let (mut ws, a, b, _, _) = authored_keys();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let mut draw = |imgui: &mut Headless, ws: &mut DopesheetWorkspace| {
        let mut out = crate::TimelineWidgetOutput::default();
        let mut origin = [0.; 2];
        imgui.frame(|ui| {
            out = widget
                .show(ui, "timeline", ws, &TimelineWidgetConfig::default())
                .unwrap();
            origin = outliner_origin(ui, &ws.session().viewport);
        });
        (out, origin)
    };
    let (first, origin) = draw(&mut imgui, &mut ws);
    assert_eq!(first.row_metrics.total_rows, 2);
    ws.editor().seek(Tick(300).into());
    let (seek, _) = draw(&mut imgui, &mut ws);
    assert_eq!(seek.layer_revisions, ws.snapshot().layer_revisions);
    assert!(seek.layer_revisions.playhead > first.layer_revisions.playhead);
    assert_eq!(
        seek.layer_revisions.static_content,
        first.layer_revisions.static_content
    );
    assert_eq!(seek.header_rows_revision, first.header_rows_revision);
    assert_eq!(seek.row_metrics, ws.header_row_metrics());
    // Dear ImGui enables ConfigMacOSXBehaviors on macOS, remapping Ctrl+Left-Click to
    // Right-Click; Command (ModSuper) is the native macOS toggle-selection modifier.
    let toggle = if cfg!(target_os = "macos") {
        Key::ModSuper
    } else {
        Key::ModCtrl
    };
    let mut previous = seek;
    for (index, modifier, expected) in [
        (0, None, &[a][..]),
        (1, Some(Key::ModShift), &[a, b][..]),
        (0, Some(toggle), &[b][..]),
        (0, None, &[a][..]),
    ] {
        let row = ws.header_rows()[index];
        imgui.mouse([
            origin[0] + 56.,
            origin[1] + row.row_y_px + row.height_px * 0.5,
        ]);
        for key in [Key::ModShift, toggle] {
            imgui
                .context
                .io_mut()
                .add_key_event(key, Some(key) == modifier);
        }
        draw(&mut imgui, &mut ws);
        for down in [true, false] {
            imgui.button(MouseButton::Left, down);
            let (out, _) = draw(&mut imgui, &mut ws);
            assert_eq!(out.header_rows_revision, ws.header_rows_revision());
            assert!(out.header_rows_revision >= previous.header_rows_revision);
            assert!(out.layer_revisions.static_content >= previous.layer_revisions.static_content);
            assert!(out.committed.is_none());
            previous = out;
        }
        assert_eq!(ws.session().selection.tracks, expected);
        assert!(previous.changes.selection_changed);
        assert!(previous.updated_layers.selection);
        let snapshot = ws.snapshot();
        for (index, row) in snapshot.visible_rows.iter().enumerate() {
            assert_eq!(
                snapshot.interaction.is_row_selected(index),
                expected.contains(&row.track_id)
            );
        }
    }
    assert_eq!(previous.header_rows_revision, first.header_rows_revision);
    assert!(previous.layer_revisions.selection > first.layer_revisions.selection);
}

#[test]
fn sheet_cage_vertices_follow_selected_row() {
    let (mut ws, _, track, _, b) = authored_keys();
    ws.session_mut().selection.keys.push((track, b));
    ws.session_mut().retime_cage_enabled = true;
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let ui = imgui.context.frame();
    let mut origin = 0.;
    ui.window("Cage")
        .size(Headless::SIZE, Condition::Always)
        .build(|| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
            origin = outliner_origin(ui, &ws.session().viewport)[1];
        });
    let (top, bottom) = ws
        .snapshot()
        .retime_cage_px
        .unwrap()
        .sheet_y_range_px
        .unwrap();
    let color = dear_imgui_rs::ImColor32::from(config.theme.retime).to_bits();
    let frame = imgui.context.render_legacy();
    let mut bounds = (f32::INFINITY, f32::NEG_INFINITY);
    for list in frame.draw_data().draw_lists() {
        for v in list.vtx_buffer().iter().filter(|v| v.col == color) {
            bounds.0 = bounds.0.min(v.pos[1] - origin);
            bounds.1 = bounds.1.max(v.pos[1] - origin);
        }
    }
    // Handles extend three pixels across each row boundary, including antialiasing.
    assert!((bounds.0 - (top - 3.)).abs() <= 1.);
    assert!((bounds.1 - (bottom + 3.)).abs() <= 1.);
}

#[test]
fn retime_cage_draw_commands_clip_to_owning_pane_and_render_flat_graph_cage() {
    use dopesheet::transaction::{EditDelta, EditOp};
    use dopesheet::view::{ViewMode, YAxisMode};
    let (mut ws, _, track, a, b) = authored_keys();
    // Equal values give a zero-height graph cage (top == bottom).
    let mut kb = ws.doc().curve_track(track).unwrap().key(b).unwrap();
    kb.value = ws.doc().curve_track(track).unwrap().key(a).unwrap().value;
    let delta = EditDelta::new(
        ws.doc(),
        vec![EditOp::UpdateCurveKey {
            track,
            id: b,
            key: kb,
        }],
    );
    ws.apply_edit(&delta, "Flatten key").unwrap();
    ws.session_mut().viewport.mode = ViewMode::Split {
        split_ratio: 0.45,
        y_mode: YAxisMode::Raw,
    };
    ws.session_mut().selection.keys.clear();
    ws.session_mut()
        .selection
        .keys
        .extend([(track, a), (track, b)]);
    ws.session_mut().retime_cage_enabled = true;

    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let ui = imgui.context.frame();
    let mut origin = 0.;
    ui.window("CageClip")
        .size(Headless::SIZE, Condition::Always)
        .build(|| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
            origin = outliner_origin(ui, &ws.session().viewport)[1];
        });
    let cage = ws.snapshot().retime_cage_px.unwrap();
    let (gy0, gy1) = cage.y_range_px.unwrap();
    assert_eq!(gy0, gy1);
    let panes = ws.session().viewport.pane_y_ranges();
    let (sheet_top, sheet_bottom) = panes.dopesheet.unwrap();
    let (graph_top, graph_bottom) = panes.graph.unwrap();
    let color = dear_imgui_rs::ImColor32::from(config.theme.retime).to_bits();
    let frame = imgui.context.render_legacy();

    let mut saw_sheet = false;
    let mut saw_graph = false;
    for list in frame.draw_data().draw_lists() {
        let vtx = list.vtx_buffer();
        let idx = list.idx_buffer();
        for cmd in list.commands() {
            let dear_imgui_rs::DrawCmd::Elements { count, cmd_params } = cmd else {
                continue;
            };
            let start = cmd_params.idx_offset;
            let has_retime = idx[start..start + count]
                .iter()
                .any(|&i| vtx[cmd_params.vtx_offset + usize::from(i)].col == color);
            if !has_retime {
                continue;
            }
            let clip_top = cmd_params.clip_rect[1] - origin;
            let clip_bottom = cmd_params.clip_rect[3] - origin;
            if clip_top >= sheet_top - 0.5 && clip_bottom <= sheet_bottom + 0.5 {
                saw_sheet = true;
            } else if clip_top >= graph_top - 0.5 && clip_bottom <= graph_bottom + 0.5 {
                saw_graph = true;
            } else {
                panic!(
                    "retime draw cmd clip [{clip_top}, {clip_bottom}] escaped panes \
                     sheet=[{sheet_top}, {sheet_bottom}] graph=[{graph_top}, {graph_bottom}]"
                );
            }
        }
    }
    assert!(saw_sheet, "expected pane-clipped sheet retime cage");
    assert!(saw_graph, "expected pane-clipped flat graph retime cage");
}

#[test]
fn split_is_clamped_and_drop_frame_requires_a_compatible_timebase() {
    use dopesheet::time::ruler::RulerMode;
    use dopesheet::view::{ViewMode, YAxisMode};
    let (mut ws, ..) = authored_keys();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    for (split_ratio, expected, supported) in
        [(0., 0.1, false), (1., 0.9, false), (f32::NAN, 0.5, true)]
    {
        if supported {
            let mut tb = ws.doc().timebase().clone();
            tb.frame_rate = FrameRate::NTSC_29_97;
            ws.doc_mut().set_timebase(tb).unwrap();
        }
        ws.session_mut().viewport.mode = ViewMode::Split {
            split_ratio,
            y_mode: YAxisMode::Raw,
        };
        ws.session_mut().viewport.ruler_mode = RulerMode::Smpte { drop_frame: true };
        imgui.frame(|ui| {
            widget
                .show(ui, "timeline", &mut ws, &TimelineWidgetConfig::default())
                .unwrap();
        });
        assert_eq!(
            ws.session().viewport.mode,
            ViewMode::Split {
                split_ratio: expected,
                y_mode: YAxisMode::Raw
            }
        );
        assert_eq!(
            ws.session().viewport.ruler_mode,
            RulerMode::Smpte {
                drop_frame: supported
            }
        );
    }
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
    let allocations = allocation_counter::measure(|| {
        let mut items = crate::history_panel::history_items(history);
        assert_eq!(items.next(), Some((0, "Start of history", true)));
        assert_eq!(items.next(), Some((1, "Toggle track flag", true)));
        assert_eq!(items.next(), Some((2, "Toggle track flag", false)));
        assert_eq!(items.next(), None);
    });
    assert_eq!(allocations.bytes_total, 0);
}

#[test]
fn split_and_header_resize_are_anchored_and_exclusive() {
    use dopesheet::view::{ViewMode, YAxisMode};
    let (mut ws, ..) = authored_keys();
    ws.set_view_mode(ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    })
    .unwrap();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut imgui = Headless::new();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let split = origin[1] + ws.session().viewport.pane_y_ranges().graph.unwrap().0;
    let header = origin[0] + config.track_header_width;
    for (start, end) in [
        ([header + 90.0, split + 3.0], [header + 90.0, split + 43.0]),
        ([header - 3.0, split], [header + 42.0, split]),
    ] {
        for (point, button) in [(start, Some(true)), (end, None), (end, Some(false))] {
            imgui.mouse(point);
            if let Some(down) = button {
                imgui.button(MouseButton::Left, down);
            }
            imgui.frame(|ui| {
                let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
                assert!(out.captured_button.is_none());
                assert!(!out.changes.document_changed && !out.changes.selection_changed);
            });
        }
    }
    let view = ws.session().viewport;
    assert!((view.pane_y_ranges().graph.unwrap().0 + origin[1] - split - 40.0).abs() < 0.01);
    assert!((view.layout.header_width_px - config.track_header_width - 45.0).abs() < 0.01);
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
        theme.row_color(rows[0], snapshot.interaction.is_row_selected(0)),
        theme.row
    );
    assert_eq!(
        theme.row_color(rows[1], snapshot.interaction.is_row_selected(1)),
        theme.alternate_row
    );
    assert_eq!(
        theme.row_color(rows[2], snapshot.interaction.is_row_selected(2)),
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
    let mut imgui = Headless::new();
    imgui.size = [420.0, 220.0];
    for theme in [
        crate::TimelineTheme::light_studio(),
        crate::TimelineTheme::high_contrast(),
    ] {
        let config = TimelineWidgetConfig {
            theme,
            ..Default::default()
        };
        let mut widget = TimelineWidget::new();
        let mut empty = DopesheetWorkspace::new(DocId(903), Viewport2D::default());
        imgui.frame(|ui| {
            widget.show(ui, "empty", &mut empty, &config).unwrap();
        });
        assert_eq!(empty.snapshot().visible_rows.as_slice(), []);
        let (mut ws, ..) = mixed_rows();
        imgui.frame(|ui| {
            widget.show(ui, "narrow", &mut ws, &config).unwrap();
        });
        assert!(ws.session().viewport.canvas_px.0 > 200.0);
        assert!(ws.snapshot().visible_rows.len() >= 2);
    }
}

#[test]
fn nice_axis_grid_vertices_land_at_the_projected_values() {
    use dopesheet::view::{ViewMode, YAxisMode};
    let (mut ws, ..) = mixed_rows();
    ws.mutate_viewport(|v| {
        v.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        };
        v.value_min = -0.817;
        v.value_max = 0.917;
    })
    .unwrap();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let ui = imgui.context.frame();
    let mut origin = 0.0;
    ui.window("Axis")
        .size(Headless::SIZE, Condition::Always)
        .build(|| {
            TimelineWidget::new()
                .show(ui, "timeline", &mut ws, &config)
                .unwrap();
            origin = outliner_origin(ui, &ws.session().viewport)[1];
        });
    let frame = imgui.context.render_legacy();
    let axis = ws.snapshot().value_axis(&ws.session().viewport).unwrap();
    let mut lines = 0;
    for tick in axis.ticks_iter(56.0) {
        let color = dear_imgui_rs::ImColor32::from(crate::theme::alpha(
            config.theme.grid,
            if tick.is_zero { 0.70 } else { 0.26 },
        ))
        .to_bits();
        assert!(
            frame.draw_data().draw_lists().any(|list| list
                .vtx_buffer()
                .iter()
                .any(|v| v.col == color && (v.pos[1] - origin - tick.y_px).abs() < 1.5)),
            "missing grid line at {tick:?}"
        );
        lines += 1;
    }
    assert!(lines >= 3);
}

#[test]
fn marker_label_typing_commits_once_on_deactivation() {
    let (mut ws, _, _, _, marker) = mixed_rows();
    ws.session_mut().selection.markers.push(marker);
    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    let mut point = [0.0; 2];
    imgui.frame(|ui| {
        let [x, y] = ui.cursor_screen_pos();
        point = [
            x + 80.0,
            y + ui.text_line_height_with_spacing() + ui.frame_height() * 0.5,
        ];
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    imgui.mouse(point);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            inspector.show(ui, "marker", &mut ws).unwrap();
        });
    }
    for ch in ['A', 'B', 'C'] {
        imgui.context.io_mut().add_input_character(ch);
        imgui.frame(|ui| {
            inspector.show(ui, "marker", &mut ws).unwrap();
        });
    }
    assert_eq!(ws.doc().marker(marker).unwrap().label, "Cue");
    assert_eq!(ws.history().undo_len(), 0);
    imgui.mouse([700.0, 300.0]);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    assert_eq!(ws.doc().marker(marker).unwrap().label, "CueABC");
    assert_eq!(ws.history().undo_len(), 1);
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
    let mut imgui = Headless::new();
    for expected in [
        CaptureEffect::Release(Button::Primary),
        CaptureEffect::NoChange,
    ] {
        imgui.frame(|ui| {
            assert_eq!(
                widget
                    .show_pane(
                        ui,
                        "timeline",
                        &mut host,
                        pane,
                        &TimelineWidgetConfig::default()
                    )
                    .unwrap()
                    .capture,
                expected
            );
        });
    }
}
