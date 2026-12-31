//! The date filters, on a host whose time zone is UTC and whose locale is en-US.

use std::rc::Rc;
use std::sync::LazyLock;

use js::{Civil, Regexp};
use jsjson::{JsStr, JsString};

use crate::date_parse;
use crate::evaluate::Context;
use crate::filters::{Outcome, argument};
use crate::limits::Limits;
use crate::units;
use crate::value::{RenderError, Value, number_of, number_text};

/// The time value, whole milliseconds, or NaN for what is none or lies outside JavaScript's range.
pub fn clip(time: f64) -> f64 {
    if time.abs() <= 8.64e15 { time.trunc() } else { f64::NAN }
}

/// A date as it is shown in a time zone.
struct Date {
    /// Milliseconds since the epoch.
    time: f64,
    zone: Zone,
    /// How many minutes the zone is behind UTC.
    behind: f64,
    /// The date and time in the zone.
    shown: Civil,
}

enum Zone {
    Host,
    Offset,
    Named(String),
}

impl Date {
    /// Reads a filter's value as a date; None where it is none.
    fn read(context: &Context<'_>, value: &Value, zone: &Value) -> Result<Option<Date>, RenderError> {
        let time = match value.resolved() {
            Value::Undefined | Value::Null => return Ok(None),
            Value::Number(seconds) => clip(seconds * 1000.0),
            Value::Bool(value) => f64::from(u8::from(value)),
            Value::Text(text) if *text == "now" || *text == "today" => clip(context.limits.now() as f64),
            Value::Text(text) if is_digits(text.as_bytes()) => clip(number_of(&text) * 1000.0),
            value => date_parse::parse(&value.to_text()),
        };
        let (behind, zone) = match zone {
            Value::Undefined | Value::Null => (0.0, Zone::Host),
            Value::Text(name) => {
                let name = name.to_str().ok_or(RenderError)?;
                (minutes_behind(name, time)?, Zone::Named(name.to_owned()))
            }
            minutes => (minutes.to_number(), Zone::Offset),
        };
        let shown = clip(time - behind * 60_000.0);
        Ok(if shown.is_nan() { None } else { Some(Date { time, zone, behind, shown: js::civil(shown as i64) }) })
    }
}

/// How many minutes a zone is behind UTC at a time. A zone nothing knows fails.
fn minutes_behind(name: &str, time: f64) -> Result<f64, RenderError> {
    let seconds = match fixed_offset(name) {
        Some(seconds) => seconds,
        None => tz::load(name).map_err(|_| RenderError)?.offset(time as i64),
    };
    Ok(-f64::from(seconds) / 60.0)
}

/// The seconds ahead of UTC that a sign, two digits of hours and perhaps two of minutes state.
fn fixed_offset(name: &str) -> Option<i32> {
    let (sign, rest) = match name.strip_prefix('+') {
        Some(rest) => (1, rest),
        None => (-1, name.strip_prefix('-')?),
    };
    let (hours, minutes) = rest.split_at_checked(2)?;
    let minutes = match minutes {
        "" => "00",
        minutes => minutes.strip_prefix(':').unwrap_or(minutes),
    };
    if minutes.len() != 2 || !is_digits(hours.as_bytes()) || !is_digits(minutes.as_bytes()) {
        return None;
    }
    let (hours, minutes): (i32, i32) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours <= 23 && minutes <= 59).then_some(sign * (hours * 3600 + minutes * 60))
}

fn is_digits(text: &[u8]) -> bool {
    !text.is_empty() && text.iter().all(u8::is_ascii_digit)
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

fn month_name(date: &Civil) -> &'static str {
    MONTHS.get(date.month as usize - 1).copied().unwrap_or_default()
}

fn day_name(date: &Civil) -> &'static str {
    DAYS.get(date.weekday as usize).copied().unwrap_or_default()
}

fn day_of_year(date: &Civil) -> u32 {
    let days = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    // The engine takes the year 0 for no leap year.
    let leap = date.year % 4 == 0 && (date.year % 100 != 0 || date.year % 400 == 0 && date.year != 0);
    let before: u32 = days.iter().take(date.month as usize - 1).sum();
    before + u32::from(leap && date.month > 2) + date.day
}

/// The number of the week, counted from the first that begins with the weekday in the year.
fn week_of_year(date: &Civil, first_day: u32) -> u32 {
    let since = (date.weekday + 7 - first_day) % 7;
    (day_of_year(date) + 6 - since) / 7
}

