//! The values the engine works on, which behave as JavaScript's: a body renders to the text the engine gives.

use std::cell::Cell;
use std::rc::Rc;

use jsjson::{JsStr, JsString, from_utf16};

use crate::limits::MEMORY;
use crate::{json, units};

/// How deep one value may hold others. A render that would make a deeper one fails, so everything that walks a
/// value, dropping it included, may recurse.
pub const MAX_DEPTH: usize = 500;

/// A render that cannot go on: a value of the wrong kind, a limit reached, or a text no filter can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderError;

/// A shared text: the values that name one text share it, however long it is.
pub type Text = Rc<JsString>;

/// A value of a render. Arrays, objects and loop records are equal only to themselves, whatever they hold.
#[derive(Clone, Default)]
pub enum Value {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Text(Text),
    Array(Rc<Array>),
    Object(Rc<Object>),
    /// The literals `nil`, `empty` and `blank`: objects of the engine that compare by their own rules.
    Nil,
    Empty,
    Blank,
    /// The `forloop` or `tablerowloop` record of a running loop.
    Loop(Rc<LoopRecord>),
}

#[derive(Clone)]
pub struct Array {
    pub items: Vec<Value>,
    extent: Extent,
}

/// An object, its members in their order.
pub struct Object {
    pub members: Vec<(&'static str, Value)>,
    extent: Extent,
}

/// A loop's record. It changes as the loop goes on, also for whoever kept it.
pub struct LoopRecord {
    index: Cell<f64>,
    pub length: f64,
    pub name: Text,
    /// The columns a table row was given; a `for` loop has none.
    pub columns: Option<Value>,
    extent: Extent,
}

/// How far a value goes on.
#[derive(Clone, Copy, Default)]
struct Extent {
    /// How deep it holds others.
    depth: usize,
    /// The values and the bytes of text it holds, those it holds many times counted each time: what a walk of it costs.
    size: usize,
}

impl Extent {
    /// The extent of a value that holds these. One deeper than [`MAX_DEPTH`] or larger than [`MEMORY`] ends the render: a
    /// list put into itself doubles with each step, however little memory that takes.
    fn over<'v>(held: impl IntoIterator<Item = &'v Value>) -> Result<Extent, RenderError> {
        let mut extent = Extent { depth: 1, size: 0 };
        for value in held {
            let inner = value.extent();
            extent.depth = extent.depth.max(inner.depth + 1);
            extent.size = extent.size.saturating_add(inner.size).saturating_add(1);
        }
        if extent.depth > MAX_DEPTH || extent.size > MEMORY { Err(RenderError) } else { Ok(extent) }
    }
}

/// What tells a value from the others in a JavaScript `Set` or `Map`: they are the same where `===` says so, and NaN
/// is itself. It is good for as long as the value lives.
#[derive(PartialEq, Eq, Hash)]
pub enum Identity {
    Undefined,
    Null,
    Bool(bool),
    Number(u64),
    Text(Text),
    Held(*const ()),
    Nil,
    Empty,
    Blank,
}

impl LoopRecord {
    pub fn new(length: usize, name: Text, columns: Option<Value>) -> Result<Rc<LoopRecord>, RenderError> {
        let mut extent = Extent::over(&columns)?;
        extent.size += name.byte_len();
        Ok(Rc::new(LoopRecord { index: Cell::new(0.0), length: length as f64, name, columns, extent }))
    }

    /// Goes on to the next element.
    pub fn advance(&self) {
        self.index.set(self.index.get() + 1.0);
    }

    pub fn row(&self) -> f64 {
        (self.index.get() / self.column_count()).floor() + 1.0
    }

    /// The column, counted from 0.
    pub fn column(&self) -> f64 {
        self.index.get() % self.column_count()
    }

    fn column_count(&self) -> f64 {
        self.columns.as_ref().map_or(f64::NAN, Value::to_number)
    }

    /// The record's own properties, which its JSON has.
    pub fn members(&self) -> Vec<(&'static str, Value)> {
        let mut members = vec![
            ("i", self.index.get().into()),
            ("length", self.length.into()),
            ("name", self.name.clone().into()),
        ];
        members.extend(self.columns.clone().map(|columns| ("cols", columns)));
        members
    }

