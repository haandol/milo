//! `Date.parse` as V8 reads a text on a host in UTC: the ISO date-time format first, then the forms people write
//! (`Nov 20 2026`, `2026/11/20 10:00 GMT+0900`).

use jsjson::{JsStr, is_space};

use crate::date::clip;

/// The milliseconds since the epoch of the time a text states, NaN when it states none.
pub fn parse(text: &JsStr) -> f64 {
    let units = text.to_utf16();
    let mut parser =
        Parser { tokens: Tokens::new(&units), day: Day::default(), time: Time::default(), zone: Zone::default() };
    parser.read().and_then(|()| parser.time_value()).unwrap_or(f64::NAN)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    End,
    Number(Number),
    Symbol(u8),
    Space,
    Word(Option<Keyword>),
    Unknown,
}

/// A number and how many digits it was written with. Of digits past the ninth only their count is kept.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Number {
    value: i64,
    digits: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keyword {
    Month(i64),
    /// The hours to add to an hour of a half day.
    HalfDay(i64),
    /// The offset of a zone in hours.
    Zone(i64),
    /// `Z` alone, which is the zone UTC.
    Z,
    T,
}

/// The words the parser knows by their first three letters.
const KEYWORDS: [(&str, Keyword); 27] = [
    ("jan", Keyword::Month(1)),
    ("feb", Keyword::Month(2)),
    ("mar", Keyword::Month(3)),
    ("apr", Keyword::Month(4)),
    ("may", Keyword::Month(5)),
    ("jun", Keyword::Month(6)),
    ("jul", Keyword::Month(7)),
    ("aug", Keyword::Month(8)),
    ("sep", Keyword::Month(9)),
    ("oct", Keyword::Month(10)),
    ("nov", Keyword::Month(11)),
    ("dec", Keyword::Month(12)),
    ("am", Keyword::HalfDay(0)),
    ("pm", Keyword::HalfDay(12)),
    ("ut", Keyword::Zone(0)),
    ("utc", Keyword::Zone(0)),
    ("z", Keyword::Z),
    ("gmt", Keyword::Zone(0)),
    ("cdt", Keyword::Zone(-5)),
    ("cst", Keyword::Zone(-6)),
    ("edt", Keyword::Zone(-4)),
    ("est", Keyword::Zone(-5)),
    ("mdt", Keyword::Zone(-6)),
    ("mst", Keyword::Zone(-7)),
    ("pdt", Keyword::Zone(-7)),
    ("pst", Keyword::Zone(-8)),
    ("t", Keyword::T),
];

impl Token {
    /// The number when it has this many digits and lies in the bounds.
    fn number(self, digits: usize, low: i64, high: i64) -> Option<i64> {
        match self {
            Token::Number(number) if number.digits == digits && (low..=high).contains(&number.value) => {
                Some(number.value)
            }
            _ => None,
        }
    }

    fn sign(self) -> Option<i64> {
        match self {
            Token::Symbol(b'+') => Some(1),
            Token::Symbol(b'-') => Some(-1),
            _ => None,
        }
    }
}

impl Number {
    /// The number as the digits of a fraction of a second, in milliseconds.
    fn millis(self) -> i64 {
        match self.digits {
            0..=3 => self.value * 10i64.pow(3 - self.digits as u32),
            digits => self.value / 10i64.pow(digits.min(9) as u32 - 3),
        }
    }
}

struct Tokens<'t> {
    units: &'t [u16],
    at: usize,
    next: Token,
}

impl<'t> Tokens<'t> {
    fn new(units: &'t [u16]) -> Tokens<'t> {
        let mut tokens = Tokens { units, at: 0, next: Token::End };
        tokens.take();
        tokens
    }

    /// Answers the next token and moves past it.
    fn take(&mut self) -> Token {
        let next = self.scan();
        std::mem::replace(&mut self.next, next)
    }

    fn skip(&mut self, symbol: u8) -> bool {
        let found = self.next == Token::Symbol(symbol);
        if found {
            self.take();
        }
        found
    }

    /// Takes the next token when it is a number of this many digits within the bounds.
    fn take_number(&mut self, digits: usize, low: i64, high: i64) -> Option<i64> {
        let number = self.next.number(digits, low, high)?;
        self.take();
        Some(number)
    }

    fn take_while(&mut self, belongs: impl Fn(u16) -> bool) -> &'t [u16] {
        let rest = &self.units[self.at..];
        let length = rest.iter().take_while(|unit| belongs(**unit)).count();
        self.at += length;
        &rest[..length]
    }

