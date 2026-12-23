use dear_imgui_rs::{DragFlags, Id, Key, NumericFormat, Ui};
use dopesheet::DocumentStamp;
use dopesheet::curve::Interpolation;
use dopesheet::error::Result;
use dopesheet::interaction::EditCapabilities as Caps;
use dopesheet::model::{Clip, ClipLoopMode, ClipTimeWarp, CurveKey, TimelineDoc};
use dopesheet::time::Tick;
use dopesheet::{ClipFieldEdit, CoalesceKey, KeyFieldEdit, MarkerFieldEdit};
use dopesheet::{ClipId, DopesheetWorkspace, KeyId, MarkerId, MultiViewHost, SessionId, TrackId};

use crate::context_menu::{INTERPOLATIONS, TANGENT_MODES};
use dopesheet::TimelineEditor;

/// Reads the canonical key, replaces one field and records one undo entry if it changed.
pub fn apply_key_field_edit(
    ws: &mut DopesheetWorkspace,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<bool> {
    Ok(ws.apply_key_field_edit(track, id, edit, None)?.is_some())
}

/// Reads the canonical clip, replaces one field and records one undo entry if it changed.
pub fn apply_clip_field_edit(
    ws: &mut DopesheetWorkspace,
    id: ClipId,
    edit: ClipFieldEdit,
) -> Result<bool> {
    Ok(ws.apply_clip_field_edit(id, edit, None)?.is_some())
}

/// Shows authored fields for the selected scalar key, clip or marker.
/// Keep an instance per view so an active numeric input can retain its draft across frames.
#[derive(Debug, Default)]
pub struct TimelineInspector {
    pending: Option<NumericDraft>,
    label: Option<LabelDraft>,
}

impl TimelineInspector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Renders the inspector and returns whether a field committed into workspace history.
    pub fn show(&mut self, ui: &Ui, id: &str, ws: &mut DopesheetWorkspace) -> Result<bool> {
        self.show_view(ui, id, &mut TimelineEditor::Workspace(ws))
    }

    /// Renders the inspector for a pane selection and commits through the shared host history.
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
        let identity = format!(
            "{}/{}/{}",
            doc.instance_id().as_u64(),
            session.0,
            stamp.history_head.0
        );
        let _identity = ui.push_id(identity.as_str());
        let caps = view.edit_capabilities();
        let cancelled = !ui.is_window_focused() || ui.is_key_pressed(Key::Escape);
        let selection = &view.session().selection;
        let key = selection
            .keys
            .iter()
            .find_map(|&(track, id)| Some((track, id, doc.curve_track(track).ok()?.key(id)?)));
        let clip = selection
            .clips
            .iter()
            .find_map(|&id| Some((doc.clip_owner(id)?, doc.clip(id)?)));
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
        let key_edit = key.and_then(|(track, id, key)| {
            let _track_slot = ui.push_id(track.index() as i32);
            let _track_generation = ui.push_id(track.generation() as i32);
            let _key_slot = ui.push_id(id.index() as i32);
            let _key_generation = ui.push_id(id.generation() as i32);
            ui.text("Curve Key");
            let _disabled = ui.begin_disabled_with_cond(doc.ensure_track_editable(track).is_err());
            fields.target = Some(NumericTarget::Key(track, id));
            draw_key_fields(&mut fields, key, caps).map(|edit| (track, id, edit))
        });
        let clip_edit = clip.and_then(|(track, clip)| {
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
        let marker = selection.primary_marker().filter(|_| selection.len() == 1);
        let label_draft = self.label.take();
        let mut label_edit = None;
        let mut marker_edit = None;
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
                let label_id = ui.get_id("Label");
                let previous = label_draft.filter(|draft| {
                    !cancelled
                        && fields.editable
                        && draft.id == label_id
                        && draft.marker == id
                        && draft.session == session
                        && draft.stamp == stamp
                });
                let had_draft = previous.is_some();
                let mut text = previous.map_or_else(|| m.label.clone(), |draft| draft.text);
                let confirmed = ui
                    .input_text("Label", &mut text)
                    .enter_returns_true(true)
                    .build();
                if fields.editable && !cancelled {
                    if had_draft && (confirmed || ui.is_item_deactivated_after_edit()) {
                        if text != m.label {
                            label_edit = Some((id, MarkerFieldEdit::Label(text)));
                        }
                    } else if ui.is_item_active() && (had_draft || ui.is_item_activated()) {
                        self.label = Some(LabelDraft {
                            id: label_id,
                            marker: id,
                            session,
                            stamp,
                            text,
                        });
                    }
                }
            }
            if let Some(start) = fields.tick("Start (ticks)", m.range.start()) {
                marker_edit = Some((id, MarkerFieldEdit::Start(start), fields.committed));
            }
            if let Some(duration) = fields.tick("Duration", m.range.duration()) {
                marker_edit = Some((id, MarkerFieldEdit::Duration(duration), fields.committed));
            }
        } else if key.is_none() && clip.is_none() {
            ui.text_disabled("Select a curve key, clip or marker.");
        }
        let mut changed = false;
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
}

#[derive(Debug)]
struct LabelDraft {
    id: Id,
    marker: MarkerId,
    session: SessionId,
    stamp: DocumentStamp,
    text: String,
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