    /// What the function members of a loop record answer when they are read, which calls them.
    fn member(&self, key: &str) -> Option<Value> {
        let index = self.index.get();
        Some(match key {
            "next" => {
                self.advance();
                Value::Undefined
            }
            "index0" => index.into(),
            "index" => (index + 1.0).into(),
            "first" => (index == 0.0).into(),
            "last" => (index == self.length - 1.0).into(),
            "rindex" => (self.length - index).into(),
            "rindex0" => (self.length - index - 1.0).into(),
            _ => {
                let columns = self.columns.as_ref()?;
                match key {
                    "row" => self.row().into(),
                    "col0" => self.column().into(),
                    "col" => (self.column() + 1.0).into(),
                    "col_first" => (self.column() == 0.0).into(),
                    "col_last" => Value::from(self.column() + 1.0).strictly_equals(columns).into(),
                    _ => return None,
                }
            }
        })
    }
}

/// The members every JavaScript object inherits.
pub fn is_inherited(key: &JsStr) -> bool {
    matches!(
        key.to_str(),
        Some(
            "constructor"
                | "__defineGetter__"
                | "__defineSetter__"
                | "hasOwnProperty"
                | "__lookupGetter__"
                | "__lookupSetter__"
                | "isPrototypeOf"
                | "propertyIsEnumerable"
                | "toString"
                | "valueOf"
                | "__proto__"
                | "toLocaleString"
        )
    )
}

impl Value {
    pub fn array(items: Vec<Value>) -> Result<Value, RenderError> {
        let extent = Extent::over(&items)?;
        Ok(Value::Array(Rc::new(Array { items, extent })))
    }

