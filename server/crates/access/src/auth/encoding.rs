//! How the identity provider's texts are read.

use base64::Engine;
use base64::alphabet::URL_SAFE;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use jsjson::Value;

const BASE64URL: GeneralPurpose = engine(DecodePaddingMode::Indifferent);
const UNPADDED: GeneralPurpose = engine(DecodePaddingMode::RequireNone);

const fn engine(padding: DecodePaddingMode) -> GeneralPurpose {
    let config =
        GeneralPurposeConfig::new().with_decode_padding_mode(padding).with_decode_allow_trailing_bits(true);
    GeneralPurpose::new(&URL_SAFE, config)
}

/// Decodes base64url as JavaScript's `Uint8Array.fromBase64` does with that alphabet: ASCII whitespace is skipped, the
/// padding is complete or left out, and the bits after the last byte are not looked at.
pub fn base64url(text: &str) -> Option<Vec<u8>> {
    let text: String = text.chars().filter(|character| !character.is_ascii_whitespace()).collect();
    if text.contains('=') && !text.len().is_multiple_of(4) {
        return None;
    }
    BASE64URL.decode(text).ok()
}

/// Decodes a number of a key: base64url in which line breaks are skipped, no other whitespace is, and any padding behind
/// it is left out.
pub fn key_number(text: &str) -> Option<Vec<u8>> {
    UNPADDED.decode(text.trim_end_matches('=').replace(['\r', '\n'], "")).ok()
}

/// Reads bytes as JavaScript's `TextDecoder` with `fatal` and `JSON.parse` do: invalid UTF-8 is refused and a byte order
/// mark is left out.
pub fn json(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    jsjson::parse(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()
}
