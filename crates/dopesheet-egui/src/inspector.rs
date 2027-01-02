use dopesheet::curve::{Interpolation, QuatInterp, TangentFlags, TangentMode};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{
    EditCapabilities as Caps, TimeWarpConvertPolicy, plan_align_quat_hemispheres,
    plan_break_tangents, plan_enable_clip_time_warp_curve, plan_flatten_tangents,
    plan_set_key_types, plan_set_tangent_weighted, plan_set_track_ruler_pinned,
    plan_unify_tangents,
};
use dopesheet::model::{
    ClipLoopMode, ClipTimeWarp, DiscreteKind, KeyframeType, PayloadMeta, PayloadMetaKey,
    TimelineDoc, TrackFlags, TrackKind,
};
use dopesheet::studio::{
    ClipInspectorSnapshot, CompoundInspectorSnapshot, CurveFieldSpec,
    FieldValue as StudioFieldValue, FrameEditGate, InspectorModel, KeyInspectorSnapshot,
    ScopedTextEdit, SelectionInspection, SelectionKey, TextEditOutcome, TimelinePalette,
    drag_speed_for_unit, parse_curve_value,
};
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::{
    ClipFieldEdit, ClipId, CoalesceKey, CommitPolicy, DocumentStamp, DopesheetWorkspace, FadeCurve,
    FadeEnvelope, InstanceId, KeyFieldEdit, KeyId, MarkerFieldEdit, MarkerId, MultiViewHost,
    PayloadId, SessionId, Tick, TimelineEditor, TrackId,
};
use egui::{
    Align2, Button, Color32, ComboBox, DragValue, Id, Key, RichText, Sense, Stroke, StrokeKind,
    TextEdit, TextStyle, Ui, vec2,
};

use crate::theme::from_rgba8;
use crate::{StackLabel, format_unit_suffix};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SelectedItem {
    Key(TrackId, KeyId),
    Clip(TrackId, ClipId),
    Marker(TrackId, MarkerId),
}

impl SelectedItem {
    fn capability(self) -> Caps {
        match self {
            Self::Key(..) => Caps::KEY_EDIT,
            Self::Clip(..) => Caps::CLIP_EDIT,
            Self::Marker(..) => Caps::MARKER_EDIT,
        }
    }

    fn track(self) -> TrackId {
        match self {
            Self::Key(track, _) | Self::Clip(track, _) | Self::Marker(track, _) => track,
        }
    }

