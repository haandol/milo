//! JavaScript strings as WTF-8.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;

/// A JavaScript string: UTF-8 that may also hold lone surrogates, each as its three-byte encoding. Every
/// constructor keeps that form, so no other invalid byte is ever in one.
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JsString(Vec<u8>);

/// A borrowed [`JsString`].
#[derive(PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct JsStr([u8]);

const REPLACEMENT: u32 = 0xFFFD;

fn surrogate(point: u32) -> bool {
    (0xD800..=0xDFFF).contains(&point)
}

impl JsStr {
    pub fn new(text: &str) -> &JsStr {
        JsStr::from_checked(text.as_bytes())
    }

    #[allow(unsafe_code)]
    fn from_checked(bytes: &[u8]) -> &JsStr {
        // SAFETY: JsStr is a transparent wrapper of [u8].
        unsafe { &*(bytes as *const [u8] as *const JsStr) }
    }

    /// The WTF-8 bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The length in WTF-8 bytes. JavaScript's own length is [`JsStr::length`].
    pub fn byte_len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The text when it holds no lone surrogate.
    pub fn to_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    /// The text with each byte of a lone surrogate as one U+FFFD (three for each lone surrogate). It is what a
    /// UTF-8 reader of the bytes sees.
    pub fn lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.0)
    }

    /// The text with each lone surrogate as one U+FFFD, as a conversion to a USVString (TextEncoder, URL) does.
    pub fn well_formed(&self) -> Cow<'_, str> {
        match std::str::from_utf8(&self.0) {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => Cow::Owned(
                self.code_points()
                    .map(|point| char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect(),
            ),
        }
    }

    /// Its code points in order, a lone surrogate as itself. Two surrogates held apart are two code points.
    pub fn code_points(&self) -> CodePoints<'_> {
        CodePoints { bytes: &self.0, at: 0 }
    }

    /// The string's UTF-16 code units, as JavaScript holds it.
    pub fn to_utf16(&self) -> Vec<u16> {
        let mut units = Vec::with_capacity(self.0.len());
        for point in self.code_points() {
            push_units(&mut units, point);
        }
        units
    }

    /// The string's length as JavaScript counts it, in UTF-16 code units.
    pub fn length(&self) -> usize {
        self.code_points().map(|point| if point >= 0x10000 { 2 } else { 1 }).sum()
    }

    /// The JavaScript length of the text as a UTF-8 reader sees it: each byte of a lone surrogate counts as one
    /// U+FFFD. [`JsStr::length`], which reads a lone surrogate as one code unit, differs only there.
    pub fn decoded_length(&self) -> usize {
        self.code_points()
            .map(|point| match point {
                _ if surrogate(point) => 3,
                0x10000.. => 2,
                _ => 1,
            })
            .sum()
    }

    /// The number of code points of a JavaScript string, a lone surrogate counting as one: the length zod's
    /// string bounds and `Array.from` count. A high and a low surrogate held apart form one pair, as they do once
    /// JavaScript joins them.
    pub fn code_point_count(&self) -> usize {
        let mut count = 0;
        let mut points = self.code_points().peekable();
        while let Some(point) = points.next() {
            count += 1;
            if (0xD800..=0xDBFF).contains(&point) {
                points.next_if(|low| (0xDC00..=0xDFFF).contains(low));
            }
        }
        count
    }

    /// Whether the string holds a lone surrogate, which UTF-8 cannot encode.
    pub fn has_lone_surrogate(&self) -> bool {
        std::str::from_utf8(&self.0).is_err()
    }

    /// Removes leading and trailing whitespace as `String#trim` does.
    pub fn trim(&self) -> &JsStr {
        self.trim_start().trim_end()
    }

    /// Removes leading whitespace as `String#trimStart` does.
    pub fn trim_start(&self) -> &JsStr {
        let mut points = self.code_points();
        let mut start = 0;
        while let Some(point) = points.next() {
            if !is_space(point) {
                break;
            }
            start = points.at;
        }
        JsStr::from_checked(&self.0[start..])
    }

    /// Removes trailing whitespace as `String#trimEnd` does.
    pub fn trim_end(&self) -> &JsStr {
        let mut end = 0;
        let mut points = self.code_points();
        while let Some(point) = points.next() {
            if !is_space(point) {
                end = points.at;
            }
        }
        JsStr::from_checked(&self.0[..end])
    }

    pub fn starts_with(&self, prefix: impl AsRef<JsStr>) -> bool {
        self.0.starts_with(&prefix.as_ref().0)
    }

    pub fn ends_with(&self, suffix: impl AsRef<JsStr>) -> bool {
        self.0.ends_with(&suffix.as_ref().0)
    }

    pub fn strip_prefix(&self, prefix: impl AsRef<JsStr>) -> Option<&JsStr> {
        self.0.strip_prefix(&prefix.as_ref().0).map(JsStr::from_checked)
    }

    pub fn strip_suffix(&self, suffix: impl AsRef<JsStr>) -> Option<&JsStr> {
        self.0.strip_suffix(&suffix.as_ref().0).map(JsStr::from_checked)
    }

    /// The byte offset of the first occurrence of `needle`.
    pub fn find(&self, needle: impl AsRef<JsStr>) -> Option<usize> {
        let needle = &needle.as_ref().0;
        if needle.is_empty() {
            return Some(0);
        }
        self.0.windows(needle.len()).position(|window| window == needle)
    }

    pub fn contains(&self, needle: impl AsRef<JsStr>) -> bool {
        self.find(needle).is_some()
    }

    /// The part between two byte offsets, which must fall between code points.
    pub fn slice_bytes(&self, start: usize, end: usize) -> &JsStr {
        let boundary = |at: usize| at == self.0.len() || self.0[at] & 0xC0 != 0x80;
        assert!(boundary(start) && boundary(end), "byte offsets inside a code point");
        JsStr::from_checked(&self.0[start..end])
    }
}

