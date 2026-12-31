//! `JSON.stringify` of a render's values.

use jsjson::{JsStr, JsString, from_utf16, stringify_string};

use crate::limits::Limits;
use crate::value::{RenderError, Value};

/// `JSON.stringify(value, null, gap)`, each level on its own lines indented by one more `gap` unless that is empty.
/// None for undefined, which has no JSON.
pub fn stringify(value: &Value, gap: &JsStr) -> Option<JsString> {
    if value.is_undefined() {
        return None;
    }
    let mut out = JsString::new();
    append(&mut out, value, gap, 0);
    Some(out)
}

fn append(out: &mut JsString, value: &Value, gap: &JsStr, level: usize) {
    match value {
        Value::Undefined | Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) => out.push_str(jsjson::format_number(*number)),
        Value::Text(text) => out.push_str(stringify_string(&**text)),
        Value::Array(array) if array.items.is_empty() => out.push_str("[]"),
        Value::Array(array) => {
            out.push_str("[");
            for (index, item) in array.items.iter().enumerate() {
                if index > 0 {
                    out.push_str(",");
                }
                break_line(out, gap, level + 1);
                append(out, item, gap, level + 1);
            }
            break_line(out, gap, level);
            out.push_str("]");
        }
        _ => append_object(out, &value.members(), gap, level),
    }
}

fn append_object(out: &mut JsString, members: &[(&str, Value)], gap: &JsStr, level: usize) {
    out.push_str("{");
    let mut separator = "";
    for (key, value) in members.iter().filter(|(_, value)| !value.is_undefined()) {
        out.push_str(separator);
        separator = ",";
        break_line(out, gap, level + 1);
        out.push_str(stringify_string(key));
        out.push_str(if gap.is_empty() { ":" } else { ": " });
        append(out, value, gap, level + 1);
    }
    if !separator.is_empty() {
        break_line(out, gap, level);
    }
    out.push_str("}");
}

fn break_line(out: &mut JsString, gap: &JsStr, level: usize) {
    if !gap.is_empty() {
        out.push_str("\n");
        for _ in 0..level {
            out.push_str(gap);
        }
    }
}

/// The indentation `JSON.stringify` takes from its space argument: up to ten spaces for a number, the first ten code
/// units of a text, none for anything else.
pub fn gap(space: &Value) -> JsString {
    match space {
        Value::Number(count) => " ".repeat(count.clamp(0.0, 10.0) as usize).into(),
        Value::Text(text) => {
            let units = text.to_utf16();
            from_utf16(&units[..units.len().min(10)])
        }
        _ => JsString::new(),
    }
}

/// Claims the memory the JSON of a value takes, for everything `JSON.stringify` visits under it and for the indentation
/// of its lines.
pub fn claim(limits: &Limits<'_>, value: &Value, gap: &JsStr, level: usize) -> Result<(), RenderError> {
    let line = |level: usize| if gap.is_empty() { 0.0 } else { 1.0 + (level * gap.length()) as f64 };
    let claim_lines = |count: usize| {
        let lines = if count == 0 { 0.0 } else { count as f64 * line(level + 1) + line(level) };
        limits.claim_number(lines)
    };
    match value {
        Value::Undefined => Ok(()),
        Value::Text(text) => limits.claim(text.length()),
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            let mut text = JsString::new();
            append(&mut text, value, JsStr::new(""), 0);
            limits.claim(text.byte_len())
        }
        Value::Array(array) => {
            limits.claim(array.items.len() + 1)?;
            claim_lines(array.items.len())?;
            array.items.iter().try_for_each(|item| claim(limits, item, gap, level + 1))
        }
        _ => {
            let members = value.members();
            limits.claim(2)?;
            claim_lines(members.iter().filter(|(_, member)| !member.is_undefined()).count())?;
            members.iter().try_for_each(|(_, member)| claim(limits, member, gap, level + 1))
        }
    }
}
