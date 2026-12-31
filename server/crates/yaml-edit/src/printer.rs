//! Writes a document: two spaces for each level, lists in brackets padded with spaces, and no line folded.

use jsjson::JsStr;

use crate::comment;
use crate::node::{Content, Document, Node, Pair, Scalar};
use crate::number;
use crate::text;

pub(crate) const INDENT_STEP: usize = 2;

/// The longest key written without a `?`, in UTF-16 code units.
const SIMPLE_KEY_MAX: usize = 1024;

/// Where a value is written.
#[derive(Clone, Copy)]
pub(crate) struct Context {
    pub indent: usize,
    pub is_in_flow: bool,
    /// Whether it is a key that only the colon behind it shows to be one, and so stays on one line.
    pub is_simple_key: bool,
}

impl Context {
    fn indented(self, steps: usize) -> Context {
        Context { indent: self.indent + steps * INDENT_STEP, ..self }
    }
}

/// A value as it is written.
pub(crate) struct Printed {
    pub text: String,
    /// Whether the value's own comment is in the text.
    pub has_comment: bool,
    /// Whether it ends with a block scalar that keeps the line breaks behind it, so that no empty line may follow.
    pub keeps_line_breaks: bool,
}

impl From<String> for Printed {
    fn from(text: String) -> Printed {
        Printed { text, has_comment: false, keeps_line_breaks: false }
    }
}

pub(crate) fn print(document: &Document) -> String {
    let Document { comment_before, root, comment } = document;
    let mut lines = Vec::new();
    if !comment_before.is_empty() {
        lines.extend([comment::indented(&comment::print(comment_before), 0), String::new()]);
    }
    if !root.comment_before.is_empty() {
        lines.push(comment::indented(&comment::print(&root.comment_before), 0));
    }
    let mut printed = node(root, Context { indent: 0, is_in_flow: false, is_simple_key: false });
    let has_comment_behind = !root.comment.is_empty() && !printed.has_comment;
    if has_comment_behind {
        comment::append(&mut printed.text, &root.comment, 0);
    }
    lines.push(printed.text);
    let last = if printed.keeps_line_breaks { comment.trim_start_matches('\n') } else { comment };
    if !last.is_empty() {
        if (!printed.keeps_line_breaks || has_comment_behind) && lines.last().is_some_and(|line| !line.is_empty()) {
            lines.push(String::new());
        }
        lines.push(comment::indented(&comment::print(last), 0));
    }
    lines.join("\n") + "\n"
}

fn node(node: &Node, context: Context) -> Printed {
    match &node.content {
        Content::Scalar(Scalar::Word(word)) => word.clone().into(),
        Content::Scalar(Scalar::Number { value, notation }) => number::print(*value, *notation).into(),
        Content::Scalar(Scalar::Text { value, style }) => text::print(value, *style, &node.comment, context),
        Content::Map { pairs, is_flow } if context.is_in_flow || *is_flow => flow_map(pairs, context).into(),
        Content::Sequence { items, is_flow } if context.is_in_flow || *is_flow => {
            flow_sequence(items, context).into()
        }
        Content::Map { pairs, .. } => block_map(pairs, &node.comment, context),
        Content::Sequence { items, .. } => block_sequence(items, &node.comment, context),
    }
}

/// The lines of a collection, without its indentation.
struct Lines {
    lines: Vec<String>,
    indent: usize,
    keeps_line_breaks: bool,
}

impl Lines {
    fn new(context: Context) -> Lines {
        Lines { lines: Vec::new(), indent: context.indent, keeps_line_breaks: false }
    }

    /// Adds the empty line and the comment before an entry. Behind a block scalar that keeps its line breaks an empty
    /// line would be part of it.
    fn push_lead(&mut self, first: &Node) {
        let mut comment = first.comment_before.as_str();
        if self.keeps_line_breaks {
            comment = comment.trim_start_matches('\n');
        } else if first.has_line_before {
            self.lines.push(String::new());
        }
        if !comment.is_empty() {
            let printed = comment::indented(&comment::print(comment), self.indent);
            self.lines.push(printed.trim_start().into());
        }
    }