/// The code points of a [`JsStr`].
#[derive(Clone)]
pub struct CodePoints<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl CodePoints<'_> {
    /// The byte offset of the next code point.
    pub fn offset(&self) -> usize {
        self.at
    }
}

impl Iterator for CodePoints<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        let bytes = &self.bytes[self.at..];
        let first = *bytes.first()?;
        let tail = |index: usize| u32::from(bytes[index] & 0x3F);
        // The bytes are WTF-8 by construction, so the first byte alone tells the length.
        let (point, size) = match first {
            0..0x80 => (u32::from(first), 1),
            0x80..0xE0 => (u32::from(first & 0x1F) << 6 | tail(1), 2),
            0xE0..0xF0 => (u32::from(first & 0x0F) << 12 | tail(1) << 6 | tail(2), 3),
            _ => (u32::from(first & 0x07) << 18 | tail(1) << 12 | tail(2) << 6 | tail(3), 4),
        };
        self.at += size;
        Some(point)
    }
}

fn push_units(units: &mut Vec<u16>, point: u32) {
    if point >= 0x10000 {
        units.push((0xD800 + ((point - 0x10000) >> 10)) as u16);
        units.push((0xDC00 + ((point - 0x10000) & 0x3FF)) as u16);
    } else {
        units.push(point as u16);
    }
}

impl JsString {
    pub fn new() -> JsString {
        JsString::default()
    }

    pub fn push_str(&mut self, text: impl AsRef<JsStr>) {
        self.0.extend_from_slice(&text.as_ref().0);
    }

    /// Appends a code point, a lone surrogate as its three-byte encoding. A value that is no code point is
    /// U+FFFD.
    pub fn push_code_point(&mut self, point: u32) {
        if surrogate(point) {
            self.0.extend_from_slice(&[0xED, 0x80 | (point >> 6 & 0x3F) as u8, 0x80 | (point & 0x3F) as u8]);
            return;
        }
        let character = char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER);
        self.0.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
    }

    /// The text with each byte of a lone surrogate as one U+FFFD (see [`JsStr::lossy`]).
    pub fn into_lossy(self) -> String {
        String::from_utf8(self.0).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// The string of WTF-8 bytes; every byte that is part of no code point is one U+FFFD.
    pub fn from_wtf8(bytes: &[u8]) -> JsString {
        match std::str::from_utf8(bytes) {
            Ok(text) => JsString::from(text),
            Err(_) => {
                let mut out = JsString(Vec::with_capacity(bytes.len()));
                let mut at = 0;
                while at < bytes.len() {
                    let (point, size) = decode_point(bytes, at);
                    out.push_code_point(point);
                    at += size;
                }
                out
            }
        }
    }
}

/// Reads the code point at `at` as WTF-8; an invalid byte reads as U+FFFD of size 1.
fn decode_point(bytes: &[u8], at: usize) -> (u32, usize) {
    let rest = &bytes[at..];
    if rest.len() >= 3 && rest[0] == 0xED && (0xA0..=0xBF).contains(&rest[1]) && (0x80..=0xBF).contains(&rest[2]) {
        return (0xD000 | u32::from(rest[1] & 0x3F) << 6 | u32::from(rest[2] & 0x3F), 3);
    }
    let size = match rest[0] {
        0..0x80 => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return (REPLACEMENT, 1),
    };
    match rest.get(..size).and_then(|part| std::str::from_utf8(part).ok()).and_then(|text| text.chars().next()) {
        Some(character) => (u32::from(character), size),
        None => (REPLACEMENT, 1),
    }
}

