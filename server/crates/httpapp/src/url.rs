//! Request targets, query strings and forms, read and written as JavaScript and the WHATWG URL parser do.

use std::collections::BTreeMap;
use std::fmt::Write;

/// Decodes the percent escapes of a text as JavaScript's `decodeURI` does with this set of reserved characters, whose
/// escapes are kept as written. None on what it throws on: a malformed escape, or escaped bytes that are no UTF-8.
pub(crate) fn decode_uri(text: &str, reserved: &str) -> Option<String> {
    let mut out: Vec<u8> = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        out.extend_from_slice(&rest.as_bytes()[..at]);
        rest = &rest[at..];
        let (character, size) = escaped_character(rest)?;
        if character.is_ascii() && reserved.contains(character) {
            out.extend_from_slice(&rest.as_bytes()[..size]);
        } else {
            out.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
        }
        rest = &rest[size..];
    }
    out.extend_from_slice(rest.as_bytes());
    String::from_utf8(out).ok()
}

/// The character the escapes at the start of the text state, and how long they are.
fn escaped_character(text: &str) -> Option<(char, usize)> {
    let length = match escaped_byte(text, 0)? {
        0..0x80 => 1,
        0xC0..0xE0 => 2,
        0xE0..0xF0 => 3,
        0xF0..0xF8 => 4,
        _ => return None,
    };
    let bytes: Vec<u8> = (0..length).map(|index| escaped_byte(text, index)).collect::<Option<_>>()?;
    let character = std::str::from_utf8(&bytes).ok()?.chars().next()?;
    Some((character, length * 3))
}

/// The byte the escape at the place `index` of a run of escapes states.
fn escaped_byte(text: &str, index: usize) -> Option<u8> {
    let escape = text.as_bytes().get(index * 3..index * 3 + 3)?;
    let digit = |digit: u8| (digit as char).to_digit(16);
    match escape {
        [b'%', high, low] => Some((digit(*high)? << 4 | digit(*low)?) as u8),
        _ => None,
    }
}

/// Decodes as JavaScript's `decodeURIComponent` does; None on what it throws on.
pub(crate) fn decode_uri_component(text: &str) -> Option<String> {
    decode_uri(text, "")
}

/// The path a route is matched against: `decodeURI`, which also keeps `%25` as written, so the decoding of a path
/// parameter that follows reads each escape once.
pub(crate) fn route_path(path: &str) -> Option<String> {
    decode_uri(path, ";/?:@&=+$,#%")
}

/// Writes the text with every byte `plain` refuses percent-encoded.
fn encode(out: &mut String, text: &str, plain: impl Fn(u8) -> bool) {
    for byte in text.bytes() {
        if byte.is_ascii() && plain(byte) {
            out.push(byte as char);
        } else {
            write!(out, "%{byte:02X}").expect("a string takes every text");
        }
    }
}

/// Writes names and values as a form does (`URLSearchParams#toString`).
pub fn form_encode<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (name, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        form_field(&mut out, name);
        out.push('=');
        form_field(&mut out, value);
    }
    out
}

fn form_field(out: &mut String, text: &str) {
    let mut field = String::with_capacity(text.len());
    encode(&mut field, text, |byte| byte.is_ascii_alphanumeric() || b"*-._".contains(&byte));
    // A percent sign of the text is escaped itself, so each "%20" is a space.
    out.push_str(&field.replace("%20", "+"));
}

/// Whether a URL parser leaves the byte as it is in the path of an http URL.
fn plain_in_path(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"\"#<>?^`{}".contains(&byte)
}

/// Whether a URL parser leaves the byte as it is in the query of an http URL.
fn plain_in_query(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"\"#<>'".contains(&byte)
}

/// The request target as a browser's URL parser reads it for an http URL: backslashes are slashes, dot segments,
/// escaped ones too, are resolved, and what may not stand in a path or a query is percent-encoded. A path a gateway's
/// event names reaches the application only in this form, so no other spelling of a path passes a check on it.
pub fn request_target(target: &str) -> String {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut out = String::with_capacity(target.len());
    for segment in resolved(&without_host(path)) {
        out.push('/');
        encode(&mut out, segment, plain_in_path);
    }
    if !query.is_empty() {
        out.push('?');
        encode(&mut out, query, plain_in_query);
    }
    out
}

/// The path with slashes for backslashes. `/\host/rest` names a host then, of which only the path after it remains; a
/// path that began with two slashes is one already.
fn without_host(path: &str) -> String {
    if path.starts_with("//") {
        return path.to_owned();
    }
    let path = path.replace('\\', "/");
    match path.strip_prefix("//") {
        Some(host) => host.find('/').map_or("/", |slash| &host[slash..]).to_owned(),
        None => path,
    }
}

/// The path's segments with its dot segments resolved; a path that ends in one ends in a slash.
fn resolved(path: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut ends_in_dots = false;
    for segment in path.strip_prefix('/').unwrap_or(path).split('/') {
        let dots = dot_count(segment);
        ends_in_dots = dots > 0;
        match dots {
            0 => out.push(segment),
            1 => {}
            _ => {
                out.pop();
            }
        }
    }
    if ends_in_dots {
        out.push("");
    }
    out
}

/// How many dots a dot segment has, each as itself or escaped; 0 when the segment is another one.
fn dot_count(segment: &str) -> usize {
    match segment.to_ascii_lowercase().as_str() {
        "." | "%2e" => 1,
        ".." | ".%2e" | "%2e." | "%2e%2e" => 2,
        _ => 0,
    }
}

/// Reads a query string: `+` is a space, an escape that does not decode is kept as written, and a repeated name
/// collects every value.
pub(crate) fn parse_query(query: &str) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pair in query.split('&') {
        let (name, value) = match pair.split_once('=') {
            Some(parts) => parts,
            None if pair.is_empty() => continue,
            None => (pair, ""),
        };
        out.entry(decode_field(name)).or_default().push(decode_field(value));
    }
    out
}

fn decode_field(text: &str) -> String {
    let text = text.replace('+', " ");
    decode_uri_component(&text).unwrap_or(text)
}
