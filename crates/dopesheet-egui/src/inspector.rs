use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::EditCapabilities as Caps;
use dopesheet::model::{ClipLoopMode, ClipTimeWarp, TimelineDoc};
use dopesheet::{ClipFieldEdit, CoalesceKey, KeyFieldEdit, MarkerFieldEdit, MarkerId};
use dopesheet::{ClipId, DopesheetWorkspace, KeyId, MultiViewHost, SessionId, Tick, TrackId};
use egui::{Align2, ComboBox, Id, Key, TextEdit, TextStyle, Ui};

use crate::{StackLabel, format_unit_suffix};
use dopesheet::DocumentStamp;
use dopesheet::TimelineEditor;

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

#[derive(Debug, PartialEq)]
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

    fn parse(&self, text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let error = CoreError::NonFiniteOrOutOfDomain("inspector numeric field");
        match self {
            Self::Label(_) => Ok(Self::Label(text.to_owned())),
            Self::Ticks(_) => trimmed
                .parse::<i64>()
                .map(|value| Self::Ticks(Tick(value)))
                .map_err(|_| error),
            Self::Scalar(_) => trimmed
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .map(Self::Scalar)
                .ok_or(error),
        }
    }
}

#[derive(Debug)]
struct FieldDraft {
    id: Id,
    stamp: DocumentStamp,
    item: SelectedItem,
    field: Field,
    text: String,
}

/// A field-diff inspector for one selected scalar knot, clip or marker.
/// Integer time fields edit canonical ticks. Numeric input is committed once when the
/// field loses focus or Enter is pressed, and Escape discards the current draft.
#[derive(Debug, Default)]
pub struct TimelineInspector {
    draft: Option<FieldDraft>,
    dragging: bool,
}

impl TimelineInspector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether a numeric or discrete field published a history entry.
    pub fn show(&mut self, ui: &mut Ui, workspace: &mut DopesheetWorkspace) -> Result<bool> {
        self.show_target(ui, &mut TimelineEditor::Workspace(workspace))
    }

    /// Inspects the pane's selection and records edits in the shared host's history.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> Result<bool> {
        self.show_target(ui, &mut host.editor(pane)?)
    }

    /// Discards an uncommitted field when the inspector is hidden.
    pub fn cancel(&mut self, ctx: &egui::Context) {
        if let Some(draft) = self.draft.take() {
            ctx.memory_mut(|memory| memory.surrender_focus(draft.id));
        }
    }

    fn show_target(&mut self, ui: &mut Ui, target: &mut TimelineEditor<'_>) -> Result<bool> {
        let item = SelectedItem::from_selection(target);
        if self.dragging
            && (!ui.input(|i| i.focused && i.pointer.primary_down())
                || !matches!(item, Some(SelectedItem::Clip(..))))
        {
            target.break_history_coalescing();
            self.dragging = false;
        }
        let mut dragging = false;
        let mut changed = false;
        if let Some(draft) = &self.draft {
            if !target.edit_capabilities().contains(draft.item.capability())
                || target.doc().validate_stamp(draft.stamp).is_err()
                || ui.input(|input| !input.focused || input.key_pressed(Key::Escape))
            {
                self.cancel(ui.ctx());
            } else if item != Some(draft.item) {
                let id = draft.id;
                changed |= self.commit(target)?;
                ui.memory_mut(|memory| memory.surrender_focus(id));
            }
        }
        ui.heading("Inspector");
        let Some(item) = item else {
            ui.label("Select a scalar key, clip or marker.");
            return Ok(changed);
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
        let locked = !target.edit_capabilities().contains(item.capability())
            || target.doc().locking_track(item.track())?.is_some();
        if !target.edit_capabilities().contains(item.capability()) {
            ui.weak("Read only");
        } else if locked {
            ui.weak("Track is locked");
        }
        let width = (ui.available_width() - 86.0).clamp(48.0, 160.0);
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
        let scope = (
            "inspector",
            target.doc().instance_id(),
            target.session().id(),
            item,
        );
        let edited = ui
            .push_id(scope, |ui| {
                ui.add_enabled_ui(!locked, |ui| -> Result<bool> {
                    let mut edited = false;
                    egui::Grid::new("numeric-fields")
                        .num_columns(2)
                        .spacing([10.0, 5.0])
                        .show(ui, |ui| -> Result<()> {
                            for &field in fields {
                                edited |= self.field(ui, target, item, field, width)?;
                            }
                            if let SelectedItem::Clip(_, id) = item {
                                let clip = target
                                    .doc()
                                    .clip(id)
                                    .ok_or(CoreError::InvalidHandle("clip"))?;
                                let mut fades = clip.fades;
                                let mut mode = clip.loop_mode;
                                let warp = clip.time_warp;
                                for (incoming, label, slot) in [
                                    (true, "In curve", &mut fades.incoming),
                                    (false, "Out curve", &mut fades.outgoing),
                                ] {
                                    if let Some(fade) = slot {
                                        let before = *fade;
                                        let mut active = None;
                                        fade_fields(ui, label, fade, width, &mut active);
                                        if before != *fade {
                                            self.commit(target)?;
                                            edited |= target
                                                .apply_clip_field_edit(
                                                    id,
                                                    ClipFieldEdit::FadeEnvelope {
                                                        incoming,
                                                        envelope: Some(*fade),
                                                    },
                                                    active,
                                                )?
                                                .is_some();
                                        }
                                        dragging |= active.is_some();
                                    }
                                }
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
                                            ui.selectable_value(
                                                &mut mode,
                                                choice,
                                                loop_label(choice),
                                            );
                                        }
                                    });
                                ui.end_row();
                                if mode
                                    != target
                                        .doc()
                                        .clip(id)
                                        .ok_or(CoreError::InvalidHandle("clip"))?
                                        .loop_mode
                                {
                                    self.commit(target)?;
                                    edited |= target
                                        .apply_clip_field_edit(
                                            id,
                                            ClipFieldEdit::LoopMode(mode),
                                            None,
                                        )?
                                        .is_some();
                                }
                                match warp {
                                    ClipTimeWarp::Linear(_) => {
                                        edited |=
                                            self.field(ui, target, item, Field::Speed, width)?;
                                    }
                                    ClipTimeWarp::Curve(reference) => {
                                        ui.label("Warp");
                                        let name = target
                                            .doc()
                                            .track(reference.0)
                                            .map_or("Curve", |entry| {
                                                entry.properties().name.as_str()
                                            });
                                        ui.label(name);
                                        ui.end_row();
                                    }
                                }
                            }
                            Ok(())
                        })
                        .inner?;
                    if let SelectedItem::Clip(_, id) = item {
                        let clip = target
                            .doc()
                            .clip(id)
                            .ok_or(CoreError::InvalidHandle("clip"))?;
                        if matches!(clip.time_warp, ClipTimeWarp::Curve(_))
                            && ui
                                .button("Convert to linear (1x)")
                                .on_hover_text(
                                    "Replace the curve warp with 1 source tick per timeline tick",
                                )
                                .clicked()
                        {
                            self.commit(target)?;
                            edited |= target
                                .apply_clip_field_edit(id, ClipFieldEdit::ConvertToLinear, None)?
                                .is_some();
                        }
                    }
                    Ok(edited)
                })
                .inner
            })
            .inner?;
        if self.dragging && !dragging {
            target.break_history_coalescing();
        }
        self.dragging = dragging;
        Ok(changed || edited)
    }

    fn field(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        item: SelectedItem,
        field: Field,
        width: f32,
    ) -> Result<bool> {
        ui.label(field.label());
        let id = ui.make_persistent_id(field);
        let current = field.value(target.doc(), item)?;
        let mut text = self
            .draft
            .as_ref()
            .filter(|draft| draft.id == id)
            .map_or_else(|| current.text(), |draft| draft.text.clone());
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
            changed |= self.commit(target)?;
            self.draft = Some(FieldDraft {
                id,
                stamp: target.doc().stamp(),
                item,
                field,
                text,
            });
        }
        if self.draft.as_ref().is_some_and(|draft| draft.id == id)
            && (!response.has_focus() || response.lost_focus())
        {
            changed |= self.commit(target)?;
        }
        Ok(changed)
    }

    fn commit(&mut self, target: &mut TimelineEditor<'_>) -> Result<bool> {
        let Some(draft) = self.draft.take() else {
            return Ok(false);
        };
        let doc = target.doc();
        doc.validate_stamp(draft.stamp)?;
        doc.ensure_track_editable(draft.item.track())?;
        let before = draft.field.value(doc, draft.item)?;
        let value = before.parse(&draft.text)?;
        if before == value {
            return Ok(false);
        }
        let coalesce = Some(CoalesceKey(draft.id.value()));
        let receipt = match (draft.item, draft.field, value) {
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
                    _ => return Err(CoreError::EditRejected("invalid clip field")),
                };
                target.apply_clip_field_edit(id, edit, coalesce)
            }
            _ => return Err(CoreError::EditRejected("invalid key field")),
        };
        target.break_history_coalescing();
        Ok(receipt?.is_some())
    }
}

