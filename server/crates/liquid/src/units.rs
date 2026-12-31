//! Texts by their UTF-16 code units, as JavaScript searches, splits and cuts them.

use std::slice;

use jsjson::{JsStr, JsString, from_utf16, is_space};

/// Finds one occurrence of the second units in the first.
pub type Find = fn(&[u16], &[u16]) -> Option<usize>;

/// `String#indexOf` over code units.
pub fn find(units: &[u16], pattern: &[u16]) -> Option<usize> {
    Search::of(pattern.to_vec()).end_in(units.iter()).map(|end| end - pattern.len())
}

/// `String#lastIndexOf` over code units.
pub fn find_last(units: &[u16], pattern: &[u16]) -> Option<usize> {
    let backwards = Search::of(pattern.iter().rev().copied().collect());
    backwards.end_in(units.iter().rev()).map(|end| units.len() - end)
}

/// The search of Knuth, Morris and Pratt: it reads each unit once, however often a pattern is almost there.
struct Search {
    pattern: Vec<u16>,
    /// For each start of the pattern, how long the longest shorter start is that it ends with.
    borders: Vec<usize>,
}

impl Search {
    fn of(pattern: Vec<u16>) -> Search {
        let mut search = Search { borders: Vec::with_capacity(pattern.len()), pattern };
        let mut border = 0;
        for (index, unit) in search.pattern.iter().enumerate() {
            if index > 0 {
                border = search.after(border, *unit);
            }
            search.borders.push(border);
        }
        search
    }

    /// How much of the pattern is found once this unit follows a part of it that is.
    fn after(&self, mut found: usize, unit: u16) -> usize {
        while self.pattern[found] != unit {
            if found == 0 {
                return 0;
            }
            found = self.borders[found - 1];
        }
        found + 1
    }

    /// How many units there are up to the end of the first occurrence.
    fn end_in<'u>(&self, units: impl Iterator<Item = &'u u16>) -> Option<usize> {
        if self.pattern.is_empty() {
            return Some(0);
        }
        let mut found = 0;
        for (index, unit) in units.enumerate() {
            found = self.after(found, *unit);
            if found == self.pattern.len() {
                return Some(index + 1);
            }
        }
        None
    }
}

/// `String#split` with a text: an empty one splits into code units.
pub fn split(text: &JsStr, separator: &JsStr) -> Vec<JsString> {
    let (units, separator) = (text.to_utf16(), separator.to_utf16());
    if separator.is_empty() {
        return units.iter().map(|unit| from_utf16(slice::from_ref(unit))).collect();
    }
    let length = separator.len();
    let search = Search::of(separator);
    let mut parts = Vec::new();
    let mut rest = &units[..];
    while let Some(end) = search.end_in(rest.iter()) {
        parts.push(from_utf16(&rest[..end - length]));
        rest = &rest[end..];
    }
    parts.push(from_utf16(rest));
    parts
}

/// Replaces the one occurrence of a pattern that `find` finds.
pub fn replace_one(text: &JsStr, pattern: &JsStr, with: &JsStr, find: Find) -> JsString {
    let (units, pattern) = (text.to_utf16(), pattern.to_utf16());
    match find(&units, &pattern) {
        Some(at) => from_utf16(&[&units[..at], &with.to_utf16(), &units[at + pattern.len()..]].concat()),
        None => text.to_owned(),
    }
}

/// The code points of a text, each as its units; a lone surrogate is one.
pub fn characters(units: &[u16]) -> Vec<&[u16]> {
    let pair = |high: &u16, low: &u16| (0xD800..0xDC00).contains(high) && (0xDC00..0xE000).contains(low);
    units.chunk_by(|a, b| pair(a, b)).collect()
}

/// The parts between runs of white space, `split(/\s+/)`.
pub fn split_spaces(units: &[u16]) -> Vec<&[u16]> {
    let blank = |unit: &u16| is_space(u32::from(*unit));
    let mut parts = Vec::new();
    let mut rest = units;
    while let Some(end) = rest.iter().position(blank) {
        parts.push(&rest[..end]);
        let run = rest[end..].iter().take_while(|unit| blank(unit)).count();
        rest = &rest[end + run..];
    }
    parts.push(rest);
    parts
}

/// The text with each run of white space replaced.
pub fn replace_spaces(text: &JsStr, with: &str) -> JsString {
    let with: Vec<u16> = with.encode_utf16().collect();
    from_utf16(&split_spaces(&text.to_utf16()).join(&with[..]))
}

/// Replaces every occurrence of the first of each pair by the second, in one pass: where several could begin, the
/// one listed first does.
pub fn replace_each(text: &JsStr, pairs: &[(&str, &str)]) -> JsString {
    let bytes = text.as_bytes();
    let mut out = JsString::new();
    let (mut kept, mut at) = (0, 0);
    while at < bytes.len() {
        let Some((from, to)) = pairs.iter().find(|(from, _)| bytes[at..].starts_with(from.as_bytes())) else {
            at += 1;
            continue;
        };
        out.push_str(text.slice_bytes(kept, at));
        out.push_str(*to);
        at += from.len();
        kept = at;
    }
    out.push_str(text.slice_bytes(kept, bytes.len()));
    out
}

/// The text with the surrogates of a pair that a cut had parted together again.
pub fn joined(text: &JsStr) -> JsString {
    if text.has_lone_surrogate() { from_utf16(&text.to_utf16()) } else { text.to_owned() }
}

/// The same as [`joined`] for a text that is one's own.
pub fn whole(text: JsString) -> JsString {
    if text.has_lone_surrogate() { from_utf16(&text.to_utf16()) } else { text }
}

/// `String#toLowerCase`.
pub fn lower(text: &JsStr) -> JsString {
    js::to_lower_case_js(&joined(text))
}

/// `String#toUpperCase`.
pub fn upper(text: &JsStr) -> JsString {
    let mut out = JsString::new();
    for point in joined(text).code_points() {
        match char::from_u32(point) {
            Some(character) => out.extend(character.to_uppercase().map(u32::from)),
            None => out.push_code_point(point),
        }
    }
    out
}

/// How many of an endless sequence have an index below the bound.
pub fn count(bound: f64) -> usize {
    // NaN and what is below 0 become 0.
    bound.ceil() as usize
}

#[cfg(test)]
#[path = "units_tests.rs"]
mod units_tests;
