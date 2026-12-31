//! The characters of a text, decoded a chunk at a time, and the position in it.
//!
//! The chunks are part of the behaviour. Bytes YAML does not allow are refused when their chunk is decoded, so a
//! problem of the tokens is reported first only when it lies in an earlier chunk.

use std::ops::Range;

use crate::error::Fault;

const CHUNK: usize = 512;
const BYTE_ORDER_MARK: char = '\u{FEFF}';

/// A position in the text, counted in characters from zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    pub index: usize,
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16LittleEndian,
    Utf16BigEndian,
}

pub(crate) struct Reader<'t> {
    input: &'t [u8],
    encoding: Encoding,
    /// The bytes read from the input and not decoded yet.
    chunk: Range<usize>,
    /// Whether reading has found the end of the input.
    ended: bool,
    buffer: Vec<char>,
    /// The current character's place in the buffer.
    position: usize,
    pub mark: Mark,
    /// The line breaks since the last character that was neither blank nor a break.
    pub newlines: usize,
}

impl<'t> Reader<'t> {
    pub fn new(input: &'t [u8]) -> Reader<'t> {
        let (encoding, start) = match input {
            [0xFF, 0xFE, ..] => (Encoding::Utf16LittleEndian, 2),
            [0xFE, 0xFF, ..] => (Encoding::Utf16BigEndian, 2),
            [0xEF, 0xBB, 0xBF, ..] => (Encoding::Utf8, 3),
            _ => (Encoding::Utf8, 0),
        };
        Reader {
            input,
            encoding,
            chunk: start..input.len().min(CHUNK),
            // Three bytes are read to tell the encoding: a shorter input is at its end by then.
            ended: input.len() < 3,
            buffer: Vec::new(),
            position: 0,
            mark: Mark::default(),
            newlines: 0,
        }
    }

    /// Decodes until `count` characters are there to be looked at. After the end of the text each is a NUL, which no
    /// text holds.
    pub fn ensure(&mut self, count: usize) -> Result<(), Fault> {
        if self.unread() >= count {
            return Ok(());
        }
        self.buffer.drain(..self.position);
        self.position = 0;
        // Whether what is left of the chunk is the beginning of a character.
        let mut partial = false;
        while self.unread() < count {
            if partial || self.chunk.is_empty() {
                self.read_chunk();
            }
            self.decode_chunk()?;
            if self.ended {
                self.buffer.push('\0');
                break;
            }
            partial = true;
        }
        Ok(())
    }

    fn unread(&self) -> usize {
        self.buffer.len() - self.position
    }

    /// Tops the chunk up from the input.
    fn read_chunk(&mut self) {
        let end = self.input.len().min(self.chunk.start + CHUNK);
        self.ended = end == self.chunk.end;
        self.chunk.end = end;
    }

    /// Decodes the characters of the chunk that are complete.
    fn decode_chunk(&mut self) -> Result<(), Fault> {
        while !self.chunk.is_empty() {
            let bytes = &self.input[self.chunk.clone()];
            let decoded = match self.encoding {
                Encoding::Utf8 => decode_utf8(bytes, self.ended),
                Encoding::Utf16LittleEndian => decode_utf16(bytes, self.ended, u16::from_le_bytes),
                Encoding::Utf16BigEndian => decode_utf16(bytes, self.ended, u16::from_be_bytes),
            };
            let Some((character, width)) = decoded.map_err(Fault::of_bytes)? else { break };
            if !is_allowed(character) {
                return Err(Fault::of_bytes("control characters are not allowed"));
            }
            self.chunk.start += width;
            self.buffer.push(character);
        }
        Ok(())
    }

    /// The character `ahead` of the current one.
    pub fn peek(&self, ahead: usize) -> char {
        self.buffer.get(self.position + ahead).copied().unwrap_or('\0')
    }

    pub fn current(&self) -> char {
        self.peek(0)
    }

    /// Whether what is buffered begins with a byte order mark. That is not the current character once the buffer has
    /// been read from: until the next chunk, every line of the text then loses a character more.
    pub fn at_byte_order_mark(&self) -> bool {
        self.buffer.first() == Some(&BYTE_ORDER_MARK)
    }

    /// Whether a line begins here with a document indicator, `---` or `...`. Four characters must be there.
    pub fn at_document_indicator(&self) -> bool {
        self.mark.column == 0
            && matches!((self.peek(0), self.peek(1), self.peek(2)), ('-', '-', '-') | ('.', '.', '.'))
            && is_blank_break_or_end(self.peek(3))
    }

    /// Passes the current character, which is no line break, and answers it.
    pub fn take(&mut self) -> char {
        let character = self.current();
        if !is_blank(character) {
            self.newlines = 0;
        }
        self.mark.index += 1;
        self.mark.column += 1;
        self.position += 1;
        character
    }

    /// Passes the line break that is here. Two characters must be there.
    pub fn skip_break(&mut self) {
        let width = if (self.current(), self.peek(1)) == ('\r', '\n') { 2 } else { 1 };
        self.mark.index += width;
        self.mark.column = 0;
        self.mark.line += 1;
        self.position += width;
        self.newlines += 1;
    }

    /// Passes a line break if one is here and appends what it means to `text`: a line feed, except for the line and
    /// the paragraph separator, which stay. Two characters must be there.
    pub fn take_break(&mut self, text: &mut String) {
        match self.current() {
            separator @ ('\u{2028}' | '\u{2029}') => text.push(separator),
            character if is_break(character) => text.push('\n'),
            _ => return,
        }
        self.skip_break();
    }

    /// Passes spaces and tabs.
    pub fn skip_blanks(&mut self) -> Result<(), Fault> {
        self.ensure(1)?;
        while is_blank(self.current()) {
            self.take();
            self.ensure(1)?;
        }
        Ok(())
    }

    /// Passes what is left of the line up to its break.
    pub fn skip_line(&mut self) -> Result<(), Fault> {
        while !is_break_or_end(self.current()) {
            self.take();
            self.ensure(1)?;
        }
        Ok(())
    }
}

/// The first character of `bytes` and its width in bytes, or None when `bytes` holds only a part of it and more may
/// follow.
fn decode_utf8(bytes: &[u8], ended: bool) -> Result<Option<(char, usize)>, &'static str> {
    let lead = bytes[0];
    let (width, bits) = match lead {
        0x00..=0x7F => return Ok(Some((char::from(lead), 1))),
        0xC0..=0xDF => (2, lead & 0x1F),
        0xE0..=0xEF => (3, lead & 0x0F),
        0xF0..=0xF7 => (4, lead & 0x07),
        _ => return Err("invalid leading UTF-8 octet"),
    };
    let Some(trailing) = bytes.get(1..width) else {
        return if ended { Err("incomplete UTF-8 octet sequence") } else { Ok(None) };
    };
    let mut code = u32::from(bits);
    for byte in trailing {
        if byte & 0xC0 != 0x80 {
            return Err("invalid trailing UTF-8 octet");
        }
        code = code << 6 | u32::from(byte & 0x3F);
    }
    let shortest = [0, 0, 0x80, 0x800, 0x10000];
    if code < shortest[width] {
        return Err("invalid length of a UTF-8 sequence");
    }
    let character = char::from_u32(code).ok_or("invalid Unicode character")?;
    Ok(Some((character, width)))
}

