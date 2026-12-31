//! The tokens of a text.
//!
//! Block collections have no brackets, so the scanner derives where they begin and end from the indentation, and a
//! key without a `?` is recognised only at its `:`. Until then the scanner remembers the token a key may begin with
//! and puts the tokens for the key, and for a mapping that begins with it, in front of that token.

use std::collections::{HashMap, VecDeque};

use crate::comments::Comments;
use crate::error::Fault;
use crate::reader::{Mark, Reader, is_blank, is_blank_break_or_end, is_break, is_break_or_end};

/// How deep flow collections may nest, and how many block collections may be open.
const MAX_LEVELS: usize = 10_000;
/// How far from its beginning the `:` of a key without a `?` may stand.
const MAX_KEY_LENGTH: usize = 1024;

#[derive(Debug)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub start: Mark,
    /// Where the scanner stood when it had the token: behind an indicator, and for others behind the white space it
    /// had to look over too.
    pub end: Mark,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    StreamStart,
    StreamEnd,
    VersionDirective {
        major: u8,
        minor: u8,
    },
    TagDirective {
        handle: String,
        prefix: String,
    },
    DocumentStart,
    DocumentEnd,
    BlockSequenceStart,
    BlockMappingStart,
    BlockEnd,
    FlowSequenceStart,
    FlowSequenceEnd,
    FlowMappingStart,
    FlowMappingEnd,
    BlockEntry,
    FlowEntry,
    Key,
    Value,
    Alias(String),
    Anchor(String),
    /// A tag without a handle is a whole one, `!<…>`, or the non-specific tag `!`.
    Tag {
        handle: Option<String>,
        suffix: String,
    },
    Scalar {
        value: String,
        style: ScalarStyle,
    },
}

/// How a text writes a scalar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScalarStyle {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
}

/// The place where a key without a `?` may begin.
struct SimpleKey {
    possible: bool,
    /// Whether nothing but a key may stand here.
    required: bool,
    /// The number of its first token among all tokens of the text.
    token: usize,
    mark: Mark,
}

pub(crate) struct Scanner<'t> {
    pub reader: Reader<'t>,
    /// The tokens scanned and not taken yet.
    pub tokens: VecDeque<Token>,
    /// How many tokens were taken.
    taken: usize,
    pub comments: Comments,
    /// How many flow collections are open.
    pub flow_level: usize,
    /// The column of the innermost open block collection; None outside of all.
    pub indent: Option<usize>,
    /// The columns of the block collections around it.
    indents: Vec<Option<usize>>,
    pub simple_key_allowed: bool,
    /// The place a key may begin, for the block context and each open flow collection.
    simple_keys: Vec<SimpleKey>,
    /// The index in `simple_keys` by token.
    simple_keys_by_token: HashMap<usize, usize>,
    /// A fault the scanner went on after. The text is refused at the next event, unless another fault comes first.
    pub put_aside: Option<Fault>,
}