    fn from_selection(target: &TimelineEditor<'_>) -> Option<Self> {
        let selection = &target.session().selection;
        if let Some(id) = selection.primary_marker() {
            return (selection.len() == 1)
                .then_some(Self::Marker(target.doc().marker_owner(id)?, id));
        }
        match (selection.keys.as_slice(), selection.clips.as_slice()) {
            ([(track, key)], []) => target
                .doc()
                .curve_track(*track)
                .ok()?
                .key(*key)
                .map(|_| Self::Key(*track, *key)),
            ([], [clip]) => target
                .doc()
                .clip_owner(*clip)
                .map(|track| Self::Clip(track, *clip)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Field {
    Label,
    KeyTime,
    Value,
    Start,
    Duration,
    SourceIn,
    FadeIn,
    FadeOut,
    Speed,
    Fade(bool, FadeField),
}

impl Field {
    const fn label(self) -> &'static str {
        match self {
            Self::Label => "Label",
            Self::KeyTime => "Time",
            Self::Value => "Value",
            Self::Start => "Start",
            Self::Duration => "Duration",
            Self::SourceIn => "Source in",
            Self::FadeIn => "Fade in",
            Self::FadeOut => "Fade out",
            Self::Speed => "Speed",
            Self::Fade(_, field) => field.label(),
        }
    }

    fn value(self, doc: &TimelineDoc, item: SelectedItem) -> Result<FieldValue> {
        match item {
            SelectedItem::Marker(_, id) => {
                let marker = doc.marker(id).ok_or(CoreError::InvalidHandle("marker"))?;
                match self {
                    Self::Start => Ok(FieldValue::Ticks(marker.range.start())),
                    Self::Duration => Ok(FieldValue::Ticks(marker.range.duration())),
                    Self::Label => Ok(FieldValue::Label(marker.label.clone())),
                    _ => Err(CoreError::EditRejected("invalid marker field")),
                }
            }
            SelectedItem::Key(track, id) => {
                let key = doc
                    .curve_track(track)?
                    .key(id)
                    .ok_or(CoreError::InvalidHandle("key"))?;
                match self {
                    Self::KeyTime => Ok(FieldValue::Ticks(key.tick)),
                    Self::Value => Ok(FieldValue::Scalar(key.value)),
                    _ => Err(CoreError::EditRejected("invalid key field")),
                }
            }
            SelectedItem::Clip(_, id) => {
                let clip = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
                match self {
                    Self::Start => Ok(FieldValue::Ticks(clip.start)),
                    Self::Duration => Ok(FieldValue::Ticks(clip.duration)),
                    Self::SourceIn => Ok(FieldValue::Ticks(clip.source_in)),
                    Self::FadeIn => Ok(FieldValue::Ticks(
                        clip.fades.incoming.map_or(Tick::ZERO, |fade| fade.duration),
                    )),
                    Self::FadeOut => Ok(FieldValue::Ticks(
                        clip.fades.outgoing.map_or(Tick::ZERO, |fade| fade.duration),
                    )),
                    Self::Fade(incoming, field) => field
                        .value(fade_envelope(clip, incoming)?)
                        .ok_or(CoreError::EditRejected("fade field no longer exists")),
                    Self::Speed => match clip.time_warp {
                        ClipTimeWarp::Linear(speed) => Ok(FieldValue::Scalar(speed)),
                        ClipTimeWarp::Curve(_) => Err(CoreError::EditRejected(
                            "convert curve warp explicitly before editing speed",
                        )),
                    },
                    _ => Err(CoreError::EditRejected("invalid clip field")),
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum FieldValue {
    Label(String),
    Ticks(Tick),
    Scalar(f64),
}

impl FieldValue {
    fn text(self) -> String {
        match self {
            Self::Label(label) => label,
            Self::Ticks(tick) => tick.0.to_string(),
            Self::Scalar(value) => value.to_string(),
        }
    }

    fn parse(&self, text: &str, unit: dopesheet::model::UnitTag) -> Result<Self> {
        let trimmed = text.trim();
        let error = CoreError::NonFiniteOrOutOfDomain("inspector numeric field");
        match self {
            Self::Label(_) => Ok(Self::Label(text.to_owned())),
            Self::Ticks(_) => trimmed
                .parse::<i64>()
                .map(|value| Self::Ticks(Tick(value)))
                .map_err(|_| error),
            Self::Scalar(_) => parse_curve_value(trimmed, unit)
                .map(Self::Scalar)
                .map_err(|_| error),
        }
    }
}

#[derive(Debug)]
struct FieldDraft {
    id: Id,
    stamp: DocumentStamp,
    instance: InstanceId,
    session: SessionId,
    item: SelectedItem,
    field: Field,
    text: String,
}

const MULTI_KEY_VALUE_FIELD: u64 = 1;
const MULTI_CLIP_FADE_IN_FIELD: u64 = 2;
const MULTI_CLIP_FADE_OUT_FIELD: u64 = 3;
const DISCRETE_META_LABEL_BASE: u64 = 10_000;

/// A field-diff inspector for selected scalar knots, compound channel groups (`ColorRgba`,
/// `Vec2`/`Vec3`/`Vec4`, `Euler`), `QuatTrack`s, `DiscreteTrack`s, clips, and markers backed by
/// [`dopesheet::studio::InspectorModel`], [`ScopedTextEdit`], and host-managed
/// [`dopesheet::studio::CompoundEditSession`] previews.
#[derive(Debug, Default)]
pub struct TimelineInspector {
    draft: Option<FieldDraft>,
    scoped_edit: ScopedTextEdit,
    fade_drag: Option<FadeDrag>,
    last_frame: Option<(u64, InstanceId, SessionId)>,
    frame_changed: bool,
}

impl TimelineInspector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true for published field edits. With external approval, inspect
    /// [`DopesheetWorkspace::pending_transaction`] for an unpublished edit.
    pub fn show(&mut self, ui: &mut Ui, workspace: &mut DopesheetWorkspace) -> Result<bool> {
        let mut gate = FrameEditGate::from_workspace(workspace);
        self.show_target(ui, &mut TimelineEditor::Workspace(workspace), &mut gate)
    }

    /// Inspects the pane's selection using the shared host's commit and history policies.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> Result<bool> {
        let mut gate = FrameEditGate::from_host(host);
        self.show_target(ui, &mut host.editor(pane)?, &mut gate)
    }

    /// Discards an uncommitted field when the inspector is hidden.
    pub fn cancel(&mut self, ctx: &egui::Context) {
        if let Some(draft) = self.draft.take() {
            ctx.memory_mut(|memory| memory.surrender_focus(draft.id));
        }
        self.scoped_edit.cancel();
    }

    fn show_target(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
    ) -> Result<bool> {
        sync_gate(gate, target);
        let stamp = target.doc().stamp();
        let session = target.session().id();
        let sel_key = SelectionKey::from_selection(&target.session().selection);
        let frame = (ui.ctx().cumulative_frame_nr(), stamp.instance_id, session);
        if self.last_frame != Some(frame) {
            self.last_frame = Some(frame);
            self.frame_changed = false;
        }
        self.scoped_edit.sync_selection(target.doc(), sel_key);

        let item = SelectedItem::from_selection(target);
        let cancelled = ui.input(|input| !input.focused || input.key_pressed(Key::Escape));
        if cancelled {
            self.scoped_edit.cancel();
            if target
                .active_compound_edit()
                .is_some_and(|(owner, cs)| owner == session && !cs.is_frozen())
            {
                let _ = target.cancel_compound_edit();
            }
        }
        if target
            .active_compound_edit()
            .is_some_and(|(owner, cs)| owner == session && !cs.is_frozen() && cs.stamp() != stamp)
        {
            let _ = target.cancel_compound_edit();
        }
        if let Some(drag) = &self.fade_drag
            && (cancelled
                || drag.stamp != stamp
                || drag.policy != target.commit_policy()
                || drag.session != session
                || item != Some(drag.item)
                || !can_edit(target, drag.item, *gate)
                || drag.field.value(target.doc(), drag.item).is_err()
                || !ui.input(|input| {
                    input.pointer.primary_down() || input.pointer.primary_released()
                }))
        {
            self.end_fade_drag(target);
        }
        if let Some(draft) = &self.draft {
            if cancelled
                || draft.stamp != stamp
                || draft.instance != stamp.instance_id
                || draft.session != session
                || !can_edit(target, draft.item, *gate)
                || draft.field.value(target.doc(), draft.item).is_err()
            {
                self.cancel(ui.ctx());
            } else if item != Some(draft.item) || ui.memory(egui::Memory::focused) != Some(draft.id)
            {
                let id = draft.id;
                let changed = self.commit(target, gate)?;
                self.frame_changed |= changed;
                sync_gate(gate, target);
                ui.memory_mut(|memory| memory.surrender_focus(id));
            }
        }

        let stamp = target.doc().stamp();
        if target
            .active_compound_edit()
            .is_some_and(|(owner, cs)| owner == session && !cs.is_frozen() && cs.stamp() != stamp)
        {
            let _ = target.cancel_compound_edit();
        }

        ui.heading("Inspector");
        let width = (ui.available_width() - 86.0).clamp(48.0, 160.0);

        // Compound ChannelGroup section (`ColorRgba`, `Vec2`/`Vec3`/`Vec4`, `Euler`)
        let playhead_tick = target.playback().playhead().floor_tick();
        let compound = InspectorModel::inspect_compound(
            target.doc(),
            &target.session().selection,
            playhead_tick,
        );
        if let Some((owner, cs)) = target.active_compound_edit()
            && owner == session
            && !cs.is_frozen()
        {
            let matches_current = compound
                .as_ref()
                .is_some_and(|c| c.group_id == cs.group_id() && c.tick == cs.tick());
            if !matches_current {
                let _ = target.cancel_compound_edit();
            }
        }
        if let Some(compound) = compound {
            self.frame_changed |=
                self.show_compound_section(ui, target, gate, &compound, width, cancelled)?;
            sync_gate(gate, target);
            ui.separator();
        }

        let Some(item) = item else {
            self.frame_changed |= self.show_multi_selection(ui, target, gate, sel_key)?;
            return Ok(self.frame_changed);
        };
        if let Some(entry) = target.doc().track(item.track()) {
            let mut label = StackLabel::<32>::new();
            format_unit_suffix(entry.properties().unit, &mut label);
            ui.horizontal_wrapped(|ui| {
                ui.strong(&entry.properties().name);
                if !label.as_str().is_empty() {
                    ui.weak(label.as_str());
                }
            });
        }
        ui.weak(match item {
            SelectedItem::Key(_, _) => "Keyframe · Time in ticks",
            SelectedItem::Clip(_, _) => "Clip · Times in ticks",
            SelectedItem::Marker(..) => "Marker · Times in ticks",
        });
        let editable = can_edit(target, item, *gate);
        if target.pending_transaction().is_some() || !gate.can_submit() {
            ui.weak("Awaiting approval");
        } else if !target
            .edit_capabilities()
            .contains(item.capability() | Caps::HISTORY)
        {
            ui.weak("Read only");
        } else if !editable {
            ui.weak("Track is locked");
        }
        let fields: &[Field] = match item {
            SelectedItem::Key(_, _) => &[Field::KeyTime, Field::Value],
            SelectedItem::Marker(..) => &[Field::Label, Field::Start, Field::Duration],
            SelectedItem::Clip(_, _) => &[
                Field::Start,
                Field::Duration,
                Field::SourceIn,
                Field::FadeIn,
                Field::FadeOut,
            ],
        };
        let edited = ui
            .push_id(("inspector", stamp.instance_id, session, item), |ui| {
                ui.add_enabled_ui(editable, |ui| -> Result<bool> {
                    let mut changed = field_grid("numeric-fields")
                        .show(ui, |ui| -> Result<bool> {
                            let mut changed = false;
                            for &field in fields {
                                changed |= self.field(ui, target, gate, item, field, width)?;
                            }
                            Ok(changed)
                        })
                        .inner?;
                    if let SelectedItem::Key(track, key_id) = item {
                        changed |=
                            self.single_key_tangent_fields(ui, target, gate, track, key_id, width)?;
                    }
                    if let SelectedItem::Marker(track, marker_id) = item {
                        changed |= self.marker_extra_fields(ui, target, gate, track, marker_id)?;
                    }
                    if let SelectedItem::Clip(_, id) = item {
                        for incoming in [true, false] {
                            let clip = target
                                .doc()
                                .clip(id)
                                .ok_or(CoreError::InvalidHandle("clip"))?;
                            if let Ok(fade) = fade_envelope(clip, incoming) {
                                changed |= ui
                                    .push_id(("fade", incoming), |ui| {
                                        field_grid("envelope")
                                            .show(ui, |ui| {
                                                self.fade_fields(
                                                    ui, target, gate, item, incoming, fade, width,
                                                )
                                            })
                                            .inner
                                    })
                                    .inner?;
                            }
                        }
                        changed |= self.clip_fields(ui, target, gate, item, id, width)?;
                    }
                    Ok(changed)
                })
                .inner
            })
            .inner?;
        self.frame_changed |= edited;
        Ok(self.frame_changed)
    }

    fn show_compound_section(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        snap: &CompoundInspectorSnapshot,
        width: f32,
        cancelled: bool,
    ) -> Result<bool> {
        sync_gate(gate, target);
        let palette = TimelinePalette::dark_studio();
        let session = target.session().id();
        let blocked_by_other_or_frozen = target
            .active_compound_edit()
            .is_some_and(|(owner, cs)| owner != session || cs.is_frozen());
        let all_editable = gate.can_submit()
            && !blocked_by_other_or_frozen
            && target
                .edit_capabilities()
                .contains(Caps::KEY_EDIT | Caps::HISTORY)
            && snap
                .track_ids
                .iter()
                .all(|&t| target.doc().ensure_track_editable(t).is_ok());

        let mut values: Vec<f64> = target
            .active_compound_edit()
            .filter(|(_, cs)| cs.group_id() == snap.group_id && cs.tick() == snap.tick)
            .map_or_else(
                || snap.authored_values.clone(),
                |(_, cs)| cs.current_values().to_vec(),
            );
        let is_hdr = snap.is_color_rgba && values.iter().take(3).any(|&v| v > 1.0 || v < 0.0);

        ui.horizontal(|ui| {
            ui.strong(snap.kind_label);
            if is_hdr {
                ui.label(
                    RichText::new("HDR")
                        .monospace()
                        .strong()
                        .color(from_rgba8(palette.hover_accent)),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut tick_buf = StackLabel::<48>::new();
                InspectorModel::format_tick(
                    target.doc().timebase(),
                    target.session().viewport.ruler_mode,
                    snap.tick,
                    &mut tick_buf,
                );
                ui.monospace(tick_buf.as_str());
            });
        });

        if snap.is_color_rgba && values.len() == 4 {
            let swatch_size = vec2(ui.available_width().clamp(80.0, 240.0), 18.0);
            let (rect, _) = ui.allocate_exact_size(swatch_size, Sense::hover());
            let r = (values[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            let g = (values[1].clamp(0.0, 1.0) * 255.0).round() as u8;
            let b = (values[2].clamp(0.0, 1.0) * 255.0).round() as u8;
            let a = (values[3].clamp(0.0, 1.0) * 255.0).round() as u8;
            let painter = ui.painter();
            painter.rect_filled(rect, 3, Color32::from_rgb(28, 30, 36));
            painter.rect_filled(rect, 3, Color32::from_rgba_unmultiplied(r, g, b, a));
            painter.rect_stroke(
                rect,
                3,
                Stroke::new(
                    1.0,
                    if is_hdr {
                        from_rgba8(palette.hover_accent)
                    } else {
                        from_rgba8(palette.border)
                    },
                ),
                StrokeKind::Inside,
            );
        }

        let labels: &[&str] = if snap.is_color_rgba {
            &["R", "G", "B", "A"]
        } else {
            &["X", "Y", "Z", "W"]
        };
        let axis_colors = [
            from_rgba8(palette.axis_x),
            from_rgba8(palette.axis_y),
            from_rgba8(palette.axis_z),
            from_rgba8(palette.axis_w),
        ];

        let mut dirty_mask = 0u8;
        let mut any_drag_started = false;
        let mut any_dragged = false;
        let mut any_drag_stopped = false;
        let mut any_focused = false;
        let mut any_lost_focus = false;
        let mut any_changed = false;

        ui.add_enabled_ui(all_editable, |ui| {
            field_grid("compound-fields").show(ui, |ui| {
                for (idx, &tid) in snap.track_ids.iter().enumerate() {
                    let unit = target
                        .doc()
                        .track(tid)
                        .map_or(dopesheet::model::UnitTag::Unitless, |e| e.properties().unit);
                    let spec = CurveFieldSpec::for_unit(unit);
                    let speed = if snap.is_color_rgba {
                        0.005
                    } else {
                        drag_speed_for_unit(unit)
                    };
                    let lbl = labels.get(idx).copied().unwrap_or("V");
                    let col = axis_colors.get(idx).copied().unwrap_or(Color32::WHITE);
                    ui.label(RichText::new(lbl).strong().color(col));
                    let before = values[idx];
                    let mut dv = DragValue::new(&mut values[idx])
                        .speed(speed)
                        .max_decimals(spec.decimals)
                        .clamp_existing_to_range(false);
                    if snap.is_color_rgba {
                        dv = if idx == 3 {
                            dv.range(0.0..=1.0)
                        } else {
                            dv.range(0.0..=10.0)
                        };
                    }
                    let resp = ui.add_sized([width, 20.0], dv);
                    if resp.drag_started() {
                        any_drag_started = true;
                    }
                    if resp.dragged() {
                        any_dragged = true;
                    }
                    if resp.drag_stopped() {
                        any_drag_stopped = true;
                    }
                    if resp.has_focus() {
                        any_focused = true;
                    }
                    if resp.lost_focus() {
                        any_lost_focus = true;
                    }
                    if resp.changed() && values[idx].to_bits() != before.to_bits() {
                        dirty_mask |= 1u8 << idx;
                        any_changed = true;
                    }
                    ui.end_row();
                }
            });
        });

        let mut published = false;
        let mut active_for_pane = target
            .active_compound_edit()
            .is_some_and(|(owner, cs)| owner == session && !cs.is_frozen());
        if cancelled {
            return Ok(false);
        }
        if active_for_pane && !all_editable {
            let _ = target.cancel_compound_edit();
            return Ok(false);
        }

        // If a single-field draft was still open when the user interacted with a compound control
        // in the same frame, flush the draft first so we never collide on DocumentStamp or leases.
        let mut active_snap = snap.clone();
        if (any_drag_started || any_changed || any_focused) && self.draft.is_some() {
            let draft_id = self.draft.as_ref().map(|d| d.id);
            published |= self.commit(target, gate)?;
            if let Some(id) = draft_id {
                ui.memory_mut(|m| m.surrender_focus(id));
            }
            sync_gate(gate, target);
            if !gate.can_submit() {
                return Ok(published);
            }
            let playhead_tick = target.playback().playhead().floor_tick();
            let Some(fresh) = InspectorModel::inspect_compound(
                target.doc(),
                &target.session().selection,
                playhead_tick,
            ) else {
                return Ok(published);
            };
            if fresh.group_id != active_snap.group_id {
                return Ok(published);
            }
            for (idx, val) in values.iter_mut().enumerate() {
                if (dirty_mask & (1u8 << idx)) == 0
                    && let Some(&authored) = fresh.authored_values.get(idx)
                {
                    *val = authored;
                }
            }
            active_snap = fresh;
            active_for_pane = target
                .active_compound_edit()
                .is_some_and(|(owner, cs)| owner == session && !cs.is_frozen());
        }

        if all_editable && (any_drag_started || any_changed) && !active_for_pane {
            target.begin_compound_edit(&active_snap)?;
            active_for_pane = true;
        }
        if active_for_pane && any_changed && dirty_mask != 0 {
            target.update_compound_edit(&values, dirty_mask)?;
        }
        let should_commit = active_for_pane
            && (any_drag_stopped
                || any_lost_focus
                || (!any_dragged && !any_focused && !ui.input(|i| i.pointer.primary_down())));
        if should_commit {
            published |= try_submit_editor(gate, target, |target| {
                target.commit_compound_edit("Edit compound values")
            })?
            .flatten()
            .is_some();
        }
        Ok(published)
    }

    fn single_key_tangent_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        track: TrackId,
        key_id: KeyId,
        width: f32,
    ) -> Result<bool> {
        let Some((key, key_type)) = target
            .doc()
            .curve_track(track)
            .ok()
            .and_then(|c| c.key(key_id).map(|k| (k, c.key_type(key_id))))
        else {
            return Ok(false);
        };
        let mut next_interp = None;
        let mut next_tangent = None;
        let mut next_key_type = None;
        let mut next_weighted: Option<(bool, bool)> = None;
        let mut handle_op: Option<u8> = None;

        let tangent_editable = target.edit_capabilities().contains(Caps::TANGENT_EDIT);
        let key_editable = target.edit_capabilities().contains(Caps::KEY_EDIT);
        let cur_weighted = key.tangent.flags.contains(TangentFlags::WEIGHTED);
        let cur_mirrored = key.tangent.flags.contains(TangentFlags::MIRRORED_WEIGHT);

        field_grid("key-tangent-fields").show(ui, |ui| {
            ui.label("Key type");
            ui.add_enabled_ui(key_editable, |ui| {
                ComboBox::from_id_salt("single-key-type")
                    .width(width - 12.0)
                    .selected_text(key_type_label(key_type))
                    .show_ui(ui, |ui| {
                        for choice in [
                            KeyframeType::Keyframe,
                            KeyframeType::Breakdown,
                            KeyframeType::Extreme,
                            KeyframeType::Jitter,
                            KeyframeType::MovingHold,
                        ] {
                            if ui
                                .selectable_label(key_type == choice, key_type_label(choice))
                                .clicked()
                                && key_type != choice
                            {
                                next_key_type = Some(choice);
                            }
                        }
                    });
            });
            ui.end_row();

            ui.label("Interpolation");
            ui.add_enabled_ui(tangent_editable, |ui| {
                ComboBox::from_id_salt("single-interp")
                    .width(width - 12.0)
                    .selected_text(interp_label(key.tangent.interpolation))
                    .show_ui(ui, |ui| {
                        for choice in [
                            Interpolation::Constant,
                            Interpolation::Linear,
                            Interpolation::CubicBezier,
                        ] {
                            if ui
                                .selectable_label(
                                    key.tangent.interpolation == choice,
                                    interp_label(choice),
                                )
                                .clicked()
                                && key.tangent.interpolation != choice
                            {
                                next_interp = Some(choice);
                            }
                        }
                    });
            });
            ui.end_row();

            ui.label("Tangent");
            ui.add_enabled_ui(tangent_editable, |ui| {
                ComboBox::from_id_salt("single-tangent")
                    .width(width - 12.0)
                    .selected_text(tangent_mode_label(key.tangent.tangent_mode))
                    .show_ui(ui, |ui| {
                        for choice in [
                            TangentMode::AutoClamped,
                            TangentMode::Auto,
                            TangentMode::Vector,
                            TangentMode::Aligned,
                            TangentMode::Free,
                        ] {
                            if ui
                                .selectable_label(
                                    key.tangent.tangent_mode == choice,
                                    tangent_mode_label(choice),
                                )
                                .clicked()
                                && key.tangent.tangent_mode != choice
                            {
                                next_tangent = Some(choice);
                            }
                        }
                    });
            });
            ui.end_row();

            ui.label("Weighting");
            ui.add_enabled_ui(tangent_editable, |ui| {
                ui.horizontal(|ui| {
                    let mut w = cur_weighted;
                    if ui.checkbox(&mut w, "Weighted").changed() {
                        next_weighted = Some((w, w && cur_mirrored));
                    }
                    let mut m = cur_mirrored;
                    if ui
                        .add_enabled(cur_weighted, egui::Checkbox::new(&mut m, "Mirror"))
                        .changed()
                    {
                        next_weighted = Some((true, m));
                    }
                });
            });
            ui.end_row();
        });

        ui.add_enabled_ui(tangent_editable, |ui| {
            ui.horizontal(|ui| {
                if ui.small_button("Break").clicked() {
                    handle_op = Some(1);
                }
                if ui.small_button("Unify").clicked() {
                    handle_op = Some(2);
                }
                if ui.small_button("Flatten").clicked() {
                    handle_op = Some(3);
                }
            });
        });

        let mut changed = false;
        if let Some(kt) = next_key_type {
            changed |= self.commit(target, gate)?;
            let delta = plan_set_key_types(target.doc(), &[(track, key_id)], kt)?;
            if !delta.forward_ops.is_empty() {
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_edit(&delta, "Set keyframe type")
                })?
                .flatten()
                .is_some();
            }
        }
        if next_interp.is_some() || next_tangent.is_some() {
            changed |= self.commit(target, gate)?;
            let outcome = InspectorModel::plan_set_curve_key_tangent(
                target.doc(),
                &[(track, key_id)],
                next_interp,
                next_tangent,
            )?;
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_outcome(outcome, "Set key tangent")
            })?
            .flatten()
            .is_some();
        }
        if let Some((weighted, mirrored)) = next_weighted {
            changed |= self.commit(target, gate)?;
            let delta =
                plan_set_tangent_weighted(target.doc(), &[(track, key_id)], weighted, mirrored)?;
            if !delta.forward_ops.is_empty() {
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_edit(&delta, "Set tangent weighting")
                })?
                .flatten()
                .is_some();
            }
        }
        if let Some(op) = handle_op {
            changed |= self.commit(target, gate)?;
            let (delta, label) = match op {
                1 => (
                    plan_break_tangents(target.doc(), &[(track, key_id)])?,
                    "Break tangents",
                ),
                2 => (
                    plan_unify_tangents(target.doc(), &[(track, key_id)])?,
                    "Unify tangents",
                ),
                _ => (
                    plan_flatten_tangents(target.doc(), &[(track, key_id)])?,
                    "Flatten tangents",
                ),
            };
            if !delta.forward_ops.is_empty() {
                changed |=
                    try_submit_editor(gate, target, |target| target.apply_edit(&delta, label))?
                        .flatten()
                        .is_some();
            }
        }
        Ok(changed)
    }

    fn marker_extra_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        track: TrackId,
        marker_id: MarkerId,
    ) -> Result<bool> {
        let Some(marker) = target.doc().marker(marker_id).cloned() else {
            return Ok(false);
        };
        let palette = TimelinePalette::dark_studio();
        let mut chosen_token: Option<u32> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label("Color");
            ui.spacing_mut().item_spacing.x = 3.0;
            for token in 0..=8u32 {
                let col = from_rgba8(palette.marker_color(token));
                let active = marker.color_token == token;
                let (rect, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
                ui.painter().rect_filled(rect, 3, col);
                if active {
                    ui.painter().rect_stroke(
                        rect,
                        3,
                        Stroke::new(1.8, Color32::WHITE),
                        StrokeKind::Outside,
                    );
                }
                if resp.clicked() && !active {
                    chosen_token = Some(token);
                }
            }
        });

