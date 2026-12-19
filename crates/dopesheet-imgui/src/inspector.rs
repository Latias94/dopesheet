use dear_imgui_rs::{DragFlags, Id, NumericFormat, Ui};
use dopesheet::DocumentStamp;
use dopesheet::curve::{Interpolation, TangentMode};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{EditCapabilities as Caps, plan_update_clip, plan_update_curve_key};
use dopesheet::model::{Clip, ClipLoopMode, ClipTimeWarp, CurveKey, TimelineDoc};
use dopesheet::time::Tick;
use dopesheet::{ClipId, DopesheetWorkspace, KeyId, MultiViewHost, SessionId, TrackId};

use crate::context_menu::{INTERPOLATIONS, TANGENT_MODES};
use dopesheet::TimelineEditor;

/// One authored field of a scalar key. Horizontal handles are expressed in ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyFieldEdit {
    Tick(Tick),
    Value(f64),
    InDt(f64),
    InDv(f64),
    OutDt(f64),
    OutDv(f64),
    PreValue(Option<f64>),
    Interpolation(Interpolation),
    TangentMode(TangentMode),
}

/// One authored field of a clip. Use `ConvertToLinear` to replace a curve warp explicitly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipFieldEdit {
    Start(Tick),
    Duration(Tick),
    SourceIn(Tick),
    LoopMode(ClipLoopMode),
    FadeIn(Tick),
    FadeOut(Tick),
    FadeEnvelope {
        incoming: bool,
        envelope: dopesheet::FadeEnvelope,
    },
    LinearSpeed(f64),
    ConvertToLinear,
}

/// Reads the canonical key, replaces one field and records one undo entry if it changed.
pub fn apply_key_field_edit(
    ws: &mut DopesheetWorkspace,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<bool> {
    apply_key(&mut TimelineEditor::Workspace(ws), track, id, edit)
}

/// Reads the canonical clip, replaces one field and records one undo entry if it changed.
pub fn apply_clip_field_edit(
    ws: &mut DopesheetWorkspace,
    id: ClipId,
    edit: ClipFieldEdit,
) -> Result<bool> {
    apply_clip(&mut TimelineEditor::Workspace(ws), id, edit)
}

fn apply_key(
    view: &mut TimelineEditor<'_>,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<bool> {
    let doc = view.doc();
    doc.ensure_track_editable(track)?;
    let original = doc
        .curve_track(track)?
        .key(id)
        .ok_or(CoreError::InvalidHandle("inspector key"))?;
    let mut key = original;
    match edit {
        KeyFieldEdit::Tick(value) => key.tick = value,
        KeyFieldEdit::Value(value) => key.value = value,
        KeyFieldEdit::InDt(value) => key.tangent.in_dt = value,
        KeyFieldEdit::InDv(value) => key.tangent.in_dv = value,
        KeyFieldEdit::OutDt(value) => key.tangent.out_dt = value,
        KeyFieldEdit::OutDv(value) => key.tangent.out_dv = value,
        KeyFieldEdit::PreValue(value) => key.pre_value = value,
        KeyFieldEdit::Interpolation(value) => key.tangent.interpolation = value,
        KeyFieldEdit::TangentMode(value) => key.tangent.tangent_mode = value,
    }
    if key == original {
        return Ok(false);
    }
    let outcome = if matches!(
        edit,
        KeyFieldEdit::TangentMode(_) | KeyFieldEdit::Interpolation(_)
    ) {
        use dopesheet::interaction::{SelectionIntent, SelectionSet, plan_set_key_tangents};
        let mut selected = SelectionSet::default();
        selected.select_key(track, id, SelectionIntent::Replace);
        plan_set_key_tangents(
            doc,
            &selected,
            Some(key.tangent.interpolation),
            Some(key.tangent.tangent_mode),
            true,
        )?
    } else {
        plan_update_curve_key(doc, track, id, key)?
    };
    Ok(view.apply_outcome(outcome, "Edit key field")?.is_some())
}

fn apply_clip(view: &mut TimelineEditor<'_>, id: ClipId, edit: ClipFieldEdit) -> Result<bool> {
    let doc = view.doc();
    let track = doc
        .clip_owner(id)
        .ok_or(CoreError::InvalidHandle("inspector clip track"))?;
    doc.ensure_track_editable(track)?;
    let mut clip = doc
        .clip(id)
        .ok_or(CoreError::InvalidHandle("inspector clip"))?
        .clone();
    match edit {
        ClipFieldEdit::Start(value) => clip.start = value,
        ClipFieldEdit::Duration(value) => clip.duration = value,
        ClipFieldEdit::SourceIn(value) => clip.source_in = value,
        ClipFieldEdit::LoopMode(value) => clip.loop_mode = value,
        ClipFieldEdit::FadeIn(value) => clip.set_fade_duration(true, value)?,
        ClipFieldEdit::FadeOut(value) => clip.set_fade_duration(false, value)?,
        ClipFieldEdit::FadeEnvelope { incoming, envelope } => {
            envelope.validate()?;
            if incoming {
                clip.fades.incoming = Some(envelope);
            } else {
                clip.fades.outgoing = Some(envelope);
            }
        }
        ClipFieldEdit::LinearSpeed(speed) => {
            let ClipTimeWarp::Linear(value) = &mut clip.time_warp else {
                return Err(CoreError::EditRejected(
                    "convert the curve warp before editing speed",
                ));
            };
            *value = speed;
        }
        ClipFieldEdit::ConvertToLinear => {
            if matches!(clip.time_warp, ClipTimeWarp::Curve(_)) {
                clip.time_warp = ClipTimeWarp::Linear(1.);
            }
        }
    }
    Ok(view
        .apply_outcome(plan_update_clip(doc, id, clip)?, "Edit clip field")?
        .is_some())
}

/// Shows authored fields for the first selected scalar key and first selected clip.
/// Keep an instance per view so an active numeric input can retain its draft across frames.
#[derive(Debug, Default)]
pub struct TimelineInspector {
    pending: Option<NumericDraft>,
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
        let caps = view.edit_capabilities();
        if !caps.intersects(Caps::KEY_EDIT | Caps::TANGENT_EDIT | Caps::CLIP_EDIT) {
            self.pending = None;
        }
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
            previous: self.pending.take().filter(|draft| draft.stamp == stamp),
            next: None,
        };
        let key_edit = key.and_then(|(track, id, key)| {
            let _track_slot = ui.push_id(track.index() as i32);
            let _track_generation = ui.push_id(track.generation() as i32);
            let _key_slot = ui.push_id(id.index() as i32);
            let _key_generation = ui.push_id(id.generation() as i32);
            ui.text("Curve Key");
            let _disabled = ui.begin_disabled_with_cond(doc.ensure_track_editable(track).is_err());
            draw_key_fields(&mut fields, key, caps).map(|edit| (track, id, edit))
        });
        let clip_edit = clip.and_then(|(track, clip)| {
            let _clip = ui.push_id("clip");
            let _slot = ui.push_id(clip.id.index() as i32);
            let _generation = ui.push_id(clip.id.generation() as i32);
            ui.text("Clip");
            let _disabled = ui.begin_disabled_with_cond(
                !caps.contains(Caps::CLIP_EDIT) || doc.ensure_track_editable(track).is_err(),
            );
            draw_clip_fields(&mut fields, doc, clip).map(|edit| (clip.id, edit))
        });
        if key.is_none() && clip.is_none() {
            ui.text_disabled("Select a curve key or clip.");
        }

        let mut changed = false;
        if let Some((track, id, edit)) = key_edit {
            changed |= apply_key(view, track, id, edit)?;
        }
        if let Some((id, edit)) = clip_edit {
            changed |= apply_clip(view, id, edit)?;
        }
        // A new field can gain focus in the same frame an earlier field commits.
        self.pending = fields.next.map(|draft| NumericDraft {
            stamp: view.doc().stamp(),
            ..draft
        });
        Ok(changed)
    }
}

