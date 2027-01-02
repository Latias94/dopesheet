use dear_imgui_rs::{DragFlags, Id, Key, NumericFormat, Ui};
use dopesheet::DocumentStamp;
use dopesheet::curve::Interpolation;
use dopesheet::error::Result;
use dopesheet::interaction::EditCapabilities as Caps;
use dopesheet::model::{Clip, ClipLoopMode, ClipTimeWarp, CurveKey, TimelineDoc};
use dopesheet::studio::{
    ClipInspectorSnapshot, FieldValue, InspectorModel, KeyInspectorSnapshot, SelectionInspection,
    TextEditOutcome, TextEditState,
};
use dopesheet::time::Tick;
use dopesheet::transaction::EditOutcome;
use dopesheet::{
    ClipFieldEdit, ClipId, CoalesceKey, DopesheetWorkspace, KeyFieldEdit, KeyId, MarkerFieldEdit,
    MarkerId, MultiViewHost, SessionId, TimelineEditor, TrackId,
};

use crate::StackLabel;
use crate::context_menu::{INTERPOLATIONS, TANGENT_MODES};

/// Reads the canonical key, replaces one field and submits the change under the workspace commit policy.
pub fn apply_key_field_edit(
    ws: &mut DopesheetWorkspace,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<bool> {
    Ok(ws.apply_key_field_edit(track, id, edit, None)?.is_some())
}

/// Reads the canonical clip, replaces one field and submits the change under the workspace commit policy.
pub fn apply_clip_field_edit(
    ws: &mut DopesheetWorkspace,
    id: ClipId,
    edit: ClipFieldEdit,
) -> Result<bool> {
    Ok(ws.apply_clip_field_edit(id, edit, None)?.is_some())
}

/// Shows authored fields for the selected scalar key(s), clip(s), or marker(s),
/// supporting both single-object rich editing and multi-select `Uniform` / `Mixed` batch editing
/// backed by [`dopesheet::studio::InspectorModel`] and [`dopesheet::studio::TextEditState`].
#[derive(Debug, Default)]
pub struct TimelineInspector {
    pending: Option<NumericDraft>,
    text_edit: TextEditState,
    text_scope: Option<TextScope>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextScope {
    stamp: DocumentStamp,
    session: SessionId,
    selection_rev: u64,
    target_id: u64,
}

impl TimelineInspector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Renders the inspector and returns whether a field was published.
    pub fn show(&mut self, ui: &Ui, id: &str, ws: &mut DopesheetWorkspace) -> Result<bool> {
        self.show_view(ui, id, &mut ws.editor())
    }

    /// Renders the inspector for a pane selection and uses the host commit policy.
    pub fn show_pane(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> Result<bool> {
        self.show_view(ui, id, &mut host.editor(pane)?)
    }

    fn show_view(&mut self, ui: &Ui, id: &str, view: &mut TimelineEditor<'_>) -> Result<bool> {
        let _scope = ui.push_id(id);
        let _width = ui.push_item_width((ui.content_region_avail()[0] * 0.56).max(1.0));
        let doc = view.doc();
        let stamp = doc.stamp();
        let session = view.session().id();
        let ruler_mode = view.session().viewport.ruler_mode;
        let identity = format!(
            "{}/{}/{}",
            doc.instance_id().as_u64(),
            session.0,
            stamp.history_head.0
        );
        let _identity = ui.push_id(identity.as_str());
        let selection_rev = view.session().selection.revision();
        let caps = view.edit_capabilities();
        let cancelled = !ui.is_window_focused() || ui.is_key_pressed(Key::Escape);
        if cancelled
            || self.text_scope.is_some_and(|scope| {
                scope.stamp != stamp
                    || scope.session != session
                    || scope.selection_rev != selection_rev
            })
        {
            self.text_edit.cancel();
            self.text_scope = None;
        }
        let selection = &view.session().selection;
        let inspection = InspectorModel::inspect(doc, selection);

        let mut fields = NumericFields {
            ui,
            stamp,
            session,
            target: None,
            editable: false,
            committed: None,
            // A draft whose target or field is absent from this frame is discarded.
            previous: self
                .pending
                .take()
                .filter(|draft| !cancelled && draft.stamp == stamp && draft.session == session),
            next: None,
        };

        let mut key_edit = None;
        let mut clip_edit = None;
        let mut marker_edit = None;
        let mut label_edit = None;
        let mut batch_edit: Option<(EditOutcome, &'static str)> = None;

        match inspection {
            SelectionInspection::Empty => {
                ui.text_disabled("Select a curve key, clip or marker.");
            }
            SelectionInspection::Tracks {
                count,
                editable_count,
            } => {
                ui.text(format!("Tracks ({count} selected)"));
                ui.text_disabled(format!("{editable_count} editable"));
            }
            SelectionInspection::Keys(snap) if snap.count > 1 => {
                batch_edit = self.draw_multi_keys(
                    ui,
                    doc,
                    &selection.keys,
                    snap,
                    caps,
                    ruler_mode,
                    stamp,
                    session,
                    selection_rev,
                );
            }
            SelectionInspection::Clips(snap) if snap.count > 1 => {
                batch_edit = self.draw_multi_clips(
                    ui,
                    doc,
                    &selection.clips,
                    snap,
                    caps,
                    ruler_mode,
                    stamp,
                    session,
                    selection_rev,
                );
            }
            SelectionInspection::Markers(snap) if snap.count > 1 => {
                ui.text(format!("Markers ({} selected)", snap.count));
                draw_readonly_tick_field(ui, doc, ruler_mode, "Start", snap.start);
                draw_readonly_tick_field(ui, doc, ruler_mode, "Duration", snap.duration);
            }
            SelectionInspection::Keys(_)
            | SelectionInspection::Clips(_)
            | SelectionInspection::Markers(_)
            | SelectionInspection::MixedKind { .. } => {
                if let SelectionInspection::MixedKind {
                    keys,
                    clips,
                    markers,
                    tracks,
                } = inspection
                {
                    ui.text_disabled(format!(
                        "Mixed: {keys}K / {clips}C / {markers}M / {tracks}T"
                    ));
                }
                let key = selection.keys.iter().find_map(|&(track, id)| {
                    Some((track, id, doc.curve_track(track).ok()?.key(id)?))
                });
                let clip = selection
                    .clips
                    .iter()
                    .find_map(|&id| Some((doc.clip_owner(id)?, doc.clip(id)?)));

                if selection.keys.len() > 1 {
                    let snap = InspectorModel::inspect_keys(doc, &selection.keys);
                    batch_edit = self
                        .draw_multi_keys(
                            ui,
                            doc,
                            &selection.keys,
                            snap,
                            caps,
                            ruler_mode,
                            stamp,
                            session,
                            selection_rev,
                        )
                        .or(batch_edit);
                } else {
                    key_edit = key.and_then(|(track, id, key)| {
                        let _track_slot = ui.push_id(track.index() as i32);
                        let _track_generation = ui.push_id(track.generation() as i32);
                        let _key_slot = ui.push_id(id.index() as i32);
                        let _key_generation = ui.push_id(id.generation() as i32);
                        ui.text("Curve Key");
                        let _disabled =
                            ui.begin_disabled_with_cond(doc.ensure_track_editable(track).is_err());
                        fields.target = Some(NumericTarget::Key(track, id));
                        draw_key_fields(&mut fields, key, caps).map(|edit| (track, id, edit))
                    });
                }
                if selection.clips.len() > 1 {
                    let snap = InspectorModel::inspect_clips(doc, &selection.clips);
                    batch_edit = self
                        .draw_multi_clips(
                            ui,
                            doc,
                            &selection.clips,
                            snap,
                            caps,
                            ruler_mode,
                            stamp,
                            session,
                            selection_rev,
                        )
                        .or(batch_edit);
                } else {
                    clip_edit = clip.and_then(|(track, clip)| {
                        let _clip = ui.push_id("clip");
                        let _slot = ui.push_id(clip.id.index() as i32);
                        let _generation = ui.push_id(clip.id.generation() as i32);
                        ui.text("Clip");
                        fields.target = Some(NumericTarget::Clip(clip.id));
                        fields.editable = caps.contains(Caps::CLIP_EDIT | Caps::HISTORY)
                            && doc.ensure_track_editable(track).is_ok();
                        let _disabled = ui.begin_disabled_with_cond(!fields.editable);
                        draw_clip_fields(&mut fields, doc, clip).map(|edit| (clip.id, edit))
                    });
                }
                let marker = selection.primary_marker().filter(|_| selection.len() == 1);
                if let Some(id) = marker
                    && let Some(m) = doc.marker(id)
                    && let Some(track) = doc.marker_owner(id)
                {
                    let _scope = ui.push_id("marker");
                    let _slot = ui.push_id(id.index() as i32);
                    let _generation = ui.push_id(id.generation() as i32);
                    fields.target = Some(NumericTarget::Marker(id));
                    fields.editable = caps.contains(Caps::MARKER_EDIT | Caps::HISTORY)
                        && doc.ensure_track_editable(track).is_ok();
                    let _disabled = ui.begin_disabled_with_cond(!fields.editable);
                    ui.text("Marker");
                    if m.label.contains('\0') {
                        ui.text_disabled("Label editing unavailable (contains NUL bytes)");
                    } else {
                        let label_id = u64::from(ui.get_id("Label").raw());
                        let scope = TextScope {
                            stamp,
                            session,
                            selection_rev,
                            target_id: label_id,
                        };
                        let active_here = self.text_edit.active_field() == Some(label_id)
                            && self.text_scope == Some(scope)
                            && fields.editable
                            && !cancelled;
                        let mut text = if active_here {
                            self.text_edit.draft().to_owned()
                        } else {
                            m.label.clone()
                        };
                        let confirmed = ui
                            .input_text("Label", &mut text)
                            .enter_returns_true(true)
                            .build();
                        let has_focus = ui.is_item_active();
                        let activated = ui.is_item_activated();
                        let deactivated_after_edit = ui.is_item_deactivated_after_edit();
                        if fields.editable && !cancelled {
                            if !active_here && (activated || (has_focus && text != m.label)) {
                                self.text_edit.begin(label_id, &m.label);
                                self.text_scope = Some(scope);
                            }
                            if self.text_edit.active_field() == Some(label_id) {
                                if text != self.text_edit.draft() {
                                    let draft = self.text_edit.draft_mut();
                                    draft.clear();
                                    draft.push_str(&text);
                                }
                                let outcome = self.text_edit.step(
                                    label_id,
                                    has_focus && !deactivated_after_edit,
                                    confirmed || deactivated_after_edit,
                                    false,
                                );
                                match outcome {
                                    TextEditOutcome::Commit => {
                                        let next = self.text_edit.draft().to_owned();
                                        self.text_scope = None;
                                        if next != m.label {
                                            label_edit = Some((id, MarkerFieldEdit::Label(next)));
                                        }
                                    }
                                    TextEditOutcome::Cancel | TextEditOutcome::Idle => {
                                        self.text_scope = None;
                                    }
                                    TextEditOutcome::Editing => {}
                                }
                            }
                        }
                    }
                    if let Some(start) = fields.tick("Start (ticks)", m.range.start()) {
                        marker_edit = Some((id, MarkerFieldEdit::Start(start), fields.committed));
                    }
                    if let Some(duration) = fields.tick("Duration", m.range.duration()) {
                        marker_edit =
                            Some((id, MarkerFieldEdit::Duration(duration), fields.committed));
                    }
                } else if key.is_none()
                    && clip.is_none()
                    && selection.keys.len() <= 1
                    && selection.clips.len() <= 1
                {
                    ui.text_disabled("Select a curve key, clip or marker.");
                }
            }
        }

        let mut changed = false;
        if let Some((outcome, label)) = batch_edit {
            changed |= view.apply_outcome(outcome, label)?.is_some();
        }
        if let Some((track, id, edit)) = key_edit {
            changed |= view
                .apply_key_field_edit(track, id, edit, fields.committed)?
                .is_some();
        }
        if let Some((id, edit)) = clip_edit {
            changed |= view
                .apply_clip_field_edit(id, edit, fields.committed)?
                .is_some();
        }
        if let Some((id, edit, coalesce)) = marker_edit {
            changed |= view.apply_marker_field_edit(id, edit, coalesce)?.is_some();
        }
        if let Some((id, edit)) = label_edit {
            changed |= view.apply_marker_field_edit(id, edit, None)?.is_some();
        }
        if fields.committed.is_some() || changed {
            view.break_history_coalescing();
        }
        self.pending = fields.next;
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_multi_keys(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        keys: &[(TrackId, KeyId)],
        snap: KeyInspectorSnapshot,
        caps: Caps,
        ruler_mode: dopesheet::time::ruler::RulerMode,
        stamp: DocumentStamp,
        session: SessionId,
        selection_rev: u64,
    ) -> Option<(EditOutcome, &'static str)> {
        let _scope = ui.push_id("multi_keys");
        ui.text(format!("Curve Keys ({} selected)", snap.count));
        draw_readonly_tick_field(ui, doc, ruler_mode, "Time", snap.tick);
        let mut planned = None;

        if snap.curve_key_count > 0 {
            let can_key = snap.editable_count > 0 && caps.contains(Caps::KEY_EDIT | Caps::HISTORY);
            let key_dis = ui.begin_disabled_with_cond(!can_key);
            let val_id = u64::from(ui.get_id("BatchValue").raw());
            let scope = TextScope {
                stamp,
                session,
                selection_rev,
                target_id: val_id,
            };
            let initial = match snap.value {
                FieldValue::Uniform(v) => format!("{v:.6}"),
                FieldValue::Mixed | FieldValue::Empty => String::new(),
            };
            let (_, committed) = self.step_text_field(
                ui,
                "Value",
                val_id,
                scope,
                &initial,
                if snap.value.is_mixed() { "Mixed" } else { "" },
                can_key,
            );
            if let Some(entered) = committed
                && let Ok(parsed) = entered.trim().parse::<f64>()
                && parsed.is_finite()
                && let Ok(outcome) = InspectorModel::plan_set_curve_key_value(doc, keys, parsed)
            {
                planned = Some((outcome, "Set key values"));
            }
            drop(key_dis);

            let can_tan =
                snap.editable_count > 0 && caps.contains(Caps::TANGENT_EDIT | Caps::HISTORY);
            let _tan_dis = ui.begin_disabled_with_cond(!can_tan);
            let interp_preview = match snap.interpolation {
                FieldValue::Uniform(interp) => INTERPOLATIONS
                    .iter()
                    .find_map(|&(name, v)| (v == interp).then_some(name))
                    .unwrap_or("Custom"),
                FieldValue::Mixed => "Mixed",
                FieldValue::Empty => "",
            };
            if let Some(_combo) = ui.begin_combo("Interpolation", interp_preview) {
                for &(name, value) in &INTERPOLATIONS {
                    let selected = snap.interpolation == FieldValue::Uniform(value);
                    if ui.selectable_config(name).selected(selected).build()
                        && let Ok(outcome) =
                            InspectorModel::plan_set_curve_key_tangent(doc, keys, Some(value), None)
                    {
                        planned = Some((outcome, "Set key interpolation"));
                    }
                }
            }
            let tan_preview = match snap.tangent_mode {
                FieldValue::Uniform(mode) => TANGENT_MODES
                    .iter()
                    .find_map(|&(name, v)| (v == mode).then_some(name))
                    .unwrap_or(""),
                FieldValue::Mixed => "Mixed",
                FieldValue::Empty => "",
            };
            if let Some(_combo) = ui.begin_combo("Tangent", tan_preview) {
                for &(name, value) in &TANGENT_MODES {
                    let selected = snap.tangent_mode == FieldValue::Uniform(value);
                    if ui.selectable_config(name).selected(selected).build()
                        && let Ok(outcome) =
                            InspectorModel::plan_set_curve_key_tangent(doc, keys, None, Some(value))
                    {
                        planned = Some((outcome, "Set tangent mode"));
                    }
                }
            }
        }
        planned
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_multi_clips(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        clips: &[ClipId],
        snap: ClipInspectorSnapshot,
        caps: Caps,
        ruler_mode: dopesheet::time::ruler::RulerMode,
        stamp: DocumentStamp,
        session: SessionId,
        selection_rev: u64,
    ) -> Option<(EditOutcome, &'static str)> {
        let _scope = ui.push_id("multi_clips");
        ui.text(format!("Clips ({} selected)", snap.count));
        draw_readonly_tick_field(ui, doc, ruler_mode, "Start", snap.start);
        draw_readonly_tick_field(ui, doc, ruler_mode, "Duration", snap.duration);

        let can_edit = snap.editable_count > 0 && caps.contains(Caps::CLIP_EDIT | Caps::HISTORY);
        let _dis = ui.begin_disabled_with_cond(!can_edit);
        let fade_in_id = u64::from(ui.get_id("Fade in").raw());
        let fade_out_id = u64::from(ui.get_id("Fade out").raw());
        let mut commit_fade_in: Option<Tick> = None;
        let mut commit_fade_out: Option<Tick> = None;
        for (label, fid, field, is_in) in [
            ("Fade in", fade_in_id, snap.fade_in, true),
            ("Fade out", fade_out_id, snap.fade_out, false),
        ] {
            let scope = TextScope {
                stamp,
                session,
                selection_rev,
                target_id: fid,
            };
            let mut buf = StackLabel::<64>::new();
            let initial = match field {
                FieldValue::Uniform(tick) => {
                    InspectorModel::format_tick(doc.timebase(), ruler_mode, tick, &mut buf);
                    buf.as_str()
                }
                FieldValue::Mixed | FieldValue::Empty => "",
            };
            let (flushed, committed) = self.step_text_field(
                ui,
                label,
                fid,
                scope,
                initial,
                if field.is_mixed() { "Mixed" } else { "" },
                can_edit,
            );
            if let Some((prev_id, prev_text)) = flushed
                && let Ok(parsed) =
                    InspectorModel::parse_tick(doc.timebase(), ruler_mode, &prev_text)
            {
                if prev_id == fade_in_id {
                    commit_fade_in = Some(parsed);
                } else if prev_id == fade_out_id {
                    commit_fade_out = Some(parsed);
                }
            }
            if let Some(entered) = committed
                && let Ok(parsed) = InspectorModel::parse_tick(doc.timebase(), ruler_mode, &entered)
            {
                if is_in {
                    commit_fade_in = Some(parsed);
                } else {
                    commit_fade_out = Some(parsed);
                }
            }
        }
        if commit_fade_in.is_some() || commit_fade_out.is_some() {
            InspectorModel::plan_set_clips_fade_durations(
                doc,
                clips,
                commit_fade_in,
                commit_fade_out,
            )
            .ok()
            .map(|outcome| (outcome, "Set clip fades"))
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_text_field(
        &mut self,
        ui: &Ui,
        label: &str,
        field_id: u64,
        scope: TextScope,
        initial: &str,
        hint: &str,
        editable: bool,
    ) -> (Option<(u64, String)>, Option<String>) {
        let active_here =
            self.text_edit.active_field() == Some(field_id) && self.text_scope == Some(scope);
        let mut text = if active_here {
            self.text_edit.draft().to_owned()
        } else {
            initial.to_owned()
        };
        let confirmed = ui
            .input_text(label, &mut text)
            .hint(hint)
            .enter_returns_true(true)
            .build();
        let has_focus = ui.is_item_active();
        let activated = ui.is_item_activated();
        let deactivated_after_edit = ui.is_item_deactivated_after_edit();
        if !editable {
            return (None, None);
        }
        let mut flushed = None;
        if !active_here && (activated || (has_focus && text != initial)) {
            flushed = self.text_edit.begin_or_flush(field_id, initial);
            self.text_scope = Some(scope);
        }
        let mut committed = None;
        if self.text_edit.active_field() == Some(field_id) {
            if text != self.text_edit.draft() {
                let draft = self.text_edit.draft_mut();
                draft.clear();
                draft.push_str(&text);
            }
            match self.text_edit.step(
                field_id,
                has_focus && !deactivated_after_edit,
                confirmed || deactivated_after_edit,
                false,
            ) {
                TextEditOutcome::Commit => {
                    committed = Some(self.text_edit.draft().to_owned());
                    self.text_scope = None;
                }
                TextEditOutcome::Cancel | TextEditOutcome::Idle => {
                    self.text_scope = None;
                }
                TextEditOutcome::Editing => {}
            }
        }
        (flushed, committed)
    }
}

fn draw_readonly_tick_field(
    ui: &Ui,
    doc: &TimelineDoc,
    mode: dopesheet::time::ruler::RulerMode,
    label: &str,
    field: FieldValue<Tick>,
) {
    match field {
        FieldValue::Uniform(tick) => {
            let mut buf = StackLabel::<64>::new();
            InspectorModel::format_tick(doc.timebase(), mode, tick, &mut buf);
            ui.text(format!("{label}: {}", buf.as_str()));
        }
        FieldValue::Mixed => {
            ui.text_disabled(format!("{label}: Mixed"));
        }
        FieldValue::Empty => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumericTarget {
    Key(TrackId, KeyId),
    Clip(ClipId),
    Fade(ClipId, bool),
    Marker(MarkerId),
}

#[derive(Clone, Copy, Debug)]
struct NumericDraft {
    id: Id,
    stamp: DocumentStamp,
    session: SessionId,
    target: NumericTarget,
    field: &'static str,
    value: Number,
}

#[derive(Clone, Copy, Debug)]
enum Number {
    Integer(i64),
    Float(f64),
}

struct NumericFields<'a> {
    ui: &'a Ui,
    stamp: DocumentStamp,
    session: SessionId,
    target: Option<NumericTarget>,
    editable: bool,
    previous: Option<NumericDraft>,
    committed: Option<CoalesceKey>,
    next: Option<NumericDraft>,
}

impl NumericFields<'_> {
    fn tick(&mut self, label: &'static str, value: Tick) -> Option<Tick> {
        match self.number(label, Number::Integer(value.0), 0.0)? {
            Number::Integer(value) => Some(Tick(value)),
            Number::Float(_) => None,
        }
    }

    fn float(&mut self, label: &'static str, value: f64, speed: f32) -> Option<f64> {
        match self.number(label, Number::Float(value), speed)? {
            Number::Float(value) => Some(value),
            Number::Integer(_) => None,
        }
    }

    fn number(&mut self, label: &'static str, canonical: Number, speed: f32) -> Option<Number> {
        let ui = self.ui;
        let id = ui.get_id(label);
        let target = self.target?;
        let previous = self.previous.filter(|draft| {
            self.editable && draft.id == id && draft.target == target && draft.field == label
        });
        let mut value = previous.map_or(canonical, |draft| draft.value);
        match &mut value {
            Number::Integer(value) => ui.input_scalar(label, value).build(),
            Number::Float(value) => {
                let drag = ui
                    .drag_config(label)
                    .speed(speed)
                    .flags(DragFlags::NO_ROUND_TO_FORMAT);
                match NumericFormat::new("%.9g") {
                    Ok(format) => drag.display_format(format).build(value),
                    Err(_) => drag.build(value),
                }
            }
        };
        let began = ui.is_item_activated();
        if self.editable && (began || previous.is_some()) && !ui.is_key_pressed(Key::Escape) {
            if ui.is_item_deactivated_after_edit() {
                self.committed = Some(CoalesceKey(u64::from(id.raw())));
                return Some(value);
            }
            if ui.is_item_active() {
                self.next = Some(NumericDraft {
                    id,
                    stamp: self.stamp,
                    session: self.session,
                    target,
                    field: label,
                    value,
                });
            }
        }
        None
    }
}

fn draw_key_fields(
    fields: &mut NumericFields<'_>,
    key: CurveKey,
    caps: Caps,
) -> Option<KeyFieldEdit> {
    use KeyFieldEdit as Edit;
    let ui = fields.ui;
    fields.editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY);
    let key_disabled = ui.begin_disabled_with_cond(!fields.editable);
    let mut edit = fields.tick("Tick", key.tick).map(Edit::Tick);
    edit = fields
        .float("Value", key.value, 0.01)
        .map(Edit::Value)
        .or(edit);
    drop(key_disabled);
    fields.editable = caps.contains(Caps::TANGENT_EDIT | Caps::HISTORY);
    let tangents_disabled = ui.begin_disabled_with_cond(!fields.editable);
    for (label, value, speed, field) in [
        (
            "In dt (ticks)",
            key.tangent.in_dt,
            1_000_000.0,
            Edit::InDt as fn(f64) -> Edit,
        ),
        ("In dv", key.tangent.in_dv, 0.01, Edit::InDv),
        (
            "Out dt (ticks)",
            key.tangent.out_dt,
            1_000_000.0,
            Edit::OutDt,
        ),
        ("Out dv", key.tangent.out_dv, 0.01, Edit::OutDv),
    ] {
        edit = fields.float(label, value, speed).map(field).or(edit);
    }
    drop(tangents_disabled);
    fields.editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY);
    let key_disabled = ui.begin_disabled_with_cond(!fields.editable);
    if let Some(value) = key.pre_value {
        edit = fields
            .float("Pre-value", value, 0.01)
            .map(|value| Edit::PreValue(Some(value)))
            .or(edit);
    }
    let mut has_pre_value = key.pre_value.is_some();
    if ui.checkbox("Separate incoming value", &mut has_pre_value) {
        edit = Some(Edit::PreValue(has_pre_value.then_some(key.value)));
    }
    drop(key_disabled);
    let _disabled = ui.begin_disabled_with_cond(!caps.contains(Caps::TANGENT_EDIT | Caps::HISTORY));
    let interp = key.tangent.interpolation;
    let custom;
    let fallback = if let Interpolation::Easing(spec) = interp {
        custom = format!("{:?} {:?}", spec.kind, spec.dir);
        &custom
    } else {
        ""
    };
    edit = choice(ui, "Interpolation", interp, &INTERPOLATIONS, fallback)
        .map(Edit::Interpolation)
        .or(edit);
    choice(ui, "Tangent", key.tangent.tangent_mode, &TANGENT_MODES, "")
        .map(Edit::TangentMode)
        .or(edit)
}

fn draw_clip_fields(
    fields: &mut NumericFields<'_>,
    doc: &TimelineDoc,
    clip: &Clip,
) -> Option<ClipFieldEdit> {
    use ClipFieldEdit as Edit;
    let ui = fields.ui;
    let mut edit = None;
    for (label, value, field) in [
        ("Start (ticks)", clip.start, Edit::Start as fn(Tick) -> Edit),
        ("Duration", clip.duration, Edit::Duration),
        ("Source in", clip.source_in, Edit::SourceIn),
        (
            "Fade in",
            clip.fades.incoming.map_or(Tick::ZERO, |fade| fade.duration),
            Edit::FadeIn,
        ),
        (
            "Fade out",
            clip.fades.outgoing.map_or(Tick::ZERO, |fade| fade.duration),
            Edit::FadeOut,
        ),
    ] {
        edit = fields.tick(label, value).map(field).or(edit);
    }
    for (incoming, label, fade) in [
        (true, "In curve", clip.fades.incoming),
        (false, "Out curve", clip.fades.outgoing),
    ] {
        if let Some(fade) = fade {
            let _scope = ui.push_id(label);
            fields.target = Some(NumericTarget::Fade(clip.id, incoming));
            if let Some(envelope) = fade_fields(fields, label, fade) {
                edit = Some(Edit::FadeEnvelope {
                    incoming,
                    envelope: Some(envelope),
                });
            }
        }
    }
    fields.target = Some(NumericTarget::Clip(clip.id));
    edit = choice(
        ui,
        "Loop mode",
        clip.loop_mode,
        &[
            ("Clamp", ClipLoopMode::Clamp),
            ("Loop", ClipLoopMode::Loop),
            ("Ping-Pong", ClipLoopMode::PingPong),
        ],
        "",
    )
    .map(Edit::LoopMode)
    .or(edit);
    match clip.time_warp {
        ClipTimeWarp::Linear(speed) => fields
            .float("Speed (x)", speed, 0.01)
            .map(Edit::LinearSpeed)
            .or(edit),
        ClipTimeWarp::Curve(reference) => {
            let track = reference.track_id();
            let name = doc
                .track(track)
                .map_or("", |entry| entry.properties().name.as_str());
            ui.text_wrapped(format!("Warp curve  {name} [{track:?}]"));
            if ui.button("Convert to Linear (1.0x)") {
                edit = Some(Edit::ConvertToLinear);
            }
            edit
        }
    }
}

fn choice<T: Copy + PartialEq>(
    ui: &Ui,
    label: &str,
    current: T,
    options: &[(&str, T)],
    fallback: &str,
) -> Option<T> {
    let preview = options
        .iter()
        .find_map(|&(name, value)| (value == current).then_some(name));
    let _combo = ui.begin_combo(label, preview.unwrap_or(fallback))?;
    for &(name, value) in options {
        if ui
            .selectable_config(name)
            .selected(value == current)
            .build()
        {
            return Some(value);
        }
    }
    None
}

fn fade_fields(
    fields: &mut NumericFields<'_>,
    label: &str,
    mut fade: dopesheet::FadeEnvelope,
) -> Option<dopesheet::FadeEnvelope> {
    use dopesheet::FadeCurve::{CubicBezier, Exponential, Linear, SmoothStep};
    let original = fade;
    let kind = match fade.curve {
        Linear => 0,
        SmoothStep => 1,
        CubicBezier { .. } => 2,
        Exponential { .. } => 3,
    };
    if let Some(next) = choice(
        fields.ui,
        label,
        kind,
        &[
            ("Linear", 0),
            ("SmoothStep", 1),
            ("CubicBezier", 2),
            ("Exponential", 3),
        ],
        "",
    ) && next != kind
    {
        fade.curve = match next {
            0 => Linear,
            1 => SmoothStep,
            2 => CubicBezier {
                x1: 0.25,
                y1: 0.,
                x2: 0.75,
                y2: 1.,
            },
            _ => Exponential { exponent: 2. },
        };
    }
    if let Some(start) = fields.tick("Start tick", fade.start) {
        fade.start = start;
    }
    match &mut fade.curve {
        CubicBezier { x1, y1, x2, y2 } => {
            for (axis, value) in [("X1", x1), ("Y1", y1), ("X2", x2), ("Y2", y2)] {
                if let Some(next) = fields.float(axis, *value, 0.01) {
                    *value = next.clamp(0., 1.);
                }
            }
        }
        Exponential { exponent } => {
            if let Some(next) = fields.float("Exponent", *exponent, 0.01)
                && next > 0.
            {
                *exponent = next;
            }
        }
        _ => {}
    }
    (fade != original).then_some(fade)
}
