//! The filters of texts. Each claims the text it reads.

use std::collections::HashSet;

use jsjson::{JsStr, JsString, from_utf16, is_space};

use super::{Outcome, argument, claimed_text};
use crate::evaluate::Context;
use crate::units::{self, Find};
use crate::value::{self, RenderError, Value};

pub fn escape(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let entities = [("&", "&amp;"), ("<", "&lt;"), (">", "&gt;"), ("\"", "&#34;"), ("'", "&#39;")];
    Ok(units::replace_each(&text, &entities).into())
}

/// Escapes what is not escaped yet.
pub fn escape_once(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let entities = [("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&#34;", "\""), ("&#39;", "'")];
    escape(context, units::replace_each(&text, &entities).into(), &[])
}

pub fn newline_to_br(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    Ok(units::replace_each(&text, &[("\r\n", "<br />\n"), ("\n", "<br />\n")]).into())
}

pub fn strip_newlines(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    Ok(units::replace_each(&text, &[("\r\n", ""), ("\n", "")]).into())
}

/// Removes scripts, styles, comments and tags. What a block without its end holds stays.
pub fn strip_html(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let mut blocks = vec![("<script", "</script>"), ("<style", "</style>"), ("<!--", "-->"), ("<", ">")];
    let mut out = JsString::new();
    let mut rest: &JsStr = &text;
    while let Some(start) = rest.find("<") {
        out.push_str(rest.slice_bytes(0, start));
        rest = rest.slice_bytes(start, rest.byte_len());
        let mut end = None;
        blocks.retain(|(opener, closer)| {
            if end.is_some() || !rest.starts_with(opener) {
                return true;
            }
            let content = rest.slice_bytes(opener.len(), rest.byte_len());
            end = content.find(closer).map(|at| opener.len() + at + closer.len());
            // An end that is not found once is not in what follows either.
            end.is_some()
        });
        let Some(end) = end else { break };
        rest = rest.slice_bytes(end, rest.byte_len());
    }
    out.push_str(rest);
    Ok(out.into())
}

/// Joins the value and the one argument the filter takes.
pub fn append(context: &mut Context<'_>, value: &Value, arguments: &[Value], before: bool) -> Outcome {
    let [other] = arguments else { return Err(RenderError) };
    let (text, other) = (claimed_text(context, value)?, claimed_text(context, other)?);
    let (first, second) = if before { (other, text) } else { (text, other) };
    let mut out = JsString::clone(&first);
    out.push_str(&**second);
    Ok(out.into())
}

/// The ends of a text a filter strips.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    Start,
    End,
    Both,
}

/// Strips white space, or the characters of the argument, from the ends of a text.
pub fn strip(context: &mut Context<'_>, value: &Value, arguments: &[Value], ends: Ends) -> Outcome {
    let text = claimed_text(context, value)?;
    let set = argument(arguments, 0);
    if !set.is_truthy() {
        return Ok(match ends {
            Ends::Start => units::joined(text.trim_start()),
            Ends::End => units::joined(text.trim_end()),
            Ends::Both => text.trim().to_owned(),
        }
        .into());
    }
    let set = set.written().to_utf16();
    let stripped: HashSet<&[u16]> = units::characters(&set).into_iter().collect();
    context.limits.claim(if ends == Ends::Both { stripped.len() } else { set.len() })?;
    let units = text.to_utf16();
    let characters = units::characters(&units);
    let mut kept = &characters[..];
    if ends != Ends::End {
        while let [first, rest @ ..] = kept
            && stripped.contains(first)
        {
            kept = rest;
        }
    }
    if ends != Ends::Start {
        while let [rest @ .., last] = kept
            && stripped.contains(last)
        {
            kept = rest;
        }
    }
    Ok(from_utf16(&kept.concat()).into())
}

pub fn downcase(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    Ok(units::lower(&claimed_text(context, &value)?).into())
}

pub fn upcase(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    Ok(units::upper(&claimed_text(context, &value)?).into())
}

pub fn capitalize(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let units = claimed_text(context, &value)?.to_utf16();
    let (first, rest) = units.split_at(units.len().min(1));
    let mut out = units::upper(&from_utf16(first));
    out.push_str(units::lower(&from_utf16(rest)));
    Ok(out.into())
}

pub fn remove(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let pattern = claimed_text(context, argument(arguments, 0))?;
    let mut out = JsString::new();
    for part in units::split(&text, &pattern) {
        out.push_str(part);
    }
    Ok(out.into())
}

