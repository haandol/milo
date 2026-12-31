//! Cuts YAML into its indicators, scalars, comments, line breaks and the white space between them.

use crate::Unsupported;

const BYTE_ORDER_MARK: &str = "\u{FEFF}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    ByteOrderMark,
    /// Where the lines before the content end; it has no text.
    ContentStart,
    Space,
    LineBreak,
    Comment,
    /// `-`
    SequenceEntry,
    /// `:`
    MapValue,
    Comma,
    Open(Brackets),
    Close(Brackets),
    /// A plain scalar, or the text of a block scalar, which may be empty.
    Scalar,
    SingleQuoted,
    DoubleQuoted,
    /// `|` or `>` with what it says of the indentation and the last line breaks.
    BlockHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Brackets {
    Curly,
    Square,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Lexeme<'s> {
    pub kind: Kind,
    pub text: &'s str,
}

/// The lexemes of a text, which together are the text. Refused are what the editor does not print (directives, document
/// markers, anchors, aliases, tags and keys marked with `?`) and what cannot be part of a document at its place.
pub(crate) fn lex(source: &str) -> Result<Vec<Lexeme<'_>>, Unsupported> {
    let mut lexer = Lexer {
        source,
        position: 0,
        lexemes: Vec::new(),
        indent: 0,
        next_indent: 0,
        flow_level: 0,
        is_after_flow_key: false,
    };
    lexer.lines_before_content()?;
    while lexer.position < source.len() {
        if lexer.flow_level == 0 { lexer.block_content()? } else { lexer.flow_content()? }
    }
    Ok(lexer.lexemes)
}

struct Lexer<'s> {
    source: &'s str,
    /// A byte offset. Every one it takes is next to an ASCII character or an end of the text, so none splits a
    /// character.
    position: usize,
    lexemes: Vec<Lexeme<'s>>,
    /// The indentation of the current line, its first `-` and `:` included.
    indent: usize,
    /// The least indentation of a line that still belongs to the current value.
    next_indent: usize,
    /// How many brackets are open.
    flow_level: usize,
    /// Whether a colon ends a key here even with text right behind it, as in `{"a":1}`.
    is_after_flow_key: bool,
}

fn is_blank(byte: Option<u8>) -> bool {
    matches!(byte, None | Some(b' ' | b'\t' | b'\n' | b'\r'))
}

fn is_flow_indicator(byte: Option<u8>) -> bool {
    matches!(byte, Some(b',' | b'[' | b']' | b'{' | b'}'))
}

impl<'s> Lexer<'s> {
    fn byte(&self, offset: usize) -> Option<u8> {
        self.source.as_bytes().get(offset).copied()
    }

