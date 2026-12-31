//! Edits the YAML front matter of a definition in place: [`verified_definition`] replaces its `checks` and leaves the
//! rest as it is written, comments and empty lines included.
//!
//! The front matter is read into a document that keeps comments, empty lines and the way each scalar is written
//! ([`lexer`], [`parser`], [`composer`]), and the changed document is written again ([`printer`]). Which text comes out
//! is fixed by the drafts in `testdata/`, oddities included: people compare it with their draft, and a proposal that is
//! repeated must be the same text.

mod comment;
mod composer;
mod lexer;
mod node;
mod number;
mod parser;
mod printer;
mod scalar;
mod text;
mod verified;

pub use verified::verified_definition;

/// The text is no document, or has something the editor does not print: a directive, a document marker, an anchor, an
/// alias, a tag, a key marked with `?`, or collections nested deeper than [`parser::MAX_DEPTH`].
#[derive(Debug)]
pub(crate) struct Unsupported;
