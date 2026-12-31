//! Numbers written as text, as JavaScript reads them.

use std::sync::LazyLock;

use jsjson::{JsStr, JsString, Value};
use regex::Regex;

/// `Number(text)`.
pub(crate) fn from_text(text: &JsStr) -> f64 {
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| {
        js::ascii_pattern(r"^[+-]?(?:Infinity|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)$")
    });
    // A lone surrogate is no part of a number.
    let Some(text) = text.trim().to_str() else { return f64::NAN };
    if text.is_empty() {
        return 0.0;
    }
    let digits = text.get(2..).unwrap_or_default();
    match text.get(..2) {
        Some("0x" | "0X") => from_digits(digits, 4),
        Some("0o" | "0O") => from_digits(digits, 3),
        Some("0b" | "0B") => from_digits(digits, 1),
        _ if DECIMAL.is_match(text) => text.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// The number a text of decimal digits means, which may have a minus sign and white space around it; None for any other
/// text.
pub(crate) fn from_whole_text(text: &JsStr) -> Option<f64> {
    let trimmed = text.trim();
    let digits = trimmed.strip_prefix("-").unwrap_or(trimmed).as_bytes();
    (!digits.is_empty() && digits.iter().all(u8::is_ascii_digit)).then(|| from_text(trimmed))
}

/// `String(number)`.
pub(crate) fn to_text(number: f64) -> JsString {
    js::string(&Value::Number(number))
}

/// The double nearest to a whole number written with digits of `bits` bits each, however many; NaN when there is no
/// digit or one is none of that radix.
pub(crate) fn from_digits(digits: &str, bits: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut leading: u64 = 0;
    let mut dropped_bits = 0;
    let mut dropped_any = false;
    for digit in digits.chars() {
        let Some(digit) = digit.to_digit(1 << bits) else { return f64::NAN };
        if leading.leading_zeros() >= bits {
            leading = leading << bits | u64::from(digit);
        } else {
            dropped_bits += bits as i32;
            dropped_any |= digit != 0;
        }
    }
    // The leading bits are more than a double holds, so the last of them stands for all that were dropped when the
    // conversion rounds.
    (leading | u64::from(dropped_any)) as f64 * 2f64.powi(dropped_bits)
}

/// The digits of a whole number, zero or more, in a radix: `number.toString(radix)`.
pub(crate) fn to_digits(mut number: f64, radix: u32) -> String {
    let radix_number = f64::from(radix);
    let mut digits = Vec::new();
    loop {
        // Division by a power of two and the remainder are exact however large the number is.
        digits.extend(char::from_digit((number % radix_number) as u32, radix));
        number = (number / radix_number).floor();
        if number < 1.0 {
            return digits.into_iter().rev().collect();
        }
    }
}