        let mut toggle_pin = false;
        let pinned = target
            .doc()
            .track(track)
            .is_some_and(|e| e.properties().flags.contains(TrackFlags::RULER_PINNED));
        let can_pin = target.edit_capabilities().contains(Caps::TRACK_PROPERTIES);
        ui.add_enabled_ui(can_pin, |ui| {
            let mut p = pinned;
            if ui.checkbox(&mut p, "Pin marker track to ruler").changed() {
                toggle_pin = true;
            }
        });

        let mut changed = false;
        if let Some(token) = chosen_token {
            changed |= self.commit(target, gate)?;
            let mut next = marker;
            next.color_token = token;
            let mut delta = EditDelta::new(
                target.doc(),
                vec![EditOp::ReplaceMarker {
                    track,
                    id: marker_id,
                    marker: next,
                }],
            );
            delta.dirty_tracks.push(track);
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_edit(&delta, "Set marker color")
            })?
            .flatten()
            .is_some();
        }
        if toggle_pin {
            changed |= self.commit(target, gate)?;
            let delta = plan_set_track_ruler_pinned(target.doc(), track, !pinned)?;
            if !delta.forward_ops.is_empty() {
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_edit(&delta, "Toggle ruler pin")
                })?
                .flatten()
                .is_some();
            }
        }
        Ok(changed)
    }

    fn show_multi_selection(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        sel_key: SelectionKey,
    ) -> Result<bool> {
        let inspection = InspectorModel::inspect(target.doc(), &target.session().selection);
        let width = (ui.available_width() - 86.0).clamp(48.0, 160.0);
        match inspection {
            SelectionInspection::Empty => {
                ui.label("Select a scalar key, clip or marker.");
                Ok(false)
            }
            SelectionInspection::Keys(snap) => {
                self.show_multi_keys(ui, target, gate, snap, sel_key, width)
            }
            SelectionInspection::Clips(snap) => {
                self.show_multi_clips(ui, target, gate, snap, sel_key, width)
            }
            SelectionInspection::Markers(snap) => {
                ui.strong(format!("{} markers selected", snap.count));
                let mode = target.session().viewport.ruler_mode;
                let timebase = target.doc().timebase();
                field_grid("multi-marker-fields").show(ui, |ui| {
                    ui.label("Start");
                    ui.monospace(format_field_tick(timebase, mode, snap.start));
                    ui.end_row();
                    ui.label("Duration");
                    ui.monospace(format_field_tick(timebase, mode, snap.duration));
                    ui.end_row();
                });
                Ok(false)
            }
            SelectionInspection::Tracks {
                count,
                editable_count,
            } => {
                ui.strong(format!(
                    "{count} {} selected",
                    if count == 1 { "track" } else { "tracks" }
                ));
                if editable_count < count {
                    ui.weak(format!("{editable_count} editable"));
                }
                if count == 1
                    && let Some(track_id) = target.session().selection.primary_track()
                {
                    if InspectorModel::inspect_quat_track(target.doc(), track_id).is_some() {
                        return Self::show_quat_track_section(
                            ui, target, gate, track_id, None, width,
                        );
                    }
                    if InspectorModel::inspect_discrete_track(target.doc(), track_id).is_some() {
                        return self.show_discrete_track_section(
                            ui, target, gate, track_id, None, sel_key, width,
                        );
                    }
                }
                Ok(false)
            }
            SelectionInspection::MixedKind {
                keys,
                clips,
                markers,
                tracks,
            } => {
                ui.strong("Mixed selection");
                ui.weak(format!(
                    "{keys} keys · {clips} clips · {markers} markers · {tracks} tracks"
                ));
                Ok(false)
            }
        }
    }

    fn show_quat_track_section(
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        track_id: TrackId,
        key_id: Option<KeyId>,
        width: f32,
    ) -> Result<bool> {
        sync_gate(gate, target);
        let Some(qsnap) = InspectorModel::inspect_quat_track(target.doc(), track_id) else {
            return Ok(false);
        };
        let editable = gate.can_submit()
            && target
                .edit_capabilities()
                .contains(Caps::KEY_EDIT | Caps::HISTORY)
            && target.doc().ensure_track_editable(track_id).is_ok();
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Quaternion Track");
            if qsnap.discontinuity_count > 0 {
                let warn = from_rgba8(TimelinePalette::dark_studio().quat_seam_warn);
                ui.label(
                    RichText::new(format!("{} ±q", qsnap.discontinuity_count))
                        .monospace()
                        .color(warn),
                );
            }
        });
        let mut next_interp: Option<QuatInterp> = None;
        if let Some(kid) = key_id
            && let Some(TrackKind::Quat(q)) = target
                .doc()
                .track(track_id)
                .map(dopesheet::model::TrackEntry::kind)
            && let Some(idx) = q.dense_index(kid)
        {
            let quat = q.quats()[idx];
            let interp = q.interps()[idx];
            let [rx, ry, rz] = quat_to_euler_deg(quat);
            field_grid("quat-key-fields").show(ui, |ui| {
                ui.label("XYZW");
                ui.monospace(format!(
                    "{:.2}, {:.2}, {:.2}, {:.2}",
                    quat[0], quat[1], quat[2], quat[3]
                ));
                ui.end_row();
                ui.label("Euler °");
                ui.monospace(format!("{rx:.1}°, {ry:.1}°, {rz:.1}°"));
                ui.end_row();
                ui.label("Quat interp");
                ui.add_enabled_ui(editable, |ui| {
                    ComboBox::from_id_salt("quat-interp")
                        .width(width - 12.0)
                        .selected_text(quat_interp_label(interp))
                        .show_ui(ui, |ui| {
                            for choice in [
                                QuatInterp::Constant,
                                QuatInterp::Slerp,
                                QuatInterp::Squad,
                                QuatInterp::CubicHermite,
                            ] {
                                if ui
                                    .selectable_label(interp == choice, quat_interp_label(choice))
                                    .clicked()
                                    && interp != choice
                                {
                                    next_interp = Some(choice);
                                }
                            }
                        });
                });
                ui.end_row();
            });
        }
        let mut align_clicked = false;
        if qsnap.has_cubic_hermite_opposite_hemisphere {
            let warn = from_rgba8(TimelinePalette::dark_studio().quat_seam_warn);
            ui.label(
                RichText::new("Warning: opposite-hemisphere CubicHermite seam — fixup alters trajectory (Undoable).")
                    .small()
                    .color(warn),
            );
        }
        let (align_label, align_tip) = if qsnap.has_cubic_hermite_opposite_hemisphere {
            (
                "Fixup: alters CubicHermite trajectory (Undoable)",
                "Align adjacent ±q hemispheres across CubicHermite segments. This may alter the interpolated trajectory and is undoable as a single step.",
            )
        } else {
            (
                "Align ±q Hemispheres",
                "Ensure adjacent keys share the same hemisphere (lossless on Slerp/Squad)",
            )
        };
        ui.add_enabled_ui(editable && qsnap.discontinuity_count > 0, |ui| {
            if ui.button(align_label).on_hover_text(align_tip).clicked() {
                align_clicked = true;
            }
        });
        let mut changed = false;
        if let Some(interp) = next_interp
            && let Some(kid) = key_id
            && let Some(TrackKind::Quat(q)) = target
                .doc()
                .track(track_id)
                .map(dopesheet::model::TrackEntry::kind)
            && let Some(idx) = q.dense_index(kid)
        {
            let mut delta = EditDelta::new(
                target.doc(),
                vec![EditOp::UpdateQuatKey {
                    track: track_id,
                    id: kid,
                    tick: q.times()[idx],
                    quat: q.quats()[idx],
                    interp,
                }],
            );
            delta.dirty_tracks.push(track_id);
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_edit(&delta, "Set quaternion interpolation")
            })?
            .flatten()
            .is_some();
        }
        if align_clicked {
            let delta = plan_align_quat_hemispheres(target.doc(), track_id)?;
            if !delta.forward_ops.is_empty() {
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_edit(&delta, "Align quaternion hemispheres")
                })?
                .flatten()
                .is_some();
            }
        }
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn show_discrete_track_section(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        track_id: TrackId,
        key_id: Option<KeyId>,
        sel_key: SelectionKey,
        width: f32,
    ) -> Result<bool> {
        sync_gate(gate, target);
        let Some(dsnap) = InspectorModel::inspect_discrete_track(target.doc(), track_id) else {
            return Ok(false);
        };
        let editable = gate.can_submit()
            && target
                .edit_capabilities()
                .contains(Caps::KEY_EDIT | Caps::HISTORY)
            && target.doc().ensure_track_editable(track_id).is_ok();
        let palette = TimelinePalette::dark_studio();

        ui.separator();
        ui.strong("Discrete Track");
        let mut next_kind: Option<DiscreteKind> = None;
        let mut next_payload: Option<PayloadId> = None;
        let mut flushed_meta_upserts: Vec<(PayloadMetaKey, PayloadMeta)> = Vec::new();
        let mut meta_upserts: Vec<(PayloadMetaKey, PayloadMeta)> = Vec::new();

        field_grid("discrete-track-fields").show(ui, |ui| {
            ui.label("Kind");
            ui.add_enabled_ui(editable, |ui| {
                ComboBox::from_id_salt("discrete-kind")
                    .width(width - 12.0)
                    .selected_text(discrete_kind_label(dsnap.kind))
                    .show_ui(ui, |ui| {
                        for choice in [
                            DiscreteKind::Opaque,
                            DiscreteKind::Bool,
                            DiscreteKind::Enum,
                            DiscreteKind::String,
                        ] {
                            if ui
                                .selectable_label(dsnap.kind == choice, discrete_kind_label(choice))
                                .clicked()
                                && dsnap.kind != choice
                            {
                                next_kind = Some(choice);
                            }
                        }
                    });
            });
            ui.end_row();

            if let Some(kid) = key_id
                && let Some(TrackKind::Discrete(disc)) = target
                    .doc()
                    .track(track_id)
                    .map(dopesheet::model::TrackEntry::kind)
                && let Some(idx) = disc.dense_index(kid)
            {
                let cur_payload = disc.payloads()[idx];
                ui.label("State");
                ui.add_enabled_ui(editable, |ui| {
                    if dsnap.kind == DiscreteKind::Bool {
                        let mut b = cur_payload.0 != 0;
                        let label = if b { "True (1)" } else { "False (0)" };
                        if ui.checkbox(&mut b, label).changed() {
                            next_payload = Some(PayloadId(u64::from(b)));
                        }
                    } else if !dsnap.meta_entries.is_empty() {
                        let cur_label = dsnap
                            .meta_entries
                            .iter()
                            .find(|(k, _)| match *k {
                                PayloadMetaKey::Track(t, p) => t == track_id && p == cur_payload,
                                PayloadMetaKey::Global(p) => p == cur_payload,
                            })
                            .map_or("Custom", |(_, m)| m.label.as_str());
                        ComboBox::from_id_salt("discrete-payload")
                            .width(width - 12.0)
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (k, meta) in &dsnap.meta_entries {
                                    let pid = match *k {
                                        PayloadMetaKey::Track(_, p) | PayloadMetaKey::Global(p) => {
                                            p
                                        }
                                    };
                                    if ui
                                        .selectable_label(cur_payload == pid, &meta.label)
                                        .clicked()
                                        && cur_payload != pid
                                    {
                                        next_payload = Some(pid);
                                    }
                                }
                            });
                    } else {
                        let mut raw = cur_payload.0;
                        if ui.add(DragValue::new(&mut raw)).changed() {
                            next_payload = Some(PayloadId(raw));
                        }
                    }
                });
                ui.end_row();
            }
        });

        // Inline PayloadMeta label & color editor
        if !dsnap.meta_entries.is_empty() {
            ui.weak("Payload labels");
            ui.add_enabled_ui(editable, |ui| {
                for (idx, (meta_key, meta)) in dsnap.meta_entries.iter().take(6).enumerate() {
                    ui.horizontal(|ui| {
                        let col = from_rgba8(palette.discrete_color(meta.color_token));
                        let (rect, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
                        ui.painter().rect_filled(rect, 3, col);
                        let swatch_color = (editable
                            && resp.on_hover_text("Cycle badge color").clicked())
                        .then(|| (meta.color_token.wrapping_add(1)) % 8);
                        let field_id = DISCRETE_META_LABEL_BASE + idx as u64;
                        let (flushed, committed) = self.scoped_text_field(
                            ui,
                            target.doc(),
                            sel_key,
                            field_id,
                            &meta.label,
                            (width - 20.0).max(60.0),
                        );
                        if editable
                            && let Some((prev_field_id, prev_label)) = flushed
                            && let Some(prev_idx) = prev_field_id
                                .checked_sub(DISCRETE_META_LABEL_BASE)
                                .and_then(|offset| usize::try_from(offset).ok())
                            && prev_idx < 6
                            && let Some((prev_key, prev_meta)) = dsnap.meta_entries.get(prev_idx)
                            && prev_label != prev_meta.label
                        {
                            // Merge with any swatch click already queued for the same key.
                            let queued_color = meta_upserts
                                .iter()
                                .position(|(k, _)| *k == *prev_key)
                                .map(|pos| meta_upserts.remove(pos).1.color_token);
                            merge_payload_meta_upsert(
                                &mut flushed_meta_upserts,
                                *prev_key,
                                prev_meta,
                                Some(prev_label),
                                queued_color,
                            );
                        }
                        let committed_label = editable
                            .then_some(committed)
                            .flatten()
                            .filter(|new_label| new_label != &meta.label);
                        if swatch_color.is_some() || committed_label.is_some() {
                            if let Some((_, existing)) = flushed_meta_upserts
                                .iter_mut()
                                .find(|(k, _)| *k == *meta_key)
                            {
                                if let Some(label) = committed_label {
                                    existing.label = label;
                                }
                                if let Some(color) = swatch_color {
                                    existing.color_token = color;
                                }
                            } else {
                                merge_payload_meta_upsert(
                                    &mut meta_upserts,
                                    *meta_key,
                                    meta,
                                    committed_label,
                                    swatch_color,
                                );
                            }
                        }
                    });
                }
            });
        }

        let mut changed = false;
        // Apply any flushed text draft first so switching directly from entry #1 to entry #0
        // commits the previous entry cleanly before any other edit runs.
        for (key, meta) in flushed_meta_upserts {
            let mut delta =
                EditDelta::new(target.doc(), vec![EditOp::UpsertPayloadMeta { key, meta }]);
            delta.dirty_tracks.push(track_id);
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_edit(&delta, "Update payload metadata")
            })?
            .flatten()
            .is_some();
        }
        if let Some(kind) = next_kind {
            let mut delta = EditDelta::new(
                target.doc(),
                vec![EditOp::SetDiscreteKind {
                    track: track_id,
                    kind,
                }],
            );
            delta.dirty_tracks.push(track_id);
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_edit(&delta, "Set discrete track kind")
            })?
            .flatten()
            .is_some();
        }
        if let Some(payload) = next_payload
            && let Some(kid) = key_id
            && let Some(TrackKind::Discrete(disc)) = target
                .doc()
                .track(track_id)
                .map(dopesheet::model::TrackEntry::kind)
            && let Some(idx) = disc.dense_index(kid)
        {
            let mut delta = EditDelta::new(
                target.doc(),
                vec![EditOp::UpdateDiscreteKey {
                    track: track_id,
                    id: kid,
                    tick: disc.times()[idx],
                    payload,
                }],
            );
            delta.dirty_tracks.push(track_id);
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_edit(&delta, "Set discrete key payload")
            })?
            .flatten()
            .is_some();
        }
        for (key, meta) in meta_upserts {
            let mut delta =
                EditDelta::new(target.doc(), vec![EditOp::UpsertPayloadMeta { key, meta }]);
            delta.dirty_tracks.push(track_id);
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_edit(&delta, "Update payload metadata")
            })?
            .flatten()
            .is_some();
        }
        Ok(changed)
    }

    fn show_multi_keys(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        snap: KeyInspectorSnapshot,
        sel_key: SelectionKey,
        width: f32,
    ) -> Result<bool> {
        sync_gate(gate, target);
        ui.strong(format!("{} keys selected", snap.count));
        let not_pending = gate.can_submit() && snap.editable_count > 0;
        let key_editable = not_pending
            && target
                .edit_capabilities()
                .contains(Caps::KEY_EDIT | Caps::HISTORY);
        let tangent_editable = not_pending
            && target
                .edit_capabilities()
                .contains(Caps::TANGENT_EDIT | Caps::HISTORY);
        if snap.editable_count < snap.count {
            ui.weak(format!(
                "{} of {} editable",
                snap.editable_count, snap.count
            ));
        }
        let mode = target.session().viewport.ruler_mode;
        let timebase = target.doc().timebase();
        let mut commit_value: Option<f64> = None;
        let mut next_interp: Option<Interpolation> = None;
        let mut next_tangent: Option<TangentMode> = None;
        let mut next_key_type: Option<KeyframeType> = None;

        field_grid("multi-key-fields").show(ui, |ui| {
            ui.label("Time");
            ui.monospace(format_field_tick(timebase, mode, snap.tick));
            ui.end_row();

            ui.label("Key type");
            let kt_text = match snap.key_type {
                StudioFieldValue::Uniform(k) => key_type_label(k),
                StudioFieldValue::Mixed => "Mixed",
                StudioFieldValue::Empty => "—",
            };
            ui.add_enabled_ui(key_editable, |ui| {
                ComboBox::from_id_salt("multi-key-type")
                    .width(width - 12.0)
                    .selected_text(kt_text)
                    .show_ui(ui, |ui| {
                        for choice in [
                            KeyframeType::Keyframe,
                            KeyframeType::Breakdown,
                            KeyframeType::Extreme,
                            KeyframeType::Jitter,
                            KeyframeType::MovingHold,
                        ] {
                            if ui
                                .selectable_label(
                                    snap.key_type == StudioFieldValue::Uniform(choice),
                                    key_type_label(choice),
                                )
                                .clicked()
                            {
                                next_key_type = Some(choice);
                            }
                        }
                    });
            });
            ui.end_row();

            if snap.curve_key_count > 0 {
                ui.label("Value");
                let display = match snap.value {
                    StudioFieldValue::Uniform(v) => format!("{v}"),
                    StudioFieldValue::Mixed => "—".to_owned(),
                    StudioFieldValue::Empty => String::new(),
                };
                ui.add_enabled_ui(key_editable, |ui| {
                    let (_, committed) = self.scoped_text_field(
                        ui,
                        target.doc(),
                        sel_key,
                        MULTI_KEY_VALUE_FIELD,
                        &display,
                        width,
                    );
                    if let Some(committed) = committed
                        && let Ok(parsed) =
                            parse_curve_value(&committed, dopesheet::model::UnitTag::Unitless)
                    {
                        commit_value = Some(parsed);
                    }
                });
                ui.end_row();

                ui.label("Interpolation");
                let interp_text = match snap.interpolation {
                    StudioFieldValue::Uniform(i) => interp_label(i),
                    StudioFieldValue::Mixed => "Mixed",
                    StudioFieldValue::Empty => "—",
                };
                ui.add_enabled_ui(tangent_editable, |ui| {
                    ComboBox::from_id_salt("multi-interp")
                        .width(width - 12.0)
                        .selected_text(interp_text)
                        .show_ui(ui, |ui| {
                            for choice in [
                                Interpolation::Constant,
                                Interpolation::Linear,
                                Interpolation::CubicBezier,
                            ] {
                                if ui
                                    .selectable_label(
                                        snap.interpolation == StudioFieldValue::Uniform(choice),
                                        interp_label(choice),
                                    )
                                    .clicked()
                                {
                                    next_interp = Some(choice);
                                }
                            }
                        });
                });
                ui.end_row();

                ui.label("Tangent");
                let tangent_text = match snap.tangent_mode {
                    StudioFieldValue::Uniform(t) => tangent_mode_label(t),
                    StudioFieldValue::Mixed => "Mixed",
                    StudioFieldValue::Empty => "—",
                };
                ui.add_enabled_ui(tangent_editable, |ui| {
                    ComboBox::from_id_salt("multi-tangent")
                        .width(width - 12.0)
                        .selected_text(tangent_text)
                        .show_ui(ui, |ui| {
                            for choice in [
                                TangentMode::AutoClamped,
                                TangentMode::Auto,
                                TangentMode::Vector,
                                TangentMode::Aligned,
                                TangentMode::Free,
                            ] {
                                if ui
                                    .selectable_label(
                                        snap.tangent_mode == StudioFieldValue::Uniform(choice),
                                        tangent_mode_label(choice),
                                    )
                                    .clicked()
                                {
                                    next_tangent = Some(choice);
                                }
                            }
                        });
                });
                ui.end_row();
            }
        });

        let mut changed = false;
        if let Some(kt) = next_key_type {
            let keys = target.session().selection.keys.clone();
            let delta = plan_set_key_types(target.doc(), &keys, kt)?;
            if !delta.forward_ops.is_empty() {
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_edit(&delta, "Set keyframe types")
                })?
                .flatten()
                .is_some();
            }
        }
        if commit_value.is_some() || next_interp.is_some() || next_tangent.is_some() {
            let keys = target.session().selection.keys.clone();
            if let Some(val) = commit_value {
                let outcome = InspectorModel::plan_set_curve_key_value(target.doc(), &keys, val)?;
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_outcome(outcome, "Set keys value")
                })?
                .flatten()
                .is_some();
            }
            if next_interp.is_some() || next_tangent.is_some() {
                let outcome = InspectorModel::plan_set_curve_key_tangent(
                    target.doc(),
                    &keys,
                    next_interp,
                    next_tangent,
                )?;
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_outcome(outcome, "Set keys tangent")
                })?
                .flatten()
                .is_some();
            }
        }

        // Dedicated Quat / Discrete key details when selecting a single Quat or Discrete key
        if snap.count == 1
            && let Some((track_id, key_id)) = target.session().selection.primary_key()
        {
            if snap.is_quat {
                changed |=
                    Self::show_quat_track_section(ui, target, gate, track_id, Some(key_id), width)?;
            } else if snap.is_discrete {
                changed |= self.show_discrete_track_section(
                    ui,
                    target,
                    gate,
                    track_id,
                    Some(key_id),
                    sel_key,
                    width,
                )?;
            }
        }
        Ok(changed)
    }

    fn show_multi_clips(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        snap: ClipInspectorSnapshot,
        sel_key: SelectionKey,
        width: f32,
    ) -> Result<bool> {
        sync_gate(gate, target);
        ui.strong(format!("{} clips selected", snap.count));
        let editable = gate.can_submit()
            && snap.editable_count > 0
            && target
                .edit_capabilities()
                .contains(Caps::CLIP_EDIT | Caps::HISTORY);
        let mode = target.session().viewport.ruler_mode;
        let timebase = target.doc().timebase();
        let mut commit_fade_in: Option<Tick> = None;
        let mut commit_fade_out: Option<Tick> = None;

        ui.add_enabled_ui(editable, |ui| {
            field_grid("multi-clip-fields").show(ui, |ui| {
                ui.label("Start");
                ui.monospace(format_field_tick(timebase, mode, snap.start));
                ui.end_row();
                ui.label("Duration");
                ui.monospace(format_field_tick(timebase, mode, snap.duration));
                ui.end_row();

                ui.label("Fade in");
                let fi = format_field_tick(timebase, mode, snap.fade_in);
                let (flushed_in, committed_in) = self.scoped_text_field(
                    ui,
                    target.doc(),
                    sel_key,
                    MULTI_CLIP_FADE_IN_FIELD,
                    &fi,
                    width,
                );
                if let Some((prev_id, prev_text)) = flushed_in
                    && prev_id == MULTI_CLIP_FADE_OUT_FIELD
                    && let Ok(tick) = InspectorModel::parse_tick(timebase, mode, &prev_text)
                {
                    commit_fade_out = Some(tick);
                }
                if let Some(committed) = committed_in
                    && let Ok(tick) = InspectorModel::parse_tick(timebase, mode, &committed)
                {
                    commit_fade_in = Some(tick);
                }
                ui.end_row();

                ui.label("Fade out");
                let fo = format_field_tick(timebase, mode, snap.fade_out);
                let (flushed_out, committed_out) = self.scoped_text_field(
                    ui,
                    target.doc(),
                    sel_key,
                    MULTI_CLIP_FADE_OUT_FIELD,
                    &fo,
                    width,
                );
                if let Some((prev_id, prev_text)) = flushed_out
                    && prev_id == MULTI_CLIP_FADE_IN_FIELD
                    && let Ok(tick) = InspectorModel::parse_tick(timebase, mode, &prev_text)
                {
                    commit_fade_in = Some(tick);
                }
                if let Some(committed) = committed_out
                    && let Ok(tick) = InspectorModel::parse_tick(timebase, mode, &committed)
                {
                    commit_fade_out = Some(tick);
                }
                ui.end_row();
            });
        });

        if commit_fade_in.is_some() || commit_fade_out.is_some() {
            let clips = target.session().selection.clips.clone();
            let outcome = InspectorModel::plan_set_clips_fade_durations(
                target.doc(),
                &clips,
                commit_fade_in,
                commit_fade_out,
            )?;
            return Ok(try_submit_editor(gate, target, |target| {
                target.apply_outcome(outcome, "Set clips fade durations")
            })?
            .flatten()
            .is_some());
        }
        Ok(false)
    }

    fn scoped_text_field(
        &mut self,
        ui: &mut Ui,
        doc: &TimelineDoc,
        sel_key: SelectionKey,
        field_id: u64,
        display: &str,
        width: f32,
    ) -> (Option<(u64, String)>, Option<String>) {
        let active = self.scoped_edit.active_scope() == Some((sel_key, field_id));
        let mut text = if active {
            self.scoped_edit.draft().to_owned()
        } else {
            display.to_owned()
        };
        let response = ui.add(
            TextEdit::singleline(&mut text)
                .id(ui.make_persistent_id(("scoped-field", field_id)))
                .desired_width(width)
                .font(TextStyle::Monospace)
                .align(Align2::RIGHT_CENTER),
        );
        let mut flushed = None;
        if !active && (response.gained_focus() || response.changed()) {
            let initial = if display.starts_with('—') {
                ""
            } else {
                display
            };
            flushed = self
                .scoped_edit
                .begin_or_flush(doc, sel_key, field_id, initial)
                .map(|(_, prev_field, prev_text)| (prev_field, prev_text));
            if response.changed() {
                self.scoped_edit.draft_mut().clone_from(&text);
            }
        } else if active && response.changed() {
            *self.scoped_edit.draft_mut() = text;
        }
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        let committed =
            match self
                .scoped_edit
                .step(doc, sel_key, field_id, response.has_focus(), enter, escape)
            {
                TextEditOutcome::Commit => Some(self.scoped_edit.draft().to_owned()),
                TextEditOutcome::Cancel | TextEditOutcome::Editing | TextEditOutcome::Idle => None,
            };
        (flushed, committed)
    }

    fn clip_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        item: SelectedItem,
        id: ClipId,
        width: f32,
    ) -> Result<bool> {
        let clip = target
            .doc()
            .clip(id)
            .ok_or(CoreError::InvalidHandle("clip"))?;
        let warp = clip.time_warp;
        let before = clip.loop_mode;
        let mut mode = before;
        let mut changed = field_grid("clip-fields")
            .show(ui, |ui| -> Result<bool> {
                ui.label("Loop mode");
                ComboBox::from_id_salt("loop-mode")
                    .width(width - 12.0)
                    .selected_text(loop_label(mode))
                    .show_ui(ui, |ui| {
                        for choice in [
                            ClipLoopMode::Clamp,
                            ClipLoopMode::Loop,
                            ClipLoopMode::PingPong,
                        ] {
                            ui.selectable_value(&mut mode, choice, loop_label(choice));
                        }
                    });
                ui.end_row();
                match warp {
                    ClipTimeWarp::Linear(_) => {
                        self.field(ui, target, gate, item, Field::Speed, width)
                    }
                    ClipTimeWarp::Curve(reference) => {
                        ui.label("Warp");
                        let name = target
                            .doc()
                            .track(reference.0)
                            .map_or("Curve", |entry| entry.properties().name.as_str());
                        ui.label(name);
                        ui.end_row();
                        Ok(false)
                    }
                }
            })
            .inner?;
        if mode != before {
            changed |= self.commit(target, gate)?;
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_clip_field_edit(id, ClipFieldEdit::LoopMode(mode), None)
            })?
            .flatten()
            .is_some();
        }
        match warp {
            ClipTimeWarp::Linear(_) => {
                if ui
                    .button("Enable TimeWarp curve")
                    .on_hover_text("Create a dedicated speed-ramp TimeWarp curve for this clip")
                    .clicked()
                {
                    changed |= self.commit(target, gate)?;
                    let delta = plan_enable_clip_time_warp_curve(
                        target.doc(),
                        id,
                        TimeWarpConvertPolicy::Approximate,
                    )?;
                    if !delta.forward_ops.is_empty() {
                        changed |= try_submit_editor(gate, target, |target| {
                            target.apply_edit(&delta, "Enable TimeWarp curve")
                        })?
                        .flatten()
                        .is_some();
                    }
                }
            }
            ClipTimeWarp::Curve(_) => {
                ui.horizontal_wrapped(|ui| -> Result<()> {
                    if ui
                        .button("Convert to linear (1x)")
                        .on_hover_text(
                            "Replace the curve warp with 1 source tick per timeline tick",
                        )
                        .clicked()
                    {
                        changed |= self.commit(target, gate)?;
                        changed |= try_submit_editor(gate, target, |target| {
                            target.apply_clip_field_edit(id, ClipFieldEdit::ConvertToLinear, None)
                        })?
                        .flatten()
                        .is_some();
                    }
                    let overlay_on = target.session().show_clip_warp_overlay;
                    if ui
                        .add(Button::selectable(overlay_on, "Warp Overlay"))
                        .on_hover_text("Show draggable TimeWarp speed-ramp points on clips")
                        .clicked()
                    {
                        target.session_mut().show_clip_warp_overlay = !overlay_on;
                    }
                    Ok(())
                })
                .inner?;
            }
        }
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn fade_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        item: SelectedItem,
        incoming: bool,
        fade: FadeEnvelope,
        width: f32,
    ) -> Result<bool> {
        use FadeCurve::{CubicBezier, Exponential, Linear, SmoothStep};
        let (name, fields): (_, &[FadeField]) = match fade.curve {
            Linear => ("Linear", &[]),
            SmoothStep => ("SmoothStep", &[]),
            CubicBezier { .. } => (
                "CubicBezier",
                &[FadeField::X1, FadeField::Y1, FadeField::X2, FadeField::Y2],
            ),
            Exponential { .. } => ("Exponential", &[FadeField::Exponent]),
        };
        let mut curve = None;
        ui.label(if incoming { "In curve" } else { "Out curve" });
        ComboBox::from_id_salt("curve")
            .width(width - 12.0)
            .selected_text(name)
            .show_ui(ui, |ui| {
                for (option, choice) in [
                    ("Linear", Linear),
                    ("SmoothStep", SmoothStep),
                    (
                        "CubicBezier",
                        CubicBezier {
                            x1: 0.25,
                            y1: 0.,
                            x2: 0.75,
                            y2: 1.,
                        },
                    ),
                    ("Exponential", Exponential { exponent: 2. }),
                ] {
                    if ui.selectable_label(name == option, option).clicked() && name != option {
                        curve = Some(choice);
                    }
                }
            });
        ui.end_row();
        let mut changed = false;
        for field in core::iter::once(FadeField::Start).chain(fields.iter().copied()) {
            let binding = Field::Fade(incoming, field);
            let response = ui
                .push_id(("scrub", field.id()), |ui| {
                    ui.add(egui::Label::new(field.label()).sense(Sense::drag()))
                        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
                        .on_hover_text("Drag the label to adjust the value")
                })
                .inner;
            changed |= self.scrub_fade(ui, target, gate, item, binding, &response)?;
            let id = ui.make_persistent_id(field.id());
            changed |= self.text_field(ui, target, gate, item, binding, id, width)?;
        }
        if let Some(curve) = curve
            && let SelectedItem::Clip(_, id) = item
        {
            changed |= self.commit(target, gate)?;
            sync_gate(gate, target);
            if !gate.can_submit() {
                return Ok(changed);
            }
            self.end_fade_drag(target);
            let clip = target
                .doc()
                .clip(id)
                .ok_or(CoreError::InvalidHandle("clip"))?;
            let envelope = Some(FadeEnvelope {
                curve,
                ..fade_envelope(clip, incoming)?
            });
            changed |= try_submit_editor(gate, target, |target| {
                target.apply_clip_field_edit(
                    id,
                    ClipFieldEdit::FadeEnvelope { incoming, envelope },
                    None,
                )
            })?
            .flatten()
            .is_some();
        }
        Ok(changed)
    }

    fn scrub_fade(
        &mut self,
        ui: &Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        item: SelectedItem,
        field: Field,
        response: &egui::Response,
    ) -> Result<bool> {
        let primary = egui::PointerButton::Primary;
        let mut changed = false;
        if response.drag_started_by(primary)
            && ui.input(|input| input.focused && !input.key_pressed(Key::Escape))
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            changed |= self.commit(target, gate)?;
            sync_gate(gate, target);
            if !gate.can_submit() {
                return Ok(changed);
            }
            self.end_fade_drag(target);
            self.fade_drag = Some(FadeDrag {
                id: response.id,
                item,
                field,
                session: target.session().id(),
                stamp: target.doc().stamp(),
                start_x: origin.x,
                start_value: field.value(target.doc(), item)?,
                policy: target.commit_policy(),
                draft: None,
            });
        }
        sync_gate(gate, target);
        if gate.can_submit()
            && let Some(drag) = &mut self.fade_drag
            && drag.id == response.id
            && (response.dragged() || response.drag_stopped())
        {
            if let Some(pos) = response.interact_pointer_pos() {
                drag.draft = drag.value_at(pos.x);
            }
            let immediate = drag.policy == CommitPolicy::Immediate;
            if (immediate || response.drag_stopped())
                && drag.stamp == target.doc().stamp()
                && let Some(value) = drag.draft.take()
                && value != field.value(target.doc(), item)?
                && let SelectedItem::Clip(_, clip) = item
                && let Field::Fade(incoming, field) = field
            {
                let edit = fade_edit(target.doc(), clip, incoming, field, value)?;
                let coalesce = immediate.then_some(CoalesceKey(drag.id.value()));
                changed |= try_submit_editor(gate, target, |target| {
                    target.apply_clip_field_edit(clip, edit, coalesce)
                })?
                .flatten()
                .is_some();
                drag.stamp = target.doc().stamp();
            }
            if response.drag_stopped() {
                self.end_fade_drag(target);
            }
        }
        Ok(changed)
    }

    fn end_fade_drag(&mut self, target: &mut TimelineEditor<'_>) {
        if self.fade_drag.take().is_some() {
            target.break_history_coalescing();
        }
    }

    fn field(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        item: SelectedItem,
        field: Field,
        width: f32,
    ) -> Result<bool> {
        ui.label(field.label());
        let id = ui.make_persistent_id(field);
        self.text_field(ui, target, gate, item, field, id, width)
    }

    #[allow(clippy::too_many_arguments)]
    fn text_field(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
        item: SelectedItem,
        field: Field,
        id: Id,
        width: f32,
    ) -> Result<bool> {
        let current = field.value(target.doc(), item)?;
        let scrub = self
            .fade_drag
            .as_ref()
            .filter(|drag| drag.item == item && drag.field == field)
            .and_then(|drag| drag.draft.as_ref());
        let mut text = self
            .draft
            .as_ref()
            .filter(|draft| draft.id == id)
            .map_or_else(
                || scrub.cloned().unwrap_or(current).text(),
                |draft| draft.text.clone(),
            );
        let response = ui.add(
            TextEdit::singleline(&mut text)
                .id(id)
                .desired_width(width)
                .font(TextStyle::Monospace)
                .align(Align2::RIGHT_CENTER),
        );
        ui.end_row();
        let mut changed = false;
        let is_active = self.draft.as_ref().is_some_and(|draft| draft.id == id);
        if is_active {
            if let Some(draft) = &mut self.draft {
                draft.text = text;
            }
        } else if response.has_focus() || response.changed() {
            changed |= self.commit(target, gate)?;
            self.draft = Some(FieldDraft {
                id,
                stamp: target.doc().stamp(),
                instance: target.doc().instance_id(),
                session: target.session().id(),
                item,
                field,
                text,
            });
        }
        if self.draft.as_ref().is_some_and(|draft| draft.id == id)
            && (!response.has_focus() || response.lost_focus())
        {
            changed |= self.commit(target, gate)?;
        }
        Ok(changed)
    }

    fn commit(
        &mut self,
        target: &mut TimelineEditor<'_>,
        gate: &mut FrameEditGate,
    ) -> Result<bool> {
        let Some(draft) = self.draft.take() else {
            return Ok(false);
        };
        sync_gate(gate, target);
        if !gate.can_submit() {
            return Ok(false);
        }
        let doc = target.doc();
        doc.validate_stamp(draft.stamp)?;
        doc.ensure_track_editable(draft.item.track())?;
        let unit = doc
            .track(draft.item.track())
            .map_or(dopesheet::model::UnitTag::Unitless, |e| e.properties().unit);
        let before = draft.field.value(doc, draft.item)?;
        let value = before.parse(&draft.text, unit)?;
        if before == value {
            return Ok(false);
        }
        let coalesce = Some(CoalesceKey(draft.id.value()));
        let receipt = try_submit_editor(gate, target, |target| {
            match (draft.item, draft.field, value) {
                (SelectedItem::Key(track, id), Field::KeyTime, FieldValue::Ticks(v)) => {
                    target.apply_key_field_edit(track, id, KeyFieldEdit::Tick(v), coalesce)
                }
                (SelectedItem::Key(track, id), Field::Value, FieldValue::Scalar(v)) => {
                    target.apply_key_field_edit(track, id, KeyFieldEdit::Value(v), coalesce)
                }
                (SelectedItem::Marker(_, id), field, value) => {
                    let edit = match (field, value) {
                        (Field::Label, FieldValue::Label(v)) => MarkerFieldEdit::Label(v),
                        (Field::Start, FieldValue::Ticks(v)) => MarkerFieldEdit::Start(v),
                        (Field::Duration, FieldValue::Ticks(v)) => MarkerFieldEdit::Duration(v),
                        _ => return Err(CoreError::EditRejected("invalid marker field")),
                    };
                    target.apply_marker_field_edit(id, edit, coalesce)
                }
                (SelectedItem::Clip(_, id), field, value) => {
                    let edit = match (field, value) {
                        (Field::Start, FieldValue::Ticks(v)) => ClipFieldEdit::Start(v),
                        (Field::Duration, FieldValue::Ticks(v)) => ClipFieldEdit::Duration(v),
                        (Field::SourceIn, FieldValue::Ticks(v)) => ClipFieldEdit::SourceIn(v),
                        (Field::FadeIn, FieldValue::Ticks(v)) => ClipFieldEdit::FadeIn(v),
                        (Field::FadeOut, FieldValue::Ticks(v)) => ClipFieldEdit::FadeOut(v),
                        (Field::Speed, FieldValue::Scalar(v)) => ClipFieldEdit::LinearSpeed(v),
                        (Field::Fade(incoming, field), value) => {
                            fade_edit(target.doc(), id, incoming, field, value)?
                        }
                        _ => return Err(CoreError::EditRejected("invalid clip field")),
                    };
                    target.apply_clip_field_edit(id, edit, coalesce)
                }
                _ => Err(CoreError::EditRejected("invalid key field")),
            }
        })?;
        target.break_history_coalescing();
        Ok(receipt.flatten().is_some())
    }
}