    pub fn object(members: Vec<(&'static str, Value)>) -> Result<Value, RenderError> {
        let extent = Extent::over(members.iter().map(|(_, value)| value))?;
        Ok(Value::Object(Rc::new(Object { members, extent })))
    }

    fn extent(&self) -> Extent {
        match self {
            Value::Array(array) => array.extent,
            Value::Object(object) => object.extent,
            Value::Loop(record) => record.extent,
            Value::Text(text) => Extent { depth: 0, size: text.byte_len() },
            _ => Extent::default(),
        }
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    /// Whether the value is undefined or null, which the literal `nil` itself is not.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_object(&self) -> bool {
        !matches!(self, Value::Undefined | Value::Null | Value::Bool(_) | Value::Number(_) | Value::Text(_))
    }

    /// Whether this is exactly the text.
    pub fn is_text(&self, text: &str) -> bool {
        matches!(self, Value::Text(value) if ***value == *text)
    }

    /// The value, or None when it is undefined.
    pub fn defined(&self) -> Option<&Value> {
        if self.is_undefined() { None } else { Some(self) }
    }

    /// The elements of what a filter takes as a list: an array's, or the value itself unless it is none.
    pub fn into_elements(self) -> Vec<Value> {
        match self.resolved() {
            Value::Undefined | Value::Null => Vec::new(),
            Value::Array(array) => Rc::unwrap_or_clone(array).items,
            value => vec![value],
        }
    }

    /// What a loop goes over: an array's elements, a text that is not empty as itself, an object's members as pairs
    /// of name and value.
    pub fn entries(&self) -> Result<Vec<Value>, RenderError> {
        match self.resolved() {
            Value::Array(array) => Ok(array.items.clone()),
            Value::Text(text) if !text.is_empty() => Ok(vec![text.into()]),
            Value::Object(object) => {
                let pairs = object.members.iter();
                pairs.map(|(name, value)| Value::array(vec![(*name).into(), value.clone()])).collect()
            }
            _ => Ok(Vec::new()),
        }
    }

    /// The value one of the engine's own objects stands for: null for `nil`, no text for `empty` and `blank`, its
    /// JSON for a loop record. Any other value is itself.
    pub fn resolved(&self) -> Value {
        match self {
            Value::Nil => Value::Null,
            Value::Empty | Value::Blank => "".into(),
            Value::Loop(_) => json::stringify(self, JsStr::new("")).map_or(Value::Undefined, Value::from),
            _ => self.clone(),
        }
    }

    /// JavaScript's truthiness. A template's own conditions use [`Value::is_falsy`].
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::Text(value) => !value.is_empty(),
            _ => true,
        }
    }

    /// JavaScript's `||`.
    pub fn or(self, other: Value) -> Value {
        if self.is_truthy() { self } else { other }
    }

    /// Whether a condition over the value fails: only for false, undefined, null and `nil`.
    pub fn is_falsy(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null | Value::Nil | Value::Bool(false))
    }

    /// The primitive an object converts to where a number or any primitive is wanted.
    pub fn to_primitive(&self) -> Value {
        match self {
            Value::Array(_) | Value::Object(_) => self.to_text().into(),
            _ => self.resolved(),
        }
    }

    /// JavaScript's `Number(value)`.
    pub fn to_number(&self) -> f64 {
        match self {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(value) => f64::from(u8::from(*value)),
            Value::Number(value) => *value,
            Value::Text(text) => number_of(text),
            _ => self.to_primitive().to_number(),
        }
    }

    /// The number a filter reads: 0 for what is none.
    pub fn number_or_zero(&self) -> f64 {
        let number = self.to_number();
        if number.is_nan() || number == 0.0 { 0.0 } else { number }
    }

    /// JavaScript's `String(value)`.
    pub fn to_text(&self) -> Text {
        match self {
            Value::Undefined => Rc::new("undefined".into()),
            Value::Null => Rc::new("null".into()),
            Value::Bool(value) => Rc::new(value.to_string().into()),
            Value::Number(value) => Rc::new(number_text(*value).into()),
            Value::Text(text) => text.clone(),
            Value::Array(array) => Rc::new(join(&array.items, JsStr::new(","))),
            _ => Rc::new("[object Object]".into()),
        }
    }

    /// The text a template writes for the value: nothing for undefined and null, an array's elements run together.
    pub fn written(&self) -> Text {
        match self.resolved() {
            Value::Undefined | Value::Null => Text::default(),
            Value::Array(array) => {
                let mut out = JsString::new();
                array.write(&mut out);
                Rc::new(units::whole(out))
            }
            value => value.to_text(),
        }
    }

    /// JavaScript's `===`.
    pub fn strictly_equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined)
            | (Value::Null, Value::Null)
            | (Value::Nil, Value::Nil)
            | (Value::Empty, Value::Empty)
            | (Value::Blank, Value::Blank) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Text(a), Value::Text(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => Rc::ptr_eq(a, b),
            (Value::Object(a), Value::Object(b)) => Rc::ptr_eq(a, b),
            (Value::Loop(a), Value::Loop(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn identity(&self) -> Identity {
        match self {
            Value::Undefined => Identity::Undefined,
            Value::Null => Identity::Null,
            Value::Bool(value) => Identity::Bool(*value),
            Value::Number(value) if value.is_nan() => Identity::Number(f64::NAN.to_bits()),
            // Adding 0 makes -0 the 0 it equals.
            Value::Number(value) => Identity::Number((value + 0.0).to_bits()),
            Value::Text(text) => Identity::Text(text.clone()),
            Value::Array(array) => Identity::Held(Rc::as_ptr(array).cast()),
            Value::Object(object) => Identity::Held(Rc::as_ptr(object).cast()),
            Value::Loop(record) => Identity::Held(Rc::as_ptr(record).cast()),
            Value::Nil => Identity::Nil,
            Value::Empty => Identity::Empty,
            Value::Blank => Identity::Blank,
        }
    }

    /// The equality of a template: arrays by their elements, `nil`, `empty` and `blank` by their own rules.
    pub fn equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Nil | Value::Empty | Value::Blank, _) => self.literal_equals(other),
            (_, Value::Nil | Value::Empty | Value::Blank) => other.literal_equals(self),
            (Value::Array(a), Value::Array(b)) => {
                a.items.len() == b.items.len() && a.items.iter().zip(&b.items).all(|(a, b)| a.equals(b))
            }
            _ => self.resolved().strictly_equals(&other.resolved()),
        }
    }

    fn literal_equals(&self, other: &Value) -> bool {
        let nil = matches!(other, Value::Undefined | Value::Null | Value::Nil);
        match self {
            Value::Nil => return nil,
            Value::Blank => match other {
                _ if nil => return true,
                Value::Bool(value) => return !value,
                Value::Text(text) => return text.trim().is_empty(),
                _ => {}
            },
            _ => {}
        }
        match other {
            Value::Text(text) => text.is_empty(),
            Value::Array(array) => array.items.is_empty(),
            Value::Object(object) => object.members.is_empty(),
            _ => false,
        }
    }

    /// JavaScript's `<`: None when a side is no number.
    fn less_than(&self, other: &Value) -> Option<bool> {
        let (a, b) = (self.to_primitive(), other.to_primitive());
        if let (Value::Text(a), Value::Text(b)) = (&a, &b) {
            return Some(js::compare_utf16(&**a, &**b).is_lt());
        }
        a.to_number().partial_cmp(&b.to_number()).map(std::cmp::Ordering::is_lt)
    }

    pub fn is_less(&self, other: &Value) -> bool {
        self.less_than(other) == Some(true)
    }

    pub fn is_greater(&self, other: &Value) -> bool {
        other.is_less(self)
    }

    pub fn is_at_most(&self, other: &Value) -> bool {
        other.less_than(self) == Some(false)
    }

    pub fn is_at_least(&self, other: &Value) -> bool {
        self.less_than(other) == Some(false)
    }

    /// JavaScript's `+`.
    pub fn plus(&self, other: &Value) -> Value {
        let (a, b) = (self.to_primitive(), other.to_primitive());
        if matches!(a, Value::Text(_)) || matches!(b, Value::Text(_)) {
            let mut text = JsString::clone(&a.to_text());
            text.push_str(&**b.to_text());
            return text.into();
        }
        (a.to_number() + b.to_number()).into()
    }

    /// The own members of an object: `nil`, `empty` and `blank` have none.
    pub fn members(&self) -> Vec<(&'static str, Value)> {
        match self {
            Value::Object(object) => object.members.clone(),
            Value::Loop(record) => record.members(),
            _ => Vec::new(),
        }
    }

    /// The value's own property, None when it has none of that name.
    pub fn own(&self, key: &JsStr) -> Option<Value> {
        let is_length = *key == *"length";
        match self {
            Value::Text(text) if is_length => Some(text.length().into()),
            Value::Text(text) => {
                let unit = *text.to_utf16().get(array_index(key)?)?;
                Some(from_utf16(&[unit]).into())
            }
            Value::Array(array) if is_length => Some(array.items.len().into()),
            Value::Array(array) => array.items.get(array_index(key)?).cloned(),
            _ => self.members().into_iter().find(|(name, _)| *key == **name).map(|(_, value)| value),
        }
    }

    /// What reading a member that the class of one of the engine's own objects gives it answers; None for a value or
    /// a name that has none.
    fn class_member(&self, key: &JsStr) -> Option<Result<Value, RenderError>> {
        let name = key.to_str()?;
        let own = match self {
            Value::Loop(record) => record.member(name),
            Value::Nil | Value::Empty | Value::Blank => match name {
                "equals" => Some((!matches!(self, Value::Empty)).into()),
                "gt" | "geq" | "lt" | "leq" => Some(false.into()),
                _ => None,
            },
            _ => return None,
        };
        if let Some(value) = own {
            return Some(Ok(value));
        }
        Some(match name {
            "valueOf" => Ok(self.resolved()),
            "liquidMethodMissing" | "__lookupGetter__" | "__lookupSetter__" => Ok(Value::Undefined),
            "toString" | "toLocaleString" => Ok("[object Object]".into()),
            "hasOwnProperty" | "isPrototypeOf" | "propertyIsEnumerable" => Ok(false.into()),
            "__proto__" => Value::object(Vec::new()),
            // The others throw when they are called without arguments.
            _ if is_inherited(key) => Err(RenderError),
            _ => return None,
        })
    }

    /// The value's own property or class member of a name; None when it has neither.
    pub fn member(&self, key: &JsStr) -> Option<Result<Value, RenderError>> {
        self.own(key).map(Ok).or_else(|| self.class_member(key))
    }

    /// Reads a property as the engine does: an own one, a member of an engine's object, an array's element at a
    /// number (from the end for a negative one), and the size, first and last of a value without such a property.
    pub fn property(&self, key: &Value) -> Result<Value, RenderError> {
        if self.is_nullish() {
            return Ok(self.clone());
        }
        let key = key.resolved();
        if let (Value::Array(array), Value::Number(index)) = (self, &key) {
            return Ok(array.element(*index));
        }
        if let Some(member) = self.member(&key.to_text()) {
            return member;
        }
        Ok(match self {
            _ if key.is_text("size") => self.size(),
            Value::Array(array) if key.is_text("first") => array.element(0.0),
            Value::Array(array) if key.is_text("last") => array.element(-1.0),
            _ => Value::Undefined,
        })
    }

    fn size(&self) -> Value {
        match self {
            Value::Text(text) => text.length().into(),
            Value::Array(array) => array.items.len().into(),
            Value::Object(object) => object.members.len().into(),
            _ => Value::Undefined,
        }
    }

    /// Reads a path of properties, each from what the one before it answered.
    pub fn path(&self, path: &[Value]) -> Result<Value, RenderError> {
        path.iter().try_fold(self.clone(), |value, key| value.property(key))
    }

    /// The value's `length` where it has one.
    pub fn length(&self) -> Value {
        self.own(JsStr::new("length")).unwrap_or_default()
    }
}

