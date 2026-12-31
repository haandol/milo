//! The JavaScript semantics the server reproduces so it computes what JavaScript computes: Node.js's lenient
//! base64 decoding, string order and slicing by UTF-16 code units, `localeCompare`, `String#toLowerCase`, `===`,
//! `Object.values`, `Date.parse`, `encodeURIComponent` and JavaScript regular expressions.
//!
//! A function that can meet or make half a surrogate pair takes or answers a [`jsjson::JsStr`]; the others take
//! `&str`.

mod base64;
mod date;
mod regexp;
mod strings;
mod uri;
mod values;

pub use base64::decode_base64;
pub use date::{Civil, civil, date_parse, iso_string, utc_millis};
pub use regexp::{DOT, Match, Regexp, SPACE, ascii_pattern, translate};
pub use strings::{
    compare_utf16, decoded_less, locale_compare, prefix_utf16, slice_utf16, sort_utf16, to_lower_case,
    to_lower_case_js, valid_utf8,
};
pub use uri::{UriError, encode_uri_component, try_encode_uri_component};
pub use values::{max, min, object_values, stable_sort, strict_equal, string};
