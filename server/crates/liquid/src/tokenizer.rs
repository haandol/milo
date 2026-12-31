//! Reads a body as the engine reads it (liquidjs 10.30.1), over UTF-16 code units, so that every position, boundary
//! and character class is the same.

use std::ops::Range;
use std::rc::Rc;

use jsjson::{JsStr, JsString, from_utf16};

use crate::filters::Filter;
use crate::value::{Text, Value, number_of};

/// A body the engine cannot read, or reads only in part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxError;

/// How deep the tags, brackets, ranges and filters' expressions of a body may nest in each other, so that whatever
/// walks a template may recurse.
pub const MAX_NESTING: usize = 500;

/// A value a body names.
pub enum Operand {
    /// A number, a quoted text, a property's name or a literal.
    Constant(Value),
    Property(Box<Property>),
    /// The whole numbers from the first to the second.
    Range(Box<(Operand, Operand)>),
}

/// A path of properties, read from `base`, or from what its first key names where there is none.
pub struct Property {
    pub base: Option<Operand>,
    pub keys: Vec<Operand>,
}

impl Property {
    /// Parses the path a text begins with, as the filters that take a property do; None where it begins with none. It
    /// counts its levels from its filter's `nesting`.
    pub fn parse(text: &JsStr, nesting: usize) -> Result<Option<Property>, SyntaxError> {
        let units = text.to_utf16();
        let mut reader = Tokenizer::new(&units, 0..units.len(), nesting);
        reader.skip_blank();
        let keys = reader.properties(true)?;
        Ok(if keys.is_empty() { None } else { Some(Property { base: None, keys }) })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Equal,
    NotEqual,
    Greater,
    Less,
    GreaterOrEqual,
    LessOrEqual,
    Contains,
    Not,
    And,
    Or,
}

/// One step of an expression in the order it is computed: operands, each operator after its own.
pub enum Step {
    Operand(Operand),
    Operator(Operator),
}

/// An expression and the filters its value goes through.
pub struct FilteredValue {
    pub expression: Vec<Step>,
    pub filters: Vec<FilterCall>,
}

pub struct FilterCall {
    /// None for a name the engine has no filter of.
    pub filter: Option<Filter>,
    pub arguments: Vec<Argument>,
    /// How deep the call stands in its body, which the texts it parses go on from.
    pub nesting: usize,
}

pub enum Argument {
    Positional(Operand),
    /// The keyword as written, and its value unless there is none.
    Keyword(Text, Option<Operand>),
}

impl FilteredValue {
    /// Parses a text that is one expression with its filters, as the filters that evaluate one take it. It
    /// stands one level below its filter's `nesting`.
    pub fn parse(text: &JsStr, nesting: usize) -> Result<FilteredValue, SyntaxError> {
        let units = text.to_utf16();
        let mut reader = Tokenizer::new(&units, 0..units.len(), nesting);
        let value = reader.nested(Tokenizer::filtered_value)?.with_known_filters()?;
        reader.finish()?;
        Ok(value)
    }

    /// Refuses a filter the engine does not have.
    pub fn with_known_filters(self) -> Result<FilteredValue, SyntaxError> {
        if self.filters.iter().all(|call| call.filter.is_some()) { Ok(self) } else { Err(SyntaxError) }
    }
}

pub fn is_blank(unit: u16) -> bool {
    matches!(unit, 9..=13 | 32 | 160 | 5760 | 6158 | 8192..=8202 | 8232 | 8233 | 8239 | 8287 | 12288)
}

/// Whether a name may hold the character: ASCII letters, digits, `-`, `_` and `?`, and every other character from
/// 128 on but blanks and curly quotes.
fn is_word(unit: u16) -> bool {
    match u8::try_from(unit) {
        Ok(byte) if byte.is_ascii() => byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'?'),
        _ => !is_blank(unit) && !matches!(unit, 0x201C | 0x201D),
    }
}

fn is_digit(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|byte| byte.is_ascii_digit())
}

/// Reads a part of a text's code units.
pub struct Tokenizer<'t> {
    units: &'t [u16],
    at: usize,
    end: usize,
    nesting: usize,
}

