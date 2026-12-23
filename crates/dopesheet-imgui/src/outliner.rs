use dear_imgui_rs::{DragDropPayloadCond, DragDropTargetFlags, Ui};
use dopesheet::DocumentStamp;
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{EditCapabilities as Caps, SelectionIntent};
use dopesheet::model::{TimelineDoc, TrackFlags, UnitTag};
use dopesheet::view::{VisibleTrackKind, VisibleTrackRow};
use dopesheet::{OutlinerCommand, TrackId};

use crate::StackLabel;
use crate::draw::Canvas;
use crate::theme::alpha;
use crate::widget::tooltip;
use dopesheet::TimelineEditor;
use dopesheet::format::format_unit_suffix as append_unit;

const TRACK_PAYLOAD: &str = "dopesheet-track";

#[derive(Clone, Copy)]
struct TrackDrag {
    stamp: DocumentStamp,
    track: TrackId,
}

#[derive(Clone, Copy)]
pub(crate) enum SiblingPlacement {
    Before,
    After,
}

pub(crate) fn track_headers(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &TimelineEditor<'_>,
    rows: &[VisibleTrackRow],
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
        for &row in rows {
            if let Some(entry) = ws.doc().track(row.track_id) {
                let layout = RowLayout::new(width, row);
                paint_row(ui, panel, width, row, layout, entry);
            }
        }
        if panes.graph.is_some() {
            panel.line([0.0, bottom], [width, bottom], theme.border, 1.0);
        }
    }
    panel.line([width - 0.5, 0.0], [width - 0.5, height], theme.border, 1.0);
}

