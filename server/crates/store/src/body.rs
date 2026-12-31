//! Reads the parts of a body the store needs, and sets its revision, without writing the rest anew: every other byte
//! stays as given.

use std::ops::Range;

use base::Result;
use domain::{Code, fail};

/// How deep the containers of a body may nest.
const MAX_DEPTH: usize = 10_000;

/// Whether the bytes are one JSON text.
pub fn is_json(text: &[u8]) -> bool {
    let mut scanner = Scanner { text, at: 0, depth: MAX_DEPTH };
    scanner.space();
    scanner.value().is_some() && scanner.is_over()
}

/// One JSON object and its top-level members in their order, repeated ones included.
pub struct Members<'a> {
    text: &'a [u8],
    members: Vec<Member>,
    /// Where the object's closing brace is.
    end: usize,
}

struct Member {
    key: String,
    value: Range<usize>,
}

impl<'a> Members<'a> {
    /// The members of the text; None when it is not one JSON object.
    pub fn of(text: &'a [u8]) -> Option<Members<'a>> {
        let mut scanner = Scanner { text, at: 0, depth: MAX_DEPTH - 1 };
        let mut members = Vec::new();
        scanner.space();
        scanner.take(b'{')?;
        scanner.space();
        while scanner.peek()? != b'}' {
            if !members.is_empty() {
                scanner.take(b',')?;
                scanner.space();
            }
            let key = scanner.at;
            scanner.string()?;
            let key = string(&text[key..scanner.at]);
            scanner.colon()?;
            let start = scanner.at;
            scanner.value()?;
            members.push(Member { key, value: start..scanner.at });
            scanner.space();
        }
        let end = scanner.at;
        scanner.at += 1;
        scanner.is_over().then_some(Members { text, members, end })
    }

    /// The members in their order, each key with its value as JSON.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &'a [u8])> {
        self.members.iter().map(|member| (&*member.key, &self.text[member.value.clone()]))
    }

    /// The value of the last member with the key, as `JSON.parse` keeps the last.
    pub fn value(&self, key: &str) -> Option<&'a [u8]> {
        let member = self.members.iter().rfind(|member| member.key == key)?;
        Some(&self.text[member.value.clone()])
    }

    /// The value of the last member with the key when it is a string.
    pub fn string(&self, key: &str) -> Option<String> {
        self.value(key).filter(|value| is_string(value)).map(string)
    }

    /// Whether the member with the key is truthy as JavaScript judges it.
    pub fn truthy(&self, key: &str) -> bool {
        let Some(value) = self.value(key) else { return false };
        match value.first() {
            None | Some(b'f' | b'n') => false,
            Some(b't' | b'{' | b'[') => true,
            Some(b'"') => value.len() > 2,
            Some(_) => std::str::from_utf8(value)
                .ok()
                .and_then(|text| text.parse::<f64>().ok())
                .is_some_and(|number| number != 0.0),
        }
    }
}

/// Whether the JSON value is a string.
pub fn is_string(value: &[u8]) -> bool {
    value.first() == Some(&b'"')
}

/// The text of a JSON string, each lone surrogate as U+FFFD.
pub fn string(quoted: &[u8]) -> String {
    if !quoted.contains(&b'\\') {
        let inner = quoted.get(1..quoted.len().saturating_sub(1)).unwrap_or_default();
        return String::from_utf8_lossy(inner).into_owned();
    }
    let value = jsjson::parse_bytes(quoted).unwrap_or_default();
    value.as_js().map(|text| text.well_formed().into_owned()).unwrap_or_default()
}

/// The document's id and project, which the store keeps it by.
pub fn identity(body: &[u8]) -> Result<(String, String)> {
    let identity =
        Members::of(body).and_then(|members| Some((members.string("id")?, members.string("projectId")?)));
    identity.ok_or_else(|| Code::InvalidInput.error())
}