impl<'t> Tokenizer<'t> {
    /// A reader of the units in `span`, which stand `nesting` levels deep in their body.
    pub fn new(units: &'t [u16], span: Range<usize>, nesting: usize) -> Tokenizer<'t> {
        let end = span.end.min(units.len());
        Tokenizer { units, at: span.start.min(end), end, nesting }
    }

    /// Where the reader stands.
    pub fn position(&self) -> usize {
        self.at
    }

    pub fn go_to(&mut self, position: usize) {
        self.at = position.min(self.end);
    }

    /// The units that are left.
    pub fn rest(&self) -> Range<usize> {
        self.at..self.end
    }

    fn peek(&self, ahead: usize) -> Option<u16> {
        self.units[self.at..self.end].get(ahead).copied()
    }

    /// Whether the character `ahead` is this one.
    fn sees(&self, ahead: usize, character: u8) -> bool {
        self.peek(ahead) == Some(u16::from(character))
    }

    pub fn is_at(&self, character: u8) -> bool {
        self.sees(0, character)
    }

    pub fn is_at_quote(&self) -> bool {
        self.is_at(b'"') || self.is_at(b'\'')
    }

    pub fn ended(&self) -> bool {
        self.at >= self.end
    }

    pub fn skip_blank(&mut self) {
        while self.peek(0).is_some_and(is_blank) {
            self.at += 1;
        }
    }

    /// Consumes the character if it is next.
    pub fn eat(&mut self, character: u8) -> bool {
        let found = self.is_at(character);
        self.at += usize::from(found);
        found
    }

    /// Fails unless nothing but blanks is left.
    pub fn finish(&mut self) -> Result<(), SyntaxError> {
        self.skip_blank();
        if self.ended() { Ok(()) } else { Err(SyntaxError) }
    }

    fn text(&self, span: Range<usize>) -> JsString {
        from_utf16(&self.units[span])
    }

    /// Whether the units before the position end with `mark`.
    pub fn is_after(&self, mark: &str) -> bool {
        let before = &self.units[..self.at];
        let start = before.len().checked_sub(mark.len());
        start.is_some_and(|start| before[start..].iter().copied().eq(mark.bytes().map(u16::from)))
    }

    /// Moves past the next `mark`, or to the end when there is none.
    pub fn read_to(&mut self, mark: &str) -> bool {
        while !self.ended() {
            self.at += 1;
            if self.is_after(mark) {
                return true;
            }
        }
        false
    }

    /// Consumes a word that the character after it does not continue.
    fn eat_word(&mut self, word: &str) -> bool {
        self.eat_exactly(word, |next| !is_word(next))
    }

    fn eat_exactly(&mut self, text: &str, may_follow: impl Fn(u16) -> bool) -> bool {
        let found = self.units[self.at..self.end].iter().take(text.len()).copied().eq(text.bytes().map(u16::from))
            && self.peek(text.len()).is_none_or(may_follow);
        if found {
            self.at += text.len();
        }
        found
    }

    /// Consumes the word `or` between two values of a `when`.
    pub fn eat_or(&mut self) -> bool {
        self.eat_exactly("or", |next| {
            !u8::try_from(next).is_ok_and(|next| next.is_ascii_alphanumeric() || matches!(next, b'-' | b'_'))
        })
    }

    fn operator(&mut self) -> Option<Operator> {
        const SYMBOLS: [(&str, Operator); 6] = [
            ("==", Operator::Equal),
            ("!=", Operator::NotEqual),
            (">=", Operator::GreaterOrEqual),
            ("<=", Operator::LessOrEqual),
            (">", Operator::Greater),
            ("<", Operator::Less),
        ];
        const WORDS: [(&str, Operator); 4] = [
            ("contains", Operator::Contains),
            ("not", Operator::Not),
            ("and", Operator::And),
            ("or", Operator::Or),
        ];
        self.skip_blank();
        let symbol = SYMBOLS.into_iter().find(|(text, _)| self.eat_exactly(text, |_| true));
        symbol.or_else(|| WORDS.into_iter().find(|(word, _)| self.eat_word(word))).map(|(_, operator)| operator)
    }

    fn expression(&mut self) -> Result<Vec<Step>, SyntaxError> {
        let mut steps = Vec::new();
        let mut waiting: Vec<Operator> = Vec::new();
        while !self.ended() {
            if let Some(operator) = self.operator() {
                while let Some(before) = waiting.pop_if(|before| before.precedence() > operator.precedence()) {
                    steps.push(Step::Operator(before));
                }
                waiting.push(operator);
            } else if let Some(operand) = self.value()? {
                steps.push(Step::Operand(operand));
            } else {
                break;
            }
        }
        steps.extend(waiting.into_iter().rev().map(Step::Operator));
        Ok(steps)
    }

    /// Reads an expression with its filters.
    pub fn filtered_value(&mut self) -> Result<FilteredValue, SyntaxError> {
        let expression = self.expression()?;
        if expression.is_empty() {
            return Err(SyntaxError);
        }
        let mut filters = Vec::new();
        while let Some(filter) = self.filter()? {
            filters.push(filter);
        }
        Ok(FilteredValue { expression, filters })
    }

    /// Whether a filter ends here: at the end, a comma, a closing parenthesis or the next filter.
    fn is_past_filter(&self) -> bool {
        self.ended() || self.is_at(b',') || self.is_at(b')') || self.is_at(b'|')
    }

    fn filter(&mut self) -> Result<Option<FilterCall>, SyntaxError> {
        self.skip_blank();
        if !self.eat(b'|') {
            return if self.is_past_filter() { Ok(None) } else { Err(SyntaxError) };
        }
        let Some(name) = self.identifier() else {
            // A `|` that nothing follows is no filter.
            return if self.ended() { Ok(None) } else { Err(SyntaxError) };
        };
        self.skip_blank();
        let mut arguments = Vec::new();
        if self.eat(b':') {
            loop {
                arguments.extend(self.argument()?);
                self.skip_blank();
                if !self.eat(b',') {
                    break;
                }
            }
        }
        if !self.is_past_filter() {
            return Err(SyntaxError);
        }
        Ok(Some(FilterCall { filter: name.to_str().and_then(Filter::named), arguments, nesting: self.nesting }))
    }

    /// Reads a filter's argument; None where a comma or the filter's end stands in its place.
    fn argument(&mut self) -> Result<Option<Argument>, SyntaxError> {
        let Some((first, span)) = self.spanned_value()? else { return Ok(None) };
        self.skip_blank();
        if !self.eat(b':') {
            return Ok(Some(Argument::Positional(first)));
        }
        Ok(Some(Argument::Keyword(Rc::new(self.text(span)), self.value()?)))
    }

    /// Reads a name; None where there is none.
    pub fn identifier(&mut self) -> Option<JsString> {
        self.skip_blank();
        let start = self.at;
        while self.peek(0).is_some_and(is_word) {
            self.at += 1;
        }
        (self.at > start).then(|| self.text(start..self.at))
    }

    /// Reads a value; None where there is none.
    pub fn value(&mut self) -> Result<Option<Operand>, SyntaxError> {
        Ok(self.spanned_value()?.map(|(operand, _)| operand))
    }

    /// Reads a value that must be there.
    pub fn required_value(&mut self) -> Result<Operand, SyntaxError> {
        self.value()?.ok_or(SyntaxError)
    }

    /// Reads a value that must be there, with its source text.
    pub fn written_value(&mut self) -> Result<(Operand, JsString), SyntaxError> {
        let (operand, span) = self.spanned_value()?.ok_or(SyntaxError)?;
        Ok((operand, self.text(span)))
    }

    fn spanned_value(&mut self) -> Result<Option<(Operand, Range<usize>)>, SyntaxError> {
        self.skip_blank();
        let start = self.at;
        let base = if self.is_at(b'(') { Some(self.nested(Tokenizer::range)?) } else { self.constant()? };
        let end = self.at;
        let keys = self.properties(base.is_none())?;
        if keys.is_empty() {
            return Ok(base.map(|base| (base, start..end)));
        }
        Ok(Some((Operand::Property(Box::new(Property { base, keys })), start..self.at)))
    }

    /// Reads the keys of a path. `starts` tells that no value stands before them, so the first may be a bare name.
    fn properties(&mut self, starts: bool) -> Result<Vec<Operand>, SyntaxError> {
        let mut keys = Vec::new();
        loop {
            if self.eat(b'[') {
                let key = self.nested(Tokenizer::value)?;
                keys.push(key.unwrap_or_else(|| Operand::Constant("".into())));
                // The engine skips whatever stands between the value and its bracket.
                if !self.read_to("]") {
                    return Err(SyntaxError);
                }
                continue;
            }
            let name = if starts && keys.is_empty() { self.identifier() } else { None };
            let name = name.or_else(|| {
                let dot = self.is_at(b'.') && !self.sees(1, b'.');
                (dot && self.eat(b'.')).then(|| self.identifier()).flatten()
            });
            let Some(name) = name else { return Ok(keys) };
            keys.push(Operand::Constant(name.into()));
        }
    }

    /// Reads one level deeper in the body.
    fn nested<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T, SyntaxError>) -> Result<T, SyntaxError> {
        if self.nesting >= MAX_NESTING {
            return Err(SyntaxError);
        }
        self.nesting += 1;
        let read = read(self);
        self.nesting -= 1;
        read
    }

