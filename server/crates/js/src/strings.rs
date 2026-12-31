use std::cmp::Ordering;
use std::sync::LazyLock;

use icu_collator::options::CollatorOptions;
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use jsjson::{JsStr, JsString, from_utf16};

/// Orders strings as JavaScript's default sort and `<` do: by UTF-16 code units.
pub fn compare_utf16(a: impl AsRef<JsStr>, b: impl AsRef<JsStr>) -> Ordering {
    fn units(text: &JsStr) -> impl Iterator<Item = u32> + '_ {
        text.code_points().flat_map(|point| {
            let (first, second) = if point >= 0x10000 {
                (0xD800 + ((point - 0x10000) >> 10), Some(0xDC00 + ((point - 0x10000) & 0x3FF)))
            } else {
                (point, None)
            };
            std::iter::once(first).chain(second)
        })
    }
    units(a.as_ref()).cmp(units(b.as_ref()))
}

/// Sorts strings as JavaScript's default sort does: stably, by UTF-16 code units.
pub fn sort_utf16<T: AsRef<JsStr>>(values: &mut [T]) {
    values.sort_by(|a, b| compare_utf16(a, b));
}

/// Whether `a < b` in JavaScript, reading them as [`JsStr::decoded_length`] does: each byte of a lone surrogate is
/// one U+FFFD.
pub fn decoded_less(a: impl AsRef<JsStr>, b: impl AsRef<JsStr>) -> bool {
    compare_utf16(a.as_ref().lossy(), b.as_ref().lossy()).is_lt()
}

/// `text.slice(start, end)` in UTF-16 code units for a start and end clamped to the string; a pair the cut splits
/// leaves its half as a lone surrogate.
pub fn slice_utf16(text: impl AsRef<JsStr>, start: usize, end: usize) -> JsString {
    let text = text.as_ref();
    if start == 0 && text.byte_len() <= end {
        return text.to_owned();
    }
    let units = text.to_utf16();
    let end = end.min(units.len());
    if start >= end {
        return JsString::new();
    }
    if start == 0 && end == units.len() {
        return text.to_owned();
    }
    from_utf16(&units[start..end])
}

/// `text.slice(0, length)`: the first UTF-16 code units, which may end in half a surrogate pair.
pub fn prefix_utf16(text: impl AsRef<JsStr>, length: usize) -> JsString {
    slice_utf16(text, 0, length)
}

/// The Unicode root collation, which is what JavaScript's `localeCompare` uses with no locale: punctuation and
/// symbols are not ignored, and the two cases of a letter differ only at the tertiary level, lowercase first.
static ROOT: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
    CollatorBorrowed::try_new(CollatorPreferences::default(), CollatorOptions::default())
        .expect("the root collation is compiled in")
});

/// Compares two strings as JavaScript's `localeCompare` does without a locale.
pub fn locale_compare(a: impl AsRef<JsStr>, b: impl AsRef<JsStr>) -> Ordering {
    ROOT.compare_utf8(a.as_ref().as_bytes(), b.as_ref().as_bytes())
}

/// `String#toLowerCase`: the Unicode default lowercase mapping with the final sigma rule, independent of any
/// locale.
pub fn to_lower_case(text: &str) -> String {
    text.to_lowercase()
}

/// [`to_lower_case`] of a JavaScript string, whose lone surrogates stay.
pub fn to_lower_case_js(text: &JsStr) -> JsString {
    if let Some(text) = text.to_str() {
        return text.to_lowercase().into();
    }
    // U+FFFD, like a surrogate, is neither cased nor skipped by the final sigma rule and is its own lowercase, so
    // it holds each surrogate's place.
    let mut held = text.code_points().filter(|point| matches!(point, 0xD800..=0xDFFF | 0xFFFD));
    let mut out = JsString::new();
    for character in text.well_formed().to_lowercase().chars() {
        let point = match character {
            char::REPLACEMENT_CHARACTER => held.next().unwrap_or(0xFFFD),
            _ => u32::from(character),
        };
        out.push_code_point(point);
    }
    out
}

/// The bytes as UTF-8 text, with one U+FFFD for each run of bytes that are none.
pub fn valid_utf8(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.into();
    }
    let mut out = String::with_capacity(bytes.len());
    let mut broken = false;
    for chunk in bytes.utf8_chunks() {
        if !chunk.valid().is_empty() {
            out.push_str(chunk.valid());
            broken = false;
        }
        if !chunk.invalid().is_empty() && !broken {
            out.push(char::REPLACEMENT_CHARACTER);
            broken = true;
        }
    }
    out.into()
}
