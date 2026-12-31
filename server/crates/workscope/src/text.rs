//! How the crate reads text: white space is what JavaScript's `\s` and `String#trim` match.

use base64::Engine;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use jsjson::{JsStr, JsString};

pub(crate) fn is_space(character: char) -> bool {
    jsjson::is_space(u32::from(character))
}

/// The text's words on one line: every run of white space as one space, none at either end.
pub(crate) fn one_line(text: &str) -> String {
    text.split(is_space).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The text with every `from` replaced; its lone surrogates stay.
pub(crate) fn replace(mut text: &JsStr, from: &str, to: &str) -> JsString {
    let mut replaced = JsString::new();
    while let Some(at) = text.find(from) {
        replaced.push_str(text.slice_bytes(0, at));
        replaced.push_str(to);
        text = text.slice_bytes(at + from.len(), text.byte_len());
    }
    replaced.push_str(text);
    replaced
}

/// The lines, each but the last with a line feed after it.
pub(crate) fn join_lines(lines: &[JsString]) -> JsString {
    let mut text = JsString::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            text.push_str("\n");
        }
        text.push_str(line);
    }
    text
}

const FORGIVING: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone),
);

/// Decodes base64 as a browser's `atob` does: ASCII white space is dropped, one or two `=` may pad a length that is a
/// multiple of four, and spare bits are ignored. None when the text is not base64.
pub(crate) fn atob(text: &str) -> Option<Vec<u8>> {
    let data = text.replace([' ', '\t', '\n', '\x0C', '\r'], "");
    let unpadded = match data.len() % 4 {
        0 => data.strip_suffix("==").or_else(|| data.strip_suffix('=')).unwrap_or(&data),
        _ => &data,
    };
    FORGIVING.decode(unpadded).ok()
}
