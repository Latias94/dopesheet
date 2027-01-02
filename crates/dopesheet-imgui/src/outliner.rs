use dear_imgui_rs::{DragDropPayloadCond, DragDropTargetFlags, ItemFlags, Key, MouseButton, Ui};
use dopesheet::DocumentStamp;
use dopesheet::format::format_unit_suffix as append_unit;
use dopesheet::interaction::{EditCapabilities as Caps, Modifiers, SelectionSet};
use dopesheet::model::{TimelineDoc, TrackFlags, UnitTag};
use dopesheet::studio::{
    DropZone, FilterChipState, InlineRenameState, OutlinerController, OutlinerFlag,
};
use dopesheet::transaction::{EditDelta, EditOutcome};
use dopesheet::view::{TrackKindFilter, VisibleTrackKind, VisibleTrackRow};
use dopesheet::{OutlinerCommand, TimelineEditor, TrackId};

use crate::StackLabel;
use crate::draw::Canvas;
use crate::theme::alpha;
use crate::widget::{Toolbar, toggle, tooltip};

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
    Delta {
        delta: EditDelta,
        label: &'static str,
    },
    ToggleCurvePin(TrackId),
    TogglePinRow(TrackId),
    BeginRename(TrackId),
}

/// Renders the structured v0.8 Outliner filter bar backed by [`FilterChipState`].
/// Keeps Search, Anim, and Sel at their canonical leading positions for layout stability.
pub(crate) fn filter_chip_bar(ui: &Ui, chips: &mut FilterChipState) -> bool {
    let mut toolbar = Toolbar::new(ui);

    let search_width = toolbar.width.clamp(1.0, 184.0);
    toolbar.item(search_width);
    ui.set_next_item_width(search_width);
    let mut changed = {
        // Keep Tab reserved for StudioFocusRing panel cycling instead of hijacking focus into search.
        let _no_tab = ui.push_item_flag(ItemFlags::NO_TAB_STOP, true);
        ui.input_text("##track-search", &mut chips.name_query)
            .hint("Search tracks")
            .build()
    };

    toolbar.item(43.0);
    if toggle(
        ui,
        "Anim",
        chips.animated_only,
        43.0,
        "Show animated tracks only",
    ) {
        chips.toggle_animated_only();
        changed = true;
    }

    toolbar.item(37.0);
    if toggle(
        ui,
        "Sel",
        chips.selected_only,
        37.0,
        "Show selected tracks only",
    ) {
        chips.toggle_selected_only();
        changed = true;
    }

    if toolbar.width >= 560.0 {
        toolbar.item(38.0);
        if toggle(
            ui,
            "Fx",
            chips.has_modifiers_only,
            38.0,
            "Show tracks with curve modifiers only",
        ) {
            chips.toggle_modifiers_only();
            changed = true;
        }

        let (lock_label, lock_on, lock_hint) = match chips.locked_filter {
            None => (
                "Lock",
                false,
                "Filter by lock state: All (click for Locked)",
            ),
            Some(true) => (
                "Locked",
                true,
                "Filter: Locked tracks only (click for Unlocked)",
            ),
            Some(false) => ("Unlk", true, "Filter: Unlocked tracks only (click for All)"),
        };
        toolbar.item(50.0);
        if toggle(ui, lock_label, lock_on, 50.0, lock_hint) {
            chips.cycle_locked_filter();
            changed = true;
        }

        for (label, width, bit, hint) in [
            ("Crv", 34.0, TrackKindFilter::CURVE, "Filter: Curve tracks"),
            (
                "Qat",
                34.0,
                TrackKindFilter::QUAT,
                "Filter: Quaternion tracks",
            ),
            ("Clp", 34.0, TrackKindFilter::CLIP, "Filter: Clip tracks"),
            (
                "Dsc",
                34.0,
                TrackKindFilter::DISCRETE,
                "Filter: Discrete tracks",
            ),
            (
                "Mrk",
                36.0,
                TrackKindFilter::MARKER,
                "Filter: Marker tracks",
            ),
        ] {
            let on = !chips.kind_mask.is_empty() && chips.kind_mask.contains(bit);
            toolbar.item(width);
            if toggle(ui, label, on, width, hint) {
                chips.toggle_kind(bit);
                changed = true;
            }
        }

        if chips.active_chip_count() > 0 || !chips.name_query.is_empty() {
            toolbar.item(30.0);
            if ui.button_with_size("X", [30.0, 0.0]) {
                chips.clear_all();
                changed = true;
            }
            tooltip(ui, "Clear all track filters");
        }
    } else {
        toolbar.item(50.0);
        let active_extra = chips.has_modifiers_only
            || chips.locked_filter.is_some()
            || !chips.kind_mask.is_empty();
        if toggle(ui, "Chips", active_extra, 50.0, "Structured track filters") {
            ui.open_popup("##filter-chips-popup");
        }
        if let Some(_popup) = ui.begin_popup("##filter-chips-popup") {
            if ui.menu_item_enabled_selected_no_shortcut(
                "Has Modifiers (Fx)",
                chips.has_modifiers_only,
                true,
            ) {
                chips.toggle_modifiers_only();
                changed = true;
            }
            let lock_text = match chips.locked_filter {
                None => "Lock: All",
                Some(true) => "Lock: Locked Only",
                Some(false) => "Lock: Unlocked Only",
            };
            if ui.menu_item(lock_text) {
                chips.cycle_locked_filter();
                changed = true;
            }
            ui.separator();
            for (label, bit) in [
                ("Curves", TrackKindFilter::CURVE),
                ("Quaternions", TrackKindFilter::QUAT),
                ("Clips", TrackKindFilter::CLIP),
                ("Discrete", TrackKindFilter::DISCRETE),
                ("Markers", TrackKindFilter::MARKER),
            ] {
                let on = !chips.kind_mask.is_empty() && chips.kind_mask.contains(bit);
                if ui.menu_item_enabled_selected_no_shortcut(label, on, true) {
                    chips.toggle_kind(bit);
                    changed = true;
                }
            }
            if chips.active_chip_count() > 0 || !chips.name_query.is_empty() {
                ui.separator();
                if ui.menu_item("Clear All Filters") {
                    chips.clear_all();
                    changed = true;
                }
            }
        }
    }

    changed
}

