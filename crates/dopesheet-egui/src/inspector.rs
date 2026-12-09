use dopesheet::error::{CoreError, Result};
use dopesheet::model::{Clip, ClipLoopMode, ClipTimeWarp, TimelineDoc, TrackKind};
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::{
    ClipId, DopesheetWorkspace, KeyId, MultiViewHost, Tick, TimelinePaneView, TrackId,
};
use egui::{Align, ComboBox, Id, Key, TextEdit, TextStyle, Ui};

use crate::widget::EditTarget;
use crate::{DocumentStamp, StackLabel, ensure_unlocked, format_unit_suffix, track_locked};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SelectedItem {
    Key(TrackId, KeyId),
    Clip(TrackId, ClipId),
}

impl SelectedItem {
    fn track(self) -> TrackId {
        match self {
            Self::Key(track, _) | Self::Clip(track, _) => track,
        }
    }

    fn from_selection(target: &EditTarget<'_>) -> Option<Self> {
        let selection = &target.session().selection;
        match (selection.keys.as_slice(), selection.clips.as_slice()) {
            ([(track, key)], []) => target
                .doc()
                .curve_track(*track)
                .ok()?
                .key(*key)
                .map(|_| Self::Key(*track, *key)),
            ([], [clip]) => target.doc().tracks().find_map(|(track, entry)| {
                matches!(entry.kind(), TrackKind::Clip(clips) if clips.clips().contains(clip))
                    .then_some(Self::Clip(track, *clip))
            }),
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
                    Self::FadeIn => Ok(Number::Ticks(clip.fade_in)),
                    Self::FadeOut => Ok(Number::Ticks(clip.fade_out)),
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

    fn operation(self, doc: &TimelineDoc, item: SelectedItem, value: Number) -> Result<EditOp> {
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
                Ok(EditOp::UpdateCurveKey { track, id, key })
            }
            SelectedItem::Clip(track, id) => {
                let mut clip = doc
                    .clip(id)
                    .ok_or(CoreError::InvalidHandle("clip"))?
                    .clone();
                match (self, value) {
                    (Self::Start, Number::Ticks(value)) => clip.start = value,
                    (Self::Duration, Number::Ticks(value)) => clip.duration = value,
                    (Self::SourceIn, Number::Ticks(value)) => clip.source_in = value,
                    (Self::FadeIn, Number::Ticks(value)) => clip.fade_in = value,
                    (Self::FadeOut, Number::Ticks(value)) => clip.fade_out = value,
                    (Self::Speed, Number::Scalar(value))
                        if matches!(clip.time_warp, ClipTimeWarp::Linear(_)) =>
                    {
                        clip.time_warp = ClipTimeWarp::Linear(value);
                    }
                    _ => return Err(CoreError::EditRejected("invalid clip field")),
                }
                Ok(EditOp::ReplaceClip { track, id, clip })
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
        self.show_target(ui, &mut EditTarget::Single(workspace))
    }

    /// Inspects the pane's selection and records edits in the shared host's history.
    pub fn show_pane(
        &mut self,
        ui: &mut Ui,
        host: &mut MultiViewHost,
        pane: &mut TimelinePaneView,
    ) -> Result<bool> {
        self.show_target(ui, &mut EditTarget::Pane { host, pane })
    }

    /// Discards an uncommitted field when the inspector is hidden.
    pub fn cancel(&mut self, ctx: &egui::Context) {
        if let Some(draft) = self.draft.take() {
            ctx.memory_mut(|memory| memory.surrender_focus(draft.id));
        }
    }

    fn show_target(&mut self, ui: &mut Ui, target: &mut EditTarget<'_>) -> Result<bool> {
        target.sync()?;
        let item = SelectedItem::from_selection(target);
        let mut changed = false;
        if let Some(draft) = &self.draft {
            if draft.stamp.validate(target.doc()).is_err()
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
        let locked = track_locked(target.doc(), item.track());
        if locked {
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
                                let mut mode = clip.loop_mode;
                                let warp = clip.time_warp;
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
        target: &mut EditTarget<'_>,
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
                .horizontal_align(Align::RIGHT),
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
                stamp: DocumentStamp::capture(target.doc()),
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

    fn commit(&mut self, target: &mut EditTarget<'_>) -> Result<bool> {
        let Some(draft) = self.draft.take() else {
            return Ok(false);
        };
        let doc = target.doc();
        draft.stamp.validate(doc)?;
        ensure_unlocked(doc, draft.item.track())?;
        let before = draft.field.value(doc, draft.item)?;
        let value = before.parse(&draft.text)?;
        if before == value {
            return Ok(false);
        }
        let op = draft.field.operation(doc, draft.item, value)?;
        let delta = EditDelta::new(doc, vec![op]);
        target.apply_edit(&delta, draft.field.label())?;
        Ok(true)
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
    target: &mut EditTarget<'_>,
    track: TrackId,
    id: ClipId,
    label: &str,
    update: impl FnOnce(&mut Clip),
) -> Result<()> {
    ensure_unlocked(target.doc(), track)?;
    let mut clip = target
        .doc()
        .clip(id)
        .ok_or(CoreError::InvalidHandle("clip"))?
        .clone();
    update(&mut clip);
    let delta = EditDelta::new(target.doc(), vec![EditOp::ReplaceClip { track, id, clip }]);
    target.apply_edit(&delta, label)
}
