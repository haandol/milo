//! The tokens of scalars: block, quoted and plain ones.

use crate::error::Fault;
use crate::reader::{Mark, is_blank, is_blank_break_or_end, is_break, is_break_or_end};
use crate::scanner::{ScalarStyle, Scanner, TokenKind};

/// What a block scalar keeps of the line breaks at its end.
enum Chomping {
    /// `-`: none.
    Strip,
    /// The one of its last line.
    Clip,
    /// `+`: all.
    Keep,
}

/// The white space inside a scalar of several lines, until content follows it.
#[derive(Default)]
struct Folding {
    /// Whether an escaped break came first.
    continued: bool,
    /// The blanks before any break.
    blanks: String,
    first_break: String,
    further_breaks: String,
}

impl Folding {
    fn is_on_new_line(&self) -> bool {
        self.continued || !self.first_break.is_empty()
    }

    /// Appends what the white space means to `value` and forgets it. A single line feed is a space, and of several
    /// the first is dropped; everything else stays.
    fn flush(&mut self, value: &mut String) {
        if self.first_break != "\n" {
            value.push_str(&self.blanks);
            value.push_str(&self.first_break);
            value.push_str(&self.further_breaks);
        } else if self.further_breaks.is_empty() {
            value.push(' ');
        } else {
            value.push_str(&self.further_breaks);
        }
        self.continued = false;
        self.blanks.clear();
        self.first_break.clear();
        self.further_breaks.clear();
    }
}

