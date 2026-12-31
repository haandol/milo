//! What a scalar means and how it is written, by YAML 1.2's core schema.

use std::sync::LazyLock;

use jsjson::JsString;
use regex::Regex;

use crate::Unsupported;
use crate::node::{Notation, Scalar, Style};
use crate::number;

const BLANKS: [char; 2] = [' ', '\t'];

/// The rest of a text behind the line break it starts with.
fn after_line_break(text: &str) -> Option<&str> {
    text.strip_prefix('\n').or_else(|| text.strip_prefix("\r\n"))
}

/// A plain scalar, as it stands in the text.
pub(crate) fn plain(source: &str) -> Result<Scalar, Unsupported> {
    if source.starts_with(['\t', ',', '%', '|', '>', '@', '`']) {
        return Err(Unsupported);
    }
    Ok(resolved(fold_lines(source)))
}

/// Whether a plain scalar of the text is that text, not a null, a boolean or a number.
pub(crate) fn is_plain_text(text: &str) -> bool {
    matches!(resolved(text.into()), Scalar::Text { .. })
}

fn resolved(text: String) -> Scalar {
    let number = |value, notation| Scalar::Number { value, notation };
    let decimal = |value| number(value, Notation::Decimal { fraction_digits: 0 });
    let radix = |prefix, bits| text.strip_prefix(prefix).and_then(|digits| number::from_digits(digits, bits));
    match text.as_str() {
        "" | "~" | "null" | "Null" | "NULL" | "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => {
            return Scalar::Word(text);
        }
        ".nan" | ".NaN" | ".NAN" => return decimal(f64::NAN),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return decimal(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => return decimal(f64::NEG_INFINITY),
        _ => {}
    }
    if let Some(value) = radix("0o", 3) {
        return number(value, Notation::Octal);
    }
    if let Some(value) = radix("0x", 4) {
        return number(value, Notation::Hexadecimal);
    }
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        js::ascii_pattern(
            r"^[-+]?(?:[0-9]+(?:\.(?P<fraction>[0-9]*))?|\.(?P<only>[0-9]+))(?P<exponent>[eE][-+]?[0-9]+)?$",
        )
    });
    let parsed = NUMBER.captures(&text).and_then(|parts| {
        let fraction = parts.name("fraction").or_else(|| parts.name("only")).map_or("", |digits| digits.as_str());
        let notation = match parts.name("exponent") {
            Some(_) => Notation::Exponent,
            None if fraction.ends_with('0') => Notation::Decimal { fraction_digits: fraction.len() },
            None => Notation::Decimal { fraction_digits: 0 },
        };
        Some(number(text.parse().ok()?, notation))
    });
    parsed.unwrap_or_else(|| Scalar::Text { value: text.into(), style: Style::Plain })
}

pub(crate) fn single_quoted(source: &str) -> Result<Scalar, Unsupported> {
    let quoted = source.strip_prefix('\'').and_then(|text| text.strip_suffix('\'')).ok_or(Unsupported)?;
    let value = fold_lines(quoted).replace("''", "'");
    Ok(Scalar::Text { value: value.into(), style: Style::SingleQuoted })
}

/// Joins the lines of a plain or single-quoted scalar: a line break is a space, of several one is left out, and the
/// white space around them goes.
fn fold_lines(source: &str) -> String {
    let Some((first, rest)) = source.split_once('\n') else { return source.into() };
    let trim_end = |line| str::strip_suffix(line, '\r').unwrap_or(line).trim_end_matches(BLANKS);
    let mut folded = String::from(trim_end(first));
    let mut lines = rest.split('\n').peekable();
    let mut separator = " ";
    while let Some(line) = lines.next() {
        let line = line.trim_start_matches(BLANKS);
        if lines.peek().is_none() {
            folded.push_str(separator);
            folded.push_str(line);
            break;
        }
        let line = trim_end(line);
        if !line.is_empty() {
            folded.push_str(separator);
            folded.push_str(line);
            separator = " ";
        } else if separator == "\n" {
            folded.push('\n');
        } else {
            separator = "\n";
        }
    }
    folded
}

pub(crate) fn double_quoted(source: &str) -> Result<Scalar, Unsupported> {
    let quoted = source.strip_prefix('"').and_then(|text| text.strip_suffix('"')).ok_or(Unsupported)?;
    let mut value = JsString::new();
    let mut rest = quoted;
    while let Some(first) = rest.chars().next() {
        if let Some(mut after) = after_line_break(rest) {
            let mut empty_lines = 0;
            loop {
                after = after.trim_start_matches(BLANKS);
                let Some(next) = after_line_break(after) else { break };
                after = next;
                empty_lines += 1;
            }
            value.push_str(if empty_lines == 0 { " ".into() } else { "\n".repeat(empty_lines) });
            rest = after;
        } else if first == '\\' {
            rest = escaped(&rest[1..], &mut value)?;
        } else if BLANKS.contains(&first) {
            let after = rest.trim_start_matches(BLANKS);
            if after_line_break(after).is_none() {
                value.push_str(&rest[..rest.len() - after.len()]);
            }
            rest = after;
        } else {
            value.push_code_point(first.into());
            rest = &rest[first.len_utf8()..];
        }
    }
    Ok(Scalar::Text { value, style: Style::DoubleQuoted })
}