impl<'t> Scanner<'t> {
    pub fn new(text: &'t [u8]) -> Scanner<'t> {
        let start = Mark::default();
        Scanner {
            reader: Reader::new(text),
            tokens: VecDeque::new(),
            taken: 0,
            comments: Comments::default(),
            flow_level: 0,
            indent: None,
            indents: Vec::new(),
            simple_key_allowed: true,
            simple_keys: vec![SimpleKey { possible: false, required: false, token: 0, mark: start }],
            simple_keys_by_token: HashMap::new(),
            put_aside: None,
        }
    }

    /// The next token.
    pub fn peek(&mut self) -> Result<&mut Token, Fault> {
        while !self.is_first_token_settled()? {
            self.scan_token()?;
        }
        let token = &mut self.tokens[0];
        self.comments.take_for(token);
        Ok(token)
    }

    /// Removes the next token.
    pub fn take(&mut self) -> Option<Token> {
        self.taken += 1;
        self.tokens.pop_front()
    }

    pub fn put_aside(&mut self, fault: Fault) {
        self.put_aside = Some(fault.after(self.put_aside.take()));
    }

    /// Whether the first token in the queue can be taken: no key can begin with it any more, and two tokens follow
    /// it, so that the comments behind it are known.
    fn is_first_token_settled(&mut self) -> Result<bool, Fault> {
        if self.tokens.len() < 3 {
            return Ok(false);
        }
        match self.simple_keys_by_token.get(&self.taken) {
            Some(&key) => Ok(!self.is_simple_key_possible(key)?),
            None => Ok(true),
        }
    }

    fn scan_token(&mut self) -> Result<(), Fault> {
        if self.tokens.is_empty() && self.taken == 0 {
            let mark = self.reader.mark;
            self.push(TokenKind::StreamStart, mark);
            return Ok(());
        }

        let before = self.reader.mark;
        self.skip_to_token()?;
        self.end_blocks(Some(self.reader.mark.column), before);
        // The longest indicator is `--- `.
        self.reader.ensure(4)?;

        let mark = self.reader.mark;
        match self.reader.current() {
            '\0' => return self.scan_stream_end(),
            '%' if mark.column == 0 => return self.scan_directive(),
            '-' if self.reader.at_document_indicator() => {
                return self.scan_document_indicator(TokenKind::DocumentStart);
            }
            '.' if self.reader.at_document_indicator() => {
                return self.scan_document_indicator(TokenKind::DocumentEnd);
            }
            _ => {}
        }

        self.scan_content_token()?;
        // A comment behind a `-` stands above what follows, so it waits for the next token.
        if self.tokens.back().is_some_and(|last| last.kind == TokenKind::BlockEntry) {
            return Ok(());
        }
        self.skip_line_comment()
    }

    fn scan_content_token(&mut self) -> Result<(), Fault> {
        let in_flow = self.flow_level > 0;
        let separated = is_blank_break_or_end(self.reader.peek(1));
        match self.reader.current() {
            '[' => self.scan_flow_start(TokenKind::FlowSequenceStart),
            '{' => self.scan_flow_start(TokenKind::FlowMappingStart),
            ']' => self.scan_flow_end(TokenKind::FlowSequenceEnd),
            '}' => self.scan_flow_end(TokenKind::FlowMappingEnd),
            ',' => self.scan_flow_entry(),
            '-' if separated => self.scan_block_entry(),
            '?' if in_flow || separated => self.scan_key(),
            ':' if in_flow || separated => self.scan_value(),
            '*' => self.scan_alias(),
            '&' => self.scan_anchor(),
            '!' => self.scan_tag(),
            '|' if !in_flow => self.scan_block_scalar(ScalarStyle::Literal),
            '>' if !in_flow => self.scan_block_scalar(ScalarStyle::Folded),
            '\'' => self.scan_quoted_scalar(ScalarStyle::SingleQuoted),
            '"' => self.scan_quoted_scalar(ScalarStyle::DoubleQuoted),
            '\t' | '#' | '%' | '@' | '`' | '|' | '>' => {
                let mark = self.reader.mark;
                Err(Fault::of_token("found character that cannot start any token", mark, mark))
            }
            _ => self.scan_plain_scalar(),
        }
    }

    /// Appends a token that ends here.
    pub fn push(&mut self, kind: TokenKind, start: Mark) {
        self.tokens.push_back(Token { kind, start, end: self.reader.mark });
    }

    /// Puts a token without extent in front of the token of that number, or at the end when that one was taken.
    fn insert(&mut self, number: usize, kind: TokenKind, at: Mark) {
        let index = number.checked_sub(self.taken).unwrap_or(self.tokens.len());
        self.tokens.insert(index, Token { kind, start: at, end: at });
    }

    /// The number the next token gets.
    fn next_number(&self) -> usize {
        self.taken + self.tokens.len()
    }

    /// Whether a key can still begin at the place of `simple_keys[index]`: it must end on its line, and soon.
    fn is_simple_key_possible(&mut self, index: usize) -> Result<bool, Fault> {
        let here = self.reader.mark;
        let Some(key) = self.simple_keys.get_mut(index).filter(|key| key.possible) else {
            return Ok(false);
        };
        if key.mark.line < here.line || key.mark.index + MAX_KEY_LENGTH < here.index {
            if key.required {
                return Err(Fault::of_token("could not find expected ':'", key.mark, here));
            }
            key.possible = false;
        }
        Ok(key.possible)
    }

    /// Remembers that a key may begin with the token to be scanned.
    pub fn save_simple_key(&mut self) -> Result<(), Fault> {
        if !self.simple_key_allowed {
            return Ok(());
        }
        let mark = self.reader.mark;
        let required = self.flow_level == 0 && self.indent == Some(mark.column);
        let token = self.next_number();
        self.remove_simple_key()?;
        *self.simple_key() = SimpleKey { possible: true, required, token, mark };
        self.simple_keys_by_token.insert(token, self.simple_keys.len() - 1);
        Ok(())
    }

    /// Forgets the key that may have begun in the innermost collection.
    pub fn remove_simple_key(&mut self) -> Result<(), Fault> {
        let here = self.reader.mark;
        let key = self.simple_key();
        if !key.possible {
            return Ok(());
        }
        if key.required {
            return Err(Fault::of_token("could not find expected ':'", key.mark, here));
        }
        key.possible = false;
        let token = key.token;
        self.simple_keys_by_token.remove(&token);
        Ok(())
    }

    fn simple_key(&mut self) -> &mut SimpleKey {
        self.simple_keys.last_mut().expect("the block context always has its place")
    }

    /// Opens a block collection when this column is further in than the innermost one. Its token goes in front of the
    /// token `number`, or to the end.
    fn begin_block(
        &mut self,
        column: usize,
        number: Option<usize>,
        kind: TokenKind,
        mark: Mark,
    ) -> Result<(), Fault> {
        if self.flow_level > 0 || self.indent >= Some(column) {
            return Ok(());
        }
        self.indents.push(self.indent);
        self.indent = Some(column);
        if self.indents.len() > MAX_LEVELS {
            let context = self.simple_key().mark;
            return Err(Fault::of_token("exceeded max depth of 10000", context, self.reader.mark));
        }
        self.insert(number.unwrap_or(self.next_number()), kind, mark);
        Ok(())
    }

    /// Closes the block collections that are further in than this column; None closes all. `scanned_from` is where the
    /// white space and the comments before this place begin.
    fn end_blocks(&mut self, column: Option<usize>, scanned_from: Mark) {
        if self.flow_level > 0 {
            return;
        }
        let mut end = Mark { index: scanned_from.index.saturating_sub(1), ..scanned_from };
        while self.indent > column {
            end = self.comments.end_of_block(self.indent, end);
            self.tokens.push_back(Token { kind: TokenKind::BlockEnd, start: end, end });
            self.indent = self.indents.pop().flatten();
        }
    }

    fn scan_stream_end(&mut self) -> Result<(), Fault> {
        // The end of the text ends its last line.
        if self.reader.mark.column != 0 {
            self.reader.mark.column = 0;
            self.reader.mark.line += 1;
        }
        self.end_document_content()?;
        let mark = self.reader.mark;
        self.push(TokenKind::StreamEnd, mark);
        Ok(())
    }

    fn end_document_content(&mut self) -> Result<(), Fault> {
        self.end_blocks(None, self.reader.mark);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        Ok(())
    }

    fn scan_document_indicator(&mut self, kind: TokenKind) -> Result<(), Fault> {
        self.end_document_content()?;
        let start = self.reader.mark;
        for _ in 0..3 {
            self.reader.take();
        }
        self.push(kind, start);
        Ok(())
    }

    /// Appends the token of the character here.
    fn push_indicator(&mut self, kind: TokenKind) {
        let start = self.reader.mark;
        self.reader.take();
        self.push(kind, start);
    }

    fn scan_flow_start(&mut self, kind: TokenKind) -> Result<(), Fault> {
        self.save_simple_key()?;
        let mark = self.reader.mark;
        let token = self.next_number();
        self.simple_keys.push(SimpleKey { possible: false, required: false, token, mark });
        self.flow_level += 1;
        if self.flow_level > MAX_LEVELS {
            return Err(Fault::of_token("exceeded max depth of 10000", mark, mark));
        }
        self.simple_key_allowed = true;
        self.push_indicator(kind);
        Ok(())
    }

    fn scan_flow_end(&mut self, kind: TokenKind) -> Result<(), Fault> {
        self.remove_simple_key()?;
        if self.flow_level > 0 {
            self.flow_level -= 1;
            // An empty collection still has the number of its own first token here, so a key that may begin with the
            // collection is no longer waited for.
            if let Some(key) = self.simple_keys.pop() {
                self.simple_keys_by_token.remove(&key.token);
            }
        }
        self.simple_key_allowed = false;
        self.push_indicator(kind);
        Ok(())
    }

    fn scan_flow_entry(&mut self) -> Result<(), Fault> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        self.push_indicator(TokenKind::FlowEntry);
        Ok(())
    }

