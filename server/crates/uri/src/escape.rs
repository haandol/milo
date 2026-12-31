//! Percent-encoding, by the part of a URL a text belongs to.

use crate::ParseError;

/// The part of a URL a text belongs to, which decides the characters it states as they are.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Path,
    PathSegment,
    Host,
    /// The zone of an IPv6 address in brackets, after its `%25` (RFC 6874).
    Zone,
    UserInfo,
    QueryComponent,
    Fragment,
}

/// Whether `part` states `byte` as it is. Every byte beyond ASCII is escaped.
fn is_plain(byte: u8, part: Part) -> bool {
    if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
        return true;
    }
    let also: &[u8] = match part {
        Part::Path => b"$&+,/:;=@",
        Part::PathSegment => b"$&+:=@",
        // The port and the brackets of an address belong to the host here. A host cannot escape an ASCII character,
        // so what it may hold at all it states as it is.
        Part::Host | Part::Zone => b"!$&'()*+,;=:[]<>\"",
        Part::UserInfo => b"$&+,;=",
        Part::QueryComponent => b"",
        Part::Fragment => b"$&+,/:;=?@!()*",
    };
    also.contains(&byte)
}

/// Writes `bytes` as `part` states them; a space of a query component is a `+`.
pub(crate) fn escape(bytes: &[u8], part: Part) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut escaped = String::with_capacity(bytes.len());
    for &byte in bytes {
        if is_plain(byte, part) {
            escaped.push(char::from(byte));
        } else if byte == b' ' && part == Part::QueryComponent {
            escaped.push('+');
        } else {
            escaped.push('%');
            escaped.push(char::from(HEX[usize::from(byte >> 4)]));
            escaped.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    escaped
}

/// The bytes `text` states as `part`. Every `%` needs two hexadecimal digits. A host may escape only bytes beyond ASCII
/// and the `%` before a zone, and a zone only what it could state as it is, or a space.
pub(crate) fn unescape(text: &str, part: Part) -> Result<Vec<u8>, ParseError> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        match *first {
            b'%' => {
                let (byte, after) = escaped_byte(rest).ok_or(ParseError("invalid URL escape"))?;
                let refused = match part {
                    _ if byte == b'%' => false,
                    Part::Host => byte.is_ascii(),
                    Part::Zone => byte != b' ' && !is_plain(byte, Part::Host),
                    _ => false,
                };
                if refused {
                    return Err(ParseError("invalid URL escape in a host name"));
                }
                bytes.push(byte);
                rest = after;
            }
            b'+' if part == Part::QueryComponent => bytes.push(b' '),
            byte => {
                if matches!(part, Part::Host | Part::Zone) && byte.is_ascii() && !is_plain(byte, part) {
                    return Err(ParseError("invalid character in a host name"));
                }
                bytes.push(byte);
            }
        }
    }
    Ok(bytes)
}

/// The byte two hexadecimal digits at the start of `text` state, and what follows them.
fn escaped_byte(text: &[u8]) -> Option<(u8, &[u8])> {
    let (&[high, low], rest) = text.split_first_chunk()?;
    let digit = |byte: u8| char::from(byte).to_digit(16);
    Some(((digit(high)? << 4 | digit(low)?) as u8, rest))
}

/// Whether `text` holds only what an escaped path or fragment may hold, whichever of it this module would escape.
pub(crate) fn is_escaped(text: &str, part: Part) -> bool {
    text.bytes().all(|byte| is_plain(byte, part) || b"!$&'()*+,;=:@[]%".contains(&byte))
}

/// Decoded bytes as text; those that are no UTF-8 read as U+FFFD.
pub(crate) fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// Escapes a text so that it is one segment of a path: `/` is escaped too.
pub fn path_escape(text: &str) -> String {
    escape(text.as_bytes(), Part::PathSegment)
}

/// Escapes a text so that it is a name or a value of a query: a space is a `+`.
pub fn query_escape(text: &str) -> String {
    escape(text.as_bytes(), Part::QueryComponent)
}

/// The text a segment of a path states. Bytes that are no UTF-8 read as U+FFFD.
pub fn path_unescape(escaped: &str) -> Result<String, ParseError> {
    unescape(escaped, Part::PathSegment).map(text)
}

/// The text a name or a value of a query states: a `+` is a space. Bytes that are no UTF-8 read as U+FFFD.
pub fn query_unescape(escaped: &str) -> Result<String, ParseError> {
    unescape(escaped, Part::QueryComponent).map(text)
}
