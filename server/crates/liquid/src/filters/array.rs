//! The filters of lists. Each takes a value that is none as a list of that one.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use jsjson::{JsStr, JsString, from_utf16};

use super::{Outcome, argument};
use crate::evaluate::{Context, Environment};
use crate::sort::tim_sort;
use crate::tokenizer::{FilteredValue, Property};
use crate::units;
use crate::value::{self, RenderError, Value};

/// The elements of a list, which are claimed.
fn claimed(context: &Context<'_>, value: Value) -> Result<Vec<Value>, RenderError> {
    let items = value.into_elements();
    context.limits.claim(items.len())?;
    Ok(items)
}

pub fn join(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let items = value.into_elements();
    let separator = match argument(arguments, 0).resolved() {
        Value::Undefined | Value::Null => Rc::new(" ".into()),
        separator => separator.written(),
    };
    let separators = separator.length() * items.len().saturating_sub(1);
    context.limits.claim(separators + items.iter().map(|item| item.to_text().length()).sum::<usize>())?;
    Ok(value::join(&items, &separator).into())
}

/// The element, or the unit of a text, at an index from the start or the end; no text for a value without any.
pub fn end(value: &Value, index: f64) -> Value {
    match value.resolved() {
        Value::Array(array) => array.element(index),
        Value::Text(text) => {
            let units = text.to_utf16();
            let unit = if index < 0.0 { units.last_chunk::<1>() } else { units.first_chunk::<1>() };
            unit.map_or_else(|| "".into(), |unit| from_utf16(unit).into())
        }
        _ => "".into(),
    }
}

pub fn reverse(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let mut items = claimed(context, value)?;
    items.reverse();
    Value::array(items)
}

/// The path of properties a filter's argument names.
fn path(property: &Value) -> Vec<Value> {
    units::split(&property.written(), JsStr::new(".")).into_iter().map(Value::from).collect()
}

/// What each element has at the path of the filter's argument, or itself without one.
fn keys(context: &Context<'_>, items: &[Value], property: &Value) -> Result<Vec<Value>, RenderError> {
    if property.is_truthy() { read(context, items, &path(property)) } else { Ok(items.to_vec()) }
}

/// What each element has at a path.
fn read(context: &Context<'_>, items: &[Value], path: &[Value]) -> Result<Vec<Value>, RenderError> {
    let read = |item: &Value| {
        context.limits.check_time()?;
        item.path(path)
    };
    items.iter().map(read).collect()
}

/// Sorts by keys of which None, that of a value that is none, stands last.
fn sort_by_key<K: Clone>(items: Vec<Value>, keys: Vec<Option<K>>, less: impl Fn(&K, &K) -> bool) -> Outcome {
    let mut pairs: Vec<(Value, Option<K>)> = items.into_iter().zip(keys).collect();
    tim_sort(&mut pairs, |(_, a), (_, b)| match (a, b) {
        (Some(a), Some(b)) => less(a, b),
        (a, _) => a.is_some(),
    });
    Value::array(pairs.into_iter().map(|(item, _)| item).collect())
}

pub fn sort(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let items = claimed(context, value)?;
    let keys = keys(context, &items, argument(arguments, 0))?;
    // What a key is compared by is made once, not for each comparison.
    let keys = keys.into_iter().map(|key| if key.is_nullish() { None } else { Some(key.to_primitive()) }).collect();
    sort_by_key(items, keys, Value::is_less)
}

/// Sorts by the lowercase texts of the keys.
pub fn sort_natural(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let items = claimed(context, value)?;
    let keys = keys(context, &items, argument(arguments, 0))?;
    let lower = |key: Value| if key.is_nullish() { None } else { Some(units::lower(&key.to_text())) };
    sort_by_key(items, keys.into_iter().map(lower).collect(), |a, b| js::compare_utf16(a, b).is_lt())
}

pub fn map(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let items = claimed(context, value)?;
    Value::array(read(context, &items, &path(argument(arguments, 0)))?)
}

/// Adds up the elements that are numbers.
pub fn sum(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let keys = keys(context, &value.into_elements(), argument(arguments, 0))?;
    let numbers = keys.iter().map(Value::to_number).filter(|number| !number.is_nan());
    Ok(numbers.fold(0.0, |sum, number| sum + number).into())
}

pub fn compact(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let mut items = claimed(context, value)?;
    items.retain(|item| !item.resolved().is_nullish());
    Value::array(items)
}

