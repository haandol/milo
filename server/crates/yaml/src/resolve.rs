//! The tags that plain scalars imply.

use std::str::FromStr;

const YAML_TAGS: &str = "tag:yaml.org,2002:";

/// A tag of YAML's own in its short form, any other as it is.
pub(crate) fn short_tag(tag: String) -> String {
    match tag.strip_prefix(YAML_TAGS) {
        Some(name) => format!("!!{name}"),
        None => tag,
    }
}

/// The tag of a plain scalar.
pub(crate) fn plain_tag(value: &str) -> &'static str {
    match value {
        "" | "~" | "null" | "Null" | "NULL" => "!!null",
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => "!!bool",
        ".nan" | ".NaN" | ".NAN" => "!!float",
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" | "-.inf" | "-.Inf" | "-.INF" => "!!float",
        "<<" => "!!merge",
        _ => match value.as_bytes()[0] {
            b'.' if is_fraction(value) => "!!float",
            b'+' | b'-' | b'0'..=b'9' => number_tag(value),
            _ => "!!str",
        },
    }
}

fn number_tag(value: &str) -> &'static str {
    if is_timestamp(value) {
        return "!!timestamp";
    }
    let digits = value.replace('_', "");
    if is_integer(&digits) {
        "!!int"
    } else if is_decimal(&digits) {
        "!!float"
    } else {
        "!!str"
    }
}

/// Whether `text` is an integer of 64 bits: decimal, octal with a leading `0`, or with the prefix `0b`, `0o` or `0x`.
/// Without a sign it may take all 64 bits. A sign may also follow the prefixes `0b` and `0o`.
fn is_integer(text: &str) -> bool {
    let sign = text.chars().next().filter(|first| matches!(first, '+' | '-'));
    let digits = &text[sign.map_or(0, char::len_utf8)..];
    let (radix, digits) = match digits.as_bytes() {
        [b'0', b'b' | b'B', _, ..] => (2, &digits[2..]),
        [b'0', b'o' | b'O', _, ..] => (8, &digits[2..]),
        [b'0', b'x' | b'X', _, ..] => (16, &digits[2..]),
        [b'0', _, ..] => (8, &digits[1..]),
        _ => (10, digits),
    };
    if digits.starts_with(['+', '-']) {
        return sign.is_none()
            && (text.starts_with("0b") || text.starts_with("0o"))
            && i64::from_str_radix(digits, radix).is_ok();
    }
    let largest = match sign {
        None => u64::MAX,
        Some('-') => i64::MIN.unsigned_abs(),
        Some(_) => i64::MAX as u64,
    };
    u64::from_str_radix(digits, radix).is_ok_and(|magnitude| magnitude <= largest)
}

/// Whether `text` is digits with an optional sign, point and exponent, and no more than a double holds.
fn is_decimal(text: &str) -> bool {
    // The names of the numbers without digits are not read here.
    text.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E'))
        && f64::from_str(text).is_ok_and(f64::is_finite)
}

/// Whether `text`, which begins with a point, is a number. Its digits may be separated by single `_`.
fn is_fraction(text: &str) -> bool {
    let bytes = text.as_bytes();
    let separates_digits = |at: usize| {
        let is_digit = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_digit);
        is_digit(at.checked_sub(1).and_then(|before| bytes.get(before))) && is_digit(bytes.get(at + 1))
    };
    (0..bytes.len()).all(|at| bytes[at] != b'_' || separates_digits(at)) && is_decimal(&text.replace('_', ""))
}

/// Whether `text` is a date, `2001-12-14`, or a date and a time, either `2001-12-14t21:59:43.10-05:00` or
/// `2001-12-14 21:59:43.10` without a zone. Every number but the year may have one digit.
fn is_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 5 || !bytes[..4].iter().all(u8::is_ascii_digit) || bytes[4] != b'-' {
        return false;
    }
    let year = bytes[..4].iter().fold(0, |year, digit| year * 10 + u32::from(digit - b'0'));
    let mut rest = &bytes[5..];
    let Some(month @ 1..=12) = take_number(&mut rest) else { return false };
    if !take(&mut rest, b'-') {
        return false;
    }
    let Some(day) = take_number(&mut rest) else { return false };
    if day == 0 || day > days_in(month, year) {
        return false;
    }
    match rest {
        [] => true,
        [b'T' | b't', ..] => {
            rest = &rest[1..];
            take_time(&mut rest) && is_zone(rest)
        }
        [b' ', ..] => {
            while take(&mut rest, b' ') {}
            take_time(&mut rest) && rest.is_empty()
        }
        _ => false,
    }
}

fn days_in(month: u32, year: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Takes a time of the day, whose seconds may have a fraction behind a point or a comma.
fn take_time(rest: &mut &[u8]) -> bool {
    if !matches!(take_number(rest), Some(0..24))
        || !take(rest, b':')
        || !matches!(take_number(rest), Some(0..60))
        || !take(rest, b':')
        || !matches!(take_number(rest), Some(0..60))
    {
        return false;
    }
    if let [b'.' | b',', digits @ ..] = *rest
        && digits.first().is_some_and(u8::is_ascii_digit)
    {
        let end = digits.iter().position(|byte| !byte.is_ascii_digit()).unwrap_or(digits.len());
        *rest = &digits[end..];
    }
    true
}

/// `Z`, or the offset from it: up to 24 hours and 60 minutes, two digits each.
fn is_zone(text: &[u8]) -> bool {
    let two_digits = |tens: u8, ones: u8| (tens - b'0') * 10 + (ones - b'0');
    match *text {
        [b'Z'] => true,
        [b'+' | b'-', a @ b'0'..=b'9', b @ b'0'..=b'9', b':', c @ b'0'..=b'9', d @ b'0'..=b'9'] => {
            two_digits(a, b) <= 24 && two_digits(c, d) <= 60
        }
        _ => false,
    }
}

/// Takes a number of one or two digits.
fn take_number(rest: &mut &[u8]) -> Option<u32> {
    let length = rest.iter().take(2).take_while(|byte| byte.is_ascii_digit()).count();
    let (digits, others) = rest.split_at(length);
    *rest = others;
    (length > 0).then(|| digits.iter().fold(0, |number, digit| number * 10 + u32::from(digit - b'0')))
}

fn take(rest: &mut &[u8], wanted: u8) -> bool {
    let found = rest.first() == Some(&wanted);
    if found {
        *rest = &rest[1..];
    }
    found
}