/// The document with its revision set, as `{...value, revision}` does: a revision it has keeps its place, a missing
/// one is added last.
pub fn with_revision(body: &[u8], revision: i64) -> Result<Vec<u8>> {
    let Some(Members { members, end, .. }) = Members::of(body) else { return fail(Code::InvalidInput) };
    let number = revision.to_string();
    let mut result = Vec::with_capacity(body.len() + number.len() + 12);
    let mut copied = 0;
    for member in members.iter().filter(|member| member.key == "revision") {
        result.extend_from_slice(&body[copied..member.value.start]);
        result.extend_from_slice(number.as_bytes());
        copied = member.value.end;
    }
    if copied == 0 {
        let (at, name) = members.last().map_or((end, r#""revision":"#), |last| (last.value.end, r#","revision":"#));
        result.extend_from_slice(&body[..at]);
        result.extend_from_slice(name.as_bytes());
        result.extend_from_slice(number.as_bytes());
        copied = at;
    }
    result.extend_from_slice(&body[copied..]);
    Ok(result)
}

/// Steps over JSON and answers None where it is none.
struct Scanner<'a> {
    text: &'a [u8],
    at: usize,
    /// How deep the containers of a value may nest.
    depth: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn take(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.at += 1)
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    /// Whether nothing but white space is left.
    fn is_over(&mut self) -> bool {
        self.space();
        self.at == self.text.len()
    }

    fn colon(&mut self) -> Option<()> {
        self.space();
        self.take(b':')?;
        self.space();
        Some(())
    }

    /// Steps over one value, without recursion: a body may nest deeper than a thread's stack bears.
    fn value(&mut self) -> Option<()> {
        // The bytes that close the containers around the value.
        let mut open: Vec<u8> = Vec::new();
        loop {
            match self.peek()? {
                start @ (b'{' | b'[') => {
                    if open.len() == self.depth {
                        return None;
                    }
                    self.at += 1;
                    self.space();
                    let close = if start == b'{' { b'}' } else { b']' };
                    if self.peek()? != close {
                        open.push(close);
                        self.name(close)?;
                        continue;
                    }
                    self.at += 1;
                }
                b'"' => self.string()?,
                b't' => self.word(b"true")?,
                b'f' => self.word(b"false")?,
                b'n' => self.word(b"null")?,
                _ => self.number()?,
            }
            // The value is over, and so is every container that ends right after it.
            loop {
                let Some(&close) = open.last() else { return Some(()) };
                self.space();
                if self.take(b',').is_some() {
                    self.space();
                    self.name(close)?;
                    break;
                }
                self.take(close)?;
                open.pop();
            }
        }
    }

    /// Steps over the key of the next value in a container with this end, which only an object has.
    fn name(&mut self, close: u8) -> Option<()> {
        if close == b'}' {
            self.string()?;
            self.colon()?;
        }
        Some(())
    }

    fn string(&mut self) -> Option<()> {
        self.take(b'"')?;
        loop {
            match self.peek()? {
                b'"' => {
                    self.at += 1;
                    return Some(());
                }
                b'\\' => {
                    self.at += 1;
                    match self.peek()? {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.at += 1,
                        b'u' => {
                            let digits = self.text.get(self.at + 1..self.at + 5)?;
                            digits.iter().all(u8::is_ascii_hexdigit).then_some(())?;
                            self.at += 5;
                        }
                        _ => return None,
                    }
                }
                0..0x20 => return None,
                _ => self.at += 1,
            }
        }
    }

    fn word(&mut self, word: &[u8]) -> Option<()> {
        self.text[self.at..].starts_with(word).then(|| self.at += word.len())
    }

    fn number(&mut self) -> Option<()> {
        let _ = self.take(b'-');
        if self.take(b'0').is_none() {
            self.digits()?;
        }
        if self.take(b'.').is_some() {
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            self.digits()?;
        }
        Some(())
    }

    fn digits(&mut self) -> Option<()> {
        let start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        (self.at > start).then_some(())
    }
}
