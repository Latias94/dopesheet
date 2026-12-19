use dear_imgui_rs::{DragDropPayloadCond, DragDropTargetFlags, Ui};
use dopesheet::DocumentStamp;
use dopesheet::TrackId;
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{EditCapabilities as Caps, SelectionIntent, plan_toggle_track_flag};
use dopesheet::model::{TimelineDoc, TrackFlags, UnitTag};
use dopesheet::view::{VisibleTrackKind, VisibleTrackRow};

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

#[derive(Clone, Copy)]
pub(crate) enum RowAction {
    Sibling(TrackId, bool),
    Select(TrackId),
    Collapse(TrackId),
    Flag(TrackId, TrackFlags, &'static str),
    Move(TrackId, TrackId, SiblingPlacement),
}

pub(crate) fn track_headers(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &TimelineEditor<'_>,
    rows: &[VisibleTrackRow],
) -> Option<RowAction> {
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
) -> Option<RowAction> {
    let doc = ws.doc();
    let track = row.track_id;
    let caps = ws.edit_capabilities();
    let editable = caps.contains(Caps::HIERARCHY);
    let entry = doc.track(track)?;
    let props = entry.properties();
    let theme = panel.theme;
    let viewport = &ws.session().viewport;
    let top = row.row_y_px;
    let bottom = top + row.height_px;
    let center = top.midpoint(bottom);
    let move_buttons = width >= 208.0;
    let flags_start = width
        - if move_buttons {
            101.0
        } else if width >= 144.0 {
            63.0
        } else {
            3.0
        };
    let content_x = (10.0 + row.depth as f32 * 12.0).min((flags_start - 28.0).max(0.0));
    panel.fill(
        [0.0, top],
        [width, bottom],
        theme.row_color(
            row,
            viewport.layout.row_height_px,
            viewport.layout.ruler_height_px,
            viewport.scroll_y_px,
        ),
        0.0,
    );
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
    let start = if group { content_x + 14.0 } else { content_x };
    if group {
        let x = content_x + 3.0;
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
        ui.set_cursor_screen_pos(panel.point([content_x, top]));
        if ui.invisible_button("##collapse", [14.0, row.height_px]) {
            action = Some(RowAction::Collapse(track));
        }
    }
    if flags_start > start + 1.0 {
        ui.set_cursor_screen_pos(panel.point([start, top]));
        if ui.invisible_button("##select", [flags_start - start, row.height_px])
            && caps.contains(Caps::SELECTION)
        {
            action = Some(RowAction::Select(track));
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
                && matches!(sibling_anchor(doc, source, track, placement), Ok(Some(_)))
            {
                let y = match placement {
                    SiblingPlacement::Before => top,
                    SiblingPlacement::After => bottom,
                };
                panel.line([start, y], [width - 3.0, y], theme.snap, 2.0);
                if drop.delivery {
                    action = Some(RowAction::Move(source, track, placement));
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
        panel.text([name_right - unit_width + 5.0, y], theme.muted_text, &unit);
        name_right -= unit_width + 5.0;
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
            let x = flags_start + index as f32 * 19.0;
            let button_height = row.height_px.min(20.0);
            ui.set_cursor_screen_pos(panel.point([x, center - button_height * 0.5]));
            if ui.invisible_button(label, [17.0, button_height]) {
                action = Some(RowAction::Flag(track, flag, hint));
            }
            if enabled || ui.is_item_hovered() {
                panel.fill(
                    [x, center - button_height * 0.5],
                    [x + 17.0, center + button_height * 0.5],
                    if enabled {
                        theme.selected_row
                    } else {
                        theme.header
                    },
                    3.0,
                );
            }
            panel.text(
                [x + (17.0 - ui.calc_text_size(label)[0]) * 0.5, y],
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
    if move_buttons {
        let siblings = siblings(doc, entry.parent());
        let index = siblings.iter().position(|&sibling| sibling == track)?;
        let previous = index.checked_sub(1).and_then(|i| siblings.get(i));
        let next = siblings.get(index + 1);
        let locked = !editable || row.effective_locked;
        for (index, (label, hint, neighbor, placement)) in [
            ("^", "Move track up", previous, SiblingPlacement::Before),
            ("v", "Move track down", next, SiblingPlacement::After),
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = !locked && neighbor.is_some();
            let x = flags_start + (index + 3) as f32 * 19.0;
            let button_height = row.height_px.min(20.0);
            let _disabled = ui.begin_disabled_with_cond(!enabled);
            ui.set_cursor_screen_pos(panel.point([x, center - button_height * 0.5]));
            if ui.invisible_button(label, [17.0, button_height]) && enabled {
                action = Some(RowAction::Sibling(
                    track,
                    matches!(placement, SiblingPlacement::After),
                ));
            }
            if enabled && ui.is_item_hovered() {
                panel.fill(
                    [x, center - button_height * 0.5],
                    [x + 17.0, center + button_height * 0.5],
                    theme.header,
                    3.0,
                );
            }
            panel.text(
                [x + (17.0 - ui.calc_text_size(label)[0]) * 0.5, y],
                alpha(theme.muted_text, if enabled { 1.0 } else { 0.35 }),
                label,
            );
            tooltip(ui, hint);
        }
    }
    action
}

pub(crate) fn apply_row_action(ws: &mut TimelineEditor<'_>, action: RowAction) -> Result<bool> {
    match action {
        RowAction::Select(id) => {
            let changed = ws
                .session_mut()
                .selection
                .select_track(id, SelectionIntent::Replace);
            ws.sync_links()?;
            Ok(changed)
        }
        RowAction::Collapse(id) => ws.toggle_collapsed(id),
        RowAction::Flag(track, flag, label) => Ok(ws
            .apply_outcome(plan_toggle_track_flag(ws.doc(), track, flag)?, label)?
            .is_some()),
        RowAction::Sibling(track, forward) => Ok(ws.move_sibling(track, forward)?.is_some()),
        RowAction::Move(track, sibling, placement) => {
            let Some((parent, index)) = sibling_anchor(ws.doc(), track, sibling, placement)? else {
                return Ok(false);
            };
            Ok(ws.move_track(track, parent, index)?.is_some())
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
