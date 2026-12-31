//! Writes texts in the style they had, or else in the simplest one that reads back as the same text.

use std::sync::LazyLock;

use jsjson::JsStr;
use regex::{Captures, Regex};

use crate::comment;
use crate::node::Style;
use crate::printer::{Context, INDENT_STEP, Printed};
use crate::scalar;

/// The least length of a double-quoted text that has real line breaks, in UTF-16 code units with its quotes and
/// escapes.
const MULTI_LINE_MIN: usize = 40;

const BLANKS: [char; 2] = [' ', '\t'];

/// Writes the text of a scalar. `comment` is the one behind it, which a block scalar has in its header.
pub(crate) fn print(value: &JsStr, style: Style, comment: &str, context: Context) -> Printed {
    // Only double quotes can write a lone surrogate or a control character.
    let Some(text) = value.to_str().filter(|text| !text.contains(is_escaped_only)) else {
        return double_quoted(value, context).into();
    };
    let is_on_one_line = context.is_simple_key || context.is_in_flow;
    match style {
        Style::DoubleQuoted => double_quoted(value, context).into(),
        Style::SingleQuoted => single_quoted(text, context).into(),
        Style::Literal | Style::Folded if is_on_one_line => quoted(text, context).into(),
        Style::Literal | Style::Folded => block(text, style, comment, context),
        Style::Plain | Style::Any => plain(text, style, comment, context),
    }
}

fn is_escaped_only(character: char) -> bool {
    matches!(character, '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f'..='\u{9f}')
}

fn plain(text: &str, style: Style, comment: &str, context: Context) -> Printed {
    static UNSAFE: LazyLock<Regex> = LazyLock::new(|| {
        js::ascii_pattern(concat!(
            r##"^[\n\t ,\[\]{}#&*!|>'"%@`]|^[?-]$|^[?-][ \t]"##,
            r"|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$",
        ))
    });
    let has_line_break = text.contains('\n');
    let is_unsafe = UNSAFE.is_match(text);
    let is_quoted = if context.is_simple_key || context.is_in_flow {
        is_unsafe
            || context.is_simple_key && has_line_break
            || context.is_in_flow && text.contains(['[', ']', '{', '}', ','])
    } else {
        is_unsafe && !has_line_break
    };
    // A key of the root would read as a directive or a document marker.
    let is_marker = context.is_simple_key && context.indent == INDENT_STEP && starts_with_marker(text);
    if is_quoted || is_marker {
        return quoted(text, context).into();
    }
    if !context.is_in_flow && has_line_break && (is_unsafe || style == Style::Any) {
        return block(text, style, comment, context);
    }
    let folded = after_line_breaks(text, &format!("\n{}", " ".repeat(context.indent)));
    if scalar::is_plain_text(&folded) { folded.into() } else { quoted(text, context).into() }
}

/// Whether a line of the text starts like a directive or a document marker.
fn starts_with_marker(text: &str) -> bool {
    comment::lines(text).any(|(line, _)| ["%", "---", "..."].iter().any(|marker| line.starts_with(marker)))
}

fn quoted(text: &str, context: Context) -> String {
    if text.contains('"') && !text.contains('\'') {
        single_quoted(text, context)
    } else {
        double_quoted(text.as_ref(), context)
    }
}

fn single_quoted(text: &str, context: Context) -> String {
    let has_blank_at_line_break = [" \n", "\t\n", "\n ", "\n\t"].iter().any(|blank| text.contains(blank));
    if has_blank_at_line_break || context.is_simple_key && text.contains('\n') {
        return double_quoted(text.as_ref(), context);
    }
    let line_start = format!("\n{}", " ".repeat(context.indent));
    format!("'{}'", after_line_breaks(&text.replace('\'', "''"), &line_start))
}

