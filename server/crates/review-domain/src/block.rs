//! Where a block of source text ends, by its delimiters outside strings and comments.

use std::sync::LazyLock;

use regex::Regex;

/// How a language's strings and comments read, so the delimiters inside them are not counted.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Syntax {
    /// `'` opens a string (JavaScript, Groovy) rather than a character literal or a lifetime.
    pub quoted_strings: bool,
    /// Raw strings are written `r#"…"#`, as in Rust.
    pub raw_strings: bool,
    /// Line comments start with `;` instead of `//`, as in Lisp, and there are no block comments.
    pub lisp: bool,
}

/// The block a marker opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Block {
    /// The first braced block after the marker, or the statement that ends at a `;` outside brackets before any brace.
    Braces,
    /// The parenthesised text after an opening parenthesis already read.
    Call,
}

/// The index of the line that closes the block starting at the byte `column` of the line at `start`; the last line when
/// the block is not closed.
pub(crate) fn block_end(text: &[&str], start: usize, column: usize, block: Block, syntax: Syntax) -> usize {
    let mut scan =
        Scan { syntax, block, depth: if block == Block::Call { 1 } else { 0 }, brackets: 0, within: Within::Code };
    for (index, line) in text.iter().enumerate().skip(start) {
        let mut at = if index == start { column } else { 0 };
        while at < line.len() {
            match scan.step(line, at) {
                Step::Over(length) => at += length,
                Step::Comment => break,
                Step::End => return index,
            }
        }
    }
    text.len().saturating_sub(1)
}

/// What the text at a position is part of.
#[derive(Clone, Copy)]
enum Within {
    Code,
    /// A block comment.
    Comment,
    /// A string, up to the quote that closes it.
    String(Quote),
}

#[derive(Clone, Copy)]
enum Quote {
    /// A single quote character.
    Single(char),
    /// `"""`
    Triple,
    /// `@"…"`, in which a backslash escapes nothing.
    Verbatim,
    /// `r"…"` with this many hashes, in which a backslash escapes nothing.
    Raw(usize),
}

impl Quote {
    fn escapes(self) -> bool {
        matches!(self, Quote::Single(_) | Quote::Triple)
    }

    /// The length of the closing quote the text starts with.
    fn closing(self, text: &str) -> Option<usize> {
        match self {
            Quote::Single(quote) => text.starts_with(quote).then(|| quote.len_utf8()),
            Quote::Verbatim => text.starts_with('"').then_some(1),
            Quote::Triple => text.starts_with(r#"""""#).then_some(3),
            Quote::Raw(hashes) => {
                let after = text.strip_prefix('"')?;
                let closing = after.bytes().take_while(|byte| *byte == b'#').count();
                (closing >= hashes).then_some(1 + hashes)
            }
        }
    }
}

/// What a read piece of text means for the scan.
enum Step {
    /// This many bytes are read.
    Over(usize),
    /// The rest of the line is a comment.
    Comment,
    /// The block ends here.
    End,
}

struct Scan {
    syntax: Syntax,
    block: Block,
    /// How many of the block's own delimiters are open; none before the block opens.
    depth: usize,
    /// How many brackets are open before the block opens. More may close than open: the marker can be inside some.
    brackets: isize,
    within: Within,
}

impl Scan {
    /// Reads what starts at the byte `at` of the line.
    fn step(&mut self, line: &str, at: usize) -> Step {
        let (before, rest) = line.split_at(at);
        let mut characters = rest.chars();
        let Some(character) = characters.next() else { return Step::Comment };
        match self.within {
            Within::Code => self.code(before, rest, character),
            Within::Comment if rest.starts_with("*/") => self.over(2, Within::Code),
            Within::String(quote) if character == '\\' && quote.escapes() => {
                Step::Over(1 + characters.next().map_or(0, char::len_utf8))
            }
            Within::String(quote) => match quote.closing(rest) {
                Some(length) => self.over(length, Within::Code),
                None => Step::Over(character.len_utf8()),
            },
            Within::Comment => Step::Over(character.len_utf8()),
        }
    }

    fn over(&mut self, length: usize, within: Within) -> Step {
        self.within = within;
        Step::Over(length)
    }

    fn code(&mut self, before: &str, rest: &str, character: char) -> Step {
        if rest.starts_with(if self.syntax.lisp { ";" } else { "//" }) {
            return Step::Comment;
        }
        if !self.syntax.lisp && rest.starts_with("/*") {
            return self.over(2, Within::Comment);
        }
        if rest.starts_with(r#"""""#) {
            return self.over(3, Within::String(Quote::Triple));
        }
        if self.syntax.raw_strings
            && !before.ends_with(is_word)
            && let Some((hashes, length)) = raw_string(rest)
        {
            return self.over(length, Within::String(Quote::Raw(hashes)));
        }
        if rest.starts_with("@\"") {
            return self.over(2, Within::String(Quote::Verbatim));
        }
        match character {
            '"' | '`' => self.over(1, Within::String(Quote::Single(character))),
            '\'' if self.syntax.quoted_strings => self.over(1, Within::String(Quote::Single(character))),
            // A lone quote is a Rust lifetime or a Lisp quote.
            '\'' => Step::Over(character_literal(rest).unwrap_or(1)),
            _ if self.closes(character) => Step::End,
            _ => Step::Over(character.len_utf8()),
        }
    }

    /// Counts a delimiter, and whether it ends the block.
    fn closes(&mut self, character: char) -> bool {
        let (open, close) = match self.block {
            Block::Braces => ('{', '}'),
            Block::Call => ('(', ')'),
        };
        if self.depth == 0 {
            match character {
                '(' | '[' => self.brackets += 1,
                ')' | ']' => self.brackets -= 1,
                ';' => return self.brackets <= 0,
                '{' => self.depth = 1,
                _ => {}
            }
            return false;
        }
        if character == open {
            self.depth += 1;
        } else if character == close {
            self.depth -= 1;
        }
        self.depth == 0
    }
}

fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// The hashes of the raw string opening (`r#"`, `br"`) the text starts with, and the opening's length.
fn raw_string(text: &str) -> Option<(usize, usize)> {
    let opened = text.strip_prefix('b').unwrap_or(text).strip_prefix('r')?;
    let quoted = opened.trim_start_matches('#');
    let string = quoted.strip_prefix('"')?;
    Some((opened.len() - quoted.len(), text.len() - string.len()))
}

/// The length of the character literal the text starts with: one character or one escape between single quotes. A
/// character outside the basic multilingual plane is none, as it takes two places in a JavaScript string.
fn character_literal(text: &str) -> Option<usize> {
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        js::ascii_pattern(concat!(
            r"^'(\\(u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|[^\n\r\x{2028}\x{2029}\x{10000}-\x{10FFFF}])",
            r"|[^\\'\x{10000}-\x{10FFFF}])'",
        ))
    });
    LITERAL.find(text).map(|literal| literal.end())
}