    fn scan_block_entry(&mut self) -> Result<(), Fault> {
        // Inside a flow collection the parser refuses it, naming where that collection begins.
        if self.flow_level == 0 {
            let refusal = "block sequence entries are not allowed in this context";
            self.begin_block_here(TokenKind::BlockSequenceStart, refusal)?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        self.push_indicator(TokenKind::BlockEntry);
        Ok(())
    }

    fn scan_key(&mut self) -> Result<(), Fault> {
        if self.flow_level == 0 {
            self.begin_block_here(TokenKind::BlockMappingStart, "mapping keys are not allowed in this context")?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = self.flow_level == 0;
        self.push_indicator(TokenKind::Key);
        Ok(())
    }

    fn scan_value(&mut self) -> Result<(), Fault> {
        if self.is_simple_key_possible(self.simple_keys.len() - 1)? {
            let &mut SimpleKey { token, mark, .. } = self.simple_key();
            self.insert(token, TokenKind::Key, mark);
            self.begin_block(mark.column, Some(token), TokenKind::BlockMappingStart, mark)?;
            self.simple_key().possible = false;
            self.simple_keys_by_token.remove(&token);
            self.simple_key_allowed = false;
        } else {
            // The value of a key with a `?`, or of an empty one.
            if self.flow_level == 0 {
                let refusal = "mapping values are not allowed in this context";
                self.begin_block_here(TokenKind::BlockMappingStart, refusal)?;
            }
            self.simple_key_allowed = self.flow_level == 0;
        }
        self.push_indicator(TokenKind::Value);
        Ok(())
    }

    /// Opens a block collection at this place if there is none, or refuses to where no key may begin.
    fn begin_block_here(&mut self, kind: TokenKind, refusal: &'static str) -> Result<(), Fault> {
        let mark = self.reader.mark;
        if !self.simple_key_allowed {
            return Err(Fault::of_token(refusal, mark, mark));
        }
        self.begin_block(mark.column, None, kind, mark)
    }

    /// Passes white space, line breaks and comments.
    fn skip_to_token(&mut self) -> Result<(), Fault> {
        let scanned_from = self.reader.mark;
        loop {
            self.reader.ensure(1)?;
            if self.reader.mark.column == 0 && self.reader.at_byte_order_mark() {
                self.reader.take();
                self.reader.ensure(1)?;
            }
            // A tab does not indent: where a line may begin a key it is no white space.
            let tabs = self.flow_level > 0 || !self.simple_key_allowed;
            while self.reader.current() == ' ' || tabs && self.reader.current() == '\t' {
                self.reader.take();
                self.reader.ensure(1)?;
            }

            if self.reader.current() == '#' {
                self.scan_comments(scanned_from)?;
            }

            if !is_break(self.reader.current()) {
                return Ok(());
            }
            self.reader.ensure(2)?;
            self.reader.skip_break();
            if self.flow_level == 0 {
                self.simple_key_allowed = true;
            }
        }
    }

    fn scan_directive(&mut self) -> Result<(), Fault> {
        self.end_document_content()?;
        let start = self.reader.mark;
        self.reader.take();
        let name = self.scan_word()?;
        if name.is_empty() {
            return Err(self.fault_since(start, "could not find expected directive name"));
        }
        if !is_blank_break_or_end(self.reader.current()) {
            return Err(self.fault_since(start, "found unexpected non-alphabetical character"));
        }
        let kind = match name.as_str() {
            "YAML" => self.scan_version_directive(start)?,
            "TAG" => self.scan_tag_directive(start)?,
            _ => return Err(self.fault_since(start, "found unknown directive name")),
        };
        self.finish_line(start)?;
        self.push(kind, start);
        Ok(())
    }

    /// Passes what may stand behind a directive or the header of a block scalar: white space, a comment, the break.
    pub fn finish_line(&mut self, start: Mark) -> Result<(), Fault> {
        self.reader.skip_blanks()?;
        if self.reader.current() == '#' {
            self.reader.skip_line()?;
        }
        if !is_break_or_end(self.reader.current()) {
            return Err(self.fault_since(start, "did not find expected comment or line break"));
        }
        if is_break(self.reader.current()) {
            self.reader.ensure(2)?;
            self.reader.skip_break();
        }
        Ok(())
    }

    /// A fault of the token that began at `start`, found here.
    pub fn fault_since(&self, start: Mark, problem: &'static str) -> Fault {
        Fault::of_token(problem, start, self.reader.mark)
    }

    /// Takes letters, digits, `_` and `-`.
    fn scan_word(&mut self) -> Result<String, Fault> {
        let mut word = String::new();
        self.reader.ensure(1)?;
        while is_word(self.reader.current()) {
            word.push(self.reader.take());
            self.reader.ensure(1)?;
        }
        Ok(word)
    }

    fn scan_version_directive(&mut self, start: Mark) -> Result<TokenKind, Fault> {
        self.reader.skip_blanks()?;
        let major = self.scan_version_number(start)?;
        if self.reader.current() != '.' {
            return Err(self.fault_since(start, "did not find expected digit or '.' character"));
        }
        self.reader.take();
        let minor = self.scan_version_number(start)?;
        Ok(TokenKind::VersionDirective { major, minor })
    }

    fn scan_version_number(&mut self, start: Mark) -> Result<u8, Fault> {
        let (mut number, mut length) = (0, 0);
        self.reader.ensure(1)?;
        while let Some(digit) = self.reader.current().to_digit(10) {
            length += 1;
            if length > 2 {
                return Err(self.fault_since(start, "found extremely long version number"));
            }
            number = number * 10 + digit as u8;
            self.reader.take();
            self.reader.ensure(1)?;
        }
        if length == 0 {
            return Err(self.fault_since(start, "did not find expected version number"));
        }
        Ok(number)
    }

    fn scan_tag_directive(&mut self, start: Mark) -> Result<TokenKind, Fault> {
        self.reader.skip_blanks()?;
        let handle = self.scan_tag_handle(start)?;
        if handle != "!" && !is_named_handle(&handle) {
            return Err(self.fault_since(start, "did not find expected '!'"));
        }
        self.reader.ensure(1)?;
        if !is_blank(self.reader.current()) {
            return Err(self.fault_since(start, "did not find expected whitespace"));
        }
        self.reader.skip_blanks()?;
        let prefix = self.scan_tag_uri("", start)?;
        self.reader.ensure(1)?;
        if !is_blank_break_or_end(self.reader.current()) {
            return Err(self.fault_since(start, "did not find expected whitespace or line break"));
        }
        Ok(TokenKind::TagDirective { handle, prefix })
    }

    fn scan_alias(&mut self) -> Result<(), Fault> {
        let start = self.reader.mark;
        let name = self.scan_anchor_name()?;
        self.push(TokenKind::Alias(name), start);
        Ok(())
    }

    fn scan_anchor(&mut self) -> Result<(), Fault> {
        let start = self.reader.mark;
        let name = self.scan_anchor_name()?;
        self.push(TokenKind::Anchor(name), start);
        Ok(())
    }

    fn scan_anchor_name(&mut self) -> Result<String, Fault> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let start = self.reader.mark;
        self.reader.take();
        let name = self.scan_word()?;
        let next = self.reader.current();
        if name.is_empty()
            || !is_blank_break_or_end(next) && !matches!(next, '?' | ':' | ',' | ']' | '}' | '%' | '@' | '`')
        {
            return Err(self.fault_since(start, "did not find expected alphabetic or numeric character"));
        }
        Ok(name)
    }

    fn scan_tag(&mut self) -> Result<(), Fault> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let start = self.reader.mark;
        let (handle, suffix) = if self.reader.peek(1) == '<' {
            self.reader.take();
            self.reader.take();
            let tag = self.scan_tag_uri("", start)?;
            if self.reader.current() != '>' {
                return Err(self.fault_since(start, "did not find the expected '>'"));
            }
            self.reader.take();
            (None, tag)
        } else {
            let handle = self.scan_tag_handle(start)?;
            if is_named_handle(&handle) {
                let suffix = self.scan_tag_uri("", start)?;
                (Some(handle), suffix)
            } else {
                // What looked like a handle is the beginning of the suffix.
                let suffix = self.scan_tag_uri(&handle, start)?;
                if suffix.is_empty() { (None, "!".to_owned()) } else { (Some("!".to_owned()), suffix) }
            }
        };
        self.reader.ensure(1)?;
        if !is_blank_break_or_end(self.reader.current()) {
            return Err(self.fault_since(start, "did not find expected whitespace or line break"));
        }
        self.push(TokenKind::Tag { handle, suffix }, start);
        Ok(())
    }