    /// Reads a literal, a quoted text or a number; None where there is none.
    fn constant(&mut self) -> Result<Option<Operand>, SyntaxError> {
        let value = match self.literal() {
            Some(literal) => Some(literal),
            None if self.is_at_quote() => Some(self.quoted()?.into()),
            None => self.number().map(Value::from),
        };
        Ok(value.map(Operand::Constant))
    }

    /// Reads a range, whose opening parenthesis is next.
    fn range(&mut self) -> Result<Operand, SyntaxError> {
        self.eat(b'(');
        let low = self.required_value()?;
        self.skip_blank();
        if !(self.eat(b'.') && self.eat(b'.')) {
            return Err(SyntaxError);
        }
        let high = self.required_value()?;
        self.skip_blank();
        if self.eat(b')') { Ok(Operand::Range(Box::new((low, high)))) } else { Err(SyntaxError) }
    }

    fn number(&mut self) -> Option<f64> {
        let mut length = usize::from(self.is_at(b'+') || self.is_at(b'-'));
        let (mut digit, mut point) = (false, false);
        loop {
            if self.peek(length).is_some_and(is_digit) {
                digit = true;
            } else if self.sees(length, b'.') && !self.sees(length + 1, b'.') {
                if point || !digit {
                    return None;
                }
                point = true;
            } else {
                break;
            }
            length += 1;
        }
        if !digit || self.peek(length).is_some_and(is_word) {
            return None;
        }
        let text = self.text(self.at..self.at + length);
        self.at += length;
        Some(number_of(&text))
    }

