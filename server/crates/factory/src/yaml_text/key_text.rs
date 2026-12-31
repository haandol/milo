//! The name a collection gives an object when it is a mapping's key: the collection written in flow style, as the
//! recorded reader's stringifier writes YAML.

use std::sync::LazyLock;

use jsjson::{JsStr, JsString, format_number};
use regex::Regex;
use yaml::{Content, Node, NodeId, ScalarStyle};

use super::scalar::Notation;
use super::source::Source;
use crate::number::to_digits;
use crate::values::Js;

impl Source<'_> {
    /// The text of a node that is a key. The properties of a collection itself are not written, those of the nodes
    /// inside it are.
    pub(super) fn key_text(&self, id: NodeId) -> JsString {
        let mut text = JsString::new();
        let is_collection = matches!(self.content(id), Content::Mapping { .. } | Content::Sequence { .. });
        if !is_collection {
            self.write_properties(id, &mut text);
        }
        self.write_content(id, false, &mut text);
        text
    }

    fn write_node(&self, id: NodeId, is_key: bool, out: &mut JsString) {
        self.write_properties(id, out);
        self.write_content(id, is_key, out);
    }

    fn write_properties(&self, id: NodeId, out: &mut JsString) {
        let node = self.node(id);
        if let Some(anchor) = &node.anchor {
            out.push_str("&");
            out.push_str(self.marks.reveal(anchor));
            out.push_str(" ");
        }
        if let Some(tag) = self.tag(node).filter(|tag| *tag != "!") {
            out.push_str(tag);
            out.push_str(" ");
        }
    }

    fn write_content(&self, id: NodeId, is_key: bool, out: &mut JsString) {
        let node = self.node(id);
        match &node.content {
            Content::Alias { name, .. } => {
                out.push_str("*");
                out.push_str(self.marks.reveal(name));
            }
            Content::Scalar { value, style } => self.write_scalar(node, value, *style, is_key, out),
            Content::Sequence { items, .. } if items.is_empty() => out.push_str("[]"),
            Content::Sequence { items, .. } => {
                for (index, &item) in items.iter().enumerate() {
                    out.push_str(if index == 0 { "[ " } else { ", " });
                    self.write_node(item, false, out);
                }
                out.push_str(" ]");
            }
            Content::Mapping { pairs, .. } if pairs.is_empty() => out.push_str("{}"),
            Content::Mapping { pairs, .. } => {
                for (index, &(key, value)) in pairs.iter().enumerate() {
                    out.push_str(if index == 0 { "{ " } else { ", " });
                    self.write_node(key, true, out);
                    if !self.is_left_empty(self.node(value)) {
                        out.push_str(": ");
                        self.write_node(value, false, out);
                    } else if self.has_colon_between(self.node(key), self.node(value)) {
                        // A value left empty; without a colon the pair is its key alone.
                        out.push_str(":");
                    }
                }
                out.push_str(" }");
            }
        }
    }

    /// Whether the text between a key and its empty value holds the colon of the value.
    fn has_colon_between(&self, key: &Node, value: &Node) -> bool {
        let key_length = match &key.content {
            Content::Scalar { value, .. } => value.chars().count(),
            Content::Alias { name, .. } => name.chars().count(),
            Content::Sequence { .. } | Content::Mapping { .. } => 0,
        };
        let line = self.lines.get(key.line - 1).filter(|_| key.line == value.line);
        let between = line.and_then(|line| line.get(key.column - 1 + key_length..value.column - 1));
        between.is_none_or(|between| between.contains(&':'))
    }

    fn write_scalar(&self, node: &Node, value: &str, style: ScalarStyle, is_key: bool, out: &mut JsString) {
        let text = self.marks.reveal(value);
        match self.scalar(node) {
            Ok(Js::Bool(value)) => out.push_str(value.to_string()),
            Ok(Js::Number(number)) => out.push_str(number_text(number, &text)),
            Ok(Js::String(text)) => write_string(&text, style, is_key, out),
            // A null keeps its spelling, and so does what no core type holds.
            _ => out.push_str(text),
        }
    }
}

