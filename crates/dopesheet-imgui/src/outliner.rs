use dear_imgui_rs::{DragDropPayloadCond, DragDropTargetFlags, Key, MouseButton, Ui};
use dopesheet::DocumentStamp;
use dopesheet::format::format_unit_suffix as append_unit;
use dopesheet::interaction::{EditCapabilities as Caps, Modifiers, SelectionSet};
use dopesheet::model::{TimelineDoc, TrackFlags, UnitTag};
use dopesheet::studio::{DropZone, OutlinerController, OutlinerFlag};
use dopesheet::transaction::EditOutcome;
use dopesheet::view::{VisibleTrackKind, VisibleTrackRow};
use dopesheet::{OutlinerCommand, TimelineEditor, TrackId};

use crate::StackLabel;
use crate::draw::Canvas;
use crate::theme::alpha;
use crate::widget::tooltip;

const TRACK_PAYLOAD: &str = "dopesheet-track";

#[derive(Clone, Copy)]
struct TrackDrag {
    stamp: DocumentStamp,
    track: TrackId,
}

pub(crate) enum OutlinerAction {
    Command(OutlinerCommand),
    Selection(SelectionSet),
    Edit {
        outcome: EditOutcome,
        label: &'static str,
    },
}

pub(crate) fn track_headers(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &TimelineEditor<'_>,
    controller: &OutlinerController,
) {
    let viewport = &ws.session().viewport;
    let theme = panel.theme;
    let height = viewport.canvas_px.1;
    let ruler = viewport.layout.ruler_height_px.min(height);
    let panes = viewport.pane_y_ranges();
    let _panel_clip = panel
        .draw
        .push_clip_rect(panel.origin, panel.point([width, height]), true);
    panel.fill([0.0, 0.0], [width, height], theme.canvas, 0.0);
    panel.fill([0.0, 0.0], [width, ruler], theme.header, 0.0);
    panel.line([0.0, ruler], [width, ruler], theme.border, 1.0);
    if width >= 90.0 && ruler >= ui.text_line_height() {
        let title = if panes.dopesheet.is_some() {
            "TRACKS"
        } else {
            "CHANNELS"
        };
        panel.text(
            [12.0, (ruler - ui.text_line_height()) * 0.5],
            theme.muted_text,
            title,
        );
    }
    if let Some((top, bottom)) = panes
        .dopesheet
        .or(panes.graph)
        .filter(|(top, bottom)| top < bottom)
    {
        let _clip =
            panel
                .draw
                .push_clip_rect(panel.point([0.0, top]), panel.point([width, bottom]), true);
        let snapshot = ws.snapshot();
        for (index, &row) in snapshot.visible_rows.iter().enumerate() {
            if let Some(entry) = ws.doc().track(row.track_id) {
                let layout = RowLayout::new(width, row);
                panel.row_background(snapshot, index, width);
                paint_row(ui, panel, width, row, layout, entry, controller);
            }
        }
        if panes.graph.is_some() {
            panel.line([0.0, bottom], [width, bottom], theme.border, 1.0);
        }
    }
    panel.line([width - 0.5, 0.0], [width - 0.5, height], theme.border, 1.0);
}

const TRACK_FLAGS: [(TrackFlags, OutlinerFlag, &str, &str); 3] = [
    (TrackFlags::MUTE, OutlinerFlag::Muted, "Mute track", "M"),
    (TrackFlags::SOLO, OutlinerFlag::Solo, "Solo track", "S"),
    (TrackFlags::LOCKED, OutlinerFlag::Locked, "Lock track", "L"),
];

#[derive(Clone, Copy)]
struct RowLayout {
    top: f32,
    bottom: f32,
    center: f32,
    content_x: f32,
    name_x: f32,
    flags_start: f32,
    buttons: bool,
    group: bool,
}

