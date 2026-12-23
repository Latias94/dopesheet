use dopesheet::TrackId;
use std::fmt::Display;
use wasm_bindgen::JsValue;

// Use the wasm32 range even when exercising the JS interface in native tests.
pub(super) fn checked_u32(value: f64) -> Result<u32, JsValue> {
    if (0.0..=f64::from(u32::MAX)).contains(&value) && value.fract() == 0.0 {
        Ok(value as u32)
    } else {
        Err(js_error("expected an unsigned 32-bit integer"))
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
