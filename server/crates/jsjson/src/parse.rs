//! `JSON.parse`.

use std::fmt;

use crate::text::decode_utf8;
use crate::{JsStr, JsString, Object, Value, from_utf16};

/// A text `JSON.parse` refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Syntax;

impl fmt::Display for Syntax {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("jsjson: invalid JSON")
    }
}

impl std::error::Error for Syntax {}

/// Reads bytes as JavaScript reads a UTF-8 body into a string (invalid sequences become U+FFFD) and then parses
/// it with `JSON.parse`.
pub fn parse_bytes(data: &[u8]) -> Result<Value, Syntax> {
    parse(&*decode_utf8(data))
}

/// How deep containers may nest. A value is read, written and dropped by recursion, so a text nested without a
/// bound would exhaust the stack of the thread that handles it.
pub const MAX_DEPTH: usize = 512;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

enum Frame {
    Object(Object, JsString),
    Array(Vec<Value>),
}

/// Parses a JavaScript string as `JSON.parse` does: a repeated key keeps its first place and its last value,
/// numbers are f64 (overflowing to an infinity), and lone surrogate escapes are kept. A text nested deeper than
/// [`MAX_DEPTH`] is refused.
pub fn parse(text: impl AsRef<JsStr>) -> Result<Value, Syntax> {
    parse_nested(text, MAX_DEPTH)
}

/// Parses as [`parse`] does a text that may nest up to `depth` containers. The caller answers for the stack: it has
/// checked the depth of what it does with the value, or runs on a thread that is large enough.
pub fn parse_nested(text: impl AsRef<JsStr>, depth: usize) -> Result<Value, Syntax> {
    let mut p = Parser { s: text.as_ref().as_bytes(), i: 0 };
    let mut stack: Vec<Frame> = Vec::new();
    p.space();
    loop {
        if stack.len() > depth {
            return Err(Syntax);
        }
        let mut value = match p.peek().ok_or(Syntax)? {
            b'{' => {
                p.i += 1;
                p.space();
                if p.peek() == Some(b'}') {
                    p.i += 1;
                    Value::Object(Object::new())
                } else {
                    let key = p.key()?;
                    stack.push(Frame::Object(Object::new(), key));
                    continue;
                }
            }
            b'[' => {
                p.i += 1;
                p.space();
                if p.peek() == Some(b']') {
                    p.i += 1;
                    Value::Array(Vec::new())
                } else {
                    stack.push(Frame::Array(Vec::new()));
                    continue;
                }
            }
            b'"' => Value::String(p.string()?),
            b't' => p.literal(b"true", Value::Bool(true))?,
            b'f' => p.literal(b"false", Value::Bool(false))?,
            b'n' => p.literal(b"null", Value::Null)?,
            _ => Value::Number(p.number()?),
        };
        // Place the value and close every container it completes.
        loop {
            let Some(top) = stack.last_mut() else {
                p.space();
                return if p.i == p.s.len() { Ok(value) } else { Err(Syntax) };
            };
            match top {
                Frame::Object(object, key) => {
                    object.set(std::mem::take(key), value);
                }
                Frame::Array(array) => array.push(value),
            }
            p.space();
            let end = p.peek().ok_or(Syntax)?;
            p.i += 1;
            if end == b',' {
                p.space();
                if let Frame::Object(_, key) = top {
                    *key = p.key()?;
                }
                break;
            }
            value = match (stack.pop(), end) {
                (Some(Frame::Object(object, _)), b'}') => Value::Object(object),
                (Some(Frame::Array(array)), b']') => Value::Array(array),
                _ => return Err(Syntax),
            };
        }
    }
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn literal(&mut self, word: &[u8], value: Value) -> Result<Value, Syntax> {
        if !self.s[self.i..].starts_with(word) {
            return Err(Syntax);
        }
        self.i += word.len();
        Ok(value)
    }

    /// Reads an object key and the colon after it.
    fn key(&mut self) -> Result<JsString, Syntax> {
        if self.peek() != Some(b'"') {
            return Err(Syntax);
        }
        let key = self.string()?;
        self.space();
        if self.peek() != Some(b':') {
            return Err(Syntax);
        }
        self.i += 1;
        self.space();
        Ok(key)
    }

    fn string(&mut self) -> Result<JsString, Syntax> {
        self.i += 1;
        let mut out = Vec::new();
        // Escaped code units wait here, so an escaped pair becomes one character. A surrogate the text itself
        // holds waits here too, for the same reason.
        let mut units: Vec<u16> = Vec::new();
        loop {
            let start = self.i;
            while self.peek().is_some_and(|c| c != b'"' && c != b'\\' && c >= 0x20 && c != 0xED) {
                self.i += 1;
            }
            if self.i > start {
                flush(&mut out, &mut units);
                out.extend_from_slice(&self.s[start..self.i]);
            }
            match self.peek().ok_or(Syntax)? {
                b'"' => {
                    self.i += 1;
                    flush(&mut out, &mut units);
                    return Ok(JsString::from_wtf8(&out));
                }
                b'\\' => {
                    let escape = *self.s.get(self.i + 1).ok_or(Syntax)?;
                    self.i += 2;
                    let unit = match escape {
                        b'"' | b'\\' | b'/' => u16::from(escape),
                        b'b' => 0x08,
                        b'f' => 0x0C,
                        b'n' => 0x0A,
                        b'r' => 0x0D,
                        b't' => 0x09,
                        b'u' => {
                            let digits = self.s.get(self.i..self.i + 4).ok_or(Syntax)?;
                            self.i += 4;
                            let mut unit = 0;
                            for digit in digits {
                                unit = unit << 4 | (*digit as char).to_digit(16).ok_or(Syntax)? as u16;
                            }
                            unit
                        }
                        _ => return Err(Syntax),
                    };
                    units.push(unit);
                }
                0xED => {
                    let point = unit_at(self.s, self.i);
                    self.i += 3;
                    units.push(point);
                }
                _ => return Err(Syntax),
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> Result<f64, Syntax> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(Syntax),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return Err(Syntax);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(Syntax);
            }
        }
        std::str::from_utf8(&self.s[start..self.i]).ok().and_then(|text| text.parse().ok()).ok_or(Syntax)
    }
}

/// Moves the waiting code units into the text.
fn flush(out: &mut Vec<u8>, units: &mut Vec<u16>) {
    if !units.is_empty() {
        out.extend_from_slice(from_utf16(units).as_bytes());
        units.clear();
    }
}

/// The UTF-16 unit of the three-byte code point that starts with 0xED at `at` of WTF-8 bytes: U+D000 to U+DFFF is
/// one unit each.
fn unit_at(bytes: &[u8], at: usize) -> u16 {
    0xD000 | u16::from(bytes[at + 1] & 0x3F) << 6 | u16::from(bytes[at + 2] & 0x3F)
}
