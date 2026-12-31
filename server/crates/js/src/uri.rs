use std::fmt;

use jsjson::{JsStr, from_utf16};

/// A text `encodeURIComponent` refuses, as JavaScript's throws a URIError: one holding a lone surrogate. It has no
/// public category, so it reaches people only as an internal error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UriError;

impl fmt::Display for UriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("values: text cannot be URI encoded")
    }
}

impl std::error::Error for UriError {}

/// Percent-encodes a text as JavaScript's `encodeURIComponent` does: every byte of its UTF-8 form except letters,
/// digits and `- _ . ! ~ * ' ( )`.
pub fn encode_uri_component(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.extend(['%', HEX[usize::from(byte >> 4)] as char, HEX[usize::from(byte & 15)] as char]);
        }
    }
    out
}

/// [`encode_uri_component`] of a JavaScript string. A high and a low surrogate held apart are the pair they form in
/// JavaScript; a lone surrogate is a [`UriError`].
pub fn try_encode_uri_component(text: &JsStr) -> Result<String, UriError> {
    if let Some(text) = text.to_str() {
        return Ok(encode_uri_component(text));
    }
    from_utf16(&text.to_utf16()).to_str().map(encode_uri_component).ok_or(UriError)
}