    fn literal(&mut self) -> Option<Value> {
        let literals = [
            ("true", Value::Bool(true)),
            ("false", Value::Bool(false)),
            ("nil", Value::Nil),
            ("null", Value::Nil),
            ("empty", Value::Empty),
            ("blank", Value::Blank),
        ];
        literals.into_iter().find(|(word, _)| self.eat_word(word)).map(|(_, value)| value)
    }

    /// Reads a quoted text, whose opening quote is next. One that is never closed ends with the reader, losing its
    /// last character, as the engine has it.
    pub fn quoted(&mut self) -> Result<JsString, SyntaxError> {
        let start = self.at;
        let quote = self.peek(0);
        self.at += 1;
        let mut escaped = false;
        while let Some(unit) = self.peek(0) {
            self.at += 1;
            if Some(unit) == quote && !escaped {
                break;
            }
            escaped = !escaped && unit == u16::from(b'\\');
        }
        unescape(&self.units[start..self.at])
    }
}

impl Operator {
    fn precedence(self) -> u8 {
        match self {
            Operator::And | Operator::Or => 0,
            Operator::Not => 1,
            _ => 2,
        }
    }
}

/// The text of a quoted text given with its quotes. It fails where the engine does: at a `\u` whose hexadecimal
/// digits run to the end.
fn unescape(quoted: &[u16]) -> Result<JsString, SyntaxError> {
    let digit =
        |at: usize, radix: u32| quoted.get(at).and_then(|unit| char::from_u32((*unit).into())?.to_digit(radix));
    let mut out = Vec::with_capacity(quoted.len());
    let mut at = 1;
    while at + 1 < quoted.len() {
        if quoted[at] != u16::from(b'\\') {
            out.push(quoted[at]);
            at += 1;
            continue;
        }
        let next = quoted[at + 1];
        at += 2;
        // The digits of a number that may follow: how many, and in which radix.
        let (mut unit, digits, radix) = match u8::try_from(next) {
            Ok(b'b') => (8, 0, 0),
            Ok(b'f') => (12, 0, 0),
            Ok(b'n') => (10, 0, 0),
            Ok(b'r') => (13, 0, 0),
            Ok(b't') => (9, 0, 0),
            Ok(b'v') => (11, 0, 0),
            Ok(b'u') => (0, 4, 16),
            Ok(octal @ b'0'..=b'7') => (u16::from(octal - b'0'), 2, 8),
            _ => (next, 0, 0),
        };
        for _ in 0..digits {
            if radix == 16 && at == quoted.len() {
                return Err(SyntaxError);
            }
            let Some(digit) = digit(at, radix) else { break };
            unit = unit * radix as u16 + digit as u16;
            at += 1;
        }
        out.push(unit);
    }
    Ok(from_utf16(&out))
}
