//! JSON values as JavaScript holds them.

use std::fmt;
use std::ops::Deref;

use bytes::Bytes;
use indexmap::IndexMap;

use crate::{JsStr, JsString, Syntax, parse_bytes};

/// A JavaScript value that JSON can state, with `undefined`, which an object leaves out and an array writes as
/// null, and [`Raw`], JSON text that is read and written again when the value is written.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Undefined,
    Bool(bool),
    Number(f64),
    String(JsString),
    Array(Vec<Value>),
    Object(Object),
    Raw(Raw),
}

/// JSON text as it was stored or received. Cloning it shares the bytes.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Raw(Bytes);

/// A JavaScript object of JSON values, in JavaScript's property order.
#[derive(Clone, Default)]
pub struct Object {
    members: IndexMap<JsString, Value>,
    /// How many of the first members have a key that is an array index.
    indices: usize,
}

impl Value {
    /// The value, or null when there is none.
    pub fn or_null(value: Option<impl Into<Value>>) -> Value {
        value.map_or(Value::Null, Into::into)
    }

    /// The value, or undefined when there is none, so an object leaves the member out.
    pub fn or_undefined(value: Option<impl Into<Value>>) -> Value {
        value.map_or(Value::Undefined, Into::into)
    }

    /// The object's member, as `value?.[key]` reads one: undefined when the value is no object or has no such key.
    pub fn member(&self, key: impl AsRef<JsStr>) -> &Value {
        self.as_object().map_or(&Value::Undefined, |object| object.member(key))
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    /// Whether the value is null or undefined, as JavaScript's `== null` judges.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Null | Value::Undefined)
    }

    pub fn as_bool(&self) -> Option<bool> {
        if let Value::Bool(value) = self { Some(*value) } else { None }
    }

    pub fn as_number(&self) -> Option<f64> {
        if let Value::Number(value) = self { Some(*value) } else { None }
    }

    pub fn as_js(&self) -> Option<&JsStr> {
        if let Value::String(value) = self { Some(value) } else { None }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        if let Value::Array(value) = self { Some(value) } else { None }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        if let Value::Array(value) = self { Some(value) } else { None }
    }

    pub fn as_object(&self) -> Option<&Object> {
        if let Value::Object(value) = self { Some(value) } else { None }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Object> {
        if let Value::Object(value) = self { Some(value) } else { None }
    }

    /// Whether the value is truthy as JavaScript judges it.
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null | Value::Undefined => false,
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::String(value) => !value.is_empty(),
            Value::Array(_) | Value::Object(_) | Value::Raw(_) => true,
        }
    }
}

impl Object {
    pub fn new() -> Object {
        Object::default()
    }

    /// Sets the key's value, as an assignment does: a key the object has keeps its place.
    pub fn set(&mut self, key: impl Into<JsString>, value: impl Into<Value>) -> &mut Object {
        let (key, value) = (key.into(), value.into());
        match array_index(&key) {
            Some(index) if !self.members.contains_key(&*key) => {
                let place = self.members.as_slice()[..self.indices]
                    .partition_point(|other, _| array_index(other).is_some_and(|other| other < index));
                self.members.shift_insert(place, key, value);
                self.indices += 1;
            }
            _ => {
                self.members.insert(key, value);
            }
        }
        self
    }

    /// The object with the key's value set, for building one in place.
    pub fn with(mut self, key: impl Into<JsString>, value: impl Into<Value>) -> Object {
        self.set(key, value);
        self
    }

    /// The key's value; None when the object has no such key.
    pub fn get(&self, key: impl AsRef<JsStr>) -> Option<&Value> {
        self.members.get(key.as_ref())
    }

    /// The key's value, undefined when the object has no such key.
    pub fn member(&self, key: impl AsRef<JsStr>) -> &Value {
        self.get(key).unwrap_or(&Value::Undefined)
    }

    pub fn get_mut(&mut self, key: impl AsRef<JsStr>) -> Option<&mut Value> {
        self.members.get_mut(key.as_ref())
    }

    pub fn has(&self, key: impl AsRef<JsStr>) -> bool {
        self.members.contains_key(key.as_ref())
    }

    /// Removes the key and answers its value.
    pub fn delete(&mut self, key: impl AsRef<JsStr>) -> Option<Value> {
        let (place, _, value) = self.members.shift_remove_full(key.as_ref())?;
        if place < self.indices {
            self.indices -= 1;
        }
        Some(value)
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// The object's keys in JavaScript's property order.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &JsStr> + ExactSizeIterator + Clone {
        self.members.keys().map(|key| &**key)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator + Clone {
        self.members.values()
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.members.values_mut()
    }

    /// The object's members in JavaScript's property order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&JsStr, &Value)> + ExactSizeIterator + Clone {
        self.members.iter().map(|(key, value)| (&**key, value))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&JsStr, &mut Value)> {
        self.members.iter_mut().map(|(key, value)| (&**key, value))
    }

    /// Keeps the members `keep` accepts, in their order.
    pub fn retain(&mut self, mut keep: impl FnMut(&JsStr, &mut Value) -> bool) {
        self.members.retain(|key, value| keep(key, value));
        self.indices = self.members.keys().take_while(|key| array_index(key).is_some()).count();
    }

    /// The key's value when it is a string.
    pub fn string(&self, key: impl AsRef<JsStr>) -> Option<&JsStr> {
        self.get(key)?.as_js()
    }

    /// The key's value when it is a string, as UTF-8 text (see [`JsStr::lossy`]); empty when it is none.
    pub fn text(&self, key: impl AsRef<JsStr>) -> String {
        self.string(key).map(|text| text.lossy().into_owned()).unwrap_or_default()
    }

