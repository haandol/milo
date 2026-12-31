//! Numbers as YAML and JavaScript write them.

use crate::node::Notation;

/// The double nearest to a whole number written with digits of `bits` bits each, however many; None for a text that
/// is no such number.
pub(crate) fn from_digits(digits: &str, bits: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let mut leading: u64 = 0;
    let mut dropped_bits = 0;
    let mut dropped_any = false;
    for digit in digits.chars() {
        let digit = digit.to_digit(1 << bits)?;
        if leading.leading_zeros() >= bits {
            leading = leading << bits | u64::from(digit);
        } else {
            dropped_bits += bits as i32;
            dropped_any |= digit != 0;
        }
    }
    // The leading bits are more than a double holds, so the last of them stands for all that were dropped when the
    // conversion rounds.
    Some((leading | u64::from(dropped_any)) as f64 * 2f64.powi(dropped_bits))
}

/// The digits of a whole number, zero or more, in a radix.
fn to_digits(mut number: f64, radix: u32) -> String {
    let mut digits = Vec::new();
    loop {
        // Division by a power of two and the remainder are exact however large the number is.
        digits.extend(char::from_digit((number % f64::from(radix)) as u32, radix));
        number = (number / f64::from(radix)).floor();
        if number < 1.0 {
            return digits.into_iter().rev().collect();
        }
    }
}

/// The number in its notation, or in decimal digits when it cannot be written in it.
pub(crate) fn print(value: f64, notation: Notation) -> String {
    let is_whole = value.is_finite() && value.fract() == 0.0 && value >= 0.0;
    match notation {
        Notation::Octal if is_whole => format!("0o{}", to_digits(value, 8)),
        Notation::Hexadecimal if is_whole => format!("0x{}", to_digits(value, 16)),
        Notation::Exponent if value.is_finite() => {
            let text = format!("{value:e}");
            if text.contains("e-") { text } else { text.replace('e', "e+") }
        }
        Notation::Decimal { fraction_digits } => with_fraction(decimal(value), fraction_digits),
        _ => decimal(value),
    }
}

fn decimal(value: f64) -> String {
    if value.is_nan() {
        ".nan".into()
    } else if value.is_infinite() {
        if value > 0.0 { ".inf".into() } else { "-.inf".into() }
    } else if value == 0.0 && value.is_sign_negative() {
        "-0".into()
    } else {
        jsjson::format_number(value)
    }
}

/// Fills the fraction of a positive number up with zeros.
fn with_fraction(mut text: String, digits: usize) -> String {
    if digits == 0 || !text.starts_with(|first: char| first.is_ascii_digit()) {
        return text;
    }
    let point = text.find('.').unwrap_or(text.len());
    if point == text.len() {
        text.push('.');
    }
    let missing = (point + 1 + digits).saturating_sub(text.len());
    text.extend(std::iter::repeat_n('0', missing));
    text
}