    fn push(&mut self, printed: Printed) {
        self.lines.push(printed.text);
        self.keeps_line_breaks = printed.keeps_line_breaks;
    }

    /// The text of a block collection, to stand where its first line is indented to. `comment` is the one below it.
    fn into_block(self, comment: &str) -> Printed {
        let (first, rest) = self.lines.split_first().map_or(("", [].as_slice()), |(first, rest)| (first, rest));
        let mut text = String::from(first);
        append_lines(&mut text, rest, self.indent);
        if comment.is_empty() {
            return Printed { text, has_comment: false, keeps_line_breaks: self.keeps_line_breaks };
        }
        text.push('\n');
        text.push_str(&comment::indented(&comment::print(comment), self.indent));
        Printed { text, has_comment: true, keeps_line_breaks: false }
    }
}

fn append_lines(text: &mut String, lines: &[String], indent: usize) {
    for line in lines {
        text.push('\n');
        if !line.is_empty() {
            comment::push_spaces(text, indent);
            text.push_str(line);
        }
    }
}

fn block_map(pairs: &[Pair], comment: &str, context: Context) -> Printed {
    let mut lines = Lines::new(context);
    for pair in pairs {
        lines.push_lead(&pair.key);
        lines.push(self::pair(pair, context, false));
    }
    lines.into_block(comment)
}

fn block_sequence(items: &[Node], comment: &str, context: Context) -> Printed {
    if items.is_empty() {
        return String::from("[]").into();
    }
    let inner = context.indented(1);
    let mut lines = Lines::new(context);
    for item in items {
        lines.push_lead(item);
        let mut printed = node(item, inner);
        if !item.comment.is_empty() && !printed.has_comment {
            comment::append(&mut printed.text, &item.comment, inner.indent);
            printed.keeps_line_breaks = false;
        }
        printed.text.insert_str(0, "- ");
        lines.push(printed);
    }
    lines.into_block(comment)
}

/// The entries of brackets: on one line, or on lines of their own when one has a comment or takes several.
struct FlowLines {
    lines: Lines,
    entries: usize,
    is_multi_line: bool,
}

impl FlowLines {
    fn new(context: Context, entries: usize) -> FlowLines {
        FlowLines { lines: Lines::new(context), entries, is_multi_line: false }
    }

    fn push_lead(&mut self, first: &Node) {
        let count = self.lines.lines.len();
        self.lines.push_lead(first);
        self.is_multi_line |= self.lines.lines.len() > count;
    }

    /// Adds an entry with the comment behind it.
    fn push(&mut self, mut text: String, comment: &str, indent: usize) {
        self.is_multi_line |= !comment.is_empty() || text.contains('\n');
        self.entries -= 1;
        if self.entries > 0 {
            text.push(',');
        }
        if !comment.is_empty() {
            comment::append(&mut text, comment, indent);
        }
        self.lines.lines.push(text);
    }

    fn into_text(self, [open, close]: [&str; 2]) -> String {
        let Lines { lines, indent, .. } = self.lines;
        if lines.is_empty() {
            return format!("{open}{close}");
        }
        if !self.is_multi_line {
            return format!("{open} {} {close}", lines.join(" "));
        }
        let mut text = String::from(open);
        append_lines(&mut text, &lines, indent + INDENT_STEP);
        text.push('\n');
        comment::push_spaces(&mut text, indent);
        text.push_str(close);
        text
    }
}