pub(crate) fn track_headers(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &TimelineEditor<'_>,
    controller: &OutlinerController,
    rename: &InlineRenameState,
) {
    let viewport = &ws.session().viewport;
    let theme = panel.theme;
    let height = viewport.canvas_px.1;
    let ruler = viewport.effective_ruler_height_px().min(height);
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
        let snapshot = ws.snapshot();
        let pinned_h = snapshot.pinned_rows_height_px.clamp(0.0, bottom - top);
        let scroll_top = top + pinned_h;
        if scroll_top < bottom {
            let _clip = panel.draw.push_clip_rect(
                panel.point([0.0, scroll_top]),
                panel.point([width, bottom]),
                true,
            );
            for (index, &row) in snapshot.visible_rows.iter().enumerate() {
                if !row.row_pinned
                    && let Some(entry) = ws.doc().track(row.track_id)
                {
                    let layout = RowLayout::new(width, row);
                    panel.row_background(snapshot, index, width);
                    let renaming_this = rename.active_track() == Some(row.track_id);
                    paint_row(
                        ui,
                        panel,
                        width,
                        row,
                        layout,
                        entry,
                        controller,
                        renaming_this,
                    );
                }
            }
        }
        if pinned_h > 0.0 {
            {
                let _clip = panel.draw.push_clip_rect(
                    panel.point([0.0, top]),
                    panel.point([width, scroll_top]),
                    true,
                );
                for (index, &row) in snapshot.visible_rows.iter().enumerate() {
                    if row.row_pinned
                        && let Some(entry) = ws.doc().track(row.track_id)
                    {
                        let layout = RowLayout::new(width, row);
                        panel.row_background(snapshot, index, width);
                        let renaming_this = rename.active_track() == Some(row.track_id);
                        paint_row(
                            ui,
                            panel,
                            width,
                            row,
                            layout,
                            entry,
                            controller,
                            renaming_this,
                        );
                    }
                }
            }
            let _pane_clip = panel.draw.push_clip_rect(
                panel.point([0.0, top]),
                panel.point([width, bottom]),
                true,
            );
            if scroll_top + 2.0 <= bottom {
                panel.fill(
                    [0.0, scroll_top],
                    [width, scroll_top + 2.0],
                    alpha(theme.canvas, 0.30),
                    0.0,
                );
            }
            panel.line([0.0, scroll_top], [width, scroll_top], theme.border, 1.5);
        }
        if panes.graph.is_some() {
            let _pane_clip = panel.draw.push_clip_rect(
                panel.point([0.0, top]),
                panel.point([width, bottom]),
                true,
            );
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
    pin_rect: Option<([f32; 2], [f32; 2])>,
    row_pin_rect: Option<([f32; 2], [f32; 2])>,
    name_limit_x: f32,
    buttons: bool,
    group: bool,
}

impl RowLayout {
    fn new(width: f32, row: VisibleTrackRow) -> Self {
        let top = row.row_y_px;
        let bottom = top + row.height_px;
        let center = top.midpoint(bottom);
        let buttons = width >= 144.0 && row.height_px >= 14.0;
        let flags_start = width - if buttons { 76.0 } else { 4.0 };
        let supports_pin = matches!(
            row.kind,
            VisibleTrackKind::Curve | VisibleTrackKind::Quat | VisibleTrackKind::Marker
        );
        let show_pin = buttons && supports_pin && width >= 172.0;
        let pin_rect = show_pin.then(|| {
            let x1 = flags_start - 2.0;
            let x0 = (x1 - 20.0).max(0.0);
            let half = row.height_px.min(22.0) * 0.5;
            ([x0, center - half], [x1, center + half])
        });
        let row_pin_right = pin_rect.map_or(flags_start - 2.0, |(min, _)| min[0] - 2.0);
        let show_row_pin = buttons && width >= if pin_rect.is_some() { 194.0 } else { 172.0 };
        let row_pin_rect = show_row_pin.then(|| {
            let x1 = row_pin_right;
            let x0 = (x1 - 18.0).max(0.0);
            let half = row.height_px.min(22.0) * 0.5;
            ([x0, center - half], [x1, center + half])
        });
        let name_limit_x = row_pin_rect
            .or(pin_rect)
            .map_or(flags_start, |(min, _)| min[0] - 2.0);
        let content_x = (10.0 + row.depth as f32 * 12.0).min((name_limit_x - 28.0).max(0.0));
        let group = row.kind == VisibleTrackKind::Group;
        let name_x = if group { content_x + 22.0 } else { content_x };
        Self {
            top,
            bottom,
            center,
            content_x,
            name_x,
            flags_start,
            pin_rect,
            row_pin_rect,
            name_limit_x,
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

pub(crate) fn row_clip_band(
    row: VisibleTrackRow,
    pane_top: f32,
    pane_bottom: f32,
    pinned_rows_height_px: f32,
) -> (f32, f32) {
    let pinned_h = pinned_rows_height_px.clamp(0.0, (pane_bottom - pane_top).max(0.0));
    let scroll_top = pane_top + pinned_h;
    if row.row_pinned {
        (pane_top, scroll_top)
    } else {
        (scroll_top, pane_bottom)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn header_input(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    ws: &TimelineEditor<'_>,
    controller: &mut OutlinerController,
    flag_paint_stamp: &mut Option<DocumentStamp>,
    rename: &mut InlineRenameState,
    rename_focus_pending: &mut bool,
    rename_stamp: &mut Option<DocumentStamp>,
) -> Option<OutlinerAction> {
    if controller.is_painting_flags()
        && flag_paint_stamp.is_some_and(|expected| ws.doc().validate_stamp(expected).is_err())
    {
        controller.cancel_flag_paint();
        *flag_paint_stamp = None;
    }
    let panes = ws.session().viewport.pane_y_ranges();
    let Some((top, bottom)) = panes.dopesheet.or(panes.graph) else {
        if rename.is_active() {
            rename.cancel();
            *rename_focus_pending = false;
            *rename_stamp = None;
        }
        return None;
    };
    let right = (width - 4.0).max(0.0);
    if top >= bottom || right <= 0.0 {
        if rename.is_active() {
            rename.cancel();
            *rename_focus_pending = false;
            *rename_stamp = None;
        }
        return None;
    }
    let pinned_h = ws
        .snapshot()
        .pinned_rows_height_px
        .clamp(0.0, (bottom - top).max(0.0));
    let scroll_top = top + pinned_h;
    let min = panel.point([0.0, top]);
    let max = panel.point([right, bottom]);
    let _clip = ui.push_clip_rect(min, max, true);
    let mut action = None;
    let rows = ws.header_rows();
    let row_is_visible = |track: TrackId| {
        rows.iter().any(|&row| {
            let (band_top, band_bottom) = row_clip_band(row, top, bottom, pinned_h);
            row.track_id == track
                && row.row_y_px.max(band_top) < (row.row_y_px + row.height_px).min(band_bottom)
        })
    };

    // Cancel any active inline rename whose target row is no longer visible, editable, or fresh.
    if let Some(active_track) = rename.active_track()
        && (!row_is_visible(active_track)
            || !ws.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
            || ws.doc().ensure_track_editable(active_track).is_err()
            || rename_stamp.is_some_and(|stamp| stamp != ws.doc().stamp()))
    {
        rename.cancel();
        *rename_focus_pending = false;
        *rename_stamp = None;
    }

    // While inline rename is active, defer Pass-1 outliner clicks so they cannot mutate the doc
    // or stage a PendingTransaction before Pass-2 `inline_rename_overlay` commits on blur.
    if rename.is_active() {
        controller.cancel_flag_paint();
        *flag_paint_stamp = None;
        return None;
    }

    // F2 begins inline rename for the primary selected track only when its row is visible.
    if !rename.is_active()
        && ui.is_window_focused()
        && !ui.io().want_text_input()
        && ui.is_key_pressed_with_repeat(Key::F2, false)
        && ws.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
        && let Some(track) = ws.session().selection.primary_track()
        && rows.iter().any(|&row| {
            let (band_top, band_bottom) = row_clip_band(row, top, bottom, pinned_h);
            row.track_id == track
                && !row.effective_locked
                && row.row_y_px.max(band_top) < (row.row_y_px + row.height_px).min(band_bottom)
        })
        && rename.begin(ws.doc(), track)
    {
        *rename_focus_pending = true;
        *rename_stamp = Some(ws.doc().stamp());
    }

    for &row in rows {
        let layout = RowLayout::new(width, row);
        let (band_top, band_bottom) = row_clip_band(row, top, bottom, pinned_h);
        let row_top = layout.top.max(band_top);
        let row_bottom = layout.bottom.min(band_bottom);
        if row_top < row_bottom {
            let _band_clip = ui.push_clip_rect(
                panel.point([0.0, band_top]),
                panel.point([right, band_bottom]),
                true,
            );
            action = row_input(
                ui,
                panel,
                row,
                layout,
                ws,
                rows,
                controller,
                flag_paint_stamp,
                rename,
                [right, row_top, row_bottom],
            )
            .or(action);
        }
    }
    if controller.is_painting_flags() {
        let stale_stamp =
            flag_paint_stamp.is_some_and(|expected| ws.doc().validate_stamp(expected).is_err());
        if stale_stamp || !ui.is_window_focused() || ui.is_key_pressed(Key::Escape) {
            controller.cancel_flag_paint();
            *flag_paint_stamp = None;
        } else if ui.is_mouse_down(MouseButton::Left) {
            let [mx, my] = ui.mouse_pos();
            let local_x = mx - panel.origin[0];
            let local_y = my - panel.origin[1];
            if local_x >= 0.0 && local_x <= width && local_y >= top && local_y <= bottom {
                let in_pinned = pinned_h > 0.0 && local_y < scroll_top;
                for &row in rows {
                    if row.row_pinned != in_pinned {
                        continue;
                    }
                    let (band_top, band_bottom) = row_clip_band(row, top, bottom, pinned_h);
                    let row_top = row.row_y_px.max(band_top);
                    let row_bottom = (row.row_y_px + row.height_px).min(band_bottom);
                    if local_y >= row_top && local_y < row_bottom {
                        if let Some(active_flag) = controller.painting_flag()
                            && flag_editable(ws, row, active_flag.to_track_flags())
                        {
                            controller.paint_visit_track(ws.doc(), row.track_id);
                        }
                        break;
                    }
                }
            }
        } else {
            let valid =
                flag_paint_stamp.is_none_or(|expected| ws.doc().validate_stamp(expected).is_ok());
            *flag_paint_stamp = None;
            if valid
                && let Ok(outcome) = controller.finish_flag_paint(ws.doc())
                && !matches!(outcome, EditOutcome::NoChange)
            {
                action = Some(OutlinerAction::Edit {
                    outcome,
                    label: "Toggle track flag",
                });
            } else {
                controller.cancel_flag_paint();
            }
        }
    } else {
        *flag_paint_stamp = None;
    }
    action
}

/// Pass-2 inline track rename `InputText` overlay rendered strictly AFTER opaque `track_headers`
/// so the active text input is never occluded by header background fills.
#[allow(clippy::too_many_arguments)]
pub(crate) fn inline_rename_overlay(
    ui: &Ui,
    origin: [f32; 2],
    width: f32,
    ws: &TimelineEditor<'_>,
    rename: &mut InlineRenameState,
    rename_focus_pending: &mut bool,
    rename_stamp: &mut Option<DocumentStamp>,
) -> Option<OutlinerAction> {
    let active_track = rename.active_track()?;
    let panes = ws.session().viewport.pane_y_ranges();
    let Some((top, bottom)) = panes.dopesheet.or(panes.graph) else {
        rename.cancel();
        *rename_focus_pending = false;
        *rename_stamp = None;
        return None;
    };
    let right = (width - 4.0).max(0.0);
    if top >= bottom
        || right <= 0.0
        || !ws.edit_capabilities().contains(Caps::TRACK_PROPERTIES)
        || ws.doc().ensure_track_editable(active_track).is_err()
        || rename_stamp.is_some_and(|stamp| stamp != ws.doc().stamp())
    {
        rename.cancel();
        *rename_focus_pending = false;
        *rename_stamp = None;
        return None;
    }
    let pinned_h = ws
        .snapshot()
        .pinned_rows_height_px
        .clamp(0.0, (bottom - top).max(0.0));
    let Some(&row) = ws
        .header_rows()
        .iter()
        .find(|row| row.track_id == active_track)
    else {
        rename.cancel();
        *rename_focus_pending = false;
        *rename_stamp = None;
        return None;
    };
    let (band_top, band_bottom) = row_clip_band(row, top, bottom, pinned_h);
    let layout = RowLayout::new(width, row);
    let row_top = layout.top.max(band_top);
    let row_bottom = layout.bottom.min(band_bottom);
    if row_top >= row_bottom {
        rename.cancel();
        *rename_focus_pending = false;
        *rename_stamp = None;
        return None;
    }

    let point = |[x, y]: [f32; 2]| [origin[0] + x, origin[1] + y];
    let _clip = ui.push_clip_rect(point([0.0, band_top]), point([right, band_bottom]), true);
    let _slot = ui.push_id(active_track.index() as i32);
    let _generation = ui.push_id(active_track.generation() as i32);

    let input_x0 = layout.name_x + 10.0;
    let input_x1 = layout.name_limit_x.min(right);
    let input_w = (input_x1 - input_x0).max(40.0);
    let input_y = (layout.center - ui.frame_height() * 0.5).clamp(row_top, row_bottom);
    ui.set_cursor_screen_pos(point([input_x0, input_y]));
    ui.set_next_item_width(input_w);
    if *rename_focus_pending {
        ui.set_keyboard_focus_here();
        *rename_focus_pending = false;
    }
    let enter_pressed = ui
        .input_text("##inline-rename", &mut rename.buffer)
        .enter_returns_true(true)
        .auto_select_all(true)
        .build();
    let escaped = !ui.is_window_focused() || ui.is_key_pressed(Key::Escape);
    let deactivated = ui.is_item_deactivated();
    let mut action = None;
    if escaped {
        rename.cancel();
        *rename_focus_pending = false;
        *rename_stamp = None;
    } else if enter_pressed || deactivated {
        *rename_focus_pending = false;
        *rename_stamp = None;
        match rename.commit(ws.doc()) {
            Ok(Some(delta)) => {
                action = Some(OutlinerAction::Delta {
                    delta,
                    label: "Rename track",
                });
            }
            Ok(None) | Err(_) => {
                rename.cancel();
            }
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
    flag_paint_stamp: &mut Option<DocumentStamp>,
    rename: &InlineRenameState,
    [right, row_top, row_bottom]: [f32; 3],
) -> Option<OutlinerAction> {
    let doc = ws.doc();
    let track = row.track_id;
    let caps = ws.edit_capabilities();
    let editable = caps.contains(Caps::HIERARCHY);
    let can_rename = caps.contains(Caps::TRACK_PROPERTIES) && !row.effective_locked;
    let entry = doc.track(track)?;
    let name = &entry.properties().name;
    let _slot = ui.push_id(track.index() as i32);
    let _generation = ui.push_id(track.generation() as i32);
    let mut action = None;

    // Defer rendering the active `##inline-rename` InputText to Pass 2 (`inline_rename_overlay`)
    // AFTER opaque `track_headers` paints so the text field is never occluded; skip row buttons
    // here so they cannot steal clicks from the inline editor.
    if rename.active_track() == Some(track) {
        return None;
    }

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
        [layout.name_limit_x, row_bottom],
    ) {
        let io = ui.io();
        let no_mods = !io.key_shift() && !io.key_ctrl() && !io.key_alt() && !io.key_super();
        let already_selected = ws.session().selection.tracks.as_slice() == [track];
        if can_rename
            && no_mods
            && already_selected
            && ui.is_item_hovered()
            && ui.is_mouse_double_clicked(MouseButton::Left)
        {
            action = Some(OutlinerAction::BeginRename(track));
        } else if clicked && caps.contains(Caps::SELECTION) {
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
            ui.separator();
            if ui.menu_item_enabled_selected("Rename Track", Some("F2"), false, can_rename) {
                action = Some(OutlinerAction::BeginRename(track));
            }
            if ui.menu_item_enabled_selected_no_shortcut(
                if row.row_pinned {
                    "Unpin Track Row"
                } else {
                    "Pin Track Row"
                },
                row.row_pinned,
                true,
            ) {
                action = Some(OutlinerAction::TogglePinRow(track));
            }
            if matches!(row.kind, VisibleTrackKind::Curve | VisibleTrackKind::Quat)
                && ui.menu_item_enabled_selected_no_shortcut("Pin Curve", row.curve_pinned, true)
            {
                action = Some(OutlinerAction::ToggleCurvePin(track));
            }
            if row.kind == VisibleTrackKind::Marker
                && ui.menu_item_enabled_selected_no_shortcut(
                    "Pin Marker Track to Ruler",
                    row.ruler_pinned,
                    caps.contains(Caps::TRACK_PROPERTIES) && !row.effective_locked,
                )
                && let Ok(Some(delta)) = OutlinerController::plan_toggle_ruler_pinned(doc, track)
            {
                action = Some(OutlinerAction::Delta {
                    delta,
                    label: "Toggle ruler pin",
                });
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

    // Sticky Top-Row Pin toggle button.
    if let Some((rmin, rmax)) = layout.row_pin_rect
        && let Some(clicked) = button("##pin-row", rmin, rmax)
    {
        if clicked {
            action = Some(OutlinerAction::TogglePinRow(track));
        }
        tooltip(
            ui,
            if row.row_pinned {
                "Unpin track row from sticky top region"
            } else {
                "Pin track row to sticky top region"
            },
        );
    }

    // Curve Pin (`P`) or Marker Ruler Pin (`R`) toggle button to the left of M/S/L.
    if let Some((pmin, pmax)) = layout.pin_rect {
        let is_marker = row.kind == VisibleTrackKind::Marker;
        let can_pin =
            !is_marker || (caps.contains(Caps::TRACK_PROPERTIES) && !row.effective_locked);
        let _dis = ui.begin_disabled_with_cond(!can_pin);
        if let Some(clicked) = button("##pin", pmin, pmax) {
            if clicked && can_pin {
                if is_marker {
                    if let Ok(Some(delta)) =
                        OutlinerController::plan_toggle_ruler_pinned(doc, track)
                    {
                        action = Some(OutlinerAction::Delta {
                            delta,
                            label: "Toggle ruler pin",
                        });
                    }
                } else {
                    action = Some(OutlinerAction::ToggleCurvePin(track));
                }
            }
            tooltip(
                ui,
                if is_marker {
                    "Pin marker track to ruler section ribbon"
                } else {
                    "Pin curve in Graph Editor (for Solo/Dim isolation)"
                },
            );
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
                    controller.begin_flag_paint(doc, track, oflag, !current);
                    *flag_paint_stamp = controller.is_painting_flags().then_some(doc.stamp());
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

#[allow(clippy::too_many_arguments)]
fn paint_row(
    ui: &Ui,
    panel: Canvas<'_, '_>,
    width: f32,
    row: VisibleTrackRow,
    layout: RowLayout,
    entry: &dopesheet::model::TrackEntry,
    controller: &OutlinerController,
    renaming_this: bool,
) {
    let RowLayout {
        top,
        bottom,
        center,
        content_x,
        name_x: start,
        pin_rect,
        row_pin_rect,
        name_limit_x,
        buttons,
        group,
        ..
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
    let mut name_right = name_limit_x - 3.0;
    if !renaming_this {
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
            // Search query UTF-8 substring highlight (`VisibleTrackRow::name_match`).
            if let Some((m_start, m_end)) = row.name_match {
                let s = m_start as usize;
                let e = m_end as usize;
                if s < e && e <= name.len() && name.is_char_boundary(s) && name.is_char_boundary(e)
                {
                    let prefix_w = if s > 0 {
                        ui.calc_text_size(&name[..s])[0]
                    } else {
                        0.0
                    };
                    let match_w = ui.calc_text_size(&name[s..e])[0];
                    panel.fill(
                        [name_left + prefix_w - 1.0, y],
                        [name_left + prefix_w + match_w + 1.0, y + text_height],
                        theme.search_highlight,
                        2.0,
                    );
                }
            }
            panel.text([name_left, y], color, name);
        }
    }

    // Paint Sticky Top-Row Pin toggle icon (vector top-bar + upward pin arrow, 0 B).
    if let Some((min, max)) = row_pin_rect {
        let pinned = row.row_pinned;
        let [mx, my] = ui.mouse_pos();
        let [pin_left, pin_top] = panel.point(min);
        let [pin_right, pin_bottom] = panel.point(max);
        let [cl, ct] = panel.draw.clip_rect_min();
        let [cr, cb] = panel.draw.clip_rect_max();
        let hovered = ui.is_window_hovered()
            && (pin_left.max(cl)..pin_right.min(cr)).contains(&mx)
            && (pin_top.max(ct)..pin_bottom.min(cb)).contains(&my);
        if pinned || hovered {
            let bg = if hovered {
                alpha(theme.hover_accent, 0.18)
            } else {
                alpha(theme.selection, 0.24)
            };
            panel.fill(
                [min[0] + 1.0, min[1] + 1.0],
                [max[0] - 1.0, max[1] - 1.0],
                bg,
                5.0,
            );
        }
        let icon_col = if pinned {
            theme.selection
        } else if hovered {
            theme.hover_accent
        } else {
            alpha(theme.muted_text, 0.72)
        };
        let cx = min[0].midpoint(max[0]);
        let cy = center;
        // Top sticky bar + upward arrow pin.
        panel.line([cx - 4.0, cy - 4.0], [cx + 4.0, cy - 4.0], icon_col, 1.5);
        panel
            .draw
            .add_triangle(
                panel.point([cx, cy - 2.0]),
                panel.point([cx - 3.5, cy + 2.5]),
                panel.point([cx + 3.5, cy + 2.5]),
                icon_col,
            )
            .filled(true)
            .build();
        panel.line([cx, cy + 2.0], [cx, cy + 4.5], icon_col, 1.4);
    }

    // Paint Curve Pin (`P`) or Marker Ruler Pin (`R`) badge.
    if let Some((min, max)) = pin_rect {
        let is_marker = row.kind == VisibleTrackKind::Marker;
        let pinned = if is_marker {
            row.ruler_pinned
        } else {
            row.curve_pinned
        };
        let label = if is_marker { "R" } else { "P" };
        let badge_color = if is_marker {
            theme.marker
        } else {
            theme.selection
        };
        let [mx, my] = ui.mouse_pos();
        let [pin_left, pin_top] = panel.point(min);
        let [pin_right, pin_bottom] = panel.point(max);
        let [cl, ct] = panel.draw.clip_rect_min();
        let [cr, cb] = panel.draw.clip_rect_max();
        let hovered = ui.is_window_hovered()
            && (pin_left.max(cl)..pin_right.min(cr)).contains(&mx)
            && (pin_top.max(ct)..pin_bottom.min(cb)).contains(&my);
        if pinned || hovered {
            let bg = if hovered {
                alpha(theme.hover_accent, 0.18)
            } else {
                alpha(badge_color, 0.24)
            };
            panel.fill(
                [min[0] + 1.0, min[1] + 1.0],
                [max[0] - 1.0, max[1] - 1.0],
                bg,
                5.0,
            );
        }
        let text_col = if pinned {
            badge_color
        } else if hovered {
            theme.hover_accent
        } else {
            alpha(theme.muted_text, 0.72)
        };
        let w_btn = max[0] - min[0];
        panel.text(
            [min[0] + (w_btn - ui.calc_text_size(label)[0]) * 0.5, y],
            text_col,
            label,
        );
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
