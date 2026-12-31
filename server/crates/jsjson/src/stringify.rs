//! `JSON.stringify`.

use crate::{JsStr, Unwritable, Value, canonical, parse_bytes};

/// Writes a number as JavaScript's `Number#toString` does; NaN and the infinities are null in JSON.
pub fn format_number(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    let sign = if number < 0.0 { "-" } else { "" };
    // The shortest digits that read back as the number, and the exponent n of the decimal point after them.
    let formatted = format!("{:e}", number.abs());
    let (mantissa, exponent) = formatted.split_once('e').unwrap_or((&formatted, "0"));
    let digits = mantissa.replace('.', "");
    let n = exponent.parse::<i32>().unwrap_or(0) + 1;
    let k = digits.len() as i32;
    if k <= n && n <= 21 {
        return format!("{sign}{digits}{}", "0".repeat((n - k) as usize));
    }
    if 0 < n && n <= 21 {
        let (whole, fraction) = digits.split_at(n as usize);
        return format!("{sign}{whole}.{fraction}");
    }
    if -6 < n && n <= 0 {
        return format!("{sign}0.{}{digits}", "0".repeat(-n as usize));
    }
    let exponent = n - 1;
    let exponent_sign = if exponent < 0 { '-' } else { '+' };
    let (first, rest) = digits.split_at(1);
    let point = if rest.is_empty() { "" } else { "." };
    format!("{sign}{first}{point}{rest}e{exponent_sign}{}", exponent.abs())
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn append_unit(out: &mut Vec<u8>, unit: u32) {
    out.extend_from_slice(b"\\u");
    for shift in [12, 8, 4, 0] {
        out.push(HEX[(unit >> shift & 0xF) as usize]);
    }
}

/// Appends the string as `JSON.stringify` quotes it: no HTML escaping, lone surrogates as `\udxxx`.
pub fn append_quote(out: &mut Vec<u8>, text: impl AsRef<JsStr>) {
    let text = text.as_ref();
    out.push(b'"');
    let bytes = text.as_bytes();
    let mut points = text.code_points();
    let mut plain = 0;
    loop {
        let start = points.offset();
        let Some(point) = points.next() else { break };
        let escape: &[u8] = match point {
            0x22 => b"\\\"",
            0x5C => b"\\\\",
            0x08 => b"\\b",
            0x0C => b"\\f",
            0x0A => b"\\n",
            0x0D => b"\\r",
            0x09 => b"\\t",
            0..0x20 | 0xD800..=0xDFFF => b"",
            _ => continue,
        };
        out.extend_from_slice(&bytes[plain..start]);
        plain = points.offset();
        if !escape.is_empty() {
            out.extend_from_slice(escape);
        } else {
            append_unit(out, point);
        }
    }
    out.extend_from_slice(&bytes[plain..]);
    out.push(b'"');
}

/// How many bytes [`append_quote`] appends for the text, counted without building the quoted text.
pub fn quoted_length(text: impl AsRef<JsStr>) -> usize {
    let mut length = 2;
    for point in text.as_ref().code_points() {
        length += match point {
            0x22 | 0x5C | 0x08 | 0x0C | 0x0A | 0x0D | 0x09 => 2,
            0..0x20 | 0xD800..=0xDFFF => 6,
            0x20..0x80 => 1,
            0x80..0x800 => 2,
            0x800..0x10000 => 3,
            _ => 4,
        };
    }
    length
}

/// Writes the value as `JSON.stringify(value)` does. Raw JSON is read and written again. A top-level undefined,
/// which has no JSON, and raw text that is not JSON are refused.
pub fn stringify(value: &Value) -> Result<String, Unwritable> {
    if value.is_undefined() {
        return Err(Unwritable::new("undefined, which has no JSON"));
    }
    let mut out = Vec::new();
    append(&mut out, value)?;
    // A lone surrogate is written as its escape, and raw text only as it was read, so this never fails.
    String::from_utf8(out).map_err(|_| Unwritable::new("text that is not UTF-8"))
}

/// The string as `JSON.stringify` quotes it.
pub fn stringify_string(text: impl AsRef<JsStr>) -> String {
    let mut out = Vec::new();
    append_quote(&mut out, text);
    String::from_utf8(out).unwrap_or_default()
}

fn read(raw: &[u8]) -> Result<Value, Unwritable> {
    parse_bytes(raw).map_err(|_| Unwritable::new("raw text that is not JSON"))
}

fn append(out: &mut Vec<u8>, value: &Value) -> Result<(), Unwritable> {
    match value {
        Value::Null | Value::Undefined => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => out.extend_from_slice(format_number(*number).as_bytes()),
        Value::String(text) => append_quote(out, text),
        Value::Raw(raw) if raw.len() < canonical::CANONICAL_MIN => append(out, &read(raw)?)?,
        Value::Raw(raw) => {
            let key = canonical::key(raw);
            if canonical::has(&key) {
                out.extend_from_slice(raw);
                return Ok(());
            }
            let start = out.len();
            append(out, &read(raw)?)?;
            if out[start..] == **raw {
                canonical::add(key);
            }
        }
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                append(out, item)?;
            }
            out.push(b']');
        }
        Value::Object(object) => {
            out.push(b'{');
            let mut first = true;
            for (key, member) in object.iter() {
                if member.is_undefined() {
                    continue;
                }
                if !first {
                    out.push(b',');
                }
                first = false;
                append_quote(out, key);
                out.push(b':');
                append(out, member)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

impl Value {
    /// The value as `JSON.stringify` writes it, for values the caller built, which always have JSON.
    ///
    /// # Panics
    ///
    /// When the value is undefined or holds raw text that is not JSON.
    pub fn to_json(&self) -> String {
        stringify(self).expect("the value has no JSON")
    }
}

impl crate::Object {
    /// The object as `JSON.stringify` writes it (see [`Value::to_json`]).
    pub fn to_json(&self) -> String {
        Value::from(self).to_json()
    }
}