impl RowLayout {
    fn new(width: f32, row: VisibleTrackRow) -> Self {
        let top = row.row_y_px;
        let bottom = top + row.height_px;
        let buttons = width >= 144.0 && row.height_px >= 14.0;
        let flags_start = width - if buttons { 76.0 } else { 4.0 };
        let content_x = (10.0 + row.depth as f32 * 12.0).min((flags_start - 28.0).max(0.0));
        let group = row.kind == VisibleTrackKind::Group;
        let name_x = if group { content_x + 22.0 } else { content_x };
        Self {
            top,
            bottom,
            center: top.midpoint(bottom),
            content_x,
            name_x,
            flags_start,
            buttons,
            group,
        }
    }

    fn flag_rect(self, index: usize, height: f32) -> ([f32; 2], [f32; 2]) {
        let x = self.flags_start + index as f32 * 24.0;
        let half = height.min(22.0) * 0.5;
        ([x, self.center - half], [x + 22.0, self.center + half])
    }
}

pub(crate) fn header_input(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &TimelineEditor<'_>,
    controller: &mut OutlinerController,
) -> Option<OutlinerAction> {
    let panes = ws.session().viewport.pane_y_ranges();
    let (top, bottom) = panes.dopesheet.or(panes.graph)?;
    let right = (width - 4.0).max(0.0);
    if top >= bottom || right <= 0.0 {
        return None;
    }
    let min = panel.point([0.0, top]);
    let max = panel.point([right, bottom]);
    let _clip = ui.push_clip_rect(min, max, true);
    let mut action = None;
    let rows = ws.header_rows();
    for &row in rows {
        let layout = RowLayout::new(width, row);
        let row_top = layout.top.max(top);
        let row_bottom = layout.bottom.min(bottom);
        if row_top < row_bottom {
            action = row_input(
                ui,
                panel,
                row,
                layout,
                ws,
                rows,
                controller,
                [right, row_top, row_bottom],
            )
            .or(action);
        }
    }
    if controller.is_painting_flags() {
        if !ui.is_window_focused() || ui.is_key_pressed(Key::Escape) {
            controller.cancel_flag_paint();
        } else if ui.is_mouse_down(MouseButton::Left) {
            let [mx, my] = ui.mouse_pos();
            let local_x = mx - panel.origin[0];
            let local_y = my - panel.origin[1];
            if local_x >= 0.0 && local_x <= width && local_y >= top && local_y <= bottom {
                for &row in rows {
                    let row_top = row.row_y_px.max(top);
                    let row_bottom = (row.row_y_px + row.height_px).min(bottom);
                    if local_y >= row_top && local_y < row_bottom {
                        let editable = TRACK_FLAGS.iter().any(|&(bit, oflag, _, _)| {
                            controller
                                .painted_flag_override(row.track_id, oflag)
                                .is_some()
                                || flag_editable(ws, row, bit)
                        });
                        if editable {
                            controller.paint_visit_track(row.track_id);
                        }
                        break;
                    }
                }
            }
        } else if let Ok(outcome) = controller.finish_flag_paint(ws.doc())
            && !matches!(outcome, EditOutcome::NoChange)
        {
            action = Some(OutlinerAction::Edit {
                outcome,
                label: "Toggle track flag",
            });
        }
    }
    action
}

fn flag_editable(ws: &TimelineEditor<'_>, row: VisibleTrackRow, flag: TrackFlags) -> bool {
    ws.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
        && (!row.effective_locked
            || (flag == TrackFlags::LOCKED
                && row.locked
                && ws
                    .doc()
                    .track(row.track_id)
                    .and_then(dopesheet::model::TrackEntry::parent)
                    .is_none_or(|parent| ws.doc().ensure_track_editable(parent).is_ok())))
}