/// As [`decode_utf8`], of UTF-16 whose units `unit` puts together.
fn decode_utf16(
    bytes: &[u8],
    ended: bool,
    unit: fn([u8; 2]) -> u16,
) -> Result<Option<(char, usize)>, &'static str> {
    let Some(&first) = bytes.first_chunk::<2>() else {
        return if ended { Err("incomplete UTF-16 character") } else { Ok(None) };
    };
    let first = u32::from(unit(first));
    if let Some(character) = char::from_u32(first) {
        return Ok(Some((character, 2)));
    }
    if first >= 0xDC00 {
        return Err("unexpected low surrogate area");
    }
    let Some(second) = bytes.get(2..4) else {
        return if ended { Err("incomplete UTF-16 surrogate pair") } else { Ok(None) };
    };
    let second = u32::from(unit([second[0], second[1]]));
    if second & 0xFC00 != 0xDC00 {
        return Err("expected low surrogate area");
    }
    let code = 0x10000 + ((first & 0x3FF) << 10) + (second & 0x3FF);
    let character = char::from_u32(code).ok_or("invalid Unicode character")?;
    Ok(Some((character, 4)))
}

fn is_allowed(character: char) -> bool {
    matches!(character,
        '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{A0}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}'
        | '\u{10000}'..)
}

pub(crate) fn is_blank(character: char) -> bool {
    matches!(character, ' ' | '\t')
}

pub(crate) fn is_break(character: char) -> bool {
    matches!(character, '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

pub(crate) fn is_break_or_end(character: char) -> bool {
    is_break(character) || character == '\0'
}

pub(crate) fn is_blank_break_or_end(character: char) -> bool {
    is_blank(character) || is_break_or_end(character)
}
