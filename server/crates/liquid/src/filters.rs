//! The engine's own filters: exactly the ones a body may name.

mod array;
mod encode;
mod string;

use crate::date;
use crate::evaluate::Context;
use crate::value::{RenderError, Text, Value, number_of, number_text};

pub type Outcome = Result<Value, RenderError>;

/// What a filter answers for a value and its evaluated arguments.
type Run = fn(&mut Context<'_>, Value, &[Value]) -> Outcome;

/// Every filter. The names stand apart from what they run, so a program that only checks bodies links no filter.
const NAMES: [&str; 88] = [
    "escape",
    "xml_escape",
    "escape_once",
    "newline_to_br",
    "strip_html",
    "abs",
    "ceil",
    "floor",
    "at_least",
    "at_most",
    "divided_by",
    "minus",
    "plus",
    "times",
    "modulo",
    "round",
    "to_integer",
    "url_decode",
    "url_encode",
    "cgi_escape",
    "uri_escape",
    "slugify",
    "base64_encode",
    "base64_decode",
    "sha256",
    "hmac_sha256",
    "jsonify",
    "json",
    "inspect",
    "join",
    "last",
    "first",
    "reverse",
    "sort",
    "sort_natural",
    "size",
    "map",
    "sum",
    "compact",
    "concat",
    "push",
    "unshift",
    "pop",
    "shift",
    "slice",
    "where",
    "reject",
    "where_exp",
    "reject_exp",
    "group_by",
    "group_by_exp",
    "has",
    "has_exp",
    "find",
    "find_exp",
    "find_index",
    "find_index_exp",
    "uniq",
    "sample",
    "array_to_sentence_string",
    "date",
    "date_to_xmlschema",
    "date_to_rfc822",
    "date_to_string",
    "date_to_long_string",
    "append",
    "prepend",
    "lstrip",
    "rstrip",
    "strip",
    "downcase",
    "upcase",
    "capitalize",
    "remove",
    "remove_first",
    "remove_last",
    "replace",
    "replace_first",
    "replace_last",
    "split",
    "strip_newlines",
    "squish",
    "normalize_whitespace",
    "truncate",
    "truncatewords",
    "number_of_words",
    "default",
    "raw",
];

/// A filter a body names.
#[derive(Clone, Copy)]
pub struct Filter(&'static str);

impl Filter {
    pub fn named(name: &str) -> Option<Filter> {
        NAMES.iter().find(|known| **known == name).copied().map(Filter)
    }

    /// Whether the filter evaluates its second argument over each element, which its first argument names.
    pub fn takes_expression(self) -> bool {
        self.0.ends_with("_exp")
    }

    pub fn apply(self, context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
        let run = implementation(self.0).ok_or(RenderError)?;
        run(context, value, arguments)
    }
}

fn implementation(name: &str) -> Option<Run> {
    Some(match name {
        "escape" | "xml_escape" => string::escape,
        "escape_once" => string::escape_once,
        "newline_to_br" => string::newline_to_br,
        "strip_html" => string::strip_html,

        "abs" => |_, value, _| Ok(value.number_or_zero().abs().into()),
        "ceil" => |_, value, _| Ok(value.number_or_zero().ceil().into()),
        "floor" => |_, value, _| Ok(value.number_or_zero().floor().into()),
        "at_least" => |context, value, bounds| folded(context, &value, bounds, js::max),
        "at_most" => |context, value, bounds| folded(context, &value, bounds, js::min),
        "divided_by" => divided_by,
        "minus" => |_, value, by| Ok((value.number_or_zero() - number(by, 0)).into()),
        "plus" => |_, value, by| Ok((value.number_or_zero() + number(by, 0)).into()),
        "times" => |_, value, by| Ok((value.number_or_zero() * number(by, 0)).into()),
        "modulo" => modulo,
        "round" => round,
        "to_integer" => |_, value, _| Ok(value.to_number().into()),

        "url_decode" => encode::url_decode,
        "url_encode" => encode::url_encode,
        "cgi_escape" => encode::cgi_escape,
        "uri_escape" => encode::uri_escape,
        "slugify" => encode::slugify,
        "base64_encode" => encode::base64_encode,
        "base64_decode" => encode::base64_decode,
        "sha256" => encode::sha256,
        "hmac_sha256" => encode::hmac_sha256,
        "jsonify" | "json" | "inspect" => encode::to_json,

        "join" => array::join,
        "last" => |_, value, _| Ok(array::end(&value, -1.0)),
        "first" => |_, value, _| Ok(array::end(&value, 0.0)),
        "reverse" => array::reverse,
        "sort" => array::sort,
        "sort_natural" => array::sort_natural,
        "size" => |_, value, _| Ok(value.length().or(0.0.into())),
        "map" => array::map,
        "sum" => array::sum,
        "compact" => array::compact,
        "concat" => |context, value, with| array::concat(context, value, argument(with, 0).clone().into_elements()),
        "push" => |context, value, with| array::concat(context, value, vec![argument(with, 0).clone()]),
        "unshift" => array::unshift,
        "pop" => array::pop,
        "shift" => array::shift,
        "slice" => array::slice,
        "where" => |context, value, by| array::filter(context, value, by, true),
        "reject" => |context, value, by| array::filter(context, value, by, false),
        "where_exp" => |context, value, by| array::filter_by_expression(context, value, by, true),
        "reject_exp" => |context, value, by| array::filter_by_expression(context, value, by, false),
        "group_by" => array::group_by,
        "group_by_exp" => array::group_by_expression,
        "has" => |context, value, by| Ok(array::find(context, value, by)?.is_some().into()),
        "has_exp" => |context, value, by| Ok(array::find_by_expression(context, value, by)?.is_some().into()),
        "find" => |context, value, by| Ok(array::element(array::find(context, value, by)?)),
        "find_exp" => |context, value, by| Ok(array::element(array::find_by_expression(context, value, by)?)),
        "find_index" => |context, value, by| Ok(array::index(array::find(context, value, by)?)),
        "find_index_exp" => |context, value, by| Ok(array::index(array::find_by_expression(context, value, by)?)),
        "uniq" => array::uniq,
        "sample" => array::sample,
        "array_to_sentence_string" => array::to_sentence,

        "date" => date::date,
        "date_to_xmlschema" => date::to_xmlschema,
        "date_to_rfc822" => date::to_rfc822,
        "date_to_string" => |context, value, style| date::to_words(context, value, style, "%b"),
        "date_to_long_string" => |context, value, style| date::to_words(context, value, style, "%B"),

        "append" => |context, value, with| string::append(context, &value, with, false),
        "prepend" => |context, value, with| string::append(context, &value, with, true),
        "lstrip" => |context, value, set| string::strip(context, &value, set, string::Ends::Start),
        "rstrip" => |context, value, set| string::strip(context, &value, set, string::Ends::End),
        "strip" => |context, value, set| string::strip(context, &value, set, string::Ends::Both),
        "downcase" => string::downcase,
        "upcase" => string::upcase,
        "capitalize" => string::capitalize,
        "remove" => string::remove,
        "remove_first" => string::remove_first,
        "remove_last" => string::remove_last,
        "replace" => string::replace,
        "replace_first" => string::replace_first,
        "replace_last" => string::replace_last,
        "split" => string::split,
        "strip_newlines" => string::strip_newlines,
        "squish" => string::squish,
        "normalize_whitespace" => string::normalize_whitespace,
        "truncate" => string::truncate,
        "truncatewords" => string::truncate_words,
        "number_of_words" => string::number_of_words,

        "default" => default,
        "raw" => |_, value, _| Ok(value),
        _ => return None,
    })
}

/// An argument, undefined where it is not given.
pub fn argument(arguments: &[Value], index: usize) -> &Value {
    const NOT_GIVEN: &Value = &Value::Undefined;
    arguments.get(index).unwrap_or(NOT_GIVEN)
}

/// An argument as the number a filter reads, NaN where it is not given.
fn number(arguments: &[Value], index: usize) -> f64 {
    arguments.get(index).map_or(f64::NAN, Value::number_or_zero)
}

/// The text of a value, whose length is claimed.
fn claimed_text(context: &Context<'_>, value: &Value) -> Result<Text, RenderError> {
    let text = value.written();
    context.limits.claim(text.length())?;
    Ok(text)
}

/// The number `choose` leaves of the value and all bounds. A bound may be a long list, so the time is checked before each.
fn folded(context: &Context<'_>, value: &Value, bounds: &[Value], choose: fn(f64, f64) -> f64) -> Outcome {
    let mut chosen = value.number_or_zero();
    for bound in bounds {
        context.limits.check_time()?;
        chosen = choose(chosen, bound.number_or_zero());
    }
    Ok(chosen.into())
}

fn divided_by(_: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let quotient = value.number_or_zero() / number(arguments, 0);
    let whole = Value::from(number(arguments, 1)).is_truthy();
    Ok(if whole { quotient.floor() } else { quotient }.into())
}

fn modulo(_: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let divisor = number(arguments, 0);
    Ok(((value.number_or_zero() % divisor + divisor) % divisor).into())
}

/// Rounds to a number of decimal digits, a half up, by moving the point in the number's text.
fn round(_: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    let number = value.number_or_zero();
    let digits = argument(arguments, 0).number_or_zero();
    let moved = move_point(number.abs(), digits);
    if moved.is_nan() || moved > MAX_SAFE_INTEGER {
        return Ok(number.into());
    }
    let rounded = move_point(moved.round(), -digits);
    Ok(if number < 0.0 { -rounded } else { rounded }.into())
}

fn move_point(number: f64, digits: f64) -> f64 {
    let text = number_text(number);
    let (mantissa, power) = text.split_once('e').unwrap_or((&text, "0"));
    let power = number_of(power.as_ref()) + digits;
    number_of(format!("{mantissa}e{}", number_text(power)).as_str().as_ref())
}

fn default(_: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let value = value.resolved();
    let missing = match &value {
        Value::Array(array) => array.items.is_empty(),
        Value::Text(text) => text.is_empty(),
        Value::Bool(false) => !allows_false(arguments.get(1..).unwrap_or_default())?,
        _ => value.is_falsy(),
    };
    Ok(if missing { argument(arguments, 0).clone() } else { value })
}

/// Whether the keyword arguments say `allow_false`. An argument without a keyword is no pair to look in, which the
/// engine fails at.
fn allows_false(keywords: &[Value]) -> Result<bool, RenderError> {
    let mut allows = false;
    for keyword in keywords {
        match keyword {
            Value::Array(pair) if pair.element(0.0).is_text("allow_false") => {
                allows = pair.element(1.0).is_truthy()
            }
            _ if keyword.is_object() => {}
            _ => return Err(RenderError),
        }
    }
    Ok(allows)
}

#[cfg(test)]
#[path = "filters_tests.rs"]
mod filters_tests;