impl Scanner<'_> {
    pub(crate) fn scan_block_scalar(&mut self, style: ScalarStyle) -> Result<(), Fault> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;

        let start = self.reader.mark;
        self.reader.take();
        let (chomping, increment) = self.scan_block_scalar_header(start)?;
        let mut indent = increment.map(|increment| self.indent.unwrap_or(0) + increment);

        let mut value = String::new();
        let mut last_break = String::new();
        let mut empty_lines = String::new();
        // Whether the last line begins with a blank: then its break is not folded, nor the one before it.
        let mut indented = false;
        self.scan_empty_lines(&mut indent, &mut empty_lines, start)?;
        while Some(self.reader.mark.column) == indent && self.reader.current() != '\0' {
            let was_indented = std::mem::replace(&mut indented, is_blank(self.reader.current()));
            if style == ScalarStyle::Folded && !was_indented && !indented && last_break == "\n" {
                if empty_lines.is_empty() {
                    value.push(' ');
                }
            } else {
                value.push_str(&last_break);
            }
            last_break.clear();
            value.push_str(&empty_lines);
            empty_lines.clear();

            while !is_break_or_end(self.reader.current()) {
                value.push(self.reader.take());
                self.reader.ensure(1)?;
            }
            self.reader.ensure(2)?;
            self.reader.take_break(&mut last_break);
            self.scan_empty_lines(&mut indent, &mut empty_lines, start)?;
        }

        match chomping {
            Chomping::Strip => {}
            Chomping::Clip => value.push_str(&last_break),
            Chomping::Keep => {
                value.push_str(&last_break);
                value.push_str(&empty_lines);
            }
        }
        self.push(TokenKind::Scalar { value, style }, start);
        Ok(())
    }

    /// Takes what stands behind the `|` or `>` up to the end of the line, in either order: how the end is chomped,
    /// and how much further in the content is than the collection around it.
    fn scan_block_scalar_header(&mut self, start: Mark) -> Result<(Chomping, Option<usize>), Fault> {
        let mut chomping = self.scan_chomping()?;
        let mut increment = None;
        if let Some(digit) = self.reader.current().to_digit(10) {
            if digit == 0 {
                return Err(self.fault_since(start, "found an indentation indicator equal to 0"));
            }
            increment = Some(digit as usize);
            self.reader.take();
            if chomping.is_none() {
                chomping = self.scan_chomping()?;
            }
        }
        self.finish_line(start)?;
        Ok((chomping.unwrap_or(Chomping::Clip), increment))
    }

    fn scan_chomping(&mut self) -> Result<Option<Chomping>, Fault> {
        self.reader.ensure(1)?;
        let chomping = match self.reader.current() {
            '+' => Chomping::Keep,
            '-' => Chomping::Strip,
            _ => return Ok(None),
        };
        self.reader.take();
        self.reader.ensure(1)?;
        Ok(Some(chomping))
    }

    /// Passes the indentation and the empty lines before the next line of a block scalar, whose breaks it appends to
    /// `breaks`. The first call finds how far the scalar is indented, if its header does not say it.
    fn scan_empty_lines(
        &mut self,
        indent: &mut Option<usize>,
        breaks: &mut String,
        start: Mark,
    ) -> Result<(), Fault> {
        let mut widest = 0;
        loop {
            let limit = indent.unwrap_or(usize::MAX);
            self.reader.ensure(1)?;
            while self.reader.mark.column < limit && self.reader.current() == ' ' {
                self.reader.take();
                self.reader.ensure(1)?;
            }
            widest = widest.max(self.reader.mark.column);
            if self.reader.mark.column < limit && self.reader.current() == '\t' {
                let problem = "found a tab character where an indentation space is expected";
                return Err(self.fault_since(start, problem));
            }
            if !is_break(self.reader.current()) {
                break;
            }
            self.reader.ensure(2)?;
            self.reader.take_break(breaks);
        }
        indent.get_or_insert(widest.max(self.first_content_column()).max(1));
        Ok(())
    }

    /// The first column that is further in than the innermost open block collection.
    fn first_content_column(&self) -> usize {
        self.indent.map_or(0, |column| column + 1)
    }

    pub(crate) fn scan_quoted_scalar(&mut self, style: ScalarStyle) -> Result<(), Fault> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;

        let quote = if style == ScalarStyle::SingleQuoted { '\'' } else { '"' };
        let start = self.reader.mark;
        self.reader.take();
        let mut value = String::new();
        let mut folding = Folding::default();
        loop {
            self.reader.ensure(4)?;
            if self.reader.at_document_indicator() {
                return Err(self.fault_since(start, "found unexpected document indicator"));
            }
            if self.reader.current() == '\0' {
                return Err(self.fault_since(start, "found unexpected end of stream"));
            }
            folding.continued = self.scan_quoted_word(quote, &mut value, start)?;
            self.reader.ensure(1)?;
            if self.reader.current() == quote {
                break;
            }
            self.scan_white_space(&mut folding, 0, start)?;
            folding.flush(&mut value);
        }
        self.reader.take();
        self.push(TokenKind::Scalar { value, style }, start);
        Ok(())
    }

    /// Takes the content of a quoted scalar up to white space, the closing quote or behind an escaped break, and
    /// answers whether it was such a break.
    fn scan_quoted_word(&mut self, quote: char, value: &mut String, start: Mark) -> Result<bool, Fault> {
        while !is_blank_break_or_end(self.reader.current()) {
            match (self.reader.current(), self.reader.peek(1)) {
                ('\'', '\'') if quote == '\'' => {
                    value.push('\'');
                    self.reader.take();
                    self.reader.take();
                }
                (character, _) if character == quote => break,
                ('\\', next) if quote == '"' && is_break(next) => {
                    self.reader.ensure(3)?;
                    self.reader.take();
                    self.reader.skip_break();
                    return Ok(true);
                }
                ('\\', _) if quote == '"' => value.push(self.scan_escape(start)?),
                _ => value.push(self.reader.take()),
            }
            self.reader.ensure(2)?;
        }
        Ok(false)
    }

    /// Takes a `\` and what it escapes.
    fn scan_escape(&mut self, start: Mark) -> Result<char, Fault> {
        let mut digits = 0;
        let mut character = match self.reader.peek(1) {
            '0' => '\0',
            'a' => '\x07',
            'b' => '\x08',
            't' | '\t' => '\t',
            'n' => '\n',
            'v' => '\x0B',
            'f' => '\x0C',
            'r' => '\r',
            'e' => '\x1B',
            itself @ (' ' | '"' | '\'' | '\\') => itself,
            'N' => '\u{85}',
            '_' => '\u{A0}',
            'L' => '\u{2028}',
            'P' => '\u{2029}',
            letter @ ('x' | 'u' | 'U') => {
                digits = match letter {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                '\0'
            }
            _ => return Err(self.fault_since(start, "found unknown escape character")),
        };
        self.reader.take();
        self.reader.take();
        if digits > 0 {
            self.reader.ensure(digits)?;
            let mut code = 0;
            for ahead in 0..digits {
                let Some(digit) = self.reader.peek(ahead).to_digit(16) else {
                    return Err(self.fault_since(start, "did not find expected hexdecimal number"));
                };
                code = code << 4 | digit;
            }
            character = char::from_u32(code)
                .ok_or_else(|| self.fault_since(start, "found invalid Unicode character escape code"))?;
            for _ in 0..digits {
                self.reader.take();
            }
        }
        Ok(character)
    }

    pub(crate) fn scan_plain_scalar(&mut self) -> Result<(), Fault> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;

        let start = self.reader.mark;
        let indent = self.first_content_column();
        let mut value = String::new();
        let mut folding = Folding::default();
        loop {
            self.reader.ensure(4)?;
            if self.reader.at_document_indicator() || self.reader.current() == '#' {
                break;
            }
            if self.is_at_plain_content() {
                folding.flush(&mut value);
            }
            while self.is_at_plain_content() {
                value.push(self.reader.take());
                self.reader.ensure(2)?;
            }
            if !is_blank(self.reader.current()) && !is_break(self.reader.current()) {
                break;
            }
            self.scan_white_space(&mut folding, indent, start)?;
            if self.flow_level == 0 && self.reader.mark.column < indent {
                break;
            }
        }
        // The scalar ended on an earlier line, so a key may begin here.
        if folding.is_on_new_line() {
            self.simple_key_allowed = true;
        }
        self.push(TokenKind::Scalar { value, style: ScalarStyle::Plain }, start);
        Ok(())
    }

    /// Whether the character here belongs to a plain scalar: it is no white space and no indicator that ends one.
    fn is_at_plain_content(&self) -> bool {
        match self.reader.current() {
            ':' => !is_blank_break_or_end(self.reader.peek(1)),
            ',' | '?' | '[' | ']' | '{' | '}' => self.flow_level == 0,
            character => !is_blank_break_or_end(character),
        }
    }

    /// Takes the white space inside a scalar. A line may not be indented with a tab before the column `indent`.
    fn scan_white_space(&mut self, folding: &mut Folding, indent: usize, start: Mark) -> Result<(), Fault> {
        loop {
            self.reader.ensure(1)?;
            let character = self.reader.current();
            if is_break(character) {
                self.reader.ensure(2)?;
                if folding.is_on_new_line() {
                    self.reader.take_break(&mut folding.further_breaks);
                } else {
                    folding.blanks.clear();
                    self.reader.take_break(&mut folding.first_break);
                }
            } else if !is_blank(character) {
                return Ok(());
            } else if !folding.is_on_new_line() {
                folding.blanks.push(self.reader.take());
            } else if character == '\t' && self.reader.mark.column < indent {
                return Err(self.fault_since(start, "found a tab character that violates indentation"));
            } else {
                self.reader.take();
            }
        }
    }
}