    /// The byte that many bytes ahead.
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.byte(self.position + ahead)
    }

    fn find(&self, byte: u8, from: usize) -> Option<usize> {
        let index = self.source.as_bytes().get(from..)?.iter().position(|found| *found == byte)?;
        Some(from + index)
    }

    /// Whether the line has ended at an offset.
    fn is_line_end(&self, offset: usize) -> bool {
        match self.byte(offset) {
            None | Some(b'\n') => true,
            Some(b'\r') => self.byte(offset + 1) == Some(b'\n'),
            Some(_) => false,
        }
    }

    fn is_document_marker(&self, offset: usize) -> bool {
        let marker = self.source.as_bytes().get(offset..offset + 3);
        matches!(marker, Some(b"---" | b"...")) && is_blank(self.byte(offset + 3))
    }

    /// Takes the text up to an offset as one lexeme, even when there is none.
    fn take(&mut self, kind: Kind, end: usize) {
        self.lexemes.push(Lexeme { kind, text: &self.source[self.position..end] });
        self.position = end;
    }

    fn take_indicator(&mut self, kind: Kind) {
        self.take(kind, self.position + 1);
    }

    fn take_spaces(&mut self) {
        let mut end = self.position;
        while matches!(self.byte(end), Some(b' ' | b'\t')) {
            end += 1;
        }
        if end > self.position {
            self.take(Kind::Space, end);
        }
    }

    /// Takes the spaces a line starts with, which alone are its indentation.
    fn take_indentation(&mut self) {
        self.indent = self.spaces_at(self.position);
        if self.indent > 0 {
            self.take(Kind::Space, self.position + self.indent);
        }
    }

    fn spaces_at(&self, offset: usize) -> usize {
        self.source.as_bytes().iter().skip(offset).take_while(|byte| **byte == b' ').count()
    }

    fn take_line_break(&mut self) -> bool {
        let length = match self.peek(0) {
            Some(b'\n') => 1,
            Some(b'\r') if self.peek(1) == Some(b'\n') => 2,
            _ => return false,
        };
        self.take(Kind::LineBreak, self.position + length);
        true
    }

    fn take_comment(&mut self) {
        let mut end = self.position;
        while !self.is_line_end(end) {
            end += 1;
        }
        self.take(Kind::Comment, end);
    }

    /// The comments and blank lines before the content, and the start of its first line.
    fn lines_before_content(&mut self) -> Result<(), Unsupported> {
        while self.position < self.source.len() {
            if self.source[self.position..].starts_with(BYTE_ORDER_MARK) {
                self.take(Kind::ByteOrderMark, self.position + BYTE_ORDER_MARK.len());
            }
            if self.peek(0) == Some(b'%') {
                return Err(Unsupported);
            }
            let mut content = self.position;
            while matches!(self.byte(content), Some(b' ' | b'\t')) {
                content += 1;
            }
            if self.byte(content) != Some(b'#') && !self.is_line_end(content) {
                self.take(Kind::ContentStart, self.position);
                return self.line_start();
            }
            self.take_spaces();
            if self.peek(0) == Some(b'#') {
                self.take_comment();
            }
            self.take_line_break();
        }
        Ok(())
    }

    /// The indentation of a line in block context and the indicators it starts with.
    fn line_start(&mut self) -> Result<(), Unsupported> {
        if self.is_document_marker(self.position) {
            return Err(Unsupported);
        }
        self.take_indentation();
        if self.next_indent > self.indent && !is_blank(self.peek(1)) {
            self.next_indent = self.indent;
        }
        while let Some(indicator) = self.peek(0).filter(|_| is_blank(self.peek(1))) {
            let kind = match indicator {
                b'-' => Kind::SequenceEntry,
                b':' => Kind::MapValue,
                b'?' => return Err(Unsupported),
                _ => break,
            };
            let start = self.position;
            self.take_indicator(kind);
            self.take_spaces();
            self.next_indent = self.indent + 1;
            self.indent += self.position - start;
        }
        Ok(())
    }

    fn block_content(&mut self) -> Result<(), Unsupported> {
        self.take_spaces();
        self.take_indicators()?;
        match self.peek(0) {
            Some(b'{') => self.open(Brackets::Curly),
            Some(b'[') => self.open(Brackets::Square),
            Some(b'"') => self.double_quoted()?,
            Some(b'\'') => self.single_quoted()?,
            Some(b'|' | b'>') => self.block_scalar()?,
            Some(b'}' | b']' | b'*') => return Err(Unsupported),
            Some(b'#') => {
                self.take_comment();
                self.take_line_break();
                self.line_start()?;
            }
            _ if self.is_line_end(self.position) => {
                self.take_line_break();
                self.line_start()?;
            }
            _ => self.plain_scalar(),
        }
        Ok(())
    }

    fn open(&mut self, brackets: Brackets) {
        self.take_indicator(Kind::Open(brackets));
        self.is_after_flow_key = false;
        self.flow_level += 1;
    }

    fn close(&mut self, brackets: Brackets) {
        self.take_indicator(Kind::Close(brackets));
        self.is_after_flow_key = true;
        self.flow_level -= 1;
    }

    fn flow_content(&mut self) -> Result<(), Unsupported> {
        self.flow_line_start()?;
        while self.peek(0) == Some(b',') {
            self.take_indicator(Kind::Comma);
            self.take_spaces();
            self.is_after_flow_key = false;
        }
        self.take_indicators()?;
        match self.peek(0) {
            Some(b'{') => self.open(Brackets::Curly),
            Some(b'[') => self.open(Brackets::Square),
            Some(b'}') => self.close(Brackets::Curly),
            Some(b']') => self.close(Brackets::Square),
            Some(b'"') => {
                self.is_after_flow_key = true;
                self.double_quoted()?;
            }
            Some(b'\'') => {
                self.is_after_flow_key = true;
                self.single_quoted()?;
            }
            Some(b'*') => return Err(Unsupported),
            Some(b'#') => self.take_comment(),
            Some(b':') if self.is_after_flow_key || is_blank(self.peek(1)) || self.peek(1) == Some(b',') => {
                self.is_after_flow_key = false;
                self.take_indicator(Kind::MapValue);
                self.take_spaces();
            }
            // The next turn takes it.
            _ if self.is_line_end(self.position) => {}
            _ => {
                self.is_after_flow_key = false;
                self.plain_scalar();
            }
        }
        Ok(())
    }

    /// The line breaks and white space before the next piece of a flow collection. Its lines are indented further than
    /// the block it is in, but for the last bracket, which may stand below the key.
    fn flow_line_start(&mut self) -> Result<(), Unsupported> {
        let mut is_new_line = false;
        loop {
            let start = self.position;
            if self.take_line_break() {
                is_new_line = true;
                self.take_indentation();
            }
            self.take_spaces();
            if self.position == start {
                break;
            }
        }
        let next = self.peek(0);
        let is_outside = self.indent < self.next_indent && next != Some(b'#')
            || self.indent == 0 && self.is_document_marker(self.position);
        let is_last_bracket =
            self.indent + 1 == self.next_indent && self.flow_level == 1 && matches!(next, Some(b'}' | b']'));
        if is_new_line && is_outside && !is_last_bracket { Err(Unsupported) } else { Ok(()) }
    }

    /// Takes the indicators in front of a value, each with the white space behind it.
    fn take_indicators(&mut self) -> Result<(), Unsupported> {
        let is_in_flow = self.flow_level > 0;
        loop {
            let is_indicator = is_blank(self.peek(1)) || is_in_flow && is_flow_indicator(self.peek(1));
            let kind = match self.peek(0) {
                Some(b'!' | b'&') => return Err(Unsupported),
                Some(b':') if is_indicator => Kind::MapValue,
                Some(b'-') if is_indicator && !is_in_flow => Kind::SequenceEntry,
                Some(b'-' | b'?') if is_indicator => return Err(Unsupported),
                _ => return Ok(()),
            };
            if is_in_flow {
                self.is_after_flow_key = false;
            } else {
                self.next_indent = self.indent + 1;
            }
            self.take_indicator(kind);
            self.take_spaces();
        }
    }

    /// Where a scalar goes on in a line that starts at an offset; None when the line is no longer part of it.
    fn continued(&self, line: usize) -> Option<usize> {
        if self.next_indent == 0 {
            return (!self.is_document_marker(line)).then_some(line);
        }
        let indent = self.spaces_at(line);
        let start = line + indent;
        match self.byte(start) {
            Some(b'\r') if self.byte(start + 1) == Some(b'\n') => Some(start + 1),
            Some(b'\n') => Some(start),
            _ => (indent >= self.next_indent).then_some(start),
        }
    }

    fn single_quoted(&mut self) -> Result<(), Unsupported> {
        let mut end = self.find(b'\'', self.position + 1).ok_or(Unsupported)?;
        while self.byte(end + 1) == Some(b'\'') {
            end = self.find(b'\'', end + 2).ok_or(Unsupported)?;
        }
        self.take_quoted(Kind::SingleQuoted, end)
    }

    fn double_quoted(&mut self) -> Result<(), Unsupported> {
        let mut end = self.position + 1;
        loop {
            match self.byte(end).ok_or(Unsupported)? {
                b'"' => return self.take_quoted(Kind::DoubleQuoted, end),
                b'\\' => end += 2,
                _ => end += 1,
            }
        }
    }

    fn take_quoted(&mut self, kind: Kind, quote: usize) -> Result<(), Unsupported> {
        let mut line = self.position;
        while let Some(length) = self.source.get(line..quote).and_then(|rest| rest.find('\n')) {
            line = self.continued(line + length + 1).ok_or(Unsupported)?;
        }
        self.take(kind, quote + 1);
        Ok(())
    }

    fn plain_scalar(&mut self) {
        let is_in_flow = self.flow_level > 0;
        let ends_before = |next| is_in_flow && is_flow_indicator(next);
        let mut end = self.position;
        let mut offset = self.position;
        while let Some(byte) = self.byte(offset) {
            let mut next = self.byte(offset + 1);
            if !is_blank(Some(byte)) {
                if byte == b':' && (is_blank(next) || ends_before(next)) || ends_before(Some(byte)) {
                    break;
                }
                offset += 1;
                end = offset;
                continue;
            }
            let mut is_line_break = byte == b'\n';
            if byte == b'\r' {
                if next == Some(b'\n') {
                    is_line_break = true;
                    offset += 1;
                    next = self.byte(offset + 1);
                } else {
                    end = offset + 1;
                }
            }
            if next == Some(b'#') || ends_before(next) {
                break;
            }
            offset += 1;
            if is_line_break {
                let Some(start) = self.continued(offset) else { break };
                // The last space before the text is looked at again, for a comment that may start behind it.
                offset = offset.max(start.saturating_sub(1));
            }
        }
        self.take(Kind::Scalar, end);
    }

    /// A block scalar, from its header to the start of the line behind it.
    fn block_scalar(&mut self) -> Result<(), Unsupported> {
        let mut explicit_indent = None;
        let mut keeps_line_breaks = false;
        let mut end = self.position + 1;
        while let Some(byte) = self.byte(end) {
            match byte {
                b'+' => keeps_line_breaks = true,
                b'-' => {}
                b'1'..=b'9' => explicit_indent = Some(usize::from(byte - b'0')),
                _ => break,
            }
            end += 1;
        }
        if !is_blank(self.byte(end)) && self.byte(end) != Some(b'#') {
            return Err(Unsupported);
        }
        self.take(Kind::BlockHeader, end);
        self.take_spaces();
        if self.peek(0) == Some(b'#') {
            self.take_comment();
        }
        if !self.is_line_end(self.position) {
            return Err(Unsupported);
        }
        self.take_line_break();
        let end = self.block_text_end(explicit_indent, keeps_line_breaks);
        self.take(Kind::Scalar, end);
        self.line_start()
    }

    /// Where the text of a block scalar ends that starts here, its last line break included.
    fn block_text_end(&mut self, explicit_indent: Option<usize>, keeps_line_breaks: bool) -> usize {
        // The offset behind the last line that belongs to the text.
        let mut end = self.position;
        let mut indent = 0;
        for offset in self.position.. {
            match self.byte(offset) {
                Some(b' ') => indent += 1,
                Some(b'\n') => {
                    end = offset + 1;
                    indent = 0;
                }
                Some(b'\r') if self.byte(offset + 1) == Some(b'\n') => {}
                _ => break,
            }
        }
        if indent >= self.next_indent {
            self.next_indent = explicit_indent.map_or(indent, |explicit| explicit - 1 + self.next_indent.max(1));
            while let Some(start) = self.continued(end) {
                let Some(line_break) = self.find(b'\n', start) else {
                    end = self.source.len();
                    break;
                };
                end = line_break + 1;
            }
        }
        let next = end + self.spaces_at(end);
        if self.byte(next) == Some(b'\t') {
            let blanks = self.source.as_bytes().iter().skip(next).take_while(|byte| is_blank(Some(**byte)));
            return next + blanks.count();
        }
        // Blank lines at the end belong to what follows, unless one is indented further than the text.
        if keeps_line_breaks {
            return end;
        }
        loop {
            let text = &self.source[self.position..end];
            let line = text.strip_suffix('\n').unwrap_or(text);
            let line = line.strip_suffix('\r').unwrap_or(line);
            let before = line.trim_end_matches(' ');
            if !before.ends_with('\n') || line.len() - before.len() > indent {
                return end;
            }
            end = self.position + before.len();
        }
    }
}
