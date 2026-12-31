//! Makes the document of the values of a text: which comments and blank lines belong to which value.

use crate::Unsupported;
use crate::lexer::{Brackets, Kind};
use crate::node::{Content, Document, Node, Pair, Scalar, add_comment};
use crate::parser::{Form, Item, Mark, Source, Token};
use crate::scalar;

/// The document of a text, whose root is a map; an empty one for a text of comments alone.
pub(crate) fn compose(source: Source) -> Result<Document, Unsupported> {
    let (comment_before, has_empty_line) = comment_lines(&source.before);
    let Some(root) = source.root else {
        let root = Node::new(Content::Map { pairs: Vec::new(), is_flow: false });
        return Ok(Document { comment_before, root, comment: String::new() });
    };
    if !matches!(root.form, Form::BlockMap(_) | Form::FlowCollection { brackets: Brackets::Curly, .. }) {
        return Err(Unsupported);
    }
    let mut document = Document {
        comment_before: String::new(),
        root: node(root, Lead::new(&source.start, None, true)?)?,
        comment: comment_behind(&source.end),
    };
    add_comment(&mut document.comment, &comment_lines(&source.after).0);
    let first = match &mut document.root.content {
        Content::Map { pairs, is_flow: false } => pairs.first_mut().map(|pair| &mut pair.key.comment_before),
        _ => None,
    };
    let first = match first {
        _ if has_empty_line => &mut document.comment_before,
        Some(first) => first,
        None => &mut document.root.comment_before,
    };
    let mut comment = comment_before;
    add_comment(&mut comment, first);
    *first = comment;
    Ok(document)
}

/// The comment of the lines around the content, and whether an empty line stands above the first comment or below the
/// last one.
fn comment_lines(marks: &[Mark]) -> (String, bool) {
    let mut comment = String::new();
    let mut is_after_comment = false;
    let mut has_empty_line = false;
    for mark in marks {
        if let Some(text) = mark.comment() {
            if has_empty_line && !comment.is_empty() {
                comment.push('\n');
            }
            add_comment(&mut comment, text);
            is_after_comment = true;
            has_empty_line = false;
        } else if mark.kind == Kind::LineBreak {
            has_empty_line |= !is_after_comment;
            is_after_comment = false;
        }
    }
    (comment, has_empty_line)
}

/// The comment of the marks behind a value.
fn comment_behind(marks: &[Mark]) -> String {
    let mut comment = String::new();
    let mut line_breaks = String::new();
    for mark in marks {
        if let Some(text) = mark.comment() {
            comment.push_str(&std::mem::take(&mut line_breaks));
            comment.push_str(text);
        } else if mark.kind == Kind::LineBreak && !comment.is_empty() {
            line_breaks.push_str(mark.text);
        }
    }
    comment
}

/// What stands before a value.
#[derive(Default)]
struct Lead {
    comment: String,
    has_line: bool,
    has_indicator: bool,
    has_comma: bool,
}

impl Lead {
    /// `indicator` is the one the value has, if any; `is_line_start` tells that the marks start a line.
    fn new(marks: &[Mark], indicator: Option<Kind>, is_line_start: bool) -> Result<Lead, Unsupported> {
        let mut lead = Lead::default();
        let mut is_line_start = is_line_start;
        let mut line_breaks = String::new();
        for mark in marks {
            if let Some(text) = mark.comment() {
                if !lead.comment.is_empty() {
                    lead.comment.push_str(&line_breaks);
                }
                lead.comment.push_str(text);
                line_breaks.clear();
                is_line_start = false;
            } else if mark.kind == Kind::LineBreak {
                if !is_line_start {
                    line_breaks.push_str(mark.text);
                } else if !lead.comment.is_empty() {
                    lead.comment.push_str(mark.text);
                } else if !lead.has_indicator || indicator != Some(Kind::SequenceEntry) {
                    lead.has_line = true;
                }
                is_line_start = true;
            } else if Some(mark.kind) == indicator && !lead.has_indicator {
                lead.has_indicator = true;
                is_line_start = mark.kind == Kind::SequenceEntry;
            } else if mark.kind == Kind::Comma && !lead.has_comma {
                lead.has_comma = true;
                is_line_start = false;
            } else if mark.kind != Kind::Space {
                return Err(Unsupported);
            }
        }
        Ok(lead)
    }

    /// Takes the comment behind the comma, on the line of the entry before it, off the comment.
    fn take_comment_behind_comma(&mut self, marks: &[Mark]) -> Option<String> {
        let mark = marks.iter().find(|mark| !matches!(mark.kind, Kind::Comma | Kind::Space))?;
        let behind = mark.text.strip_prefix('#').filter(|text| !text.is_empty())?;
        let mut rest = self.comment.strip_prefix(behind)?.chars();
        // The line break between the two.
        rest.next();
        self.comment = rest.as_str().into();
        Some(behind.into())
    }
}

/// A value with what stands before it.
fn node(token: Token, lead: Lead) -> Result<Node, Unsupported> {
    let mut node = match token.form {
        Form::BlockMap(items) => block_map(items, token.indent)?,
        Form::BlockSequence(items) => block_sequence(items)?,
        Form::FlowCollection { brackets, items } => flow_collection(brackets, items, &token.end)?,
        Form::Block { header, comment, text } => {
            let mut node = Node::new(Content::Scalar(scalar::block(header, text, token.indent)?));
            node.comment = comment.into();
            node
        }
        Form::Flow { kind, text } => {
            let scalar = match kind {
                Kind::SingleQuoted => scalar::single_quoted(text)?,
                Kind::DoubleQuoted => scalar::double_quoted(text)?,
                _ => scalar::plain(text)?,
            };
            let mut node = Node::new(Content::Scalar(scalar));
            node.comment = comment_behind(&token.end);
            node
        }
    };
    node.has_line_before = lead.has_line;
    node.comment_before = lead.comment;
    Ok(node)
}

