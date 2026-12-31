//! Splits a body into text, outputs and tags.

use std::ops::Range;

use jsjson::JsString;

use crate::tokenizer::{SyntaxError, Tokenizer, is_blank};

pub enum Piece {
    Text(Plain),
    Output(Markup),
    Tag(Tag),
}

/// Text between tags and outputs.
pub struct Plain {
    pub whole: Range<usize>,
    /// What the whitespace control of the pieces around leaves of it.
    pub shown: Range<usize>,
}

/// A tag or an output.
pub struct Markup {
    whole: Range<usize>,
    /// What stands between the delimiters, without the hyphens and blanks at its ends.
    pub content: Range<usize>,
    trims_left: bool,
    trims_right: bool,
}

pub struct Tag {
    pub name: JsString,
    pub arguments: Range<usize>,
    markup: Markup,
}

impl Piece {
    /// The piece's source text.
    pub fn whole(&self) -> Range<usize> {
        match self {
            Piece::Text(text) => text.whole.clone(),
            Piece::Output(markup) => markup.whole.clone(),
            Piece::Tag(tag) => tag.markup.whole.clone(),
        }
    }

    fn markup(&self) -> Option<&Markup> {
        match self {
            Piece::Text(_) => None,
            Piece::Output(markup) => Some(markup),
            Piece::Tag(tag) => Some(&tag.markup),
        }
    }

    pub fn is_tag(&self, name: &str) -> bool {
        matches!(self, Piece::Tag(tag) if tag.name == name)
    }
}

impl Markup {
    fn new(units: &[u16], whole: Range<usize>, content: Range<usize>) -> Markup {
        let hyphen = u16::from(b'-');
        let trims_left = units[content.clone()].first() == Some(&hyphen);
        let trims_right = units[content.clone()].last() == Some(&hyphen);
        let mut content = content.start + usize::from(trims_left)..content.end - usize::from(trims_right);
        trim_start(units, &mut content);
        trim_end(units, &mut content);
        // One hyphen may be both the first and the last character.
        content.end = content.end.max(content.start);
        Markup { whole, content, trims_left, trims_right }
    }
}

fn trim_start(units: &[u16], span: &mut Range<usize>) {
    while span.start < span.end && is_blank(units[span.start]) {
        span.start += 1;
    }
}

fn trim_end(units: &[u16], span: &mut Range<usize>) {
    while span.start < span.end && is_blank(units[span.end - 1]) {
        span.end -= 1;
    }
}

impl Tag {
    fn new(units: &[u16], markup: Markup) -> Result<Tag, SyntaxError> {
        let mut content = Tokenizer::new(units, markup.content.clone(), 0);
        let name = if content.eat(b'#') { "#".into() } else { content.identifier().ok_or(SyntaxError)? };
        content.skip_blank();
        Ok(Tag { name, arguments: content.rest(), markup })
    }
}

/// Splits a body into its pieces.
pub fn of_body(units: &[u16]) -> Result<Vec<Piece>, SyntaxError> {
    let mut reader = Tokenizer::new(units, 0..units.len(), 0);
    let mut pieces = Vec::new();
    let mut raw = false;
    while !reader.ended() {
        let start = reader.position();
        let piece = if raw {
            raw_piece(units, &mut reader)?
        } else if stands_at(units, start, "{%") {
            tag(units, &mut reader)?
        } else if stands_at(units, start, "{{") {
            output(units, &mut reader)?
        } else {
            text(units, &mut reader)
        };
        raw = piece.is_tag("raw") || raw && !piece.is_tag("endraw");
        pieces.push(piece);
    }
    control_whitespace(units, &mut pieces);
    Ok(pieces)
}