/// Writes the text with the escapes of JSON and the shorter ones YAML has. A long one has a real line break, doubled so
/// that it does not fold into a space, for each of its line breaks but the last.
fn double_quoted(value: &JsStr, context: Context) -> String {
    let is_multi_line =
        !context.is_simple_key && JsStr::new(&jsjson::stringify_string(value)).length() >= MULTI_LINE_MIN;
    let points: Vec<u32> = value.code_points().collect();
    let is = |index: usize, character: char| points.get(index) == Some(&character.into());
    let mut out = String::from('"');
    let mut index = 0;
    while let Some(point) = points.get(index) {
        index += 1;
        match char::from_u32(*point) {
            Some(' ') if is(index, '\n') => out.push_str(r"\ "),
            Some('\n') if is_multi_line && index < points.len() => {
                out.push_str("\n\n");
                while is(index, '\n') && index + 1 < points.len() {
                    out.push('\n');
                    index += 1;
                }
                comment::push_spaces(&mut out, context.indent);
                // A space before the next line break escapes itself.
                if is(index, ' ') && !is(index + 1, '\n') {
                    out.push('\\');
                }
            }
            Some('\n') => out.push_str(r"\n"),
            Some('"') => out.push_str(r#"\""#),
            Some('\\') => out.push_str(r"\\"),
            Some('\0') => out.push_str(r"\0"),
            Some('\x07') => out.push_str(r"\a"),
            Some('\x08') => out.push_str(r"\b"),
            Some('\t') => out.push_str(r"\t"),
            Some('\x0b') => out.push_str(r"\v"),
            Some('\x0c') => out.push_str(r"\f"),
            Some('\r') => out.push_str(r"\r"),
            Some('\x1b') => out.push_str(r"\e"),
            Some(control @ ..' ') => out.push_str(&format!(r"\x{:02x}", u32::from(control))),
            Some(character) => out.push(character),
            None => out.push_str(&format!(r"\u{point:04x}")),
        }
    }
    out.push('"');
    out
}

fn block(text: &str, style: Style, comment: &str, context: Context) -> Printed {
    if text.trim_end_matches(BLANKS).len() < text.len() && text.trim_end_matches(BLANKS).ends_with('\n') {
        return quoted(text, context).into();
    }
    let sign = if style == Style::Folded { '>' } else { '|' };
    if text.is_empty() {
        return format!("{sign}\n").into();
    }
    let indent = " ".repeat(context.indent);
    let body = text.trim_end_matches(['\n', '\t', ' ']);
    let end = &text[body.len()..];
    let keeps_line_breaks = end.contains('\n') && (body.is_empty() || end.find('\n') != Some(end.len() - 1));
    let first = body.len() - body.trim_start_matches([' ', '\n']).len();
    let start = body[..first].rfind('\n').map_or("", |line_break| &body[..=line_break]);
    let mut out = String::from(sign);
    if body[..first].contains(' ') {
        // Without a number the first line's own spaces would count as indentation.
        out.push_str(&INDENT_STEP.to_string());
    }
    if keeps_line_breaks {
        out.push('+');
    } else if !end.contains('\n') {
        out.push('-');
    }
    if !comment.is_empty() {
        out.push(' ');
        out.push_str(&comment::print(&on_one_line(comment)));
    }
    let content = &body[start.len()..];
    let content = if style == Style::Folded { unfolded(content) } else { content.into() };
    out.push('\n');
    out.push_str(&indent);
    out.push_str(&after_line_breaks(start, &indent));
    out.push_str(&after_line_breaks(&content, &indent));
    out.push_str(&between_line_breaks(end.strip_suffix('\n').unwrap_or(end), &indent));
    Printed { text: out, has_comment: !comment.is_empty(), keeps_line_breaks }
}

static LINE_BREAKS: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"\n+"));

/// The text with something behind each run of line breaks.
fn after_line_breaks(text: &str, added: &str) -> String {
    LINE_BREAKS.replace_all(text, |run: &Captures| format!("{}{added}", &run[0])).into()
}

/// The text with something behind each run of line breaks it does not end with.
fn between_line_breaks(text: &str, added: &str) -> String {
    let body = text.trim_end_matches('\n');
    after_line_breaks(body, added) + &text[body.len()..]
}

/// A comment of several lines as one.
fn on_one_line(comment: &str) -> String {
    static LINE_ENDS: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r" ?[\r\n]+"));
    LINE_ENDS.replace_all(comment, " ").into()
}

/// The text with its line breaks doubled, so that folding gives it back. Lines that start with white space are not
/// folded, so theirs stay single.
fn unfolded(text: &str) -> String {
    static INDENTED: LazyLock<Regex> = LazyLock::new(|| {
        let line = format!(r"(?:^|\n)(?P<line>[\t ]{}*)", js::DOT);
        js::ascii_pattern(&(line + r"(?:(?P<blank>[\n\t ]*)\n(?P<next>[^\n\t ]|$))?"))
    });
    let doubled = LINE_BREAKS.replace_all(text, |run: &Captures| format!("\n{}", &run[0]));
    INDENTED.replace_all(&doubled, "${line}${blank}${next}").into()
}
