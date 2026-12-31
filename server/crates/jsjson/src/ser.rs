//! The server's own types as JSON values.

use std::fmt;

use serde::ser::{self, Serialize};

use crate::{JsString, Object, Value, stringify};

/// A value that has no JSON: undefined, raw text that is not JSON, or a map whose keys are no strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unwritable(String);

impl Unwritable {
    pub(crate) fn new(what: &str) -> Unwritable {
        Unwritable(what.to_owned())
    }
}

impl fmt::Display for Unwritable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "jsjson: cannot write {}", self.0)
    }
}

impl std::error::Error for Unwritable {}

impl ser::Error for Unwritable {
    fn custom<T: fmt::Display>(message: T) -> Unwritable {
        Unwritable(message.to_string())
    }
}

/// The value of one of the server's own types, its fields in the order they are declared.
pub fn to_value<T: Serialize + ?Sized>(value: &T) -> Result<Value, Unwritable> {
    value.serialize(Writer)
}

/// The JSON of one of the server's own types.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Result<String, Unwritable> {
    stringify(&to_value(value)?)
}

struct Writer;

type Written = Result<Value, Unwritable>;

macro_rules! numbers {
    ($($method:ident $kind:ty)*) => {$(
        fn $method(self, value: $kind) -> Written {
            Ok(Value::Number(value as f64))
        }
    )*};
}

impl ser::Serializer for Writer {
    type Ok = Value;
    type Error = Unwritable;
    type SerializeSeq = Items;
    type SerializeTuple = Items;
    type SerializeTupleStruct = Items;
    type SerializeTupleVariant = Items;
    type SerializeMap = Members;
    type SerializeStruct = Members;
    type SerializeStructVariant = Members;

    numbers!(serialize_i8 i8 serialize_i16 i16 serialize_i32 i32 serialize_i64 i64 serialize_u8 u8
        serialize_u16 u16 serialize_u32 u32 serialize_u64 u64 serialize_f32 f32 serialize_f64 f64);

    fn serialize_bool(self, value: bool) -> Written {
        Ok(Value::Bool(value))
    }

    fn serialize_char(self, value: char) -> Written {
        Ok(value.to_string().into())
    }

    fn serialize_str(self, value: &str) -> Written {
        Ok(value.into())
    }

    /// Bytes are WTF-8 text: only a [`JsString`] with a lone surrogate is written as bytes.
    fn serialize_bytes(self, value: &[u8]) -> Written {
        Ok(Value::String(JsString::from_wtf8(value)))
    }

    fn serialize_none(self) -> Written {
        Ok(Value::Null)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Written {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Written {
        Ok(Value::Null)
    }

    fn serialize_unit_struct(self, name: &'static str) -> Written {
        Ok(if name == UNDEFINED { Value::Undefined } else { Value::Null })
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Written {
        Ok(variant.into())
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, value: &T) -> Written {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Written {
        Ok(Object::new().with(variant, to_value(value)?).into())
    }

    fn serialize_seq(self, length: Option<usize>) -> Result<Items, Unwritable> {
        Ok(Items { items: Vec::with_capacity(length.unwrap_or(0)), variant: None })
    }

    fn serialize_tuple(self, length: usize) -> Result<Items, Unwritable> {
        self.serialize_seq(Some(length))
    }

    fn serialize_tuple_struct(self, _: &'static str, length: usize) -> Result<Items, Unwritable> {
        self.serialize_seq(Some(length))
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        length: usize,
    ) -> Result<Items, Unwritable> {
        Ok(Items { items: Vec::with_capacity(length), variant: Some(variant) })
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Members, Unwritable> {
        Ok(Members { object: Object::new(), key: None, variant: None })
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Members, Unwritable> {
        self.serialize_map(None)
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Members, Unwritable> {
        Ok(Members { object: Object::new(), key: None, variant: Some(variant) })
    }
}

fn wrapped(variant: Option<&'static str>, value: Value) -> Written {
    Ok(match variant {
        Some(variant) => Object::new().with(variant, value).into(),
        None => value,
    })
}

struct Items {
    items: Vec<Value>,
    variant: Option<&'static str>,
}

macro_rules! items {
    ($($kind:ident $method:ident)*) => {$(
        impl ser::$kind for Items {
            type Ok = Value;
            type Error = Unwritable;
            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unwritable> {
                self.items.push(to_value(value)?);
                Ok(())
            }
            fn end(self) -> Written {
                wrapped(self.variant, Value::Array(self.items))
            }
        }
    )*};
}
items!(SerializeSeq serialize_element SerializeTuple serialize_element SerializeTupleStruct serialize_field
    SerializeTupleVariant serialize_field);

struct Members {
    object: Object,
    key: Option<JsString>,
    variant: Option<&'static str>,
}

impl ser::SerializeMap for Members {
    type Ok = Value;
    type Error = Unwritable;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Unwritable> {
        self.key = Some(match to_value(key)? {
            Value::String(key) => key,
            Value::Number(key) => crate::format_number(key).into(),
            _ => return Err(Unwritable("a map whose keys are no strings".to_owned())),
        });
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unwritable> {
        let key = self.key.take().ok_or_else(|| Unwritable("a map value without a key".to_owned()))?;
        self.object.set(key, to_value(value)?);
        Ok(())
    }

    fn end(self) -> Written {
        wrapped(self.variant, self.object.into())
    }
}

macro_rules! fields {
    ($($kind:ident)*) => {$(
        impl ser::$kind for Members {
            type Ok = Value;
            type Error = Unwritable;
            fn serialize_field<T: Serialize + ?Sized>(
                &mut self,
                key: &'static str,
                value: &T,
            ) -> Result<(), Unwritable> {
                self.object.set(key, to_value(value)?);
                Ok(())
            }
            fn end(self) -> Written {
                wrapped(self.variant, self.object.into())
            }
        }
    )*};
}
fields!(SerializeStruct SerializeStructVariant);

/// The name [`Value::Undefined`] is serialized under, so [`to_value`] keeps it apart from null.
const UNDEFINED: &str = "$jsjson::Undefined";

impl Serialize for JsString {
    fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.to_str() {
            Some(text) => serializer.serialize_str(text),
            None => serializer.serialize_bytes(self.as_bytes()),
        }
    }
}

impl Serialize for Object {
    fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter().map(|(key, value)| (key.to_owned(), value)))
    }
}

impl Serialize for crate::Raw {
    fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.parse().map_err(ser::Error::custom)?.serialize(serializer)
    }
}

impl Serialize for Value {
    fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => serializer.serialize_unit(),
            Value::Undefined => serializer.serialize_unit_struct(UNDEFINED),
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Number(value) => serializer.serialize_f64(*value),
            Value::String(value) => value.serialize(serializer),
            Value::Array(values) => serializer.collect_seq(values),
            Value::Object(object) => object.serialize(serializer),
            Value::Raw(raw) => raw.serialize(serializer),
        }
    }
}