pub fn replace(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let text = value.written();
    let (pattern, with) = (argument(arguments, 0).written(), argument(arguments, 1).written());
    let parts = units::split(&text, &pattern);
    let growth = with.length() as f64 - pattern.length() as f64;
    context.limits.claim_number(text.length() as f64 + (parts.len() as f64 - 1.0) * growth)?;
    let mut out = JsString::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            out.push_str(&**with);
        }
        out.push_str(part);
    }
    Ok(out.into())
}

pub fn remove_first(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    replace_one(context, &value, argument(arguments, 0), &Value::Undefined, units::find)
}

pub fn remove_last(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    replace_one(context, &value, argument(arguments, 0), &Value::Undefined, units::find_last)
}

pub fn replace_first(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    replace_one(context, &value, argument(arguments, 0), argument(arguments, 1), units::find)
}

pub fn replace_last(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    replace_one(context, &value, argument(arguments, 0), argument(arguments, 1), units::find_last)
}

/// Replaces the one occurrence that `find` finds.
fn replace_one(context: &Context<'_>, value: &Value, pattern: &Value, with: &Value, find: Find) -> Outcome {
    let text = claimed_text(context, value)?;
    let (pattern, with) = (claimed_text(context, pattern)?, claimed_text(context, with)?);
    Ok(units::replace_one(&text, &pattern, &with, find).into())
}

/// The parts between a separator, without the empty ones at the end.
pub fn split(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let mut parts = units::split(&text, &argument(arguments, 0).written());
    while parts.pop_if(|part| part.is_empty()).is_some() {}
    Value::array(parts.into_iter().map(Value::from).collect())
}

pub fn squish(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    Ok(units::replace_spaces(&text, " ").trim().to_owned().into())
}

pub fn normalize_whitespace(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    Ok(units::replace_spaces(&text, " ").into())
}

/// The text cut to a number of code points, 50 unless it is given, that the ellipsis counts to. A value that is no
/// longer stays as it is.
pub fn truncate(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let length = argument(arguments, 0).defined().cloned().unwrap_or_else(|| 50.0.into());
    let ellipsis = argument(arguments, 1).defined().map_or_else(|| "...".into(), Value::clone);
    let units = claimed_text(context, &value)?.to_utf16();
    let ellipsis = claimed_text(context, &ellipsis)?.to_utf16();
    let characters = units::characters(&units);
    if characters.len() <= units::count(length.to_number()) {
        return Ok(value);
    }
    let kept = length.to_number() - units::characters(&ellipsis).len() as f64;
    let kept = characters.iter().take(units::count(kept)).copied().collect::<Vec<_>>().concat();
    let mut out = from_utf16(&kept);
    out.push_str(from_utf16(&ellipsis));
    Ok(out.into())
}

/// The text cut to a number of words, 15 unless it is given.
pub fn truncate_words(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let mut count = argument(arguments, 0).defined().cloned().unwrap_or_else(|| 15.0.into());
    let ellipsis = argument(arguments, 1).defined().map_or_else(|| "...".into(), Value::clone);
    let text = claimed_text(context, &value)?;
    let ellipsis = claimed_text(context, &ellipsis)?;
    if count.is_at_most(&0.0.into()) {
        count = 1.0.into();
    }
    let units = text.trim_start().to_utf16();
    let words: Vec<Value> = units::split_spaces(&units).into_iter().map(|word| from_utf16(word).into()).collect();
    let mut out = value::join(value::slice(&words, &Value::Undefined, &count), JsStr::new(" "));
    if Value::from(words.len()).is_at_least(&count) {
        out.push_str(&**ellipsis);
    }
    Ok(out.into())
}

/// Counts the words between white space. The mode `cjk`, and `auto` for a text with any, count each Chinese,
/// Japanese or Korean character as a word of its own.
pub fn number_of_words(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(0.0.into());
    }
    let mode = argument(arguments, 0);
    let (characters, runs) = count_cjk(text);
    if mode.is_text("cjk") || mode.is_text("auto") && characters > 0 {
        return Ok((characters + runs).into());
    }
    Ok(units::split_spaces(&text.to_utf16()).len().into())
}

/// Counts the CJK characters, and the runs of others that are no white space.
fn count_cjk(text: &JsStr) -> (usize, usize) {
    let (mut characters, mut runs, mut in_run) = (0, 0, false);
    for point in text.code_points() {
        let cjk = matches!(
            point,
            0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
        );
        let other = !cjk && !is_space(point);
        characters += usize::from(cjk);
        runs += usize::from(other && !in_run);
        in_run = other;
    }
    (characters, runs)
}