/// Appends what an escape means, given the text behind its backslash, and answers what follows it.
fn escaped<'s>(text: &'s str, value: &mut JsString) -> Result<&'s str, Unsupported> {
    if let Some(after) = after_line_break(text) {
        return Ok(after.trim_start_matches(BLANKS));
    }
    let code = text.chars().next().ok_or(Unsupported)?;
    let rest = &text[code.len_utf8()..];
    let digits = match code {
        'x' => 2,
        'u' => 4,
        'U' => 8,
        _ => 0,
    };
    if digits > 0 {
        let hex = rest.get(..digits).filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let point = hex.and_then(|hex| u32::from_str_radix(hex, 16).ok());
        value.push_code_point(point.filter(|point| *point <= 0x10FFFF).ok_or(Unsupported)?);
        return Ok(&rest[digits..]);
    }
    value.push_str(match code {
        '0' => "\0",
        'a' => "\x07",
        'b' => "\x08",
        'e' => "\x1b",
        'f' => "\x0c",
        'n' => "\n",
        'r' => "\r",
        't' | '\t' => "\t",
        'v' => "\x0b",
        'N' => "\u{85}",
        '_' => "\u{a0}",
        'L' => "\u{2028}",
        'P' => "\u{2029}",
        ' ' => " ",
        '"' => "\"",
        '/' => "/",
        '\\' => "\\",
        _ => return Err(Unsupported),
    });
    Ok(rest)
}

/// What a block scalar does with the line breaks at its end.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    One,
    None,
    /// All of them, with the empty lines.
    All,
}

struct Line<'s> {
    indent: usize,
    /// The whole line and the part behind its indentation.
    text: &'s str,
    content: &'s str,
}

impl<'s> Line<'s> {
    fn new(text: &'s str) -> Line<'s> {
        let content = text.trim_start_matches(' ');
        Line { indent: text.len() - content.len(), text, content }
    }

    fn is_empty(&self) -> bool {
        matches!(self.content, "" | "\r")
    }

    /// The spaces behind an indentation.
    fn spaces_from(&self, indent: usize) -> &'s str {
        self.text[..self.indent].get(indent..).unwrap_or_default()
    }
}

/// A block scalar with the indentation of the collection it is in.
pub(crate) fn block(header: &str, text: &str, parent_indent: usize) -> Result<Scalar, Unsupported> {
    let style = if header.starts_with('>') { Style::Folded } else { Style::Literal };
    let mut ending = Ending::One;
    let mut explicit_indent = 0;
    for option in header.chars().skip(1) {
        match option {
            '-' if ending == Ending::One => ending = Ending::None,
            '+' if ending == Ending::One => ending = Ending::All,
            '1'..='9' if explicit_indent == 0 => explicit_indent = option.to_digit(10).unwrap_or(0) as usize,
            _ => return Err(Unsupported),
        }
    }
    let lines: Vec<Line> = if text.is_empty() { Vec::new() } else { text.split('\n').map(Line::new).collect() };
    let value = block_text(&lines, style, ending, parent_indent, explicit_indent)?;
    Ok(Scalar::Text { value: value.into(), style })
}

fn block_text(
    lines: &[Line],
    style: Style,
    ending: Ending,
    parent_indent: usize,
    explicit_indent: usize,
) -> Result<String, Unsupported> {
    let Some(first) = lines.iter().position(|line| !line.is_empty()) else {
        let is_kept = ending == Ending::All && !lines.is_empty();
        return Ok(if is_kept { "\n".repeat(lines.len().saturating_sub(1).max(1)) } else { String::new() });
    };
    let least = parent_indent + explicit_indent;
    let indent = if explicit_indent == 0 { lines[first].indent } else { least };
    // The empty lines before the text do not stand further in than it.
    let deepest = lines[..first].iter().map(|line| line.indent).max().unwrap_or(0);
    let is_misplaced = lines[first].indent < least || explicit_indent == 0 && deepest > indent;
    if indent == 0 || is_misplaced {
        return Err(Unsupported);
    }
    // Empty lines at the end that stand further in than the text are part of it.
    let end = 1 + lines.iter().rposition(|line| !line.is_empty() || line.indent > indent).unwrap_or(first);
    let mut value = String::new();
    for line in &lines[..first] {
        value.push_str(line.spaces_from(indent));
        value.push('\n');
    }
    if style == Style::Folded {
        fold_block(&lines[first..end], indent, &mut value)?;
    } else {
        for (index, line) in lines[first..end].iter().enumerate() {
            if index > 0 {
                value.push('\n');
            }
            value.push_str(line.spaces_from(indent));
            value.push_str(content_of(line, indent)?);
        }
    }
    match ending {
        Ending::None => {}
        Ending::One => value.push('\n'),
        Ending::All => {
            for line in &lines[end..] {
                value.push('\n');
                value.push_str(line.spaces_from(indent));
            }
            if !value.ends_with('\n') {
                value.push('\n');
            }
        }
    }
    Ok(value)
}

/// The content of a line of a block scalar; refused when the line stands less far in than the text.
fn content_of<'s>(line: &Line<'s>, indent: usize) -> Result<&'s str, Unsupported> {
    let content = line.content.strip_suffix('\r').unwrap_or(line.content);
    if content.is_empty() || line.indent >= indent { Ok(content) } else { Err(Unsupported) }
}

/// Joins the lines of a folded scalar with spaces, but for those that stand further in and those beside an empty line.
fn fold_block(lines: &[Line], indent: usize, value: &mut String) -> Result<(), Unsupported> {
    let mut separator = "";
    let mut is_after_indented = false;
    for line in lines {
        let content = content_of(line, indent)?;
        if line.indent > indent || content.starts_with('\t') {
            separator = match separator {
                " " => "\n",
                "\n" if !is_after_indented => "\n\n",
                other => other,
            };
            value.push_str(separator);
            value.push_str(line.spaces_from(indent));
            value.push_str(content);
            separator = "\n";
            is_after_indented = true;
        } else if !content.is_empty() {
            value.push_str(separator);
            value.push_str(content);
            separator = " ";
            is_after_indented = false;
        } else if separator == "\n" {
            value.push('\n');
        } else {
            separator = "\n";
        }
    }
    Ok(())
}
