//! JSON values as the server's own types.

use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeOwned, DeserializeSeed, IntoDeserializer, Visitor};
use serde::{Deserialize, Deserializer, forward_to_deserialize_any};

use crate::{JsString, Object, Raw, Value, parse_bytes};

/// JSON that is not the type it was read as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch(String);

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "jsjson: {}", self.0)
    }
}

impl std::error::Error for Mismatch {}

impl de::Error for Mismatch {
    fn custom<T: fmt::Display>(message: T) -> Mismatch {
        Mismatch(message.to_string())
    }
}

/// Reads JSON text as one of the server's own types. Unknown members are ignored, a repeated member keeps its last
/// value, and a lone surrogate in a text read as `String` becomes one U+FFFD.
pub fn decode<T: DeserializeOwned>(text: &[u8]) -> Result<T, Mismatch> {
    from_value(parse_bytes(text).map_err(de::Error::custom)?)
}

/// Reads a value as one of the server's own types (see [`decode`]).
pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T, Mismatch> {
    T::deserialize(Reader(value))
}

/// Reads a value by `read`, a function that is not generic, whatever the deserializer.
///
/// A generic `Deserialize` is compiled again in every crate that reads the type, with all it holds. The contract types
/// are large and read almost everywhere, so each one's code exists once, behind such a function in its own crate
/// (`schemaset::once!`).
pub fn read_once<'de, D: Deserializer<'de>, T>(
    deserializer: D,
    read: fn(Value) -> Result<T, Mismatch>,
) -> Result<T, D::Error> {
    let value = deserializer.deserialize_newtype_struct(WHOLE, AnyValue)?;
    read(value).map_err(|Mismatch(reason)| de::Error::custom(reason))
}

/// The name [`read_once`] asks for a value by: a [`Reader`] hands its own over instead of taking it apart.
const WHOLE: &str = "jsjson::Whole";

thread_local! {
    /// The value a [`Reader`] hands to the visitor it calls in the same moment.
    static HANDED: Cell<Option<Value>> = const { Cell::new(None) };
}

/// Reads a [`Value`] through serde.
pub struct Reader(Value);

impl Reader {
    pub fn new(value: Value) -> Reader {
        Reader(value)
    }
}

/// A whole number is offered as an integer, so it fits integer and floating-point fields alike. One beyond the range of
/// a double is refused: it would be written back as null.
fn number<'de, V: Visitor<'de>>(value: f64, visitor: V) -> Result<V::Value, Mismatch> {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    if !value.is_finite() {
        Err(de::Error::custom("a number is out of range"))
    } else if value.fract() == 0.0 && value.abs() <= EXACT && !(value == 0.0 && value.is_sign_negative()) {
        if value < 0.0 { visitor.visit_i64(value as i64) } else { visitor.visit_u64(value as u64) }
    } else {
        visitor.visit_f64(value)
    }
}

/// Only a floating-point field keeps negative zero apart from zero.
macro_rules! integers {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Mismatch> {
            match self.0 {
                Value::Number(zero) if zero == 0.0 => visitor.visit_u64(0),
                other => Reader(other).deserialize_any(visitor),
            }
        }
    )*};
}

impl<'de> Deserializer<'de> for Reader {
    type Error = Mismatch;

    integers!(deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64 deserialize_u8 deserialize_u16
        deserialize_u32 deserialize_u64);

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Mismatch> {
        match self.0 {
            Value::Null | Value::Undefined => visitor.visit_unit(),
            Value::Bool(value) => visitor.visit_bool(value),
            Value::Number(value) => number(value, visitor),
            Value::String(value) => match value.to_str() {
                Some(text) => visitor.visit_str(text),
                None => visitor.visit_byte_buf(value.into_bytes()),
            },
            Value::Array(values) => {
                let mut items = Items(values.into_iter());
                let read = visitor.visit_seq(&mut items)?;
                if items.0.len() == 0 {
                    Ok(read)
                } else {
                    Err(de::Error::custom("an array has more items than its type"))
                }
            }
            Value::Object(object) => visitor.visit_map(Members { members: object.into_iter(), value: None }),
            Value::Raw(raw) => Reader(raw.parse().map_err(de::Error::custom)?).deserialize_any(visitor),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Mismatch> {
        match self.0 {
            Value::String(text) => visitor.visit_string(text.well_formed().into_owned()),
            other => Reader(other).deserialize_any(visitor),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Mismatch> {
        self.deserialize_str(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Mismatch> {
        if self.0.is_nullish() { visitor.visit_none() } else { visitor.visit_some(self) }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Mismatch> {
        match self.0 {
            Value::String(text) => visitor.visit_enum(text.well_formed().into_owned().into_deserializer()),
            Value::Object(object) if object.len() == 1 => {
                visitor.visit_enum(de::value::MapAccessDeserializer::new(Members {
                    members: object.into_iter(),
                    value: None,
                }))
            }
            _ => Err(de::Error::custom("a value is no variant")),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Mismatch> {
        if name == WHOLE {
            HANDED.set(Some(self.0));
            return visitor.visit_unit();
        }
        visitor.visit_newtype_struct(self)
    }

    forward_to_deserialize_any! {
        bool i128 u128 f32 f64 char bytes byte_buf unit unit_struct seq tuple
        tuple_struct map struct identifier ignored_any
    }
}

struct Items(std::vec::IntoIter<Value>);

impl<'de> de::SeqAccess<'de> for &mut Items {
    type Error = Mismatch;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Mismatch> {
        self.0.next().map(|value| seed.deserialize(Reader(value))).transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct Members {
    members: indexmap::map::IntoIter<JsString, Value>,
    value: Option<(String, Value)>,
}

impl<'de> de::MapAccess<'de> for Members {
    type Error = Mismatch;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Mismatch> {
        // An undefined member is one JSON does not have.
        let Some((key, value)) = self.members.by_ref().find(|(_, value)| !value.is_undefined()) else {
            return Ok(None);
        };
        let name = key.lossy().into_owned();
        let read = seed.deserialize(Reader(Value::String(key)))?;
        self.value = Some((name, value));
        Ok(Some(read))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Mismatch> {
        let (key, value) =
            self.value.take().ok_or_else(|| Mismatch("a value was read before its key".to_owned()))?;
        seed.deserialize(Reader(value)).map_err(|error| Mismatch(format!("{key}: {}", error.0)))
    }
}

struct AnyValue;

impl<'de> Visitor<'de> for AnyValue {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(HANDED.take().unwrap_or(Value::Null))
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Value::deserialize(deserializer)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Value::deserialize(deserializer)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_bytes<E>(self, value: &[u8]) -> Result<Value, E> {
        Ok(Value::String(JsString::from_wtf8(value)))
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut values = Vec::with_capacity(items.size_hint().unwrap_or(0));
        while let Some(value) = items.next_element::<Value>()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut members: A) -> Result<Value, A::Error> {
        let mut object = Object::new();
        while let Some((key, value)) = members.next_entry::<JsString, Value>()? {
            object.set(key, value);
        }
        Ok(object.into())
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(AnyValue)
    }
}

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Object, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Object(object) => Ok(object),
            _ => Err(de::Error::custom("the value is no object")),
        }
    }
}

impl<'de> Deserialize<'de> for JsString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<JsString, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(text) => Ok(text),
            _ => Err(de::Error::custom("the value is no string")),
        }
    }
}

impl<'de> Deserialize<'de> for Raw {
    /// The JSON of the value, written as `JSON.stringify` writes it.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Raw, D::Error> {
        Ok(Raw::new(Value::deserialize(deserializer)?.to_json()))
    }
}
