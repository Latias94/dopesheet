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
) -> Option<OutlinerCommand> {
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
    let mut action = None;
    if let Some((top, bottom)) = panes
        .dopesheet
        .or(panes.graph)
        .filter(|(top, bottom)| top < bottom)
    {
        let min = panel.point([0.0, top]);
        let max = panel.point([width, bottom]);
        let _clip = ui.push_clip_rect(min, max, true);
        for &row in rows {
            action = track_row(ui, panel, width, row, ws).or(action);
        }
        if panes.graph.is_some() {
            panel.line([0.0, bottom], [width, bottom], theme.border, 1.0);
        }
    }
    panel.line([width - 0.5, 0.0], [width - 0.5, height], theme.border, 1.0);
    action
}

fn track_row(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    row: VisibleTrackRow,
    ws: &TimelineEditor<'_>,
) -> Option<OutlinerCommand> {
    let doc = ws.doc();
    let track = row.track_id;
    let caps = ws.edit_capabilities();
    let editable = caps.contains(Caps::HIERARCHY);
    let entry = doc.track(track)?;
    let props = entry.properties();
    let theme = panel.theme;
    let top = row.row_y_px;
    let bottom = top + row.height_px;
    let center = top.midpoint(bottom);
    let flags_start = width - if width >= 144.0 { 76.0 } else { 4.0 };
    let content_x = (10.0 + row.depth as f32 * 12.0).min((flags_start - 28.0).max(0.0));
    panel.fill([0.0, top], [width, bottom], theme.row_color(row), 0.0);
    panel.line(
        [0.0, bottom],
        [width, bottom],
        alpha(theme.border, 0.55),
        1.0,
    );
    let _slot = ui.push_id(track.index() as i32);
    let _generation = ui.push_id(track.generation() as i32);
    let group = row.kind == VisibleTrackKind::Group;
    let mut action = None;
    let start = if group { content_x + 22.0 } else { content_x };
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

        ui.set_cursor_screen_pos(panel.point([content_x, top]));
        if ui.invisible_button("##collapse", [22.0, row.height_px]) {
            action = Some(OutlinerCommand::ToggleCollapsed(track));
        }
        if ui.is_item_hovered() || ui.is_item_active() {
            panel.fill(
                [content_x + 1.0, top + 1.0],
                [content_x + 21.0, bottom - 1.0],
                alpha(theme.snap, if ui.is_item_active() { 0.35 } else { 0.16 }),
                6.0,
            );
        }
        panel.stroke(points, theme.muted_text, 1.5);
    }
    if flags_start > start + 1.0 {
        ui.set_cursor_screen_pos(panel.point([start, top]));
        if ui.invisible_button("##select", [flags_start - start, row.height_px])
            && caps.contains(Caps::SELECTION)
        {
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
                let _disabled =
                    ui.begin_disabled_with_cond(!editable || row.effective_locked || !available);
                if ui.menu_item(label) {
                    action = Some(OutlinerCommand::MoveSibling { track, forward });
                }
            }
        }
        if !props.name.is_empty() {
            tooltip(ui, &props.name);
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
            ui.text(if props.name.is_empty() {
                "Move track"
            } else {
                &props.name
            });
        }
        if let Some(target) = ui.drag_drop_target()
            && let Some(Ok(drop)) =
                target.accept_payload::<TrackDrag, _>(TRACK_PAYLOAD, DragDropTargetFlags::PEEK_ONLY)
        {
            let source = drop.data.track;
            let placement = if ui.mouse_pos()[1] < panel.origin[1] + center {
                SiblingPlacement::Before
            } else {
                SiblingPlacement::After
            };
            if editable
                && doc.validate_stamp(drop.data.stamp).is_ok()
                && let Ok(Some((parent, index))) = sibling_anchor(doc, source, track, placement)
            {
                let y = match placement {
                    SiblingPlacement::Before => top,
                    SiblingPlacement::After => bottom,
                };
                panel.line([start, y], [width - 3.0, y], theme.snap, 2.0);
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
    if width >= 144.0 {
        for (index, (label, flag, hint)) in [
            ("M", TrackFlags::MUTE, "Mute track"),
            ("S", TrackFlags::SOLO, "Solo track"),
            ("L", TrackFlags::LOCKED, "Lock track"),
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = props.flags.contains(flag);
            let unlock = flag == TrackFlags::LOCKED
                && row.locked
                && entry
                    .parent()
                    .is_none_or(|p| doc.ensure_track_editable(p).is_ok());
            let _disabled = ui.begin_disabled_with_cond(
                !caps.contains(Caps::TRACK_PROPERTIES) || (row.effective_locked && !unlock),
            );
            let x = flags_start + index as f32 * 24.0;
            let button_height = row.height_px.clamp(20.0, 24.0);
            ui.set_cursor_screen_pos(panel.point([x, center - button_height * 0.5]));
            if ui.invisible_button(label, [22.0, button_height]) {
                action = Some(OutlinerCommand::ToggleFlag { track, flag });
            }
            if enabled || ui.is_item_hovered() || ui.is_item_active() {
                panel.fill(
                    [x + 1.0, center - button_height * 0.5 + 1.0],
                    [x + 21.0, center + button_height * 0.5 - 1.0],
                    if ui.is_item_active() {
                        alpha(theme.snap, 0.35)
                    } else if ui.is_item_hovered() {
                        alpha(theme.snap, 0.16)
                    } else {
                        theme.selected_row
                    },
                    6.0,
                );
            }
            panel.text(
                [x + (22.0 - ui.calc_text_size(label)[0]) * 0.5, y],
                if enabled {
                    theme.snap
                } else {
                    theme.muted_text
                },
                label,
            );
            tooltip(ui, hint);
        }
    }
    action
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