#[allow(clippy::too_many_arguments)]
fn row_input(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    row: VisibleTrackRow,
    layout: RowLayout,
    ws: &TimelineEditor<'_>,
    visible_rows: &[VisibleTrackRow],
    controller: &mut OutlinerController,
    [right, row_top, row_bottom]: [f32; 3],
) -> Option<OutlinerAction> {
    let doc = ws.doc();
    let track = row.track_id;
    let caps = ws.edit_capabilities();
    let editable = caps.contains(Caps::HIERARCHY);
    let entry = doc.track(track)?;
    let name = &entry.properties().name;
    let _slot = ui.push_id(track.index() as i32);
    let _generation = ui.push_id(track.generation() as i32);
    let mut action = None;
    let button = |id, [x, y]: [f32; 2], [x1, y1]: [f32; 2]| {
        let (y, y1) = (y.max(row_top), y1.min(row_bottom));
        let x1 = x1.min(right);
        if x1 <= x || y1 <= y {
            return None;
        }
        ui.set_cursor_screen_pos(panel.point([x, y]));
        Some(ui.invisible_button(id, [x1 - x, y1 - y]))
    };
    if layout.group
        && button(
            "##collapse",
            [layout.content_x, row_top],
            [layout.name_x, row_bottom],
        ) == Some(true)
    {
        action = Some(OutlinerAction::Command(OutlinerCommand::ToggleCollapsed(
            track,
        )));
    }
    if let Some(clicked) = button(
        "##select",
        [layout.name_x, row_top],
        [layout.flags_start, row_bottom],
    ) {
        if clicked && caps.contains(Caps::SELECTION) {
            let io = ui.io();
            let modifiers = Modifiers {
                shift: io.key_shift(),
                ctrl: io.key_ctrl(),
                alt: io.key_alt(),
                command: io.key_super(),
            };
            let next =
                controller.click_track(visible_rows, &ws.session().selection, track, modifiers);
            action = Some(OutlinerAction::Selection(next));
        }
        if let Some(_menu) = ui.begin_popup_context_item() {
            let list = siblings(doc, entry.parent());
            let index = list.iter().position(|&id| id == track)?;
            for (label, forward, available) in [
                ("Move up", false, index > 0),
                ("Move down", true, index + 1 < list.len()),
            ] {
                if ui.menu_item_enabled_selected_no_shortcut(
                    label,
                    false,
                    editable && !row.effective_locked && available,
                ) {
                    action = Some(OutlinerAction::Command(OutlinerCommand::MoveSibling {
                        track,
                        forward,
                    }));
                }
            }
            for (flag, _, label, _) in TRACK_FLAGS {
                if ui.menu_item_enabled_selected_no_shortcut(
                    label,
                    entry.properties().flags.contains(flag),
                    flag_editable(ws, row, flag),
                ) {
                    action = Some(OutlinerAction::Command(OutlinerCommand::ToggleFlag {
                        track,
                        flag,
                    }));
                }
            }
        }
        if !name.is_empty() {
            tooltip(ui, name);
        }
        if editable
            && !row.effective_locked
            && let Some(_source) = ui
                .drag_drop_source_config(TRACK_PAYLOAD)
                .condition(DragDropPayloadCond::Once)
                .begin_payload(TrackDrag {
                    stamp: doc.stamp(),
                    track,
                })
        {
            ui.text(if name.is_empty() { "Move track" } else { name });
        }
        if let Some(target) = ui.drag_drop_target()
            && let Some(Ok(drop)) =
                target.accept_payload::<TrackDrag, _>(TRACK_PAYLOAD, DragDropTargetFlags::PEEK_ONLY)
        {
            let source = drop.data.track;
            let pointer_y = ui.mouse_pos()[1] - panel.origin[1];
            let zone = OutlinerController::compute_drop_zone(
                layout.top,
                row.height_px,
                pointer_y,
                row.kind,
            );
            if editable
                && source != track
                && doc.validate_stamp(drop.data.stamp).is_ok()
                && let Ok(outcome) = preview_reparent(doc, source, track, zone)
                && !matches!(outcome, EditOutcome::NoChange)
            {
                {
                    let draw = ui.get_foreground_draw_list();
                    let _clip = draw.push_clip_rect(
                        panel.point([0.0, row_top]),
                        panel.point([right, row_bottom]),
                        true,
                    );
                    match zone {
                        DropZone::Above => {
                            draw.add_line(
                                panel.point([layout.name_x, row_top]),
                                panel.point([right, row_top]),
                                panel.theme.snap,
                            )
                            .thickness(2.0)
                            .build();
                        }
                        DropZone::Below => {
                            draw.add_line(
                                panel.point([layout.name_x, row_bottom]),
                                panel.point([right, row_bottom]),
                                panel.theme.snap,
                            )
                            .thickness(2.0)
                            .build();
                        }
                        DropZone::InsideGroup => {
                            draw.add_rect(
                                panel.point([layout.name_x, row_top + 1.0]),
                                panel.point([right - 1.0, row_bottom - 1.0]),
                                panel.theme.snap,
                            )
                            .rounding(3.0)
                            .thickness(1.5)
                            .build();
                        }
                    }
                }
                if drop.delivery {
                    controller.begin_reparent_drag(source);
                    if let Ok(committed) = controller.finish_reparent_drop(doc, track, zone)
                        && !matches!(committed, EditOutcome::NoChange)
                    {
                        action = Some(OutlinerAction::Edit {
                            outcome: committed,
                            label: "Move track",
                        });
                    }
                }
            }
        }
    }
    if layout.buttons {
        for (index, (flag, oflag, hint, label)) in TRACK_FLAGS.into_iter().enumerate() {
            let can_edit = flag_editable(ws, row, flag);
            let _disabled = ui.begin_disabled_with_cond(!can_edit);
            let (min, max) = layout.flag_rect(index, row.height_px);
            if button(label, min, max).is_some() {
                if can_edit && ui.is_item_activated() && !controller.is_painting_flags() {
                    let current = entry.properties().flags.contains(flag);
                    controller.begin_flag_paint(track, oflag, !current);
                }
                tooltip(ui, hint);
            }
        }
    }
    action
}