pub fn concat(context: &mut Context<'_>, value: Value, others: Vec<Value>) -> Outcome {
    let mut items = value.into_elements();
    items.extend(others);
    context.limits.claim(items.len())?;
    Value::array(items)
}

pub fn unshift(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let mut items = claimed(context, value)?;
    items.insert(0, argument(arguments, 0).clone());
    Value::array(items)
}

pub fn pop(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let mut items = claimed(context, value)?;
    items.pop();
    Value::array(items)
}

pub fn shift(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let items = claimed(context, value)?;
    Value::array(items.into_iter().skip(1).collect())
}

/// The part of a list, or of a text's code points, from an index, of a length that is 1 unless it is given.
pub fn slice(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let zero = Value::from(0.0);
    let value = value.resolved();
    if value.is_nullish() {
        return Value::array(Vec::new());
    }
    let begin = &argument(arguments, 0).to_primitive();
    let length = argument(arguments, 1).defined().map_or_else(|| 1.0.into(), Value::to_primitive);
    // Where the part begins in `count` elements, None where there is no such part.
    let start = |count: usize| {
        let begin = if begin.is_less(&zero) { Value::from(count).plus(begin) } else { begin.clone() };
        if begin.is_less(&zero) || length.is_less(&zero) {
            return Ok(None);
        }
        context.limits.claim_number(length.to_number())?;
        Ok(Some(begin))
    };
    if let Value::Array(array) = &value {
        let Some(begin) = start(array.items.len())? else { return Value::array(Vec::new()) };
        return Value::array(value::slice(&array.items, &begin, &begin.plus(&length)).to_vec());
    }
    let units = value.written().to_utf16();
    let characters = units::characters(&units);
    let Some(begin) = start(characters.len())? else { return Ok("".into()) };
    let part = characters.iter().skip(units::count(begin.to_number())).take(units::count(length.to_number()));
    Ok(from_utf16(&part.copied().collect::<Vec<_>>().concat()).into())
}

/// What a filter reads of each element.
pub enum Reading {
    /// The path its first argument names, None for a text that names none.
    Path(Option<Property>),
    /// The expression of its second argument, over the name its first gives the element.
    Expression { name: JsString, value: FilteredValue },
}

impl Reading {
    pub fn path(context: &Context<'_>, arguments: &[Value]) -> Result<Reading, RenderError> {
        let path = Property::parse(&argument(arguments, 0).written(), context.nesting).map_err(|_| RenderError)?;
        Ok(Reading::Path(path))
    }

    pub fn expression(context: &Context<'_>, arguments: &[Value]) -> Result<Reading, RenderError> {
        let name = JsString::clone(&argument(arguments, 0).to_text());
        let text = argument(arguments, 1).written();
        let value = FilteredValue::parse(&text, context.nesting).map_err(|_| RenderError)?;
        Ok(Reading::Expression { name, value })
    }

    fn of(&self, context: &mut Context<'_>, element: &Value) -> Result<Value, RenderError> {
        context.limits.check_time()?;
        match self {
            Reading::Path(None) => Ok(Value::Undefined),
            Reading::Path(Some(path)) => {
                Context::new(Environment::Element(element.clone()), context.limits).property(path)
            }
            Reading::Expression { name, value } => context.over_element(name, element.clone(), value),
        }
    }
}

/// Whether what a filter reads is what its second argument expects: anything that holds where it has none.
fn matches(read: &Value, arguments: &[Value]) -> bool {
    match argument(arguments, 1) {
        Value::Undefined => !read.is_falsy(),
        expected => read.equals(expected),
    }
}

/// Keeps the elements that match, or those that do not.
pub fn filter(context: &mut Context<'_>, value: Value, arguments: &[Value], matching: bool) -> Outcome {
    let reading = Reading::path(context, arguments)?;
    keep(context, value, &reading, |read| matches(read, arguments) == matching)
}

/// Keeps the elements for which the expression is exactly the boolean.
pub fn filter_by_expression(context: &mut Context<'_>, value: Value, arguments: &[Value], kept: bool) -> Outcome {
    let reading = Reading::expression(context, arguments)?;
    keep(context, value, &reading, |read| matches!(read, Value::Bool(read) if *read == kept))
}

fn keep(context: &mut Context<'_>, value: Value, reading: &Reading, fits: impl Fn(&Value) -> bool) -> Outcome {
    let mut kept = Vec::new();
    for item in claimed(context, value)? {
        if fits(&reading.of(context, &item)?) {
            kept.push(item);
        }
    }
    Value::array(kept)
}