/// A value, or null where none is written. The comment before nothing reads as one behind it.
fn node_or_empty(token: Option<Token>, lead: Lead) -> Result<Node, Unsupported> {
    if let Some(token) = token {
        return node(token, lead);
    }
    let mut empty = Node::new(Content::Scalar(Scalar::Word(String::new())));
    empty.has_line_before = lead.has_line;
    empty.comment = lead.comment;
    Ok(empty)
}

fn block_map(items: Vec<Item>, indent: usize) -> Result<Node, Unsupported> {
    let mut pairs = Vec::with_capacity(items.len());
    let mut comment = String::new();
    for item in items {
        let lead = Lead::new(&item.start, None, true)?;
        let Some(separator) = item.separator else {
            add_comment(&mut comment, &lead.comment);
            continue;
        };
        let is_misplaced = item.key.as_ref().is_some_and(|key| {
            key.indent != indent || !matches!(key.form, Form::Flow { .. } | Form::FlowCollection { .. })
        });
        let value_lead = Lead::new(&separator, Some(Kind::MapValue), item.key.is_none())?;
        if is_misplaced || !value_lead.has_indicator {
            return Err(Unsupported);
        }
        let key = node_or_empty(item.key, lead)?;
        pairs.push(Pair { key, value: Some(node_or_empty(item.value, value_lead)?) });
    }
    let map = Node::new(Content::Map { pairs, is_flow: false });
    Ok(Node { comment, ..map })
}

fn block_sequence(items: Vec<Item>) -> Result<Node, Unsupported> {
    let mut nodes = Vec::with_capacity(items.len());
    let mut comment = String::new();
    for item in items {
        let lead = Lead::new(&item.start, Some(Kind::SequenceEntry), true)?;
        if lead.has_indicator {
            nodes.push(node_or_empty(item.value, lead)?);
        } else if item.value.is_some() {
            return Err(Unsupported);
        } else if !lead.comment.is_empty() {
            comment = lead.comment;
        }
    }
    let sequence = Node::new(Content::Sequence { items: nodes, is_flow: false });
    Ok(Node { comment, ..sequence })
}

/// The entries of brackets before they are known to be those of a map or of a sequence, in which a pair is a map of
/// its own.
fn flow_collection(brackets: Brackets, items: Vec<Item>, end: &[Mark]) -> Result<Node, Unsupported> {
    let mut entries = Entries::new(brackets);
    let mut comment = String::new();
    let count = items.len();
    for (index, item) in items.into_iter().enumerate() {
        let mut lead = Lead::new(&item.start, None, false)?;
        if item.separator.is_none() && item.value.is_none() {
            // What stands before the closing bracket, a last comma included.
            if index + 1 < count || index == 0 && lead.has_comma {
                return Err(Unsupported);
            }
            add_comment(&mut comment, &lead.comment);
            continue;
        }
        if lead.has_comma != (index > 0) {
            return Err(Unsupported);
        }
        if index > 0
            && let Some(behind) = lead.take_comment_behind_comma(&item.start)
        {
            add_comment(&mut entries.last().ok_or(Unsupported)?.comment, &behind);
        }
        match (&mut entries, item.separator) {
            (Entries::Sequence(nodes), None) => nodes.push(node_or_empty(item.value, lead)?),
            (Entries::Sequence(nodes), Some(separator)) => {
                let pairs = vec![flow_pair(item.key, lead, &separator, item.value)?];
                nodes.push(Node::new(Content::Map { pairs, is_flow: true }));
            }
            (Entries::Map(pairs), separator) => {
                pairs.push(flow_pair(item.key, lead, &separator.unwrap_or_default(), item.value)?);
            }
        }
    }
    add_comment(&mut comment, &comment_behind(end.get(1..).unwrap_or_default()));
    let content = match entries {
        Entries::Map(pairs) => Content::Map { pairs, is_flow: true },
        Entries::Sequence(items) => Content::Sequence { items, is_flow: true },
    };
    Ok(Node { comment, ..Node::new(content) })
}

enum Entries {
    Map(Vec<Pair>),
    Sequence(Vec<Node>),
}

impl Entries {
    fn new(brackets: Brackets) -> Entries {
        match brackets {
            Brackets::Curly => Entries::Map(Vec::new()),
            Brackets::Square => Entries::Sequence(Vec::new()),
        }
    }

    /// The last value, or the key of a pair without one.
    fn last(&mut self) -> Option<&mut Node> {
        match self {
            Entries::Map(pairs) => pairs.last_mut().map(|pair| pair.value.as_mut().unwrap_or(&mut pair.key)),
            Entries::Sequence(items) => items.last_mut(),
        }
    }
}

fn flow_pair(
    key: Option<Token>,
    lead: Lead,
    separator: &[Mark],
    value: Option<Token>,
) -> Result<Pair, Unsupported> {
    let mut key = node_or_empty(key, lead)?;
    let lead = Lead::new(separator, Some(Kind::MapValue), false)?;
    if lead.has_indicator {
        return Ok(Pair { key, value: Some(node_or_empty(value, lead)?) });
    }
    if value.is_some() {
        return Err(Unsupported);
    }
    add_comment(&mut key.comment, &lead.comment);
    Ok(Pair { key, value: None })
}
