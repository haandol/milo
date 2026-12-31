//! Repairs of a text libyaml refuses where it is read here, each taken only when the text it makes is read as the
//! original is meant.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use yaml::{Content, Documents, Node, ScalarStyle};

use super::documents_of;
use super::placeholders::Placeholders;
use crate::values::Refused;

/// Reads a text libyaml refused after the repairs that make it readable: names of anchors libyaml does not take, tabs
/// that are white space here and refused there (before a comment, behind an indicator), then keys left empty. Answers
/// the document with the text it was read from.
pub(super) fn repaired(text: &str, marks: &mut Placeholders) -> Result<(Documents, String), Refused> {
    let named = marks.rename_anchors(text);
    let tabbed = without_tabs(&named);
    let mut candidates = vec![named];
    if tabbed != candidates[0] {
        candidates.push(tabbed);
    }
    for candidate in candidates {
        if candidate != text
            && let Ok(documents) = documents_of(&candidate)
            && (documents.roots.is_empty() || reads_names(&documents, marks))
        {
            return Ok((documents, candidate));
        }
        for with_empty_keys in [with_empty_block_keys, with_empty_flow_keys] {
            if let Ok((documents, changed)) = with_empty_keys(&candidate)
                && reads_names(&documents, marks)
            {
                return Ok((documents, changed));
            }
        }
    }
    Err(Refused)
}

/// Whether every name given to an anchor is one of an anchor or an alias of the document, and not a part of a text.
fn reads_names(documents: &Documents, marks: &Placeholders) -> bool {
    let names = documents.nodes().flat_map(|(_, node)| {
        let alias = if let Content::Alias { name, .. } = &node.content { Some(name) } else { None };
        [node.anchor.as_ref(), alias]
    });
    let read: HashSet<&str> = names.flatten().map(String::as_str).collect();
    marks.names().all(|name| read.contains(name.as_str()))
}

/// Removes the tabs that indent a comment line, and turns into spaces those that separate an indicator (`- `, `: `) from
/// what follows.
fn without_tabs(text: &str) -> String {
    /// A line whose value is the header of a block scalar.
    static BLOCK_HEADER: LazyLock<Regex> =
        LazyLock::new(|| js::ascii_pattern(r"(?:^|[ \t:-])[|>][0-9+-]*[ \t]*(?:#.*)?$"));

    // A line indented with a tab inside a block scalar, or right behind one, is not read here either, so it stays. This
    // is the indentation of the header.
    let mut in_block = None;
    let line_without_tabs = |line: &str| {
        let rest = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - line.trim_start_matches(' ').len();
        if in_block.is_some_and(|header| indent <= header) && !rest.is_empty() && !line[indent..].starts_with('\t')
        {
            in_block = None;
        }
        if BLOCK_HEADER.is_match(line) {
            in_block = Some(indent);
            return line.to_owned();
        }
        if in_block.is_some() {
            return line.to_owned();
        }
        let is_comment = rest.is_empty() || rest.starts_with('#');
        if is_comment && line[..line.len() - rest.len()].contains('\t') {
            return rest.to_owned();
        }
        with_spaces_behind_indicators(line)
    };
    text.split('\n').map(line_without_tabs).collect::<Vec<_>>().join("\n")
}

fn with_spaces_behind_indicators(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut quote = None;
    let mut before = [None, None];
    let mut in_tabs = false;
    for character in line.chars() {
        in_tabs =
            character == '\t' && quote.is_none() && (in_tabs || matches!(before, [Some(':' | '-'), Some(' ')]));
        out.push(if in_tabs { ' ' } else { character });
        match quote {
            Some(open) if open == character => quote = None,
            None if matches!(character, '"' | '\'') => quote = Some(character),
            _ => {}
        }
        before = [before[1], Some(character)];
    }
    out
}

/// Reads the entries of block mappings whose key is left empty (a line `: value`, also behind the indicators of a
/// sequence), whose key is null: each such line gets an explicit empty key (`?`) before its `:`. A `:` that answers an
/// explicit key on the line before is that key's value and stays.
///
/// A key given that the document does not hold was a line of a scalar, so it is taken back and the text read again,
/// until every key given is a key.
fn with_empty_block_keys(text: &str) -> Result<(Documents, String), Refused> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut keyless: HashSet<usize> = (0..lines.len()).filter(|&line| lacks_block_key(&lines, line)).collect();
    while !keyless.is_empty() {
        let mut changed: Vec<String> = Vec::with_capacity(lines.len() + keyless.len());
        // The lines, counted from one, of the keys given, each with the line it was given for.
        let mut given = HashMap::new();
        for (index, line) in lines.iter().enumerate() {
            if !keyless.contains(&index) {
                changed.push((*line).to_owned());
                continue;
            }
            let (indentation, value) = line.split_at(line.find(':').unwrap_or_default());
            changed.push(format!("{indentation}?"));
            given.insert(changed.len(), index);
            changed.push(format!("{}{value}", " ".repeat(indentation.len())));
        }
        let changed = changed.join("\n");
        let documents = documents_of(&changed)?;
        let empty = empty_keys(&documents, false);
        let read: HashSet<usize> = empty.map(|key| key.line).collect();
        if !take_back(&mut keyless, given.iter().filter(|(line, _)| !read.contains(line)).map(|(_, index)| index)) {
            return Ok((documents, changed));
        }
    }
    Err(Refused)
}

