//! The checks every connector applies to what a provider answers: its identifiers and links, the paths a diff shows as
//! generated, the bytes of a change, and typed reads of the JSON it returned.

mod json;
mod links;

pub use json::*;
pub use links::*;

use base::Result;
use cstore::{EChangeEncoding, FileChange};
use domain::Code;
use jsjson::{Value, format_number};

/// A provider's id of a resource as text: a positive safe integer, or a string of 1 to 1000 UTF-16 code units. Anything
/// else is an answer the provider should not give (`provider_unavailable`).
pub fn provider_identifier(value: &Value) -> Result<String> {
    match value {
        Value::Number(number) if is_safe_integer(*number) && *number > 0.0 => Ok(format_number(*number)),
        Value::String(text) if (1..=1000).contains(&text.length()) => Ok(text.well_formed().into_owned()),
        _ => Err(Code::ProviderUnavailable.error()),
    }
}

/// Whether the number is an integer JavaScript represents exactly.
pub fn is_safe_integer(number: f64) -> bool {
    number == number.trunc() && number.abs() <= 9_007_199_254_740_991.0
}

/// Whether a path is build output, a minified bundle or a lock file, which a diff shows as generated rather than as
/// text.
pub fn is_generated_path(path: &str) -> bool {
    let in_output = path
        .rsplit_once('/')
        .is_some_and(|(parents, _)| parents.split('/').any(|name| matches!(name, "dist" | "build")));
    in_output || [".min.js", "lock.json", "lock.yaml"].iter().any(|suffix| path.ends_with(suffix))
}

/// The bytes a change writes: base64 decoded as Node.js decodes it (see [`js::decode_base64`]), or the text as UTF-8.
/// None for a deletion.
pub fn content_bytes(change: &FileChange) -> Option<Vec<u8>> {
    let content = change.content.as_deref()?;
    Some(match change.encoding {
        EChangeEncoding::Base64 => js::decode_base64(content),
        EChangeEncoding::Utf8 => content.as_bytes().to_vec(),
    })
}

/// Whether bytes are not text: they hold a zero byte or are not valid UTF-8.
pub fn is_binary(content: &[u8]) -> bool {
    content.contains(&0) || std::str::from_utf8(content).is_err()
}
