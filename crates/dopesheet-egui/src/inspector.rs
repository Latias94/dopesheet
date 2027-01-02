use dopesheet::curve::{Interpolation, TangentMode};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::EditCapabilities as Caps;
use dopesheet::model::{ClipLoopMode, ClipTimeWarp, TimelineDoc};
use dopesheet::studio::{
    ClipInspectorSnapshot, FieldValue as StudioFieldValue, InspectorModel, KeyInspectorSnapshot,
    SelectionInspection, TextEditOutcome, TextEditState,
};
use dopesheet::{
    ClipFieldEdit, CoalesceKey, CommitPolicy, FadeCurve, FadeEnvelope, InstanceId, KeyFieldEdit,
    MarkerFieldEdit, MarkerId,
};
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
    instance: InstanceId,
    session: SessionId,
    item: SelectedItem,
    field: Field,
    text: String,
}

const MULTI_KEY_VALUE_FIELD: u64 = 1;
const MULTI_CLIP_FADE_IN_FIELD: u64 = 2;
const MULTI_CLIP_FADE_OUT_FIELD: u64 = 3;

/// A field-diff inspector for selected scalar knots, clips, or markers, supporting both
/// exact single-object editing and `Uniform`/`Mixed` multi-select batch commits backed by
/// [`dopesheet::studio::InspectorModel`].
#[derive(Debug, Default)]
pub struct TimelineInspector {
    draft: Option<FieldDraft>,
    multi_edit: TextEditState,
    multi_scope: Option<(DocumentStamp, SessionId, u64)>,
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
        self.show_target(ui, &mut TimelineEditor::Workspace(workspace))
    }

    /// Inspects the pane's selection using the shared host's commit and history policies.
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
        self.multi_edit.cancel();
    }

    fn show_target(&mut self, ui: &mut Ui, target: &mut TimelineEditor<'_>) -> Result<bool> {
        let stamp = target.doc().stamp();
        let session = target.session().id();
        let frame = (ui.ctx().cumulative_frame_nr(), stamp.instance_id, session);
        if self.last_frame != Some(frame) {
            self.last_frame = Some(frame);
            self.frame_changed = false;
        }
        let item = SelectedItem::from_selection(target);
        let cancelled = ui.input(|input| !input.focused || input.key_pressed(Key::Escape));
        if cancelled {
            self.multi_edit.cancel();
        }
        if let Some(drag) = &self.fade_drag
            && (cancelled
                || drag.stamp != stamp
                || drag.policy != target.commit_policy()
                || drag.session != session
                || item != Some(drag.item)
                || !can_edit(target, drag.item)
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
                || !can_edit(target, draft.item)
                || draft.field.value(target.doc(), draft.item).is_err()
            {
                self.cancel(ui.ctx());
            } else if item != Some(draft.item) {
                let id = draft.id;
                let changed = self.commit(target)?;
                self.frame_changed |= changed;
                ui.memory_mut(|memory| memory.surrender_focus(id));
            }
        }
        ui.heading("Inspector");
        let Some(item) = item else {
            self.frame_changed |= self.show_multi_selection(ui, target)?;
            return Ok(self.frame_changed);
        };
        self.multi_edit.cancel();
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
        let editable = can_edit(target, item);
        if target.pending_transaction().is_some() {
            ui.weak("Awaiting approval");
        } else if !target
            .edit_capabilities()
            .contains(item.capability() | Caps::HISTORY)
        {
            ui.weak("Read only");
        } else if !editable {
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
        let edited = ui
            .push_id(("inspector", stamp.instance_id, session, item), |ui| {
                ui.add_enabled_ui(editable, |ui| -> Result<bool> {
                    let mut changed = field_grid("numeric-fields")
                        .show(ui, |ui| -> Result<bool> {
                            let mut changed = false;
                            for &field in fields {
                                changed |= self.field(ui, target, item, field, width)?;
                            }
                            Ok(changed)
                        })
                        .inner?;
                    if let SelectedItem::Key(track, key_id) = item {
                        changed |=
                            self.single_key_tangent_fields(ui, target, track, key_id, width)?;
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
                                                    ui, target, item, incoming, fade, width,
                                                )
                                            })
                                            .inner
                                    })
                                    .inner?;
                            }
                        }
                        changed |= self.clip_fields(ui, target, item, id, width)?;
                    }
                    Ok(changed)
                })
                .inner
            })
            .inner?;
        self.frame_changed |= edited;
        Ok(self.frame_changed)
    }

    fn single_key_tangent_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        track: TrackId,
        key_id: KeyId,
        width: f32,
    ) -> Result<bool> {
        let Some(key) = target
            .doc()
            .curve_track(track)
            .ok()
            .and_then(|c| c.key(key_id))
        else {
            return Ok(false);
        };
        let mut next_interp = None;
        let mut next_tangent = None;
        let tangent_editable = target.edit_capabilities().contains(Caps::TANGENT_EDIT);
        ui.add_enabled_ui(tangent_editable, |ui| {
            field_grid("key-tangent-fields").show(ui, |ui| {
                ui.label("Interpolation");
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
                ui.end_row();
                ui.label("Tangent");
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
                ui.end_row();
            });
        });
        if next_interp.is_some() || next_tangent.is_some() {
            let mut changed = self.commit(target)?;
            if target.pending_transaction().is_some() {
                return Ok(changed);
            }
            let outcome = InspectorModel::plan_set_curve_key_tangent(
                target.doc(),
                &[(track, key_id)],
                next_interp,
                next_tangent,
            )?;
            changed |= target.apply_outcome(outcome, "Set key tangent")?.is_some();
            return Ok(changed);
        }
        Ok(false)
    }

    fn show_multi_selection(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
    ) -> Result<bool> {
        let inspection = InspectorModel::inspect(target.doc(), &target.session().selection);
        let width = (ui.available_width() - 86.0).clamp(48.0, 160.0);
        match inspection {
            SelectionInspection::Empty => {
                ui.label("Select a scalar key, clip or marker.");
                Ok(false)
            }
            SelectionInspection::Keys(snap) => self.show_multi_keys(ui, target, snap, width),
            SelectionInspection::Clips(snap) => self.show_multi_clips(ui, target, snap, width),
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

    fn show_multi_keys(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        snap: KeyInspectorSnapshot,
        width: f32,
    ) -> Result<bool> {
        ui.strong(format!("{} keys selected", snap.count));
        let not_pending = target.pending_transaction().is_none() && snap.editable_count > 0;
        let key_editable = not_pending
            && target
                .edit_capabilities()
                .contains(Caps::KEY_EDIT | Caps::HISTORY);
        let tangent_editable = not_pending
            && target
                .edit_capabilities()
                .contains(Caps::TANGENT_EDIT | Caps::HISTORY);
        let scope = (
            target.stamp(),
            target.session().id(),
            target.session().selection.revision(),
        );
        if self.multi_scope != Some(scope) {
            self.multi_edit.cancel();
            self.multi_scope = Some(scope);
        }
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

        field_grid("multi-key-fields").show(ui, |ui| {
            ui.label("Time");
            ui.monospace(format_field_tick(timebase, mode, snap.tick));
            ui.end_row();

            if snap.curve_key_count > 0 {
                ui.label("Value");
                let display = match snap.value {
                    StudioFieldValue::Uniform(v) => format!("{v}"),
                    StudioFieldValue::Mixed => "—".to_owned(),
                    StudioFieldValue::Empty => String::new(),
                };
                ui.add_enabled_ui(key_editable, |ui| {
                    let (_, committed) =
                        self.multi_text_field(ui, MULTI_KEY_VALUE_FIELD, &display, width);
                    if let Some(committed) = committed
                        && let Ok(parsed) = committed.trim().parse::<f64>()
                        && parsed.is_finite()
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
        if commit_value.is_some() || next_interp.is_some() || next_tangent.is_some() {
            let keys = target.session().selection.keys.clone();
            if let Some(val) = commit_value {
                let outcome = InspectorModel::plan_set_curve_key_value(target.doc(), &keys, val)?;
                changed |= target.apply_outcome(outcome, "Set keys value")?.is_some();
            }
            if next_interp.is_some() || next_tangent.is_some() {
                let outcome = InspectorModel::plan_set_curve_key_tangent(
                    target.doc(),
                    &keys,
                    next_interp,
                    next_tangent,
                )?;
                changed |= target.apply_outcome(outcome, "Set keys tangent")?.is_some();
            }
        }
        Ok(changed)
    }

    fn show_multi_clips(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
        snap: ClipInspectorSnapshot,
        width: f32,
    ) -> Result<bool> {
        ui.strong(format!("{} clips selected", snap.count));
        let editable = target.pending_transaction().is_none()
            && snap.editable_count > 0
            && target
                .edit_capabilities()
                .contains(Caps::CLIP_EDIT | Caps::HISTORY);
        let scope = (
            target.stamp(),
            target.session().id(),
            target.session().selection.revision(),
        );
        if self.multi_scope != Some(scope) {
            self.multi_edit.cancel();
            self.multi_scope = Some(scope);
        }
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
                let (flushed_in, committed_in) =
                    self.multi_text_field(ui, MULTI_CLIP_FADE_IN_FIELD, &fi, width);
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
                let (flushed_out, committed_out) =
                    self.multi_text_field(ui, MULTI_CLIP_FADE_OUT_FIELD, &fo, width);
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
            return Ok(target
                .apply_outcome(outcome, "Set clips fade durations")?
                .is_some());
        }
        Ok(false)
    }

    fn multi_text_field(
        &mut self,
        ui: &mut Ui,
        field_id: u64,
        display: &str,
        width: f32,
    ) -> (Option<(u64, String)>, Option<String>) {
        let active = self.multi_edit.active_field() == Some(field_id);
        let mut text = if active {
            self.multi_edit.draft().to_owned()
        } else {
            display.to_owned()
        };
        let response = ui.add(
            TextEdit::singleline(&mut text)
                .id(ui.make_persistent_id(("multi-field", field_id)))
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
            flushed = self.multi_edit.begin_or_flush(field_id, initial);
            if response.changed() {
                self.multi_edit.draft_mut().clone_from(&text);
            }
        } else if active && response.changed() {
            *self.multi_edit.draft_mut() = text;
        }
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        let committed = match self
            .multi_edit
            .step(field_id, response.has_focus(), enter, escape)
        {
            TextEditOutcome::Commit => Some(self.multi_edit.draft().to_owned()),
            TextEditOutcome::Cancel | TextEditOutcome::Editing | TextEditOutcome::Idle => None,
        };
        (flushed, committed)
    }

    fn clip_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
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
                    ClipTimeWarp::Linear(_) => self.field(ui, target, item, Field::Speed, width),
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
            changed |= self.commit(target)?;
            if target.pending_transaction().is_some() {
                return Ok(changed);
            }
            changed |= target
                .apply_clip_field_edit(id, ClipFieldEdit::LoopMode(mode), None)?
                .is_some();
        }
        if matches!(warp, ClipTimeWarp::Curve(_))
            && ui
                .button("Convert to linear (1x)")
                .on_hover_text("Replace the curve warp with 1 source tick per timeline tick")
                .clicked()
        {
            changed |= self.commit(target)?;
            if target.pending_transaction().is_some() {
                return Ok(changed);
            }
            changed |= target
                .apply_clip_field_edit(id, ClipFieldEdit::ConvertToLinear, None)?
                .is_some();
        }
        Ok(changed)
    }

    fn fade_fields(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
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
                    ui.add(egui::Label::new(field.label()).sense(egui::Sense::drag()))
                        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
                        .on_hover_text("Drag the label to adjust the value")
                })
                .inner;
            changed |= self.scrub_fade(ui, target, item, binding, &response)?;
            let id = ui.make_persistent_id(field.id());
            changed |= self.text_field(ui, target, item, binding, id, width)?;
        }
        if let Some(curve) = curve
            && let SelectedItem::Clip(_, id) = item
        {
            changed |= self.commit(target)?;
            if target.pending_transaction().is_some() {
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
            changed |= target
                .apply_clip_field_edit(
                    id,
                    ClipFieldEdit::FadeEnvelope { incoming, envelope },
                    None,
                )?
                .is_some();
        }
        Ok(changed)
    }

    fn scrub_fade(
        &mut self,
        ui: &Ui,
        target: &mut TimelineEditor<'_>,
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
            changed |= self.commit(target)?;
            if target.pending_transaction().is_some() {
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
        if target.pending_transaction().is_none()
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
                changed |= target
                    .apply_clip_field_edit(
                        clip,
                        edit,
                        immediate.then_some(CoalesceKey(drag.id.value())),
                    )?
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
        item: SelectedItem,
        field: Field,
        width: f32,
    ) -> Result<bool> {
        ui.label(field.label());
        let id = ui.make_persistent_id(field);
        self.text_field(ui, target, item, field, id, width)
    }

    fn text_field(
        &mut self,
        ui: &mut Ui,
        target: &mut TimelineEditor<'_>,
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
            changed |= self.commit(target)?;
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
            changed |= self.commit(target)?;
        }
        Ok(changed)
    }

    fn commit(&mut self, target: &mut TimelineEditor<'_>) -> Result<bool> {
        let Some(draft) = self.draft.take() else {
            return Ok(false);
        };
        if target.pending_transaction().is_some() {
            return Ok(false);
        }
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
                    (Field::Fade(incoming, field), value) => {
                        fade_edit(doc, id, incoming, field, value)?
                    }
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

fn loop_label(mode: ClipLoopMode) -> &'static str {
    match mode {
        ClipLoopMode::Clamp => "Clamp",
        ClipLoopMode::Loop => "Loop",
        ClipLoopMode::PingPong => "Ping-pong",
    }
}

fn can_edit(target: &TimelineEditor<'_>, item: SelectedItem) -> bool {
    target.pending_transaction().is_none()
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