fn merge_payload_meta_upsert(
    entries: &mut Vec<(PayloadMetaKey, PayloadMeta)>,
    key: PayloadMetaKey,
    base: &PayloadMeta,
    new_label: Option<String>,
    new_color: Option<u32>,
) {
    if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| *k == key) {
        if let Some(label) = new_label {
            existing.label = label;
        }
        if let Some(color) = new_color {
            existing.color_token = color;
        }
    } else {
        entries.push((
            key,
            PayloadMeta {
                label: new_label.unwrap_or_else(|| base.label.clone()),
                color_token: new_color.unwrap_or(base.color_token),
            },
        ));
    }
}

fn quat_to_euler_deg([x, y, z, w]: [f64; 4]) -> [f64; 3] {
    let sinr_cosp = 2.0 * (w * x + y * z);
    let cosr_cosp = 1.0 - 2.0 * (x * x + y * y);
    let roll = sinr_cosp.atan2(cosr_cosp);
    let sinp = (2.0 * (w * y - z * x)).clamp(-1.0, 1.0);
    let pitch = sinp.asin();
    let siny_cosp = 2.0 * (w * z + x * y);
    let cosy_cosp = 1.0 - 2.0 * (y * y + z * z);
    let yaw = siny_cosp.atan2(cosy_cosp);
    [roll.to_degrees(), pitch.to_degrees(), yaw.to_degrees()]
}