    /// Takes `!`, `!!` or `!name!`, or what a tag without such a handle begins with, `!` or `!name`.
    fn scan_tag_handle(&mut self, start: Mark) -> Result<String, Fault> {
        if self.reader.current() != '!' {
            return Err(self.fault_since(start, "did not find expected '!'"));
        }
        let mut handle = String::from(self.reader.take());
        handle += &self.scan_word()?;
        if self.reader.current() == '!' {
            handle.push(self.reader.take());
        }
        Ok(handle)
    }

    /// Takes the characters a tag may hold. `head` is the beginning of the tag that was taken as a handle: its `!`
    /// is not part of the answer.
    fn scan_tag_uri(&mut self, head: &str, start: Mark) -> Result<String, Fault> {
        let mut uri = head.strip_prefix('!').unwrap_or(head).to_owned();
        self.reader.ensure(1)?;
        while is_uri_character(self.reader.current()) {
            if self.reader.current() == '%' {
                self.scan_uri_escapes(&mut uri, start)?;
            } else {
                uri.push(self.reader.take());
            }
            self.reader.ensure(1)?;
        }
        if head.is_empty() && uri.is_empty() {
            return Err(self.fault_since(start, "did not find expected tag URI"));
        }
        Ok(uri)
    }

    /// Takes the escapes that make one UTF-8 character. A sequence that has the right length and still is no
    /// character becomes U+FFFD.
    fn scan_uri_escapes(&mut self, uri: &mut String, start: Mark) -> Result<(), Fault> {
        let mut octets = Vec::with_capacity(4);
        let mut width = 1;
        while octets.len() < width {
            self.reader.ensure(3)?;
            let digits = (self.reader.peek(1).to_digit(16), self.reader.peek(2).to_digit(16));
            let ('%', (Some(high), Some(low))) = (self.reader.current(), digits) else {
                return Err(self.fault_since(start, "did not find URI escaped octet"));
            };
            let octet = (high << 4 | low) as u8;
            if octets.is_empty() {
                width = match octet {
                    0x00..=0x7F => 1,
                    0xC0..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF7 => 4,
                    _ => return Err(self.fault_since(start, "found an incorrect leading UTF-8 octet")),
                };
            } else if octet & 0xC0 != 0x80 {
                return Err(self.fault_since(start, "found an incorrect trailing UTF-8 octet"));
            }
            octets.push(octet);
            for _ in 0..3 {
                self.reader.take();
            }
        }
        uri.push_str(&String::from_utf8_lossy(&octets));
        Ok(())
    }
}

fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
}

/// Whether what [`Scanner::scan_tag_handle`] took is `!!` or `!name!`.
fn is_named_handle(handle: &str) -> bool {
    handle.len() > 1 && handle.ends_with('!')
}

fn is_uri_character(character: char) -> bool {
    is_word(character)
        || matches!(character, ';' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | ',' | '.' | '!' | '~')
        || matches!(character, '*' | '\'' | '(' | ')' | '[' | ']' | '%')
}