    fn scan(&mut self) -> Token {
        let Some(unit) = self.units.get(self.at).copied() else { return Token::End };
        let blank = |unit: u16| is_space(unit.into());
        match u8::try_from(unit) {
            Ok(b'0'..=b'9') => {
                let digits = self.take_while(|unit| matches!(u8::try_from(unit), Ok(b'0'..=b'9')));
                let stated = digits.iter().skip_while(|digit| **digit == u16::from(b'0')).take(9);
                let value = stated.fold(0, |value, digit| value * 10 + i64::from(digit - u16::from(b'0')));
                Token::Number(Number { value, digits: digits.len() })
            }
            Ok(symbol @ (b':' | b'-' | b'+' | b'.' | b')')) => {
                self.at += 1;
                Token::Symbol(symbol)
            }
            _ if blank(unit) => {
                self.take_while(blank);
                Token::Space
            }
            _ if unit >= u16::from(b'A') => {
                let word = self.take_while(|unit| unit >= u16::from(b'A') && !blank(unit));
                Token::Word(keyword(word))
            }
            Ok(b'(') => {
                self.skip_comment();
                Token::Unknown
            }
            _ => {
                self.at += 1;
                Token::Unknown
            }
        }
    }

    /// Moves past a text in parentheses, which may hold others.
    fn skip_comment(&mut self) {
        let mut open = 0;
        while let Some(unit) = self.units.get(self.at) {
            open += i32::from(*unit == u16::from(b'(')) - i32::from(*unit == u16::from(b')'));
            self.at += 1;
            if open == 0 {
                break;
            }
        }
    }
}

/// The keyword a word is. Only the name of a month may go on after its first three letters.
fn keyword(word: &[u16]) -> Option<Keyword> {
    let start = || word.iter().take(3).map(|unit| unit | 0x20);
    let (_, keyword) = KEYWORDS.into_iter().find(|(name, _)| start().eq(name.encode_utf16()))?;
    (word.len() <= 3 || matches!(keyword, Keyword::Month(_))).then_some(keyword)
}

/// The numbers of a date in the order they stand.
#[derive(Default)]
struct Day {
    numbers: Vec<i64>,
    month: Option<i64>,
    /// Whether it was read in the ISO format, where the year stands first.
    iso: bool,
}

/// The hour, minute, second and millisecond.
#[derive(Default)]
struct Time {
    numbers: Vec<i64>,
    /// What a half day adds to its hour.
    half_day: Option<i64>,
}

#[derive(Default)]
struct Zone {
    sign: Option<i64>,
    hours: Option<i64>,
    minutes: Option<i64>,
}

impl Day {
    /// None for a fourth number.
    fn add(&mut self, number: i64) -> Option<()> {
        (self.numbers.len() < 3).then(|| self.numbers.push(number))
    }

    /// The year, month and day.
    fn date(&self) -> Option<(i64, i64, i64)> {
        let number = |index: usize| self.numbers.get(index).copied().unwrap_or(1);
        let first = *self.numbers.first()?;
        let year_first = self.iso || !(1..=31).contains(&first);
        let (year, month, day) = match (self.month, year_first) {
            (None, true) => (first, number(1), number(2)),
            (None, false) => (number(2), first, number(1)),
            (Some(month), _) if !(1..=31).contains(&first) => (first, month, number(1)),
            (Some(month), _) => (number(1), month, first),
        };
        let year = match year {
            0..=49 if !self.iso => year + 2000,
            50..=99 if !self.iso => year + 1900,
            _ => year,
        };
        ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some((year, month, day))
    }
}

impl Time {
    /// None for a fifth number.
    fn add(&mut self, number: i64) -> Option<()> {
        (self.numbers.len() < 4).then(|| self.numbers.push(number))
    }

    /// Adds the number if there is room, and 0 for whatever would follow.
    fn add_last(&mut self, number: i64) {
        self.numbers.extend([number, 0, 0, 0]);
        self.numbers.truncate(4);
    }