/// Whether a line is an entry of a block mapping without a key.
fn lacks_block_key(lines: &[&str], index: usize) -> bool {
    let line = lines[index];
    let mut rest = line.trim_start_matches(' ');
    while let Some(entry) = rest.strip_prefix("- ") {
        rest = entry.trim_start_matches(' ');
    }
    if !is_indicator(rest, ':') {
        return false;
    }
    let indent = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let is_content = |line: &&&str| !matches!(line.trim_start_matches(' ').chars().next(), None | Some('#'));
    let answers =
        lines[..index].iter().rev().find(is_content).is_some_and(|before| {
            indent(before) == indent(line) && is_indicator(before.trim_start_matches(' '), '?')
        });
    !answers
}

/// Whether the text begins with the indicator, which white space or the end of the line follows.
fn is_indicator(text: &str, indicator: char) -> bool {
    text.strip_prefix(indicator).is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// Reads the entries of flow mappings whose key is left empty (`{: value}`), whose key is null: each such `:` gets an
/// explicit empty key (`? `) before it. A key given that the document does not hold at its place was text of a scalar,
/// so it is taken back and the text read again.
fn with_empty_flow_keys(text: &str) -> Result<(Documents, String), Refused> {
    let lines: Vec<&str> = text.split('\n').collect();
    let of_line = |(index, line)| flow_keyless_colons(line).into_iter().map(move |at| (index, at));
    let mut keyless: HashSet<(usize, usize)> = lines.iter().copied().enumerate().flat_map(of_line).collect();
    while !keyless.is_empty() {
        // The lines and columns, counted from one, of the keys given, each with the place it was given for.
        let mut given = HashMap::new();
        let mut changed = String::with_capacity(text.len() + 2 * keyless.len());
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                changed.push('\n');
            }
            let mut column = 1;
            for (at, character) in line.char_indices() {
                if keyless.contains(&(index, at)) {
                    changed.push_str("? ");
                    column += 2;
                    given.insert((index + 1, column), (index, at));
                }
                changed.push(character);
                column += 1;
            }
        }
        let documents = documents_of(&changed)?;
        let read: HashSet<_> = empty_keys(&documents, true).map(|key| (key.line, key.column)).collect();
        if !take_back(&mut keyless, given.iter().filter(|(place, _)| !read.contains(place)).map(|(_, colon)| colon))
        {
            return Ok((documents, changed));
        }
    }
    Err(Refused)
}

/// The colons of a line that follow the beginning of a flow mapping or a comma.
fn flow_keyless_colons(line: &str) -> Vec<usize> {
    let mut colons = Vec::new();
    // The last character that is not white space.
    let mut before = None;
    for (at, character) in line.char_indices() {
        let ends = line[at + character.len_utf8()..].chars().next().is_none_or(|next| " \t,}]".contains(next));
        if character == ':' && ends && matches!(before, Some('{' | ',')) {
            colons.push(at);
        }
        if !matches!(character, ' ' | '\t') {
            before = Some(character);
        }
    }
    colons
}

/// The keys of nothing in the block or in the flow mappings of a document.
fn empty_keys(documents: &Documents, in_flow: bool) -> impl Iterator<Item = &Node> {
    let keys = documents.nodes().flat_map(move |(_, node)| match &node.content {
        Content::Mapping { pairs, flow } if *flow == in_flow => pairs.as_slice(),
        _ => &[],
    });
    keys.map(|(key, _)| &documents[*key]).filter(|key| {
        let is_empty =
            matches!(&key.content, Content::Scalar { value, style: ScalarStyle::Plain } if value.is_empty());
        is_empty && key.tag.is_none()
    })
}

/// Removes places from those to give keys to; false when there is none to remove.
fn take_back<'p, P: Eq + std::hash::Hash + 'p>(
    keyless: &mut HashSet<P>,
    places: impl Iterator<Item = &'p P>,
) -> bool {
    places.filter(|place| keyless.remove(*place)).count() > 0
}
