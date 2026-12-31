//! Layouts that libyaml takes and that are refused here: flow collections and quoted scalars whose later lines are not
//! indented enough, and a flow collection as a key behind white space.

use yaml::{Content, NodeId, ScalarStyle};

use super::source::{Source, is_blank};

/// A place in the text: a line and a character of it, from zero.
type Place = (usize, usize);

impl Source<'_> {
    /// Whether each flow collection inside a block collection, and each quoted scalar, that continues on more lines is
    /// indented past the block item that holds it.
    pub(super) fn is_indented(&self, root: NodeId) -> bool {
        // Each node with the least indentation of its later lines, and whether a flow collection holds it.
        let mut pending = vec![(root, 0, false)];
        while let Some((id, indentation, in_flow)) = pending.pop() {
            let node = self.node(id);
            let place = (node.line - 1, node.column - 1);
            match &node.content {
                Content::Mapping { flow: true, .. } | Content::Sequence { flow: true, .. }
                    if !in_flow && !self.indents_flow(place, indentation) =>
                {
                    return false;
                }
                Content::Mapping { pairs, flow } => {
                    for &(key, value) in pairs {
                        let indentation = if *flow { indentation } else { self.node(key).column };
                        pending.extend([(key, indentation, *flow), (value, indentation, *flow)]);
                    }
                }
                Content::Sequence { items, flow } => {
                    let indentation = if *flow { indentation } else { node.column };
                    pending.extend(items.iter().map(|item| (*item, indentation, *flow)));
                }
                Content::Scalar { style: ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted, .. }
                    if !self.indents_quoted(place, indentation) =>
                {
                    return false;
                }
                Content::Scalar { .. } | Content::Alias { .. } => {}
            }
        }
        true
    }

    /// Whether each later line of a quoted scalar that is not blank is indented far enough, and at the top level none is
    /// a document marker.
    fn indents_quoted(&self, (line, column): Place, indentation: usize) -> bool {
        // The scalar begins behind its properties.
        let characters = self.lines.get(line).and_then(|line| line.get(column..)).unwrap_or_default();
        let Some(opening) = characters.iter().position(|character| matches!(character, '"' | '\'')) else {
            return true;
        };
        let Some((end, _)) = self.behind_quoted((line, column + opening)) else { return true };
        self.lines[line + 1..=end].iter().all(|line| {
            if indentation == 0 {
                return !is_document_marker(line);
            }
            let indent = indent_of(line);
            indent == line.len() || indent >= indentation
        })
    }

    /// Whether each line a flow collection continues on is indented far enough and none is a document marker. The line
    /// that closes the outermost collection may be indented one column less.
    fn indents_flow(&self, (mut line, mut column): Place, indentation: usize) -> bool {
        let mut depth = 0;
        // Whether the next character that is not white space begins a node: a quote there opens a quoted scalar, and one
        // inside a plain scalar (`it's`) is content.
        let mut at_scalar = false;
        let mut behind_quoted = false;
        while let Some(mut characters) = self.lines.get(line) {
            if depth > 0 {
                column = characters.iter().take_while(|character| is_blank(character)).count();
                let first = characters.get(column).copied();
                if first.is_some_and(|first| first != '#') {
                    let indent = indent_of(characters);
                    let closes = indent + 1 == indentation && depth == 1 && matches!(first, Some(']' | '}'));
                    if (indent < indentation || is_document_marker(characters)) && !closes {
                        return false;
                    }
                }
            }
            while let Some(&character) = characters.get(column) {
                let mut is_quoted = false;
                match character {
                    ' ' | '\t' => is_quoted = behind_quoted,
                    '[' | '{' => {
                        depth += 1;
                        at_scalar = true;
                    }
                    ']' | '}' if depth > 0 => {
                        depth -= 1;
                        if depth == 0 {
                            return true;
                        }
                        at_scalar = false;
                    }
                    '#' if column == 0 || is_blank(&characters[column - 1]) => {
                        behind_quoted = false;
                        break;
                    }
                    ',' if depth > 0 => at_scalar = true,
                    ':' | '?' if depth > 0 => {
                        // An indicator only before white space, a flow indicator or the end of the line, or a colon
                        // behind a quoted key; otherwise a part of a plain scalar.
                        let next = characters.get(column + 1);
                        at_scalar = next
                            .is_none_or(|next| matches!(next, ' ' | '\t' | ',' | '[' | ']' | '{' | '}'))
                            || character == ':' && behind_quoted;
                    }
                    '"' | '\'' if depth > 0 && at_scalar => {
                        let Some((end, behind)) = self.behind_quoted((line, column)) else { return true };
                        (line, column) = (end, behind - 1);
                        characters = &self.lines[line];
                        at_scalar = false;
                        is_quoted = true;
                    }
                    _ => at_scalar = false,
                }
                behind_quoted = is_quoted;
                column += 1;
            }
            line += 1;
            column = 0;
        }
        true
    }

    /// The place behind the quoted scalar that begins at the place; None when nothing closes it.
    fn behind_quoted(&self, (line, column): Place) -> Option<Place> {
        let quote = *self.lines.get(line)?.get(column)?;
        let mut column = column + 1;
        for (line, characters) in self.lines.iter().enumerate().skip(line) {
            while let Some(&character) = characters.get(column) {
                let is_escape = quote == '"' && character == '\\'
                    || quote == '\'' && character == quote && characters.get(column + 1) == Some(&quote);
                if character == quote && !is_escape {
                    return Some((line, column + 1));
                }
                column += if is_escape { 2 } else { 1 };
            }
            column = 0;
        }
        None
    }

    /// Whether a pair of a block mapping is refused for its key: a flow collection as an implicit key, when white space, a
    /// blank line or a comment separates it from the value of the pair before. A value that ends in a block scalar takes
    /// the indentation of the line behind it.
    pub(super) fn refuses_flow_key(&self, value_before: NodeId, key: NodeId) -> bool {
        let key = self.node(key);
        if !matches!(key.content, Content::Mapping { flow: true, .. } | Content::Sequence { flow: true, .. }) {
            return false;
        }
        let indent = key.column - 1;
        let is_first = self.lines.get(key.line - 1).and_then(|line| line.get(..indent));
        if key.line < 2 || !is_first.is_some_and(|before| before.iter().all(|character| *character == ' ')) {
            // An explicit key, or a key on the line of a sequence entry.
            return false;
        }
        let is_block_scalar = match &self.node(self.last_part(value_before)).content {
            // No value: the white space belongs to the pair that is still open.
            Content::Scalar { value, style: ScalarStyle::Plain } if value.is_empty() => return false,
            Content::Scalar { style, .. } => matches!(style, ScalarStyle::Literal | ScalarStyle::Folded),
            _ => false,
        };
        let line_before = &self.lines[key.line - 2];
        let start = line_before.iter().take_while(|character| is_blank(character)).count();
        let is_empty = start == line_before.len();
        let is_comment = line_before.get(start) == Some(&'#');
        if is_block_scalar {
            is_empty || is_comment && start <= indent
        } else {
            indent > 0 || is_empty || is_comment
        }
    }

    /// The node that ends a value written as block collections.
    fn last_part(&self, mut id: NodeId) -> NodeId {
        loop {
            let last = match self.content(id) {
                Content::Mapping { pairs, flow: false } => pairs.last().map(|(_, value)| *value),
                Content::Sequence { items, flow: false } => items.last().copied(),
                _ => None,
            };
            let Some(last) = last else { return id };
            id = last;
        }
    }
}

/// How many spaces a line begins with.
fn indent_of(line: &[char]) -> usize {
    line.iter().take_while(|character| **character == ' ').count()
}

/// Whether the line begins with `---` or `...` alone.
fn is_document_marker(line: &[char]) -> bool {
    matches!(
        line,
        ['-', '-', '-'] | ['-', '-', '-', ' ' | '\t', ..] | ['.', '.', '.'] | ['.', '.', '.', ' ' | '\t', ..]
    )
}
