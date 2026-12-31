//! YAML texts as trees of nodes: which texts are YAML, and for every node its kind, how it is written, its tag, its
//! anchor and its place in the text. What the nodes mean as values is for the caller to decide.
//!
//! The language is libyaml's: YAML 1.1 with what 1.2 changed for flow collections. The rules above this crate are
//! fitted to exactly the texts it accepts and the places it gives, so both are fixed by recordings
//! (`testdata/nodes.json`), oddities included.
//!
//! The scanner and the parser follow those of libyaml; see `LICENSE`.

mod comments;
mod documents;
mod error;
mod parser;
mod reader;
mod resolve;
mod scalars;
mod scanner;

pub use documents::{Content, Documents, Node, NodeId, parse};
pub use error::Error;
pub use scanner::ScalarStyle;