/// Splits the arguments of a `liquid` tag into the tags on its lines.
pub fn of_lines(units: &[u16], arguments: Range<usize>) -> Result<Vec<Piece>, SyntaxError> {
    let mut reader = Tokenizer::new(units, arguments, 0);
    let mut tags = Vec::new();
    loop {
        reader.skip_blank();
        if reader.ended() {
            return Ok(tags);
        }
        let start = reader.position();
        reader.read_to("\n");
        let line = start..reader.position();
        tags.push(Piece::Tag(Tag::new(units, Markup::new(units, line.clone(), line))?));
    }
}

fn stands_at(units: &[u16], position: usize, mark: &str) -> bool {
    units[position..].iter().take(mark.len()).copied().eq(mark.bytes().map(u16::from))
}

fn text(units: &[u16], reader: &mut Tokenizer<'_>) -> Piece {
    let start = reader.position();
    let mut end = start;
    while end < units.len() && !stands_at(units, end, "{%") && !stands_at(units, end, "{{") {
        end += 1;
    }
    reader.go_to(end);
    Piece::Text(Plain { whole: start..end, shown: start..end })
}

fn tag(units: &[u16], reader: &mut Tokenizer<'_>) -> Result<Piece, SyntaxError> {
    let start = reader.position();
    if reader.read_to("%}") { tag_over(units, start..reader.position()) } else { Err(SyntaxError) }
}

fn tag_over(units: &[u16], whole: Range<usize>) -> Result<Piece, SyntaxError> {
    // The delimiters of `{%}` share a character.
    let start = whole.start + 2;
    let content = start..(whole.end - 2).max(start);
    Ok(Piece::Tag(Tag::new(units, Markup::new(units, whole, content))?))
}

/// Reads an output, whose quoted texts may hold its end.
fn output(units: &[u16], reader: &mut Tokenizer<'_>) -> Result<Piece, SyntaxError> {
    let start = reader.position();
    while !reader.ended() {
        if reader.is_at_quote() {
            reader.quoted()?;
            continue;
        }
        reader.go_to(reader.position() + 1);
        if reader.is_after("}}") {
            let end = reader.position();
            return Ok(Piece::Output(Markup::new(units, start..end, start + 2..end - 2)));
        }
    }
    Err(SyntaxError)
}

/// Reads the text of a `raw` block up to its end tag, or that tag when it is next.
fn raw_piece(units: &[u16], reader: &mut Tokenizer<'_>) -> Result<Piece, SyntaxError> {
    let next_tag = |reader: &mut Tokenizer<'_>| reader.read_to("{%").then(|| reader.position() - 2);
    let start = reader.position();
    let mut tag = next_tag(reader);
    while !reader.ended() {
        if reader.identifier().is_none_or(|name| name != "endraw") {
            tag = next_tag(reader);
            continue;
        }
        while !reader.ended() && !reader.is_after("%}") && !reader.is_after("{%") {
            reader.go_to(reader.position() + 1);
        }
        if reader.is_after("%}") {
            let tag = tag.ok_or(SyntaxError)?;
            if tag == start {
                return tag_over(units, start..reader.position());
            }
            reader.go_to(tag);
            return Ok(Piece::Text(Plain { whole: start..tag, shown: start..tag }));
        }
    }
    Err(SyntaxError)
}

/// Trims the text next to a tag or output that has a hyphen on that side, except inside `raw`.
fn control_whitespace(units: &[u16], pieces: &mut [Piece]) {
    let mut raw = false;
    for at in 0..pieces.len() {
        let Some(Markup { trims_left, trims_right, .. }) = pieces[at].markup() else { continue };
        let (trims_left, trims_right) = (*trims_left, *trims_right);
        if trims_left
            && !raw
            && let Some(Piece::Text(before)) = at.checked_sub(1).map(|before| &mut pieces[before])
        {
            trim_end(units, &mut before.shown);
        }
        raw = pieces[at].is_tag("raw") || raw && !pieces[at].is_tag("endraw");
        if trims_right
            && !raw
            && let Some(Piece::Text(after)) = pieces.get_mut(at + 1)
        {
            trim_start(units, &mut after.shown);
        }
    }
}
