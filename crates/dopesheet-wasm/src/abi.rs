use dopesheet::id::{ChannelGroupId, ClipId, DocumentStamp, HistoryHeadId, InstanceId, MarkerId};
use dopesheet::interaction::SelectionSet;
use dopesheet::model::TimelineDoc;
use dopesheet::{DocId, HistoryJumpStamp, TrackId};
use std::fmt::{Display, Write as _};
use wasm_bindgen::JsValue;

// Use the wasm32 range even when exercising the JS interface in native tests.
pub(super) fn checked_u32(value: f64) -> Result<u32, JsValue> {
    if (0.0..=f64::from(u32::MAX)).contains(&value) && value.fract() == 0.0 {
        Ok(value as u32)
    } else {
        Err(js_error("expected an unsigned 32-bit integer"))
    }
}

pub(super) fn checked_i32(value: f64) -> Result<i32, JsValue> {
    if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value) && value.fract() == 0.0 {
        Ok(value as i32)
    } else {
        Err(js_error("expected a signed 32-bit integer"))
    }
}

pub(super) fn checked_u8(value: f64) -> Result<u8, JsValue> {
    u8::try_from(checked_u32(value)?).map_err(js_error)
}

pub(super) fn checked_u16(value: f64) -> Result<u16, JsValue> {
    u16::try_from(checked_u32(value)?).map_err(js_error)
}

pub(super) fn checked_usize(value: f64) -> Result<usize, JsValue> {
    Ok(checked_u32(value)? as usize)
}

pub(super) fn track_id(index: f64, generation: f64) -> Result<TrackId, JsValue> {
    Ok(TrackId::from_raw(
        checked_u32(index)?,
        checked_u32(generation)?,
    ))
}

pub(super) fn clip_id(index: f64, generation: f64) -> Result<ClipId, JsValue> {
    Ok(ClipId::from_raw(
        checked_u32(index)?,
        checked_u32(generation)?,
    ))
}

pub(super) fn marker_id(index: f64, generation: f64) -> Result<MarkerId, JsValue> {
    Ok(MarkerId::from_raw(
        checked_u32(index)?,
        checked_u32(generation)?,
    ))
}

pub(super) fn channel_group_id(index: f64, generation: f64) -> Result<ChannelGroupId, JsValue> {
    Ok(ChannelGroupId::from_raw(
        checked_u32(index)?,
        checked_u32(generation)?,
    ))
}

pub(super) fn format_stamp_token(stamp: DocumentStamp) -> String {
    let mut out = String::with_capacity(48);
    let _ = write!(
        out,
        "{}:{}:{}",
        stamp.instance_id.as_u64(),
        stamp.doc_id.0,
        stamp.history_head.0
    );
    out
}

pub(super) fn parse_document_stamp_token(
    token: &str,
    actual: DocumentStamp,
) -> Result<DocumentStamp, JsValue> {
    let mut parts = token.split(':');
    let Some(inst) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid document stamp token"));
    };
    let Some(doc_id) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid document stamp token"));
    };
    let Some(head) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid document stamp token"));
    };
    if parts.next().is_some() {
        return Err(js_error("invalid document stamp token"));
    }
    Ok(DocumentStamp {
        instance_id: InstanceId::from_raw_check(actual.instance_id, inst),
        doc_id: DocId(doc_id),
        history_head: HistoryHeadId(head),
    })
}

pub(super) fn validate_doc_stamp_token(token: &str, doc: &TimelineDoc) -> Result<(), JsValue> {
    let parsed = parse_document_stamp_token(token, doc.stamp())?;
    doc.validate_stamp(parsed).map_err(js_error)
}

pub(super) fn format_selection_token(selection: &SelectionSet) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(selection.tracks.len() as u64);
    for &t in &selection.tracks {
        let r = t.raw();
        mix((u64::from(r.generation) << 32) | u64::from(r.index));
    }
    mix(selection.keys.len() as u64);
    for &(t, k) in &selection.keys {
        let tr = t.raw();
        let kr = k.raw();
        mix((u64::from(tr.generation) << 32) | u64::from(tr.index));
        mix((u64::from(kr.generation) << 32) | u64::from(kr.index));
    }
    mix(selection.clips.len() as u64);
    for &c in &selection.clips {
        let r = c.raw();
        mix((u64::from(r.generation) << 32) | u64::from(r.index));
    }
    mix(selection.markers.len() as u64);
    for &m in &selection.markers {
        let r = m.raw();
        mix((u64::from(r.generation) << 32) | u64::from(r.index));
    }
    let mut out = String::with_capacity(20);
    let _ = write!(out, "{h:016x}");
    out
}

pub(super) fn validate_selection_token(
    token: &str,
    selection: &SelectionSet,
) -> Result<(), JsValue> {
    if token != format_selection_token(selection) {
        return Err(js_error("stale selection token"));
    }
    Ok(())
}

pub(super) fn format_history_jump_stamp_token(stamp: HistoryJumpStamp) -> String {
    let mut out = String::with_capacity(64);
    let _ = write!(
        out,
        "{}:{}:{}:{}",
        stamp.doc.instance_id.as_u64(),
        stamp.doc.doc_id.0,
        stamp.doc.history_head.0,
        stamp.epoch
    );
    out
}

pub(super) fn validate_history_jump_stamp_token(
    token: &str,
    actual: Option<HistoryJumpStamp>,
) -> Result<HistoryJumpStamp, JsValue> {
    let actual = actual.ok_or_else(|| js_error("history jump stamp unavailable"))?;
    let mut parts = token.split(':');
    let Some(inst) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid history jump stamp token"));
    };
    let Some(doc_id) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid history jump stamp token"));
    };
    let Some(head) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid history jump stamp token"));
    };
    let Some(epoch) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
        return Err(js_error("invalid history jump stamp token"));
    };
    if parts.next().is_some() {
        return Err(js_error("invalid history jump stamp token"));
    }
    if actual.doc.instance_id != InstanceId::from_raw_check(actual.doc.instance_id, inst)
        || actual.doc.doc_id != DocId(doc_id)
        || actual.doc.history_head != HistoryHeadId(head)
        || actual.epoch != epoch
    {
        return Err(js_error("stale history jump stamp token"));
    }
    Ok(actual)
}

trait InstanceIdCheck {
    fn from_raw_check(actual: InstanceId, expected: u64) -> InstanceId;
}

impl InstanceIdCheck for InstanceId {
    fn from_raw_check(actual: InstanceId, expected: u64) -> InstanceId {
        if actual.as_u64() == expected {
            actual
        } else {
            // Return a guaranteed distinct instance id without exposing private constructor.
            InstanceId::next()
        }
    }
}

pub(super) fn js_error(error: impl Display) -> JsValue {
    #[cfg(target_arch = "wasm32")]
    return js_sys::Error::new(&error.to_string()).into();
    #[cfg(not(target_arch = "wasm32"))]
    {
        // JavaScript values cannot be allocated by native Rust tests.
        let _ = error;
        JsValue::UNDEFINED
    }
}