    /// Whether the number may be the next one after the hour.
    fn expects(&self, number: i64) -> bool {
        match self.numbers.len() {
            1 | 2 => (0..=59).contains(&number),
            3 => (0..=999).contains(&number),
            _ => false,
        }
    }

    fn of_day(&self) -> Option<[i64; 4]> {
        let mut parts = [0; 4];
        for (part, number) in parts.iter_mut().zip(&self.numbers) {
            *part = *number;
        }
        if let Some(added) = self.half_day {
            if !(0..=12).contains(&parts[0]) {
                return None;
            }
            parts[0] = parts[0] % 12 + added;
        }
        let bounded = parts.iter().zip([23, 59, 59, 999]).all(|(part, most)| (0..=most).contains(part));
        (bounded || parts == [24, 0, 0, 0]).then_some(parts)
    }
}

impl Zone {
    fn set(&mut self, hours: i64) {
        *self = Zone { sign: Some(if hours < 0 { -1 } else { 1 }), hours: Some(hours.abs()), minutes: Some(0) };
    }

    fn is_utc(&self) -> bool {
        self.hours == Some(0) && self.minutes == Some(0)
    }

    fn expects_minutes(&self, number: i64) -> bool {
        self.hours.is_some() && self.minutes.is_none() && (0..=59).contains(&number)
    }

    /// The seconds ahead of UTC, 0 where no zone is stated; None where V8 has no room for them.
    fn offset(&self) -> Option<i64> {
        let seconds = self.hours.unwrap_or(0) * 3600 + self.minutes.unwrap_or(0) * 60;
        (seconds < 1 << 30).then_some(self.sign.unwrap_or(1) * seconds)
    }
}

struct Parser<'t> {
    tokens: Tokens<'t>,
    day: Day,
    time: Time,
    zone: Zone,
}

