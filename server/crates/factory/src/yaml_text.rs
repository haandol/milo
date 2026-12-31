//! YAML as the npm package `yaml` reads it, the reader the format of the definition was made with: YAML 1.2's core
//! schema, one document, no repeated key, and no more alias expansions than the caller allows.
//!
//! The crate `yaml` parses the text into nodes with libyaml's syntax. Everything else is decided here: what a text means
//! that libyaml reads otherwise or refuses (`directives`, `placeholders`, `repair`), which layouts are refused
//! (`layout`), and what scalars, tags, keys and aliases mean (`source`, `convert`, `key_text`).

mod convert;
mod directives;
mod key_text;
mod layout;
mod placeholders;
mod repair;
mod scalar;
mod source;

use jsjson::{JsStr, JsString, Value};
use yaml::Documents;

use crate::values::{Js, Refused, ValueId, Values};
use convert::Converter;
use placeholders::Placeholders;
use source::Source;

/// How often an anchored node that holds a scalar may be expanded, unless a caller is stricter.
pub(crate) const DEFAULT_MAX_ALIAS_COUNT: usize = 100;

/// Reads a YAML file of a repository, such as a CI pipeline, as a JSON value; None when it is no YAML.
///
/// An object no JSON type holds, which a few tags make, is the object of its own members (the bytes of a `!!binary` by
/// index, nothing for a `!!timestamp`, `!!set` or `!!omap`), and a `!!merge` scalar outside a key is undefined. A text
/// is also refused when its value nests deeper than 1000 levels or repeats parts of itself without a sensible bound.
pub fn read_yaml(text: impl AsRef<JsStr>) -> Option<Value> {
    let (values, root) = read(text.as_ref(), DEFAULT_MAX_ALIAS_COUNT).ok()?;
    values.to_value(root)
}

/// Reads a text into JavaScript values: null for one without a document or content.
///
/// Each alias counts the expansions of its anchored node: 1 for a scalar, for a collection the largest count among its
/// items, where an alias counts what it has expanded so far. The text is refused once the aliases of a node, the node
/// itself counting once, have expanded it more than `max_alias_count` times. With 0 every alias of a node that holds a
/// scalar is refused; a collection without a scalar is never counted.
pub(crate) fn read(text: &JsStr, max_alias_count: usize) -> Result<(Values, ValueId), Refused> {
    let mut values = Values::of_text(text.byte_len());
    let text = with_line_feeds(text);
    let text = with_complete_last_line(&directives::readable(&text)?);
    let mut marks = Placeholders::default();
    let text = marks.hide(&text)?;
    let (documents, text) = match documents_of(&text) {
        Ok(documents) => (documents, text),
        Err(Refused) => repair::repaired(&text, &mut marks)?,
    };
    let Some(&root) = documents.roots.first() else {
        let null = values.push(Js::Null);
        return Ok((values, null));
    };
    let source = Source::new(&documents, &marks, &text);
    source.check(root)?;
    Converter::new(&source, max_alias_count, values).convert(root)
}

/// Parses a text of at most one document.
fn documents_of(text: &str) -> Result<Documents, Refused> {
    // The depth is judged later, so that a text too deep is not taken for one to repair.
    let documents = yaml::parse(text.as_bytes(), usize::MAX).map_err(|_| Refused)?;
    if documents.roots.len() > 1 { Err(Refused) } else { Ok(documents) }
}

/// The text with every CRLF as one line feed.
pub(crate) fn with_line_feeds(text: &JsStr) -> JsString {
    let bytes = text.as_bytes();
    if !bytes.contains(&b'\r') {
        return text.into();
    }
    let kept = |&(at, byte): &(usize, &u8)| *byte != b'\r' || bytes.get(at + 1) != Some(&b'\n');
    let bytes: Vec<u8> = bytes.iter().enumerate().filter(kept).map(|(_, byte)| *byte).collect();
    JsString::from_wtf8(&bytes)
}

/// The end of the text is the end of a line, and a last line of only white space is none; libyaml would end a block
/// scalar at the end of the text without its line break.
fn with_complete_last_line(text: &JsStr) -> JsString {
    let bytes = text.as_bytes();
    let start = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    if bytes[start..].iter().all(|byte| matches!(byte, b' ' | b'\t')) {
        return text.slice_bytes(0, start).into();
    }
    let mut text = JsString::from(text);
    text.push_str("\n");
    text
}
