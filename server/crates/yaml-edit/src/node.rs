//! The document the editor changes: its values with their comments and blank lines and the way each is written.

use jsjson::JsString;

/// A document. A comment holds the text of its lines without the `#` they start with; an empty one is none.
#[derive(Debug)]
pub(crate) struct Document {
    /// The comment above everything, which an empty line keeps apart from the first value.
    pub comment_before: String,
    pub root: Node,
    /// The comment below everything.
    pub comment: String,
}

#[derive(Debug)]
pub(crate) struct Node {
    pub content: Content,
    pub has_line_before: bool,
    pub comment_before: String,
    /// The comment behind a value, or below the last entry of a collection.
    pub comment: String,
}

#[derive(Debug)]
pub(crate) enum Content {
    Scalar(Scalar),
    Map { pairs: Vec<Pair>, is_flow: bool },
    Sequence { items: Vec<Node>, is_flow: bool },
}

#[derive(Debug)]
pub(crate) struct Pair {
    pub key: Node,
    /// None for a key alone, as in `{a, b}`.
    pub value: Option<Node>,
}

#[derive(Debug)]
pub(crate) enum Scalar {
    /// A null or a boolean, as it is written.
    Word(String),
    Number {
        value: f64,
        notation: Notation,
    },
    Text {
        value: JsString,
        style: Style,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notation {
    /// The last digits of a fraction that ends in zero are kept: `fraction_digits` of `1.50` is 2.
    Decimal { fraction_digits: usize },
    /// `1.5e3`
    Exponent,
    /// `0o17`
    Octal,
    /// `0x1f`
    Hexadecimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
    /// Made by the editor, so written the simplest way that fits.
    Any,
}

impl Node {
    pub fn new(content: Content) -> Node {
        Node { content, has_line_before: false, comment_before: String::new(), comment: String::new() }
    }

    pub fn text(value: &str) -> Node {
        Node::new(Content::Scalar(Scalar::Text { value: value.into(), style: Style::Any }))
    }

    pub fn number(value: f64) -> Node {
        Node::new(Content::Scalar(Scalar::Number { value, notation: Notation::Decimal { fraction_digits: 0 } }))
    }
}

/// Appends a comment to one that may be empty.
pub(crate) fn add_comment(comment: &mut String, more: &str) {
    if !comment.is_empty() && !more.is_empty() {
        comment.push('\n');
    }
    comment.push_str(more);
}