#[derive(Clone, Copy, Debug)]
struct NumericDraft {
    id: Id,
    stamp: DocumentStamp,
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
    previous: Option<NumericDraft>,
    next: Option<NumericDraft>,
}

impl NumericFields<'_> {
    fn tick(&mut self, label: &str, value: Tick) -> Option<Tick> {
        match self.number(label, Number::Integer(value.0), 0.0)? {
            Number::Integer(value) => Some(Tick(value)),
            Number::Float(_) => None,
        }
    }

    fn float(&mut self, label: &str, value: f64, speed: f32) -> Option<f64> {
        match self.number(label, Number::Float(value), speed)? {
            Number::Float(value) => Some(value),
            Number::Integer(_) => None,
        }
    }

    fn number(&mut self, label: &str, canonical: Number, speed: f32) -> Option<Number> {
        let ui = self.ui;
        let id = ui.get_id(label);
        let previous = self.previous.filter(|draft| draft.id == id);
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
        if began || previous.is_some() {
            if ui.is_item_deactivated_after_edit() {
                return Some(value);
            }
            if ui.is_item_active() {
                self.next = Some(NumericDraft {
                    id,
                    stamp: self.stamp,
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
    let key_disabled = ui.begin_disabled_with_cond(!caps.contains(Caps::KEY_EDIT));
    let mut edit = fields.tick("Tick", key.tick).map(Edit::Tick);
    edit = fields
        .float("Value", key.value, 0.01)
        .map(Edit::Value)
        .or(edit);
    drop(key_disabled);
    let tangents_disabled = ui.begin_disabled_with_cond(!caps.contains(Caps::TANGENT_EDIT));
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
    let key_disabled = ui.begin_disabled_with_cond(!caps.contains(Caps::KEY_EDIT));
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
    let _disabled = ui.begin_disabled_with_cond(!caps.contains(Caps::TANGENT_EDIT));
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
            if let Some(envelope) = fade_fields(fields, label, fade) {
                edit = Some(Edit::FadeEnvelope { incoming, envelope });
            }
        }
    }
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