fn format_field_tick(
    timebase: &dopesheet::Timebase,
    mode: dopesheet::time::ruler::RulerMode,
    value: StudioFieldValue<Tick>,
) -> String {
    match value {
        StudioFieldValue::Uniform(t) => {
            let mut label = StackLabel::<64>::new();
            InspectorModel::format_tick(timebase, mode, t, &mut label);
            label.as_str().to_owned()
        }
        StudioFieldValue::Mixed => "— (Mixed)".to_owned(),
        StudioFieldValue::Empty => "—".to_owned(),
    }
}

fn key_type_label(kt: KeyframeType) -> &'static str {
    match kt {
        KeyframeType::Keyframe => "Keyframe",
        KeyframeType::Breakdown => "Breakdown",
        KeyframeType::Extreme => "Extreme",
        KeyframeType::Jitter => "Jitter",
        KeyframeType::MovingHold => "Moving Hold",
    }
}

fn interp_label(interp: Interpolation) -> &'static str {
    match interp {
        Interpolation::Constant => "Constant",
        Interpolation::Linear => "Linear",
        Interpolation::CubicBezier => "Bezier",
        Interpolation::Easing(_) => "Easing",
    }
}

fn tangent_mode_label(mode: TangentMode) -> &'static str {
    match mode {
        TangentMode::AutoClamped => "Auto Clamped",
        TangentMode::Auto => "Auto",
        TangentMode::Vector => "Vector",
        TangentMode::Aligned => "Aligned",
        TangentMode::Free => "Free",
    }
}