fn loop_label(mode: ClipLoopMode) -> &'static str {
    match mode {
        ClipLoopMode::Clamp => "Clamp",
        ClipLoopMode::Loop => "Loop",
        ClipLoopMode::PingPong => "Ping-pong",
    }
}

fn fade_fields(
    ui: &mut Ui,
    label: &str,
    fade: &mut dopesheet::FadeEnvelope,
    width: f32,
    active: &mut Option<CoalesceKey>,
) {
    use dopesheet::FadeCurve::{CubicBezier, Exponential, Linear, SmoothStep};
    let mut track_drag = |response: egui::Response| {
        if response.dragged() {
            *active = Some(CoalesceKey(response.id.value()));
        }
    };

    let name = match fade.curve {
        Linear => "Linear",
        SmoothStep => "SmoothStep",
        CubicBezier { .. } => "CubicBezier",
        Exponential { .. } => "Exponential",
    };
    ui.label(label);
    ComboBox::from_id_salt(label)
        .width(width - 12.)
        .selected_text(name)
        .show_ui(ui, |ui| {
            for (option, curve) in [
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
                    fade.curve = curve;
                }
            }
        });
    ui.end_row();
    ui.label("Start tick");
    track_drag(ui.add(egui::DragValue::new(&mut fade.start.0).speed(1.)));
    ui.end_row();
    match &mut fade.curve {
        CubicBezier { x1, y1, x2, y2 } => {
            for (axis, value) in [("X1", x1), ("Y1", y1), ("X2", x2), ("Y2", y2)] {
                ui.label(axis);
                track_drag(ui.add(egui::DragValue::new(value).speed(0.01).range(0.0..=1.0)));
                ui.end_row();
            }
        }
        Exponential { exponent } => {
            ui.label("Exponent");
            track_drag(
                ui.add(
                    egui::DragValue::new(exponent)
                        .speed(0.01)
                        .range(f64::MIN_POSITIVE..=f64::MAX)
                        .clamp_existing_to_range(false),
                ),
            );
            ui.end_row();
        }
        _ => {}
    }
}
