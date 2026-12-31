//! Scalars of YAML 1.2's core schema.

use jsjson::{JsStr, JsString};

use crate::number;
use crate::values::Js;

/// What a plain scalar is and how it is written; a scalar that is none of these is text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Notation {
    Null,
    Bool(bool),
    /// `[-+]?[0-9]+`
    Decimal(f64),
    /// `0o17`
    Octal(f64),
    /// `0x1F`
    Hexadecimal(f64),
    /// An infinity or NaN.
    NotFinite(f64),
    /// `1.5e3`
    Exponent(f64),
    /// `1.50`
    Fraction(f64),
}

impl Notation {
    pub fn of(text: &JsStr) -> Option<Notation> {
        let text = text.to_str()?;
        let notation = match text {
            "" | "~" | "null" | "Null" | "NULL" => Notation::Null,
            "true" | "True" | "TRUE" => Notation::Bool(true),
            "false" | "False" | "FALSE" => Notation::Bool(false),
            ".nan" | ".NaN" | ".NAN" => Notation::NotFinite(f64::NAN),
            _ => return number_of(text),
        };
        Some(notation)
    }

    pub fn is_integer(self) -> bool {
        matches!(self, Notation::Decimal(_) | Notation::Octal(_) | Notation::Hexadecimal(_))
    }

    pub fn is_float(self) -> bool {
        matches!(self, Notation::NotFinite(_) | Notation::Exponent(_) | Notation::Fraction(_))
    }

    pub fn value(self) -> Js {
        match self {
            Notation::Null => Js::Null,
            Notation::Bool(value) => Js::Bool(value),
            Notation::Decimal(number)
            | Notation::Octal(number)
            | Notation::Hexadecimal(number)
            | Notation::NotFinite(number)
            | Notation::Exponent(number)
            | Notation::Fraction(number) => Js::Number(number),
        }
    }
}

fn number_of(text: &str) -> Option<Notation> {
    if let Some(digits) = text.strip_prefix("0o") {
        return Some(number::from_digits(digits, 3)).filter(|number| !number.is_nan()).map(Notation::Octal);
    }
    if let Some(digits) = text.strip_prefix("0x") {
        return Some(number::from_digits(digits, 4)).filter(|number| !number.is_nan()).map(Notation::Hexadecimal);
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") {
        let infinity = if text.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
        return Some(Notation::NotFinite(infinity));
    }
    let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))),
        None => (unsigned, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let is_number = mantissa.bytes().any(|byte| byte.is_ascii_digit()) && is_digits(whole) && is_digits(fraction);
    if !is_number || exponent.is_some_and(|exponent| exponent.is_empty() || !is_digits(exponent)) {
        return None;
    }
    let number = text.parse().ok()?;
    Some(match exponent {
        Some(_) => Notation::Exponent(number),
        None if mantissa.contains('.') => Notation::Fraction(number),
        None => Notation::Decimal(number),
    })
}

/// The core schema's reading of a plain scalar.
pub(super) fn plain_value(text: JsString) -> Js {
    Notation::of(&text).map_or(Js::String(text), Notation::value)
}