impl Parser<'_> {
    fn time_value(&self) -> Option<f64> {
        let (year, month, day) = self.day.date()?;
        let [hour, minute, second, millis] = self.time.of_day()?;
        // Far beyond the years a time value reaches, so that no product below is too large.
        if year.abs() > 400_000 {
            return None;
        }
        let time = js::utc_millis(year, month, day, hour, minute, second, millis);
        Some(clip((time - self.zone.offset()? * 1000) as f64))
    }

    /// Reads the ISO format as far as it goes, and what follows in any other form.
    fn read(&mut self) -> Option<()> {
        let mut token = self.iso()?;
        let mut numbered = !self.day.numbers.is_empty();
        while token != Token::End {
            match token {
                Token::Number(number) => {
                    numbered = true;
                    self.number(number.value)?;
                }
                Token::Word(Some(Keyword::HalfDay(hours))) if !self.time.numbers.is_empty() => {
                    self.time.half_day = Some(hours);
                }
                Token::Word(Some(Keyword::Month(month))) => {
                    self.day.month = Some(month);
                    self.tokens.skip(b'-');
                }
                Token::Word(Some(Keyword::Zone(hours))) if numbered => self.zone.set(hours),
                Token::Word(Some(Keyword::Z)) if numbered => self.zone.set(0),
                // Other words may only stand before the first number, and not right before it.
                Token::Word(_) if numbered || matches!(self.tokens.next, Token::Number(_)) => return None,
                Token::Symbol(_) => {
                    let signed = self.zone.is_utc() || !self.time.numbers.is_empty();
                    match token.sign() {
                        Some(sign) if signed => {
                            numbered = true;
                            self.offset(sign)?;
                        }
                        _ if numbered && (token.sign().is_some() || token == Token::Symbol(b')')) => return None,
                        _ => {}
                    }
                }
                _ => {}
            }
            token = self.tokens.take();
        }
        Some(())
    }

    fn number(&mut self, number: i64) -> Option<()> {
        if self.tokens.skip(b':') {
            if self.tokens.skip(b':') {
                if !self.time.numbers.is_empty() {
                    return None;
                }
                self.time.add(number)?;
                return self.time.add(0);
            }
            self.time.add(number)?;
            self.tokens.skip(b'.');
        } else if self.tokens.skip(b'.') && self.time.expects(number) {
            self.time.add(number)?;
            let Token::Number(fraction) = self.tokens.take() else { return None };
            self.time.add_last(fraction.millis());
        } else if self.zone.expects_minutes(number) {
            self.zone.minutes = Some(number);
        } else if self.time.expects(number) {
            self.time.add_last(number);
            let ends = matches!(self.tokens.next, Token::End | Token::Space | Token::Word(Some(Keyword::Z)));
            if !ends && self.tokens.next.sign().is_none() {
                return None;
            }
        } else {
            self.day.add(number)?;
            self.tokens.skip(b'-');
        }
        Some(())
    }

    /// Reads a zone's offset after its sign: `9`, `09`, `0900` or, up to the colon, `09:00`.
    fn offset(&mut self, sign: i64) -> Option<()> {
        self.zone.sign = Some(sign);
        let mut number = Number { value: 0, digits: 0 };
        if let Token::Number(stated) = self.tokens.next {
            self.tokens.take();
            number = stated;
        }
        let (hours, minutes) = match number.digits {
            _ if self.tokens.next == Token::Symbol(b':') => (number.value, None),
            1 | 2 => (number.value, Some(0)),
            3 | 4 => (number.value / 100, Some(number.value % 100)),
            _ => return None,
        };
        (self.zone.hours, self.zone.minutes) = (Some(hours), minutes);
        Some(())
    }

    /// Reads a text in the ISO format. It answers the end when that is all of it, and otherwise the first token that
    /// is not of the format; None for a time that has begun in the format and breaks it.
    fn iso(&mut self) -> Option<Token> {
        let first = self.tokens.take();
        match (first.sign(), first.number(4, 0, 9999)) {
            (Some(sign), _) => {
                let Some(year) = self.tokens.take_number(6, 0, 999_999) else { return Some(first) };
                if sign < 0 && year == 0 {
                    return Some(first);
                }
                self.day.add(sign * year)?;
            }
            (None, Some(year)) => self.day.add(year)?,
            (None, None) => return Some(first),
        }
        for most in [12, 31] {
            if !self.tokens.skip(b'-') {
                break;
            }
            let Some(number) = self.tokens.take_number(2, 1, most) else { return Some(self.tokens.take()) };
            self.day.add(number)?;
        }
        match self.tokens.next {
            Token::End => {}
            Token::Word(Some(Keyword::T)) => {
                self.tokens.take();
                self.iso_time()?;
            }
            _ => return Some(self.tokens.take()),
        }
        if self.time.numbers.is_empty() {
            self.zone.set(0);
        }
        self.day.iso = true;
        Some(Token::End)
    }

    fn iso_time(&mut self) -> Option<()> {
        let hour = self.tokens.take_number(2, 0, 24)?;
        let most = if hour == 24 { 0 } else { 59 };
        self.time.add(hour)?;
        self.tokens.skip(b':').then_some(())?;
        self.time.add(self.tokens.take_number(2, 0, most)?)?;
        if self.tokens.skip(b':') {
            self.time.add(self.tokens.take_number(2, 0, most)?)?;
            if self.tokens.skip(b'.') {
                let Token::Number(fraction) = self.tokens.take() else { return None };
                if hour == 24 && fraction.value > 0 {
                    return None;
                }
                self.time.add(fraction.millis())?;
            }
        }
        if self.tokens.next == Token::Word(Some(Keyword::Z)) {
            self.tokens.take();
            self.zone.set(0);
        } else if let Some(sign) = self.tokens.next.sign() {
            self.tokens.take();
            let (hours, minutes) = match self.tokens.take_number(4, 0, 2359) {
                Some(both) => (both / 100, both % 100),
                None => {
                    let hours = self.tokens.take_number(2, 0, 23)?;
                    self.tokens.skip(b':').then_some(())?;
                    (hours, self.tokens.take_number(2, 0, 59)?)
                }
            };
            if minutes > 59 {
                return None;
            }
            self.zone = Zone { sign: Some(sign), hours: Some(hours), minutes: Some(minutes) };
        }
        (self.tokens.next == Token::End).then_some(())
    }
}

#[cfg(test)]
#[path = "date_parse_tests.rs"]
mod date_parse_tests;