const TRACK_FLAGS: [(TrackFlags, &str, &str); 3] = [
    (TrackFlags::MUTE, "Mute track", "M"),
    (TrackFlags::SOLO, "Solo track", "S"),
    (TrackFlags::LOCKED, "Lock track", "L"),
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
) -> Option<OutlinerCommand> {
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
    for &row in ws.header_rows() {
        let layout = RowLayout::new(width, row);
        let row_top = layout.top.max(top);
        let row_bottom = layout.bottom.min(bottom);
        if row_top < row_bottom {
            action = row_input(ui, panel, row, layout, ws, [right, row_top, row_bottom]).or(action);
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

fn row_input(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    row: VisibleTrackRow,
    layout: RowLayout,
    ws: &TimelineEditor<'_>,
    [right, row_top, row_bottom]: [f32; 3],
) -> Option<OutlinerCommand> {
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
        action = Some(OutlinerCommand::ToggleCollapsed(track));
    }
    if let Some(clicked) = button(
        "##select",
        [layout.name_x, row_top],
        [layout.flags_start, row_bottom],
    ) {
        if clicked && caps.contains(Caps::SELECTION) {
            let io = ui.io();
            let intent = if io.key_ctrl() || io.key_super() {
                SelectionIntent::Toggle
            } else if io.key_shift() {
                SelectionIntent::Extend
            } else {
                SelectionIntent::Replace
            };
            action = Some(OutlinerCommand::SelectTrack { track, intent });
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
                    action = Some(OutlinerCommand::MoveSibling { track, forward });
                }
            }
            for (flag, label, _) in TRACK_FLAGS {
                if ui.menu_item_enabled_selected_no_shortcut(
                    label,
                    entry.properties().flags.contains(flag),
                    flag_editable(ws, row, flag),
                ) {
                    action = Some(OutlinerCommand::ToggleFlag { track, flag });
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
            let after = ui.mouse_pos()[1] >= panel.origin[1] + layout.center;
            let placement = if after {
                SiblingPlacement::After
            } else {
                SiblingPlacement::Before
            };
            if editable
                && doc.validate_stamp(drop.data.stamp).is_ok()
                && let Ok(Some((parent, index))) = sibling_anchor(doc, source, track, placement)
            {
                let y = if after { row_bottom } else { row_top };
                {
                    let draw = ui.get_foreground_draw_list();
                    let _clip = draw.push_clip_rect(
                        panel.point([0.0, row_top]),
                        panel.point([right, row_bottom]),
                        true,
                    );
                    draw.add_line(
                        panel.point([layout.name_x, y]),
                        panel.point([right, y]),
                        panel.theme.snap,
                    )
                    .thickness(2.0)
                    .build();
                }
                if drop.delivery {
                    action = Some(OutlinerCommand::MoveTrack {
                        track: source,
                        parent,
                        index,
                    });
                }
            }
        }
    }
    if layout.buttons {
        for (index, (flag, hint, label)) in TRACK_FLAGS.into_iter().enumerate() {
            let _disabled = ui.begin_disabled_with_cond(!flag_editable(ws, row, flag));
            let (min, max) = layout.flag_rect(index, row.height_px);
            if let Some(clicked) = button(label, min, max) {
                if clicked {
                    action = Some(OutlinerCommand::ToggleFlag { track, flag });
                }
                tooltip(ui, hint);
            }
        }
    }
    action
}

fn paint_row(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    row: VisibleTrackRow,
    layout: RowLayout,
    entry: &dopesheet::model::TrackEntry,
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
    panel.fill([0.0, top], [width, bottom], theme.row_color(row), 0.0);
    panel.line(
        [0.0, bottom],
        [width, bottom],
        alpha(theme.border, 0.55),
        1.0,
    );
    let _row_clip =
        panel
            .draw
            .push_clip_rect(panel.point([0.0, top]), panel.point([width, bottom]), true);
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
    let color = if row.muted {
        theme.muted_text
    } else {
        theme.text
    };
    panel.fill(
        [start + 1.0, center - 3.0],
        [start + 7.0, center + 3.0],
        theme.track(row),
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
    if matches!(entry.kind(), dopesheet::model::TrackKind::Curve(curve) if !curve.modifiers().is_empty())
        && name_right - name_left > 26.0
    {
        name_right -= ui.calc_text_size("fx")[0];
        panel.text([name_right, y], theme.curve(2), "fx");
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
        for (index, (flag, _, label)) in TRACK_FLAGS.into_iter().enumerate() {
            let (min, max) = layout.flag_rect(index, row.height_px);
            let enabled = props.flags.contains(flag);
            let [mx, my] = ui.mouse_pos();
            let [x, top] = panel.point(min);
            let [right, bottom] = panel.point(max);
            let [clip_left, clip_top] = panel.draw.clip_rect_min();
            let [clip_right, clip_bottom] = panel.draw.clip_rect_max();
            let hovered = ui.is_window_hovered()
                && (x.max(clip_left)..right.min(clip_right)).contains(&mx)
                && (top.max(clip_top)..bottom.min(clip_bottom)).contains(&my);
            if enabled || hovered {
                panel.fill(
                    [min[0] + 1.0, min[1] + 1.0],
                    [max[0] - 1.0, max[1] - 1.0],
                    if hovered {
                        alpha(theme.snap, 0.16)
                    } else {
                        theme.selected_row
                    },
                    6.0,
                );
            }
            panel.text(
                [min[0] + (22.0 - ui.calc_text_size(label)[0]) * 0.5, y],
                if enabled {
                    theme.snap
                } else {
                    theme.muted_text
                },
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

fn sibling_anchor(
    doc: &TimelineDoc,
    track: TrackId,
    sibling: TrackId,
    placement: SiblingPlacement,
) -> Result<Option<(Option<TrackId>, usize)>> {
    doc.ensure_track_editable(track)?;
    let parent = doc
        .track(track)
        .ok_or(CoreError::InvalidHandle("track"))?
        .parent();
    let sibling_entry = doc
        .track(sibling)
        .ok_or(CoreError::InvalidHandle("sibling track"))?;
    if track == sibling || parent != sibling_entry.parent() {
        return Ok(None);
    }
    let siblings = siblings(doc, parent);
    let index = siblings
        .iter()
        .position(|&id| id == track)
        .ok_or(CoreError::InvalidHandle("track"))?;
    let neighbor = siblings
        .iter()
        .position(|&id| id == sibling)
        .ok_or(CoreError::InvalidHandle("sibling track"))?;
    let anchor = match placement {
        SiblingPlacement::Before => neighbor,
        SiblingPlacement::After => neighbor + 1,
    };
    if anchor == index || anchor == index + 1 {
        return Ok(None);
    }
    Ok(Some((parent, anchor - usize::from(index < anchor))))
}