/// Writes a number in the notation it has in the text: hexadecimal and octal digits, an exponent, the trailing zeros of a
/// fraction.
fn number_text(number: f64, written: &JsStr) -> String {
    if number.is_nan() {
        return ".nan".to_owned();
    }
    if number.is_infinite() {
        return if number > 0.0 { ".inf" } else { "-.inf" }.to_owned();
    }
    match Notation::of(written) {
        Some(Notation::Hexadecimal(_)) => format!("0x{}", to_digits(number, 16)),
        Some(Notation::Octal(_)) => format!("0o{}", to_digits(number, 8)),
        _ if number == 0.0 && number.is_sign_negative() => "-0".to_owned(),
        Some(Notation::Exponent(_)) => {
            // `number.toExponential()`: the shortest digits, and an exponent that always has its sign.
            let text = format!("{number:e}");
            if text.contains("e-") { text } else { text.replace('e', "e+") }
        }
        Some(Notation::Fraction(_)) if written.ends_with("0") => {
            let decimals = |text: &str| text.split_once('.').map_or(0, |(_, decimals)| decimals.len());
            let mut text = format_number(number);
            let missing = decimals(&written.lossy()).saturating_sub(decimals(&text));
            if missing > 0 && !text.contains('.') {
                text.push('.');
            }
            text + &"0".repeat(missing)
        }
        _ => format_number(number),
    }
}

/// Writes a string in the quotes it has, or in quotes when it would read as something else without.
fn write_string(text: &JsStr, style: ScalarStyle, is_key: bool, out: &mut JsString) {
    /// What a plain scalar in a flow collection cannot hold, or not there.
    static NOT_PLAIN: LazyLock<Regex> = LazyLock::new(|| {
        js::ascii_pattern(concat!(
            r#"[\[\]{},]|^[\n\t #&*!|>'"%@`]|^[?-](?:[ \t]|$)"#,
            r"|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$",
        ))
    });
    let is_multiline_key = is_key && text.contains("\n");
    let may_be_plain =
        || !is_multiline_key && Notation::of(text).is_none() && !NOT_PLAIN.is_match(&text.well_formed());
    match style {
        ScalarStyle::Plain if may_be_plain() => out.push_str(text),
        ScalarStyle::SingleQuoted if !is_multiline_key => write_single_quoted(text, out),
        ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => write_double_quoted(text, out),
        ScalarStyle::Plain | ScalarStyle::Literal | ScalarStyle::Folded => {
            if text.contains("\"") && !text.contains("'") {
                write_single_quoted(text, out);
            } else {
                write_double_quoted(text, out);
            }
        }
    }
}

fn write_single_quoted(text: &JsStr, out: &mut JsString) {
    out.push_str("'");
    let mut rest = text;
    while let Some(at) = rest.find("'") {
        out.push_str(rest.slice_bytes(0, at + 1));
        out.push_str("'");
        rest = rest.slice_bytes(at + 1, rest.byte_len());
    }
    out.push_str(rest);
    out.push_str("'");
}

/// Writes a string as JSON does, with YAML's short escapes for controls.
fn write_double_quoted(text: &JsStr, out: &mut JsString) {
    out.push_str("\"");
    for point in text.code_points() {
        let short = match point {
            0x00 => "0",
            0x07 => "a",
            0x08 => "b",
            0x09 => "t",
            0x0A => "n",
            0x0B => "v",
            0x0C => "f",
            0x0D => "r",
            0x1B => "e",
            0x22 => "\"",
            0x5C => "\\",
            _ => "",
        };
        if !short.is_empty() {
            out.push_str("\\");
            out.push_str(short);
        } else if point < 0x20 {
            out.push_str(format!(r"\x{point:02x}"));
        } else if (0xD800..=0xDFFF).contains(&point) {
            out.push_str(format!(r"\u{point:04x}"));
        } else {
            out.push_code_point(point);
        }
    }
    out.push_str("\"");
}