fn hour_of_half_day(date: &Civil) -> u32 {
    if date.hour % 12 == 0 { 12 } else { date.hour % 12 }
}

/// `toLocaleDateString` in en-US.
fn locale_date(date: &Civil) -> String {
    format!("{}/{}/{}", date.month, date.day, date.year)
}

/// `toLocaleTimeString` in en-US.
fn locale_time(date: &Civil) -> String {
    let half = if date.hour < 12 { "AM" } else { "PM" };
    format!("{}:{:02}:{:02} {half}", hour_of_half_day(date), date.minute, date.second)
}

/// The first three letters of a month's or a day's name.
fn short(name: &str) -> String {
    name.chars().take(3).collect()
}

fn ordinal_ending(day: u32) -> &'static str {
    match day {
        1 | 21 | 31 => "st",
        2 | 22 => "nd",
        3 | 23 => "rd",
        _ => "th",
    }
}

fn pad_start(text: &str, width: f64, pad: char) -> String {
    let missing = (width - text.len() as f64).max(0.0) as usize;
    let mut out: String = std::iter::repeat_n(pad, missing).collect();
    out.push_str(text);
    out
}

/// One conversion of a format: `%`, its flags, its width and its letter.
struct Conversion<'f> {
    flags: &'f str,
    /// 0 where none is given.
    width: f64,
    letter: char,
}

impl Conversion<'_> {
    /// The text of the conversion, padded to its width; None for a letter that has no conversion.
    fn format(&self, date: &Date, limits: &Limits<'_>) -> Result<Option<String>, RenderError> {
        let Some(mut text) = self.text(date, limits)? else { return Ok(None) };
        if self.flags.contains('^') {
            text = text.to_uppercase();
        } else if self.flags.contains('#') {
            let lower = text.contains(|character: char| character.is_ascii_lowercase());
            text = if lower { text.to_uppercase() } else { text.to_lowercase() };
        }
        let width = match self.width {
            _ if self.flags.contains('-') => 0.0,
            0.0 => self.usual_width(),
            width => width,
        };
        limits.claim_number(width - text.len() as f64)?;
        let blank = self.flags.contains('_') || !self.flags.contains('0') && "aAbBceklpP".contains(self.letter);
        Ok(Some(match text.strip_prefix('-') {
            _ if blank => pad_start(&text, width, ' '),
            Some(digits) => format!("-{}", pad_start(digits, width - 1.0, '0')),
            None => pad_start(&text, width, '0'),
        }))
    }

    fn usual_width(&self) -> f64 {
        match self.letter {
            'C' | 'd' | 'e' | 'H' | 'I' | 'k' | 'l' | 'm' | 'M' | 'S' | 'U' | 'W' | 'y' => 2.0,
            'j' | 'L' => 3.0,
            'Y' => 4.0,
            _ => 0.0,
        }
    }

    fn text(&self, date: &Date, limits: &Limits<'_>) -> Result<Option<String>, RenderError> {
        let shown = &date.shown;
        Ok(Some(match self.letter {
            'a' => short(day_name(shown)),
            'A' => day_name(shown).to_owned(),
            'b' | 'h' => short(month_name(shown)),
            'B' => month_name(shown).to_owned(),
            'c' => format!("{}, {}", locale_date(shown), locale_time(shown)),
            'C' => shown.year.div_euclid(100).to_string(),
            'd' | 'e' => shown.day.to_string(),
            'H' | 'k' => shown.hour.to_string(),
            'I' | 'l' => hour_of_half_day(shown).to_string(),
            'j' => day_of_year(shown).to_string(),
            'L' => shown.millis.to_string(),
            'm' => shown.month.to_string(),
            'M' => shown.minute.to_string(),
            'N' => self.fraction(shown, limits)?,
            'p' => (if shown.hour < 12 { "AM" } else { "PM" }).to_owned(),
            'P' => (if shown.hour < 12 { "am" } else { "pm" }).to_owned(),
            'q' => ordinal_ending(shown.day).to_owned(),
            's' => number_text((date.time / 1000.0).floor()),
            'S' => shown.second.to_string(),
            'u' => (if shown.weekday == 0 { 7 } else { shown.weekday }).to_string(),
            'U' => week_of_year(shown, 0).to_string(),
            'w' => shown.weekday.to_string(),
            'W' => week_of_year(shown, 1).to_string(),
            'x' => locale_date(shown),
            'X' => locale_time(shown),
            'y' => shown.year.rem_euclid(100).to_string(),
            'Y' => shown.year.to_string(),
            'z' => self.offset(date),
            'Z' => match &date.zone {
                Zone::Host => "UTC".to_owned(),
                Zone::Offset => self.offset(date),
                Zone::Named(name) => name.clone(),
            },
            't' => "\t".to_owned(),
            'n' => "\n".to_owned(),
            '%' => "%".to_owned(),
            _ => return Ok(None),
        }))
    }

    /// The fraction of the second, to as many digits as the width says or 9.
    fn fraction(&self, shown: &Civil, limits: &Limits<'_>) -> Result<String, RenderError> {
        let digits = if self.width == 0.0 { 9.0 } else { self.width };
        limits.claim_number(digits - 3.0)?;
        let digits = digits as usize;
        Ok(format!("{:03}", shown.millis).chars().chain(std::iter::repeat('0')).take(digits).collect())
    }

    /// The offset from UTC as a sign, hours and minutes, parted by a colon where the flags have one.
    fn offset(&self, date: &Date) -> String {
        let minutes = date.behind.abs();
        let pad = |number: f64| pad_start(&number_text(number), 2.0, '0');
        let sign = if date.behind > 0.0 { '-' } else { '+' };
        let colon = if self.flags.contains(':') { ":" } else { "" };
        format!("{sign}{}{colon}{}", pad((minutes / 60.0).floor()), pad(minutes % 60.0))
    }
}