impl Array {
    fn write(&self, out: &mut JsString) {
        for item in &self.items {
            match item {
                Value::Array(array) => array.write(out),
                Value::Number(number) => out.push_str(number_text(*number)),
                item => out.push_str(&**item.written()),
            }
        }
    }

    /// The element at an index, which counts from the end when it is negative.
    pub fn element(&self, index: f64) -> Value {
        let index = if index < 0.0 { index + self.items.len() as f64 } else { index };
        if index < 0.0 || index != index.trunc() {
            return Value::Undefined;
        }
        self.items.get(index as usize).cloned().unwrap_or_default()
    }
}

/// `Array#slice(start, end)`: the bounds count from the end when they are negative, and an undefined end is the end.
pub fn slice<'v>(items: &'v [Value], start: &Value, end: &Value) -> &'v [Value] {
    let length = items.len() as f64;
    let bound = |value: &Value| {
        let number = value.to_number();
        let index = if number.is_nan() { 0.0 } else { number.trunc() };
        (if index < 0.0 { index + length } else { index }).clamp(0.0, length) as usize
    };
    let end = end.defined().map_or(items.len(), bound);
    items.get(bound(start)..end).unwrap_or_default()
}

impl From<bool> for Value {
    fn from(value: bool) -> Value {
        Value::Bool(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Value {
        Value::Number(value)
    }
}

impl From<usize> for Value {
    fn from(value: usize) -> Value {
        Value::Number(value as f64)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Value {
        Value::Text(Rc::new(value.into()))
    }
}

impl From<String> for Value {
    fn from(value: String) -> Value {
        Value::Text(Rc::new(value.into()))
    }
}

impl From<JsString> for Value {
    fn from(value: JsString) -> Value {
        Value::Text(Rc::new(units::whole(value)))
    }
}

impl From<Text> for Value {
    fn from(value: Text) -> Value {
        Value::Text(value)
    }
}

/// `Array#join`: undefined and null elements are empty.
pub fn join(items: &[Value], separator: &JsStr) -> JsString {
    let mut out = JsString::new();
    append_joined(&mut out, items, separator);
    out
}

fn append_joined(out: &mut JsString, items: &[Value], separator: &JsStr) {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        match item {
            Value::Undefined | Value::Null => {}
            Value::Array(array) => append_joined(out, &array.items, JsStr::new(",")),
            Value::Number(number) => out.push_str(number_text(*number)),
            item => out.push_str(&**item.to_text()),
        }
    }
}

/// A key as a canonical array index.
fn array_index(key: &JsStr) -> Option<usize> {
    let digits = key.to_str()?;
    if digits.len() > 1 && digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|index| *index != u32::MAX).map(|index| index as usize)
}

/// JavaScript's `Number#toString`.
pub fn number_text(number: f64) -> String {
    if number.is_nan() {
        "NaN".to_owned()
    } else if number.is_infinite() {
        if number > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
    } else if (1e-6..1e21).contains(&number.abs()) {
        // Here JavaScript writes no exponent either, and this is made in one step: a list may hold very many numbers.
        number.to_string()
    } else {
        jsjson::format_number(number)
    }
}

/// The number JavaScript reads a text as; NaN when it states none.
pub fn number_of(text: &JsStr) -> f64 {
    let Some(text) = text.trim().to_str() else { return f64::NAN };
    let radix = match text.as_bytes() {
        [] => return 0.0,
        [b'0', b'x' | b'X', _, ..] => 16,
        [b'0', b'o' | b'O', _, ..] => 8,
        [b'0', b'b' | b'B', _, ..] => 2,
        _ => return decimal(text),
    };
    integer(&text[2..], radix)
}

fn decimal(text: &str) -> f64 {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    // Rust also reads `inf` and `nan`, which are no numbers here.
    let stated =
        unsigned == "Infinity" || unsigned.starts_with(|first: char| first == '.' || first.is_ascii_digit());
    if stated { text.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// Reads the digits of a radix that is a power of two, rounded once to the nearest number.
fn integer(digits: &str, radix: u32) -> f64 {
    let bits = radix.trailing_zeros();
    let (mut kept, mut dropped) = (0u64, 0u32);
    for digit in digits.chars() {
        let Some(digit) = digit.to_digit(radix) else { return f64::NAN };
        if kept >> (u64::BITS - bits) == 0 {
            kept = kept << bits | u64::from(digit);
        } else {
            // Beyond the 53 bits a number has, a digit only decides which way a half rounds.
            kept |= u64::from(digit != 0);
            dropped = dropped.saturating_add(bits);
        }
    }
    kept as f64 * 2f64.powi(dropped.min(1024) as i32)
}

#[cfg(test)]
#[path = "value_tests.rs"]
mod value_tests;