fn flow_map(pairs: &[Pair], context: Context) -> String {
    let inner = Context { is_in_flow: true, ..context.indented(1) };
    let mut lines = FlowLines::new(context, pairs.len());
    let has_no_values = pairs.iter().all(|pair| pair.value.is_none());
    for pair in pairs {
        lines.push_lead(&pair.key);
        lines.is_multi_line |= !pair.key.comment.is_empty()
            || pair.value.as_ref().is_some_and(|value| !value.comment_before.is_empty());
        let last = pair.value.as_ref().unwrap_or(&pair.key);
        lines.push(self::pair(pair, inner, has_no_values).text, &last.comment, inner.indent);
    }
    lines.into_text(["{", "}"])
}

fn flow_sequence(items: &[Node], context: Context) -> String {
    let inner = Context { is_in_flow: true, ..context.indented(2) };
    let mut lines = FlowLines::new(context, items.len());
    for item in items {
        lines.push_lead(item);
        lines.push(node(item, inner).text, &item.comment, inner.indent);
    }
    lines.into_text(["[", "]"])
}

/// A pair of a map. `has_no_values` tells that no pair of its map has a value, so that its key needs no colon.
fn pair(pair: &Pair, context: Context, has_no_values: bool) -> Printed {
    let inner = Context { is_simple_key: false, ..context.indented(1) };
    let Pair { key, value } = pair;
    let is_collection = !matches!(key.content, Content::Scalar(_));
    let key_context = Context { is_simple_key: !is_collection && !has_no_values, ..inner };
    let key_text = node(key, key_context).text;
    // Only a key in brackets has no value.
    let Some(value) = value else {
        return if is_collection { format!("? {key_text}").into() } else { key_text.into() };
    };
    let is_marked = is_collection || !context.is_in_flow && JsStr::new(&key_text).length() > SIMPLE_KEY_MAX;
    let mut text = if is_marked { format!("? {key_text}") } else { key_text + ":" };
    if !key.comment.is_empty() {
        comment::append(&mut text, &key.comment, inner.indent);
    }
    if is_marked {
        text.push('\n');
        comment::push_spaces(&mut text, context.indent);
        text.push(':');
    }
    let mut printed = node(value, inner);
    text.push_str(&before_value(key, value, &printed.text, is_marked, inner));
    text.push_str(&printed.text);
    // In brackets the comment stands behind the comma.
    if !context.is_in_flow && !value.comment.is_empty() && !printed.has_comment {
        comment::append(&mut text, &value.comment, inner.indent);
        printed.keeps_line_breaks = false;
    }
    Printed { text, has_comment: false, keeps_line_breaks: printed.keeps_line_breaks }
}

/// What stands between the colon of a key and its value: a space, or lines with the value's comment.
fn before_value(key: &Node, value: &Node, text: &str, is_marked: bool, context: Context) -> String {
    let mut before = String::new();
    let new_line = |before: &mut String| {
        before.push('\n');
        comment::push_spaces(before, context.indent);
    };
    if !key.comment.is_empty() || value.has_line_before || !value.comment_before.is_empty() {
        if value.has_line_before {
            before.push('\n');
        }
        if !value.comment_before.is_empty() {
            before.push('\n');
            before.push_str(&comment::indented(&comment::print(&value.comment_before), context.indent));
        }
        if !text.is_empty() || context.is_in_flow {
            new_line(&mut before);
        } else if before == "\n" && !value.comment.is_empty() {
            before.push('\n');
        }
        return before;
    }
    let is_block = match &value.content {
        Content::Scalar(_) => false,
        Content::Map { pairs, is_flow } => !is_flow && !pairs.is_empty(),
        Content::Sequence { items, is_flow } => !is_flow && !items.is_empty(),
    };
    let is_collection = !matches!(value.content, Content::Scalar(_));
    if !is_marked && is_collection {
        if text.contains('\n') || is_block && !context.is_in_flow {
            new_line(&mut before);
        } else {
            before.push(' ');
        }
    } else if !text.is_empty() && !text.starts_with('\n') {
        before.push(' ');
    }
    before
}
