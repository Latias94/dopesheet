//! Minimal zero-dependency JSON writer for `dopesheet-wasm` (`--no-default-features` stays
//! completely `serde`-free). Encodes all `i64`/`u64` identifiers and ticks as decimal strings
//! to avoid IEEE-754 53-bit truncation in JavaScript, and escapes every user-provided string.

use std::fmt::Write as _;

pub(super) struct JsonWriter {
    buf: String,
    need_comma: Vec<bool>,
}

impl JsonWriter {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            buf: String::with_capacity(cap),
            need_comma: Vec::with_capacity(8),
        }
    }

    pub(super) fn into_string(self) -> String {
        self.buf
    }

    fn before_value(&mut self) {
        if let Some(flag) = self.need_comma.last_mut() {
            if *flag {
                self.buf.push(',');
            } else {
                *flag = true;
            }
        }
    }

    pub(super) fn begin_object(&mut self) {
        self.before_value();
        self.buf.push('{');
        self.need_comma.push(false);
    }

    pub(super) fn end_object(&mut self) {
        self.need_comma.pop();
        self.buf.push('}');
    }

    pub(super) fn begin_array(&mut self) {
        self.before_value();
        self.buf.push('[');
        self.need_comma.push(false);
    }

    pub(super) fn end_array(&mut self) {
        self.need_comma.pop();
        self.buf.push(']');
    }

    pub(super) fn key(&mut self, name: &str) {
        self.before_value();
        self.write_escaped_str(name);
        self.buf.push(':');
        if let Some(flag) = self.need_comma.last_mut() {
            *flag = false;
        }
    }

    pub(super) fn str_val(&mut self, value: &str) {
        self.before_value();
        self.write_escaped_str(value);
    }

    pub(super) fn opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(s) => self.str_val(s),
            None => self.null(),
        }
    }

    pub(super) fn null(&mut self) {
        self.before_value();
        self.buf.push_str("null");
    }

    pub(super) fn bool_val(&mut self, value: bool) {
        self.before_value();
        self.buf.push_str(if value { "true" } else { "false" });
    }

    pub(super) fn u32_val(&mut self, value: u32) {
        self.before_value();
        let _ = write!(self.buf, "{value}");
    }

    pub(super) fn usize_val(&mut self, value: usize) {
        self.before_value();
        let _ = write!(self.buf, "{value}");
    }

    pub(super) fn i64_str(&mut self, value: i64) {
        self.before_value();
        let _ = write!(self.buf, "\"{value}\"");
    }

    pub(super) fn u64_str(&mut self, value: u64) {
        self.before_value();
        let _ = write!(self.buf, "\"{value}\"");
    }

    pub(super) fn f64_val(&mut self, value: f64) {
        self.before_value();
        if value.is_finite() {
            let _ = write!(self.buf, "{value}");
        } else {
            self.buf.push_str("null");
        }
    }

    pub(super) fn f32_val(&mut self, value: f32) {
        self.f64_val(f64::from(value));
    }

    pub(super) fn field_str(&mut self, name: &str, value: &str) {
        self.key(name);
        self.str_val(value);
    }

    pub(super) fn field_opt_str(&mut self, name: &str, value: Option<&str>) {
        self.key(name);
        self.opt_str(value);
    }

    pub(super) fn field_bool(&mut self, name: &str, value: bool) {
        self.key(name);
        self.bool_val(value);
    }

    pub(super) fn field_u32(&mut self, name: &str, value: u32) {
        self.key(name);
        self.u32_val(value);
    }

    pub(super) fn field_usize(&mut self, name: &str, value: usize) {
        self.key(name);
        self.usize_val(value);
    }

    pub(super) fn field_i64_str(&mut self, name: &str, value: i64) {
        self.key(name);
        self.i64_str(value);
    }

    pub(super) fn field_u64_str(&mut self, name: &str, value: u64) {
        self.key(name);
        self.u64_str(value);
    }

    pub(super) fn field_f64(&mut self, name: &str, value: f64) {
        self.key(name);
        self.f64_val(value);
    }

    pub(super) fn field_f32(&mut self, name: &str, value: f32) {
        self.key(name);
        self.f32_val(value);
    }

    fn write_escaped_str(&mut self, s: &str) {
        self.buf.push('"');
        for ch in s.chars() {
            match ch {
                '"' => self.buf.push_str("\\\""),
                '\\' => self.buf.push_str("\\\\"),
                '\u{08}' => self.buf.push_str("\\b"),
                '\u{0C}' => self.buf.push_str("\\f"),
                '\n' => self.buf.push_str("\\n"),
                '\r' => self.buf.push_str("\\r"),
                '\t' => self.buf.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(self.buf, "\\u{:04x}", c as u32);
                }
                c => self.buf.push(c),
            }
        }
        self.buf.push('"');
    }
}
