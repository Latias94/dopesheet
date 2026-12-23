//! Inspector edits share validation and transaction planning with direct manipulation.
use super::{
    EditCapabilities, SelectionSet, plan_set_key_tangents, plan_update_clip, plan_update_curve_key,
};
use crate::curve::{Interpolation, TangentMode};
use crate::model::{ClipLoopMode, ClipTimeWarp, TimelineDoc};
use crate::transaction::{EditDelta, EditOp, EditOutcome};
use crate::{
    ClipId, CoreError, FadeEnvelope, KeyId, MarkerId, PayloadId, Result, Tick, TickRange, TrackId,
};
use alloc::{string::String, vec};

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
impl KeyFieldEdit {
    pub const fn required_capability(self) -> EditCapabilities {
        match self {
            Self::Tick(_) | Self::Value(_) | Self::PreValue(_) => EditCapabilities::KEY_EDIT,
            _ => EditCapabilities::TANGENT_EDIT,
        }
    }
    pub const fn label(self) -> &'static str {
        if self
            .required_capability()
            .contains(EditCapabilities::TANGENT_EDIT)
        {
            "Edit tangent"
        } else {
            "Edit key field"
        }
    }
}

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
        envelope: Option<FadeEnvelope>,
    },
    LinearSpeed(f64),
    ConvertToLinear,
}
impl ClipFieldEdit {
    pub const fn required_capability(self) -> EditCapabilities {
        EditCapabilities::CLIP_EDIT
    }
    pub const fn label(self) -> &'static str {
        "Edit clip field"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerFieldEdit {
    Start(Tick),
    Duration(Tick),
    Label(String),
    Payload(PayloadId),
    ColorToken(u32),
}
impl MarkerFieldEdit {
    pub const fn required_capability(&self) -> EditCapabilities {
        EditCapabilities::MARKER_EDIT
    }
    pub const fn label(&self) -> &'static str {
        "Edit marker field"
    }
}

pub fn plan_key_field_edit(
    doc: &TimelineDoc,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<EditOutcome> {
    use KeyFieldEdit as Field;
    doc.ensure_track_editable(track)?;
    let old = doc
        .curve_track(track)?
        .key(id)
        .ok_or(CoreError::InvalidHandle("curve key"))?;
    let mut key = old;
    match edit {
        Field::Tick(v) => key.tick = v,
        Field::Value(v) => key.value = v,
        Field::InDt(v) => key.tangent.in_dt = v,
        Field::InDv(v) => key.tangent.in_dv = v,
        Field::OutDt(v) => key.tangent.out_dt = v,
        Field::OutDv(v) => key.tangent.out_dv = v,
        Field::PreValue(v) => key.pre_value = v,
        Field::Interpolation(v) => key.tangent.interpolation = v,
        Field::TangentMode(v) => key.tangent.tangent_mode = v,
    }
    if matches!(edit, Field::Interpolation(_) | Field::TangentMode(_)) {
        if crate::transaction::same_key(old, key) {
            return Ok(EditOutcome::NoChange);
        }
        crate::model::preview::validate_curve_key(key)?;
        let selection = SelectionSet {
            keys: vec![(track, id)],
            ..Default::default()
        };
        return plan_set_key_tangents(
            doc,
            &selection,
            Some(key.tangent.interpolation),
            Some(key.tangent.tangent_mode),
            true,
        );
    }
    plan_update_curve_key(doc, track, id, key)
}

pub fn plan_clip_field_edit(
    doc: &TimelineDoc,
    clip_id: ClipId,
    edit: ClipFieldEdit,
) -> Result<EditOutcome> {
    use ClipFieldEdit as Field;
    let track = doc
        .clip_owner(clip_id)
        .ok_or(CoreError::InvalidHandle("clip"))?;
    doc.ensure_track_editable(track)?;
    let mut clip = doc
        .clip(clip_id)
        .ok_or(CoreError::InvalidHandle("clip"))?
        .clone();
    match edit {
        Field::Start(v) => clip.start = v,
        Field::Duration(v) => clip.duration = v,
        Field::SourceIn(v) => clip.source_in = v,
        Field::LoopMode(v) => clip.loop_mode = v,
        Field::FadeIn(v) => clip.set_fade_duration(true, v)?,
        Field::FadeOut(v) => clip.set_fade_duration(false, v)?,
        Field::FadeEnvelope {
            incoming: true,
            envelope,
        } => clip.fades.incoming = envelope,
        Field::FadeEnvelope {
            incoming: false,
            envelope,
        } => clip.fades.outgoing = envelope,
        Field::LinearSpeed(speed) => {
            let ClipTimeWarp::Linear(value) = &mut clip.time_warp else {
                return Err(CoreError::EditRejected(
                    "convert the curve warp before editing speed",
                ));
            };
            *value = speed;
        }
        Field::ConvertToLinear => {
            if matches!(clip.time_warp, ClipTimeWarp::Curve(_)) {
                clip.time_warp = ClipTimeWarp::Linear(1.0);
            }
        }
    }
    plan_update_clip(doc, clip_id, clip)
}

pub fn plan_marker_field_edit(
    doc: &TimelineDoc,
    marker_id: MarkerId,
    edit: MarkerFieldEdit,
) -> Result<EditOutcome> {
    let track = doc
        .marker_owner(marker_id)
        .ok_or(CoreError::InvalidHandle("marker"))?;
    doc.ensure_track_editable(track)?;
    let old = doc
        .marker(marker_id)
        .ok_or(CoreError::InvalidHandle("marker"))?;
    let mut marker = old.clone();
    match edit {
        MarkerFieldEdit::Start(v) => marker.range = TickRange::try_new(v, old.range.duration())?,
        MarkerFieldEdit::Duration(v) => marker.range = TickRange::try_new(old.range.start(), v)?,
        MarkerFieldEdit::Label(v) => marker.label = v,
        MarkerFieldEdit::Payload(v) => marker.payload = v,
        MarkerFieldEdit::ColorToken(v) => marker.color_token = v,
    }
    if marker.range == old.range
        && marker.label == old.label
        && marker.payload == old.payload
        && marker.color_token == old.color_token
    {
        return Ok(EditOutcome::NoChange);
    }
    let mut delta = EditDelta::new(
        doc,
        vec![EditOp::ReplaceMarker {
            track,
            id: marker_id,
            marker,
        }],
    );
    delta.dirty_tracks.push(track);
    Ok(EditOutcome::Changed(delta))
}
