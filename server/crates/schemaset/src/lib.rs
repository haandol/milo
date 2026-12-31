//! Validates values against a contract's JSON Schema documents, as `bun run contracts` generates them, and holds
//! what the generated contract types use: [`Nullable`] for a field that may be absent or null, [`Record`] for an
//! object whose keys are data, and [`text_enum!`] for a field that is one of a list of texts.

mod compile;
mod document;
mod nullable;
mod once;
mod prune;
mod record;
mod text_enum;
mod validate;

use std::fmt;
use std::sync::OnceLock;

use jsjson::Value;
use serde::de::DeserializeOwned;

pub use document::{Document, DocumentWork};
pub use nullable::Nullable;
pub use record::Record;
pub use text_enum::UnknownText;
pub use validate::is_uri;
#[doc(hidden)]
pub use {jsjson, serde};

use compile::Node;

/// Reports whether a value keeps a contract rule JSON Schema cannot state; a value of another shape is left to the
/// document's other keywords.
pub type Rule = fn(&Value) -> bool;

/// One contract's documents. A document is named by its path within the set without the `.json` suffix, such as
/// `runtimeControl` or `definitions/Run`, and references others by relative path.
pub struct Set {
    documents: Vec<Source>,
    rules: &'static [(&'static str, Rule)],
}

struct Source {
    name: String,
    text: String,
    node: OnceLock<Result<Node, String>>,
    /// Whether the document and every one it references compiled.
    whole: OnceLock<Result<(), String>>,
}

/// Why a value is not a valid instance of a document. Its text names the place and the keyword that refused it and
/// never repeats the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalid {
    /// The contract itself has no such document or it does not compile.
    Contract(String),
    /// The bytes are not JSON.
    NotJson(jsjson::Syntax),
    /// The value breaks the document at a JSON Pointer.
    Broken { document: String, at: String, reason: String },
    /// The value is valid but the type it is read into does not take it.
    Mismatch(String),
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Invalid::Contract(text) => f.write_str(text),
            Invalid::NotJson(error) => write!(f, "not JSON: {error}"),
            Invalid::Broken { document, at, reason } => {
                write!(f, "breaks the contract {document} at '{at}': {reason}")
            }
            Invalid::Mismatch(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Invalid {}

impl Set {
    /// The set of the documents, each a name and its text, checking the rules they name in `x-milo-rules` with the
    /// given implementations. A document naming a rule the set does not implement does not compile.
    pub fn new<N: Into<String>, T: Into<String>>(
        documents: impl IntoIterator<Item = (N, T)>,
        rules: &'static [(&'static str, Rule)],
    ) -> Set {
        let mut documents: Vec<Source> = documents
            .into_iter()
            .map(|(name, text)| Source {
                name: name.into(),
                text: text.into(),
                node: OnceLock::new(),
                whole: OnceLock::new(),
            })
            .collect();
        documents.sort_by(|a, b| a.name.cmp(&b.name));
        Set { documents, rules }
    }

    /// The documents of the set, in the order of their names.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.documents.iter().map(|document| document.name.as_str())
    }

    fn place(&self, name: &str) -> Option<usize> {
        self.documents.binary_search_by(|document| document.name.as_str().cmp(name)).ok()
    }

    fn node(&self, place: usize) -> Result<&Node, &str> {
        let document = &self.documents[place];
        document
            .node
            .get_or_init(|| {
                compile::document(self, &document.name, &document.text)
                    .map_err(|error| format!("contract {}: {error}", document.name))
            })
            .as_ref()
            .map_err(String::as_str)
    }

    /// Compiles the named document and every document it references.
    pub fn compile(&self, name: &str) -> Result<(), Invalid> {
        self.compiled(name).map(|_| ())
    }

    fn compiled(&self, name: &str) -> Result<&Node, Invalid> {
        let place =
            self.place(name).ok_or_else(|| Invalid::Contract(format!("contract {name}: no such document")))?;
        let whole = self.documents[place].whole.get_or_init(|| {
            let mut seen = vec![false; self.documents.len()];
            let mut pending = vec![place];
            while let Some(place) = pending.pop() {
                if !std::mem::replace(&mut seen[place], true) {
                    self.node(place).map_err(str::to_owned)?.references(&mut pending);
                }
            }
            Ok(())
        });
        whole.clone().and_then(|()| self.node(place).map_err(str::to_owned)).map_err(Invalid::Contract)
    }

    /// Reports whether a value is a valid instance of the named document. It checks the structure, values and
    /// limits the contract states, including the rules it names for code in `x-milo-rules`.
    pub fn check(&self, name: &str, value: &Value) -> Result<(), Invalid> {
        let node = self.compiled(name)?;
        validate::check(self, node, value).map_err(|broken| match broken.contract {
            true => Invalid::Contract(broken.reason),
            false => Invalid::Broken { document: name.to_owned(), at: broken.at, reason: broken.reason },
        })
    }

    /// Reports whether JSON text is a valid instance of the named document.
    pub fn validate(&self, name: &str, raw: &[u8]) -> Result<(), Invalid> {
        self.check(name, &jsjson::parse_bytes(raw).map_err(Invalid::NotJson)?)
    }

    /// Validates JSON text against the named document and then reads it as a `T`.
    pub fn decode<T: DeserializeOwned>(&self, name: &str, raw: &[u8]) -> Result<T, Invalid> {
        let value = jsjson::parse_bytes(raw).map_err(Invalid::NotJson)?;
        self.check(name, &value)?;
        jsjson::from_value(value).map_err(|error| Invalid::Mismatch(format!("contract {name}: {error}")))
    }
}