fn quat_interp_label(interp: QuatInterp) -> &'static str {
    match interp {
        QuatInterp::Constant => "Constant",
        QuatInterp::Slerp => "Slerp",
        QuatInterp::Squad => "Squad",
        QuatInterp::CubicHermite => "Cubic Hermite",
    }
}

fn discrete_kind_label(kind: DiscreteKind) -> &'static str {
    match kind {
        DiscreteKind::Opaque => "Opaque",
        DiscreteKind::Bool => "Bool",
        DiscreteKind::Enum => "Enum",
        DiscreteKind::String => "String",
    }
}

fn loop_label(mode: ClipLoopMode) -> &'static str {
    match mode {
        ClipLoopMode::Clamp => "Clamp",
        ClipLoopMode::Loop => "Loop",
        ClipLoopMode::PingPong => "Ping-pong",
    }
}

fn sync_gate(gate: &mut FrameEditGate, target: &TimelineEditor<'_>) {
    match target {
        TimelineEditor::Workspace(ws) => gate.sync_workspace(ws),
        TimelineEditor::Pane { host, .. } => gate.sync_host(host),
    }
    if target.pending_transaction().is_some() {
        gate.mark_submitted();
    }
}

fn try_submit_editor<T>(
    gate: &mut FrameEditGate,
    target: &mut TimelineEditor<'_>,
    submit: impl FnOnce(&mut TimelineEditor<'_>) -> Result<T>,
) -> Result<Option<T>> {
    sync_gate(gate, target);
    if !gate.can_submit() {
        return Ok(None);
    }
    let result = submit(target);
    sync_gate(gate, target);
    result.map(Some)
}

fn can_edit(target: &TimelineEditor<'_>, item: SelectedItem, gate: FrameEditGate) -> bool {
    gate.can_submit()
        && target
            .edit_capabilities()
            .contains(item.capability() | Caps::HISTORY)
        && target.doc().ensure_track_editable(item.track()).is_ok()
}

fn field_grid(id: &'static str) -> egui::Grid {
    egui::Grid::new(id)
        .min_col_width(82.0)
        .num_columns(2)
        .spacing([10.0, 5.0])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FadeField {
    Start,
    X1,
    Y1,
    X2,
    Y2,
    Exponent,
}

impl FadeField {
    const fn id(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::X1 => "x1",
            Self::Y1 => "y1",
            Self::X2 => "x2",
            Self::Y2 => "y2",
            Self::Exponent => "exponent",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Start => "Start tick",
            Self::X1 => "X1",
            Self::Y1 => "Y1",
            Self::X2 => "X2",
            Self::Y2 => "Y2",
            Self::Exponent => "Exponent",
        }
    }

    fn value(self, mut fade: FadeEnvelope) -> Option<FieldValue> {
        if self == Self::Start {
            Some(FieldValue::Ticks(fade.start))
        } else {
            self.parameter(&mut fade.curve)
                .map(|value| FieldValue::Scalar(*value))
        }
    }

    fn parameter(self, curve: &mut FadeCurve) -> Option<&mut f64> {
        match (self, curve) {
            (Self::X1, FadeCurve::CubicBezier { x1, .. }) => Some(x1),
            (Self::Y1, FadeCurve::CubicBezier { y1, .. }) => Some(y1),
            (Self::X2, FadeCurve::CubicBezier { x2, .. }) => Some(x2),
            (Self::Y2, FadeCurve::CubicBezier { y2, .. }) => Some(y2),
            (Self::Exponent, FadeCurve::Exponential { exponent }) => Some(exponent),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct FadeDrag {
    id: Id,
    item: SelectedItem,
    field: Field,
    session: SessionId,
    stamp: DocumentStamp,
    start_x: f32,
    start_value: FieldValue,
    policy: CommitPolicy,
    draft: Option<FieldValue>,
}

impl FadeDrag {
    fn value_at(&self, x: f32) -> Option<FieldValue> {
        let dx = x - self.start_x;
        match self.start_value {
            FieldValue::Ticks(tick) => tick
                .0
                .checked_add(dx.round() as i64)
                .map(|v| FieldValue::Ticks(Tick(v))),
            FieldValue::Scalar(value) => {
                let value = value + f64::from(dx) * 0.01;
                let value = if matches!(self.field, Field::Fade(_, FadeField::Exponent)) {
                    value.max(f64::MIN_POSITIVE)
                } else {
                    value.clamp(0.0, 1.0)
                };
                Some(FieldValue::Scalar(value))
            }
            FieldValue::Label(_) => None,
        }
    }
}

fn fade_envelope(clip: &dopesheet::model::Clip, incoming: bool) -> Result<FadeEnvelope> {
    (if incoming {
        clip.fades.incoming
    } else {
        clip.fades.outgoing
    })
    .ok_or(CoreError::EditRejected("fade no longer exists"))
}

fn fade_edit(
    doc: &TimelineDoc,
    id: ClipId,
    incoming: bool,
    field: FadeField,
    value: FieldValue,
) -> Result<ClipFieldEdit> {
    let clip = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
    let mut fade = fade_envelope(clip, incoming)?;
    match (field, value) {
        (FadeField::Start, FieldValue::Ticks(tick)) => fade.start = tick,
        (field, FieldValue::Scalar(value)) => {
            *field
                .parameter(&mut fade.curve)
                .ok_or(CoreError::EditRejected("fade field no longer exists"))? = value;
        }
        _ => return Err(CoreError::EditRejected("invalid fade field")),
    }
    Ok(ClipFieldEdit::FadeEnvelope {
        incoming,
        envelope: Some(fade),
    })
}