pub fn group_by(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let reading = Reading::path(context, arguments)?;
    group(context, &value, &reading)
}

pub fn group_by_expression(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let reading = Reading::expression(context, arguments)?;
    group(context, &value, &reading)
}

/// Groups the elements by what is read of them, in the order each group first appears.
fn group(context: &mut Context<'_>, value: &Value, reading: &Reading) -> Outcome {
    let items = value.entries()?;
    context.limits.claim(items.len())?;
    let mut groups: Vec<(Value, Vec<Value>)> = Vec::new();
    let mut places = HashMap::new();
    for item in items {
        let key = reading.of(context, &item)?;
        let place = *places.entry(key.identity()).or_insert(groups.len());
        match groups.get_mut(place) {
            Some((_, members)) => members.push(item),
            None => groups.push((key, vec![item])),
        }
    }
    let groups = groups
        .into_iter()
        .map(|(name, items)| Value::object(vec![("name", name), ("items", Value::array(items)?)]));
    Value::array(groups.collect::<Result<_, _>>()?)
}

/// The first element that matches, with its index.
pub fn find(
    context: &mut Context<'_>,
    value: Value,
    arguments: &[Value],
) -> Result<Option<(usize, Value)>, RenderError> {
    let reading = Reading::path(context, arguments)?;
    search(context, value, &reading, |read| matches(read, arguments))
}

/// The first element for which the expression is truthy in JavaScript, with its index.
pub fn find_by_expression(
    context: &mut Context<'_>,
    value: Value,
    arguments: &[Value],
) -> Result<Option<(usize, Value)>, RenderError> {
    let reading = Reading::expression(context, arguments)?;
    search(context, value, &reading, Value::is_truthy)
}

fn search(
    context: &mut Context<'_>,
    value: Value,
    reading: &Reading,
    fits: impl Fn(&Value) -> bool,
) -> Result<Option<(usize, Value)>, RenderError> {
    for (index, item) in value.into_elements().into_iter().enumerate() {
        if fits(&reading.of(context, &item)?) {
            return Ok(Some((index, item)));
        }
    }
    Ok(None)
}

pub fn element(found: Option<(usize, Value)>) -> Value {
    found.map_or(Value::Undefined, |(_, element)| element)
}

pub fn index(found: Option<(usize, Value)>) -> Value {
    found.map_or(Value::Undefined, |(index, _)| index.into())
}

pub fn uniq(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let mut items = claimed(context, value)?;
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.identity()));
    Value::array(items)
}

/// One element, or one code point of a text, taken at random; as many as the argument says when it is not 1.
pub fn sample(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let value = value.resolved();
    let mut items = match &value {
        Value::Undefined | Value::Null => return Value::array(Vec::new()),
        Value::Array(_) => claimed(context, value)?,
        _ => {
            let units = super::claimed_text(context, &value)?.to_utf16();
            units::characters(&units).into_iter().map(|character| from_utf16(character).into()).collect()
        }
    };
    for place in (1..items.len()).rev() {
        items.swap(place, context.limits.random_below(place + 1));
    }
    match argument(arguments, 0) {
        Value::Undefined => Ok(items.into_iter().next().unwrap_or_default()),
        count if count.strictly_equals(&1.0.into()) => Ok(items.into_iter().next().unwrap_or_default()),
        count => Value::array(value::slice(&items, &0.0.into(), count).to_vec()),
    }
}

/// `a, b, and c`, with the word of the argument for `and`.
pub fn to_sentence(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let items = value.into_elements();
    let connector = argument(arguments, 0).defined().map_or_else(|| Rc::new("and".into()), Value::written);
    let texts: usize = items.iter().map(|item| item.written().length()).sum();
    context.limits.claim(connector.length() + 2 * items.len() + texts)?;
    let (last, rest) = match &items[..] {
        [] => return Ok("".into()),
        [only] => return Ok(only.clone()),
        [rest @ .., last] => (last, rest),
    };
    let mut out = match rest {
        [first] => JsString::clone(&first.to_text()),
        _ => value::join(rest, JsStr::new(", ")),
    };
    out.push_str(if rest.len() == 1 { " " } else { ", " });
    out.push_str(&**connector);
    out.push_str(" ");
    out.push_str(&**last.to_text());
    Ok(out.into())
}