fn preview_reparent(
    doc: &TimelineDoc,
    source: TrackId,
    target: TrackId,
    zone: DropZone,
) -> dopesheet::error::Result<EditOutcome> {
    let mut probe = OutlinerController::new();
    probe.begin_reparent_drag(source);
    probe.finish_reparent_drop(doc, target, zone)
}

fn paint_row(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    row: VisibleTrackRow,
    layout: RowLayout,
    entry: &dopesheet::model::TrackEntry,
    controller: &OutlinerController,
) {
    let RowLayout {
        top,
        bottom,
        center,
        content_x,
        name_x: start,
        flags_start,
        buttons,
        group,
    } = layout;
    let theme = panel.theme;
    let props = entry.properties();
    let _row_clip =
        panel
            .draw
            .push_clip_rect(panel.point([0.0, top]), panel.point([width, bottom]), true);
    let accent = theme.track_accent(&row);
    // Left 3px channel accent stripe (follows ChannelRole X/Y/Z/W or 8-color curve cycle).
    panel.fill([0.0, top + 1.0], [3.0, bottom - 1.0], accent, 0.0);
    if group {
        let x = content_x + 8.0;
        let points = if row.collapsed {
            [[x, center - 4.0], [x + 4.0, center], [x, center + 4.0]]
        } else {
            [
                [x - 1.0, center - 2.0],
                [x + 3.0, center + 2.0],
                [x + 7.0, center - 2.0],
            ]
        };
        panel.stroke(points, theme.muted_text, 1.5);
    }
    let text_height = ui.text_line_height();
    let y = center - text_height * 0.5;
    let dimmed = row.inherited_muted || row.solo_dimmed;
    let color = if dimmed { theme.muted_text } else { theme.text };
    panel.fill(
        [start + 1.0, center - 3.0],
        [start + 7.0, center + 3.0],
        if dimmed { alpha(accent, 0.55) } else { accent },
        2.0,
    );
    let mut unit = StackLabel::<32>::new();
    append_unit(row.unit, &mut unit);
    let unit_width = ui.calc_text_size(unit.as_str())[0] + 10.0;
    let name_left = start + 13.0;
    let mut name_right = flags_start - 3.0;
    if row.unit != UnitTag::Unitless && name_right - name_left > unit_width + 32.0 {
        panel.fill(
            [name_right - unit_width, y - 1.0],
            [name_right, y + text_height + 1.0],
            theme.header,
            4.0,
        );
        panel.outline(
            [name_right - unit_width, y - 1.0],
            [name_right, y + text_height + 1.0],
            theme.border,
            4.0,
        );
        panel.text([name_right - unit_width + 5.0, y], theme.muted_text, &unit);
        name_right -= unit_width + 5.0;
    }
    if row.has_modifiers && name_right - name_left > 26.0 {
        name_right -= ui.calc_text_size("fx")[0];
        panel.text([name_right, y], theme.modifier, "fx");
        name_right -= 4.0;
    }
    if name_right > name_left {
        let _name_clip = panel.draw.push_clip_rect(
            panel.point([name_left, top]),
            panel.point([name_right, bottom]),
            true,
        );
        let name = if props.name.is_empty() {
            if group { "Group" } else { "Track" }
        } else {
            &props.name
        };
        panel.text([name_left, y], color, name);
    }
    if buttons {
        for (index, (flag, oflag, _, label)) in TRACK_FLAGS.into_iter().enumerate() {
            let (min, max) = layout.flag_rect(index, row.height_px);
            let direct = controller
                .painted_flag_override(row.track_id, oflag)
                .unwrap_or_else(|| props.flags.contains(flag));
            let inherited = match oflag {
                OutlinerFlag::Muted => row.inherited_muted && !direct,
                OutlinerFlag::Locked => row.effective_locked && !direct,
                OutlinerFlag::Solo => false,
            };
            let badge_color = match oflag {
                OutlinerFlag::Muted => theme.mute_active,
                OutlinerFlag::Solo => theme.solo_active,
                OutlinerFlag::Locked => theme.lock_active,
            };
            let [mx, my] = ui.mouse_pos();
            let [x, top] = panel.point(min);
            let [right, bottom] = panel.point(max);
            let [clip_left, clip_top] = panel.draw.clip_rect_min();
            let [clip_right, clip_bottom] = panel.draw.clip_rect_max();
            let hovered = ui.is_window_hovered()
                && (x.max(clip_left)..right.min(clip_right)).contains(&mx)
                && (top.max(clip_top)..bottom.min(clip_bottom)).contains(&my);
            if direct || inherited || hovered {
                let bg = if hovered {
                    alpha(theme.hover_accent, 0.18)
                } else if direct {
                    alpha(badge_color, 0.24)
                } else {
                    alpha(badge_color, 0.10)
                };
                panel.fill(
                    [min[0] + 1.0, min[1] + 1.0],
                    [max[0] - 1.0, max[1] - 1.0],
                    bg,
                    6.0,
                );
            }
            let text_color = if direct {
                badge_color
            } else if inherited {
                alpha(badge_color, 0.65)
            } else if hovered {
                theme.hover_accent
            } else {
                theme.muted_text
            };
            panel.text(
                [min[0] + (22.0 - ui.calc_text_size(label)[0]) * 0.5, y],
                text_color,
                label,
            );
        }
    }
}

fn siblings(doc: &TimelineDoc, parent: Option<TrackId>) -> &[TrackId] {
    parent.map_or_else(
        || doc.root_tracks(),
        |id| doc.children_of(id).unwrap_or_default(),
    )
}