    /// The key's value when it is a number.
    pub fn number(&self, key: impl AsRef<JsStr>) -> Option<f64> {
        self.get(key)?.as_number()
    }

    /// The key's value when it is a boolean.
    pub fn bool(&self, key: impl AsRef<JsStr>) -> Option<bool> {
        self.get(key)?.as_bool()
    }

    /// The key's value when it is an object.
    pub fn object(&self, key: impl AsRef<JsStr>) -> Option<&Object> {
        self.get(key)?.as_object()
    }

    pub fn object_mut(&mut self, key: impl AsRef<JsStr>) -> Option<&mut Object> {
        self.get_mut(key)?.as_object_mut()
    }

    /// The key's value when it is an array.
    pub fn array(&self, key: impl AsRef<JsStr>) -> Option<&[Value]> {
        self.get(key)?.as_array()
    }

    /// Whether the key's value is truthy; a missing key is not.
    pub fn truthy(&self, key: impl AsRef<JsStr>) -> bool {
        self.get(key).is_some_and(Value::truthy)
    }
}

impl PartialEq for Object {
    /// Equal members in the same order: two objects that differ in order are written differently.
    fn eq(&self, other: &Object) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K: Into<JsString>, V: Into<Value>> FromIterator<(K, V)> for Object {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(members: I) -> Object {
        let mut object = Object::new();
        for (key, value) in members {
            object.set(key, value);
        }
        object
    }
}

impl<K: Into<JsString>, V: Into<Value>> Extend<(K, V)> for Object {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, members: I) {
        for (key, value) in members {
            self.set(key, value);
        }
    }
}

impl IntoIterator for Object {
    type Item = (JsString, Value);
    type IntoIter = indexmap::map::IntoIter<JsString, Value>;
    fn into_iter(self) -> Self::IntoIter {
        self.members.into_iter()
    }
}

/// The key as a canonical array index (0 to 2^32-2), which JavaScript orders first.
fn array_index(key: &JsStr) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 10
        || (bytes.len() > 1 && bytes[0] == b'0')
        || !bytes.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    key.to_str()?.parse::<u32>().ok().filter(|index| *index != u32::MAX)
}

impl Raw {
    pub fn new(bytes: impl Into<Bytes>) -> Raw {
        Raw(bytes.into())
    }

    /// The text as a value.
    pub fn parse(&self) -> Result<Value, Syntax> {
        parse_bytes(&self.0)
    }

    /// The text as an object; None when it is not one.
    pub fn object(&self) -> Option<Object> {
        match self.parse() {
            Ok(Value::Object(object)) => Some(object),
            _ => None,
        }
    }

    pub fn into_bytes(self) -> Bytes {
        self.0
    }
}

impl Deref for Raw {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for Raw {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Raw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.0))
    }
}

impl From<Vec<u8>> for Raw {
    fn from(bytes: Vec<u8>) -> Raw {
        Raw(bytes.into())
    }
}

impl From<String> for Raw {
    fn from(text: String) -> Raw {
        Raw(text.into())
    }
}

impl From<&str> for Raw {
    fn from(text: &str) -> Raw {
        Raw(Bytes::copy_from_slice(text.as_bytes()))
    }
}

macro_rules! numbers {
    ($($kind:ty)*) => {$(
        impl From<$kind> for Value {
            fn from(value: $kind) -> Value {
                Value::Number(value as f64)
            }
        }
    )*};
}
numbers!(f64 f32 i64 i32 u64 u32 u16 u8 usize);

macro_rules! texts {
    ($($kind:ty)*) => {$(
        impl From<$kind> for Value {
            fn from(value: $kind) -> Value {
                Value::String(value.into())
            }
        }
    )*};
}
texts!(&str String &String JsString &JsStr std::borrow::Cow<'_, str>);

impl From<&JsString> for Value {
    fn from(value: &JsString) -> Value {
        Value::String(value.clone())
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Value {
        Value::Bool(value)
    }
}

impl From<Object> for Value {
    fn from(value: Object) -> Value {
        Value::Object(value)
    }
}

impl From<&Object> for Value {
    fn from(value: &Object) -> Value {
        Value::Object(value.clone())
    }
}

impl From<&Value> for Value {
    fn from(value: &Value) -> Value {
        value.clone()
    }
}

impl From<Raw> for Value {
    fn from(value: Raw) -> Value {
        Value::Raw(value)
    }
}

impl From<&Raw> for Value {
    fn from(value: &Raw) -> Value {
        Value::Raw(value.clone())
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(values: Vec<T>) -> Value {
        Value::Array(values.into_iter().map(Into::into).collect())
    }
}

impl<T: Clone + Into<Value>> From<&[T]> for Value {
    fn from(values: &[T]) -> Value {
        Value::Array(values.iter().cloned().map(Into::into).collect())
    }
}

impl<T: Into<Value>, const N: usize> From<[T; N]> for Value {
    fn from(values: [T; N]) -> Value {
        Value::Array(values.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Value>> FromIterator<T> for Value {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Value {
        Value::Array(values.into_iter().map(Into::into).collect())
    }
}

/// An [`Object`] with the keys and values set in order: `obj! { "a" => 1, "b" => true }`.
#[macro_export]
macro_rules! obj {
    ($($key:expr => $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut object = $crate::Object::new();
        $(object.set($key, $value);)*
        object
    }};
}

/// An array [`Value`] of values of any kinds: `arr![1, "a", null]`.
#[macro_export]
macro_rules! arr {
    ($($value:expr),* $(,)?) => {
        $crate::Value::Array(vec![$($crate::Value::from($value)),*])
    };
}
