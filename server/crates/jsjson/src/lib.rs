//! Reads and writes JSON as JavaScript's `JSON.parse` and `JSON.stringify` do, so the server answers and stores
//! the bytes JavaScript would.
//!
//! A JSON value is a [`Value`]. Its strings are JavaScript strings ([`JsString`]) kept as WTF-8: valid UTF-8,
//! except that a lone UTF-16 surrogate is kept as its three-byte encoding, so a string read from JSON is written
//! back exactly. An [`Object`] keeps its keys in JavaScript's property order: keys that are array indices first,
//! in ascending order, then the others in the order they were first set.
//!
//! [`decode`] and [`to_value`] join these values with the server's own types through serde.

mod canonical;
mod de;
mod parse;
mod ser;
mod stringify;
mod text;
mod value;

pub use de::{Mismatch, Reader, decode, from_value, read_once};
pub use parse::{MAX_DEPTH, Syntax, parse, parse_bytes, parse_nested};
pub use ser::{Unwritable, encode, to_value};
pub use stringify::{append_quote, format_number, quoted_length, stringify, stringify_string};
pub use text::{CodePoints, JsStr, JsString, decode_utf8, from_utf16, is_space};
pub use value::{Object, Raw, Value};
