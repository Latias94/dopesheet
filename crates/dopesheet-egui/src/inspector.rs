use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{EditCapabilities as Caps, plan_update_clip, plan_update_curve_key};
use dopesheet::model::{Clip, ClipLoopMode, ClipTimeWarp, TimelineDoc};
use dopesheet::{ClipId, DopesheetWorkspace, KeyId, MultiViewHost, SessionId, Tick, TrackId};
use egui::{Align2, ComboBox, Id, Key, TextEdit, TextStyle, Ui};

use crate::{StackLabel, format_unit_suffix};
use dopesheet::DocumentStamp;
use dopesheet::TimelineEditor;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SelectedItem {
    Key(TrackId, KeyId),
    Clip(TrackId, ClipId),
}

impl SelectedItem {
    fn capability(self) -> Caps {
        match self {
            Self::Key(..) => Caps::KEY_EDIT,
            Self::Clip(..) => Caps::CLIP_EDIT,
        }
    }

    fn track(self) -> TrackId {
        match self {
            Self::Key(track, _) | Self::Clip(track, _) => track,
        }
    }

    fn from_selection(target: &TimelineEditor<'_>) -> Option<Self> {
        let selection = &target.session().selection;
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

    fn value(self, doc: &TimelineDoc, item: SelectedItem) -> Result<Number> {
        match item {
            SelectedItem::Key(track, id) => {
                let key = doc
                    .curve_track(track)?
                    .key(id)
                    .ok_or(CoreError::InvalidHandle("key"))?;
                match self {
                    Self::KeyTime => Ok(Number::Ticks(key.tick)),
                    Self::Value => Ok(Number::Scalar(key.value)),
                    _ => Err(CoreError::EditRejected("invalid key field")),
                }
            }
            SelectedItem::Clip(_, id) => {
                let clip = doc.clip(id).ok_or(CoreError::InvalidHandle("clip"))?;
                match self {
                    Self::Start => Ok(Number::Ticks(clip.start)),
                    Self::Duration => Ok(Number::Ticks(clip.duration)),
                    Self::SourceIn => Ok(Number::Ticks(clip.source_in)),
                    Self::FadeIn => Ok(Number::Ticks(
                        clip.fades.incoming.map_or(Tick::ZERO, |fade| fade.duration),
                    )),
                    Self::FadeOut => Ok(Number::Ticks(
                        clip.fades.outgoing.map_or(Tick::ZERO, |fade| fade.duration),
                    )),
                    Self::Speed => match clip.time_warp {
                        ClipTimeWarp::Linear(speed) => Ok(Number::Scalar(speed)),
                        ClipTimeWarp::Curve(_) => Err(CoreError::EditRejected(
                            "convert curve warp explicitly before editing speed",
                        )),
                    },
                    _ => Err(CoreError::EditRejected("invalid clip field")),
                }
            }
        }
    }

    fn operation(
        self,
        doc: &TimelineDoc,
        item: SelectedItem,
        value: Number,
    ) -> Result<dopesheet::transaction::EditOutcome> {
        match item {
            SelectedItem::Key(track, id) => {
                let mut key = doc
                    .curve_track(track)?
                    .key(id)
                    .ok_or(CoreError::InvalidHandle("key"))?;
                match (self, value) {
                    (Self::KeyTime, Number::Ticks(tick)) => key.tick = tick,
                    (Self::Value, Number::Scalar(value)) => key.value = value,
                    _ => return Err(CoreError::EditRejected("invalid key field")),
                }
                plan_update_curve_key(doc, track, id, key)
            }
            SelectedItem::Clip(_, id) => {
                let mut clip = doc
                    .clip(id)
                    .ok_or(CoreError::InvalidHandle("clip"))?
                    .clone();
                match (self, value) {
                    (Self::Start, Number::Ticks(value)) => clip.start = value,
                    (Self::Duration, Number::Ticks(value)) => clip.duration = value,
                    (Self::SourceIn, Number::Ticks(value)) => clip.source_in = value,
                    (Self::FadeIn, Number::Ticks(value)) => clip.set_fade_duration(true, value)?,
                    (Self::FadeOut, Number::Ticks(value)) => {
                        clip.set_fade_duration(false, value)?;
                    }
                    (Self::Speed, Number::Scalar(value))
                        if matches!(clip.time_warp, ClipTimeWarp::Linear(_)) =>
                    {
                        clip.time_warp = ClipTimeWarp::Linear(value);
                    }
                    _ => return Err(CoreError::EditRejected("invalid clip field")),
                }
                plan_update_clip(doc, id, clip)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Number {
    Ticks(Tick),
    Scalar(f64),
}

impl Number {
    fn text(self) -> String {
        match self {
            Self::Ticks(tick) => tick.0.to_string(),
            Self::Scalar(value) => value.to_string(),
        }
    }

    fn parse(self, text: &str) -> Result<Self> {
        let text = text.trim();
        let error = CoreError::NonFiniteOrOutOfDomain("inspector numeric field");
        match self {
            Self::Ticks(_) => text
                .parse::<i64>()
                .map(|value| Self::Ticks(Tick(value)))
                .map_err(|_| error),
            Self::Scalar(_) => text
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

/// A field-diff inspector for one selected scalar knot or clip.
/// Integer time fields edit canonical ticks. Numeric input is committed once when the
/// field loses focus or Enter is pressed, and Escape discards the current draft.
#[derive(Debug, Default)]
pub struct TimelineInspector {
    draft: Option<FieldDraft>,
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
            ui.label("Select a scalar key or clip.");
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
                            if let SelectedItem::Clip(track, id) = item {
                                let clip = target
                                    .doc()
                                    .clip(id)
                                    .ok_or(CoreError::InvalidHandle("clip"))?;
                                let mut fades = clip.fades;
                                let mut mode = clip.loop_mode;
                                let warp = clip.time_warp;
                                let before = fades;
                                for (label, slot) in [
                                    ("In curve", &mut fades.incoming),
                                    ("Out curve", &mut fades.outgoing),
                                ] {
                                    if let Some(fade) = slot {
                                        fade_fields(ui, label, fade, width);
                                    }
                                }
                                if before != fades {
                                    self.commit(target)?;
                                    replace_clip(target, track, id, "Edit fade", |clip| {
                                        clip.fades = fades;
                                    })?;
                                    edited = true;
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
                                    replace_clip(target, track, id, "Set clip loop", |clip| {
                                        clip.loop_mode = mode;
                                    })?;
                                    edited = true;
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
                    if let SelectedItem::Clip(track, id) = item {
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
                            replace_clip(target, track, id, "Convert clip warp", |clip| {
                                clip.time_warp = ClipTimeWarp::Linear(1.0);
                            })?;
                            edited = true;
                        }
                    }
                    Ok(edited)
                })
                .inner
            })
            .inner?;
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
        let op = draft.field.operation(doc, draft.item, value)?;
        Ok(target.apply_outcome(op, draft.field.label())?.is_some())
    }
}

fn loop_label(mode: ClipLoopMode) -> &'static str {
    match mode {
        ClipLoopMode::Clamp => "Clamp",
        ClipLoopMode::Loop => "Loop",
        ClipLoopMode::PingPong => "Ping-pong",
    }
}

fn replace_clip(
    target: &mut TimelineEditor<'_>,
    track: TrackId,
    id: ClipId,
    label: &str,
    update: impl FnOnce(&mut Clip),
) -> Result<()> {
    target.doc().ensure_track_editable(track)?;
    let mut clip = target
        .doc()
        .clip(id)
        .ok_or(CoreError::InvalidHandle("clip"))?
        .clone();
    update(&mut clip);
    target.apply_outcome(plan_update_clip(target.doc(), id, clip)?, label)?;
    Ok(())
}

fn fade_fields(ui: &mut Ui, label: &str, fade: &mut dopesheet::FadeEnvelope, width: f32) {
    use dopesheet::FadeCurve::{CubicBezier, Exponential, Linear, SmoothStep};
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
    ui.add(egui::DragValue::new(&mut fade.start.0).speed(1.));
    ui.end_row();
    match &mut fade.curve {
        CubicBezier { x1, y1, x2, y2 } => {
            for (axis, value) in [("X1", x1), ("Y1", y1), ("X2", x2), ("Y2", y2)] {
                ui.label(axis);
                ui.add(egui::DragValue::new(value).speed(0.01).range(0.0..=1.0));
                ui.end_row();
            }
        }
        Exponential { exponent } => {
            ui.label("Exponent");
            ui.add(
                egui::DragValue::new(exponent)
                    .speed(0.01)
                    .range(f64::MIN_POSITIVE..=f64::MAX)
                    .clamp_existing_to_range(false),
            );
            ui.end_row();
        }
        _ => {}
    }
}
