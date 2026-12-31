//! The operator's installation settings.

use std::fmt;
use std::sync::LazyLock;

use jsjson::JsStr;
use regex::Regex;

/// The installation-wide concurrent work: the default and the most an operator may choose.
pub const DEFAULT_CONCURRENCY: usize = 10;
pub const MAX_CONCURRENCY: usize = 50;

/// The installation's rolling token cap: the total tokens its runs may record within [`DAILY_TOKEN_WINDOW_MS`] before no
/// new work is assigned, by default and at most.
pub const DEFAULT_DAILY_TOKEN_LIMIT: f64 = 400_000_000.0;
pub const MAX_DAILY_TOKEN_LIMIT: f64 = 1_000_000_000_000.0;
pub const DAILY_TOKEN_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// The installation namespace of a component its environment names none for.
pub const DEFAULT_NAMESPACE: &str = "milo";

/// A concurrency that is no integer from 1 to [`MAX_CONCURRENCY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidConcurrency;

impl fmt::Display for InvalidConcurrency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "concurrency must be an integer from 1 to {MAX_CONCURRENCY}")
    }
}

impl std::error::Error for InvalidConcurrency {}

/// A daily token limit that is no integer from 1 to [`MAX_DAILY_TOKEN_LIMIT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidDailyTokenLimit;

impl fmt::Display for InvalidDailyTokenLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the daily token limit must be an integer from 1 to {MAX_DAILY_TOKEN_LIMIT}")
    }
}

impl std::error::Error for InvalidDailyTokenLimit {}

/// Reads the operator's concurrency: [`DEFAULT_CONCURRENCY`] when empty, otherwise a number as JavaScript reads one.
pub fn concurrency_setting(text: &str) -> Result<usize, InvalidConcurrency> {
    if text.is_empty() {
        return Ok(DEFAULT_CONCURRENCY);
    }
    integer_setting(text, MAX_CONCURRENCY as f64).map(|chosen| chosen as usize).ok_or(InvalidConcurrency)
}

/// Reads the operator's daily token limit: [`DEFAULT_DAILY_TOKEN_LIMIT`] when empty, otherwise a number as JavaScript
/// reads one.
pub fn daily_token_limit_setting(text: &str) -> Result<f64, InvalidDailyTokenLimit> {
    if text.is_empty() {
        return Ok(DEFAULT_DAILY_TOKEN_LIMIT);
    }
    integer_setting(text, MAX_DAILY_TOKEN_LIMIT).ok_or(InvalidDailyTokenLimit)
}

/// The integer from 1 to `most` the text is; None when it is none.
fn integer_setting(text: &str, most: f64) -> Option<f64> {
    number(text).filter(|number| (1.0..=most).contains(number) && number.fract() == 0.0)
}

static DECIMAL: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$"));

/// The text as JavaScript's `Number` reads it; None when that is no number of at most 64 bits.
fn number(text: &str) -> Option<f64> {
    let text = JsStr::new(text).trim().to_str()?;
    if DECIMAL.is_match(text) {
        return text.parse().ok();
    }
    let (digits, radix) = match text.get(..2)? {
        "0x" | "0X" => (&text[2..], 16),
        "0o" | "0O" => (&text[2..], 8),
        "0b" | "0B" => (&text[2..], 2),
        _ => return None,
    };
    let is_plain = digits.bytes().all(|digit| digit.is_ascii_alphanumeric());
    if is_plain { u64::from_str_radix(digits, radix).ok().map(|number| number as f64) } else { None }
}