/// The JavaScript string of the UTF-16 code units: pairs become their code point, a lone surrogate stays.
pub fn from_utf16(units: &[u16]) -> JsString {
    let mut out = JsString(Vec::with_capacity(units.len()));
    for unit in char::decode_utf16(units.iter().copied()) {
        match unit {
            Ok(character) => out.push_code_point(u32::from(character)),
            Err(error) => out.push_code_point(u32::from(error.unpaired_surrogate())),
        }
    }
    out
}

/// Decodes bytes as the WHATWG UTF-8 decoder does (`Buffer#toString`, `TextDecoder`): each maximal invalid
/// subsequence becomes one U+FFFD. A leading byte order mark is kept.
pub fn decode_utf8(data: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(data)
}

/// Whether the code point is white space or a line terminator to `String#trim` and a regular expression's `\s`.
pub fn is_space(point: u32) -> bool {
    matches!(
        point,
        0x09..=0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

impl Deref for JsString {
    type Target = JsStr;
    fn deref(&self) -> &JsStr {
        JsStr::from_checked(&self.0)
    }
}

impl Borrow<JsStr> for JsString {
    fn borrow(&self) -> &JsStr {
        self
    }
}

impl ToOwned for JsStr {
    type Owned = JsString;
    fn to_owned(&self) -> JsString {
        JsString(self.0.to_vec())
    }
}

impl AsRef<JsStr> for JsStr {
    fn as_ref(&self) -> &JsStr {
        self
    }
}

impl AsRef<JsStr> for JsString {
    fn as_ref(&self) -> &JsStr {
        self
    }
}

impl AsRef<JsStr> for str {
    fn as_ref(&self) -> &JsStr {
        JsStr::new(self)
    }
}

impl AsRef<JsStr> for String {
    fn as_ref(&self) -> &JsStr {
        JsStr::new(self)
    }
}

impl AsRef<JsStr> for Cow<'_, str> {
    fn as_ref(&self) -> &JsStr {
        JsStr::new(self)
    }
}

impl From<&str> for JsString {
    fn from(text: &str) -> JsString {
        JsString(text.as_bytes().to_vec())
    }
}

impl From<String> for JsString {
    fn from(text: String) -> JsString {
        JsString(text.into_bytes())
    }
}

impl From<&String> for JsString {
    fn from(text: &String) -> JsString {
        JsString::from(text.as_str())
    }
}

impl From<Cow<'_, str>> for JsString {
    fn from(text: Cow<'_, str>) -> JsString {
        JsString::from(text.into_owned())
    }
}

impl From<&JsStr> for JsString {
    fn from(text: &JsStr) -> JsString {
        text.to_owned()
    }
}

impl PartialEq<str> for JsStr {
    fn eq(&self, other: &str) -> bool {
        &self.0 == other.as_bytes()
    }
}

impl PartialEq<&str> for JsStr {
    fn eq(&self, other: &&str) -> bool {
        &self.0 == other.as_bytes()
    }
}

impl PartialEq<String> for JsStr {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other.as_bytes()
    }
}

impl PartialEq<str> for &JsStr {
    fn eq(&self, other: &str) -> bool {
        &self.0 == other.as_bytes()
    }
}

impl PartialEq<String> for &JsStr {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other.as_bytes()
    }
}

impl PartialEq<JsStr> for str {
    fn eq(&self, other: &JsStr) -> bool {
        self.as_bytes() == &other.0
    }
}

impl PartialEq<str> for JsString {
    fn eq(&self, other: &str) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<&str> for JsString {
    fn eq(&self, other: &&str) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<String> for JsString {
    fn eq(&self, other: &String) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<JsStr> for JsString {
    fn eq(&self, other: &JsStr) -> bool {
        self.0 == other.0
    }
}

impl PartialEq<&JsStr> for JsString {
    fn eq(&self, other: &&JsStr) -> bool {
        self.0 == other.0
    }
}

impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.lossy(), f)
    }
}

impl fmt::Display for JsString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}

impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::stringify_string(self))
    }
}

impl fmt::Debug for JsString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl Extend<u32> for JsString {
    fn extend<I: IntoIterator<Item = u32>>(&mut self, points: I) {
        for point in points {
            self.push_code_point(point);
        }
    }
}