impl Date {
    /// Writes the date in a `strftime` format.
    fn format(&self, format: &JsStr, limits: &Limits<'_>) -> Outcome {
        static CONVERSION: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"%([-_0^#:]+)?(\d+)?([EO])?(.)", ""));
        let format = units::joined(format);
        let mut out = JsString::new();
        let mut last = 0;
        for found in CONVERSION.all(&format.well_formed()) {
            let conversion = Conversion {
                flags: found.text(1),
                width: number_of(JsStr::new(found.text(2))),
                letter: found.text(4).chars().next().unwrap_or_default(),
            };
            out.push_str(format.slice_bytes(last, found.start()));
            match conversion.format(self, limits)? {
                Some(text) => out.push_str(text),
                None => out.push_str(format.slice_bytes(found.start(), found.end())),
            }
            last = found.end();
        }
        out.push_str(format.slice_bytes(last, format.byte_len()));
        Ok(out.into())
    }
}

/// Writes the value in a format and a time zone. A value that is no date stays as it is.
fn formatted(context: &Context<'_>, value: Value, format: &JsStr, zone: &Value) -> Outcome {
    let length = |value: &Value| if let Value::Number(length) = value.length() { length } else { 0.0 };
    context.limits.claim_number(length(&value) + length(zone))?;
    let Some(date) = Date::read(context, &value, zone)? else { return Ok(value) };
    context.limits.claim(format.length())?;
    date.format(format, context.limits)
}

pub fn date(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let format = match argument(arguments, 0).resolved() {
        Value::Undefined | Value::Null => Rc::new("%A, %B %-e, %Y at %-l:%M %P %z".into()),
        format => format.written(),
    };
    formatted(context, value, &format, argument(arguments, 1))
}

pub fn to_xmlschema(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    formatted(context, value, JsStr::new("%Y-%m-%dT%H:%M:%S%:z"), &Value::Undefined)
}

pub fn to_rfc822(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    match Date::read(context, &value, &Value::Undefined)? {
        Some(date) => date.format(JsStr::new("%a, %d %b %Y %H:%M:%S %z"), context.limits),
        None => Ok(value),
    }
}

/// `07 Nov 2026` with the month in a conversion, or `7th Nov 2026` in the style `ordinal`, and `Nov 7th, 2026` in
/// the one of the US.
pub fn to_words(context: &mut Context<'_>, value: Value, style: &[Value], month: &str) -> Outcome {
    let Some(date) = Date::read(context, &value, &Value::Undefined)? else { return Ok(value) };
    let format = match (argument(style, 0).is_text("ordinal"), argument(style, 1).is_text("US")) {
        (true, true) => format!("{month} %-d%q, %Y"),
        (true, false) => format!("%-d%q {month} %Y"),
        (false, _) => format!("%d {month} %Y"),
    };
    date.format(JsStr::new(&format), context.limits)
}
