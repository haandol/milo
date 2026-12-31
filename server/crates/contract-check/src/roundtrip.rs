use std::fmt;

use jsjson::{JsStr, Object, Value};
use serde::ser::{self, Impossible, Serialize, Serializer};

/// What a value lost on its way through a type, and where. It never repeats the value, which may be a person's text.
#[derive(Debug, PartialEq, Eq)]
pub struct Fault {
    path: String,
    what: String,
}

impl Fault {
    fn new(what: impl Into<String>) -> Fault {
        Fault { path: String::new(), what: what.into() }
    }

    fn below(self, key: impl fmt::Display) -> Fault {
        Fault { path: format!("/{key}{}", self.path), ..self }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = if self.path.is_empty() { "(root)" } else { &self.path };
        write!(f, "{path}: {}", self.what)
    }
}

impl std::error::Error for Fault {}

impl ser::Error for Fault {
    fn custom<T: fmt::Display>(message: T) -> Fault {
        Fault::new(message.to_string())
    }
}

/// The value as the server's types hold it: a lone surrogate is no text and is read as the replacement character.
pub fn well_formed(value: &Value) -> Value {
    match value {
        Value::String(text) => text.well_formed().into_owned().into(),
        Value::Array(items) => Value::Array(items.iter().map(well_formed).collect()),
        Value::Object(object) => {
            let mut held = Object::new();
            for (key, value) in object.iter() {
                held.set(key.well_formed().into_owned(), well_formed(value));
            }
            held.into()
        }
        _ => value.clone(),
    }
}

/// Finds where what was written differs from the original. The members of an object may be in any order; absent, null and
/// an empty list or object are all different.
pub fn same_json(original: &Value, written: &Value) -> Result<(), Fault> {
    match (original, written) {
        (Value::Object(original), Value::Object(written)) => same_members(original, written),
        (Value::Array(original), Value::Array(written)) if original.len() == written.len() => original
            .iter()
            .zip(written)
            .enumerate()
            .try_for_each(|(index, (one, other))| same_json(one, other).map_err(|fault| fault.below(index))),
        _ if original == written => Ok(()),
        _ => Err(Fault::new(format!("{} became {}", shape(original), shape(written)))),
    }
}

fn same_members(original: &Object, written: &Object) -> Result<(), Fault> {
    for (key, value) in original.iter() {
        match written.get(key) {
            Some(other) => same_json(value, other),
            None => Err(Fault::new("dropped")),
        }
        .map_err(|fault| fault.below(key.lossy()))?;
    }
    match written.iter().find(|(key, _)| !original.has(key)) {
        Some((key, value)) => Err(Fault::new(format!("added as {}", shape(value))).below(key.lossy())),
        None => Ok(()),
    }
}

fn shape(value: &Value) -> String {
    match value {
        Value::Null | Value::Undefined => "null".to_owned(),
        Value::Bool(_) => "a boolean".to_owned(),
        Value::Number(_) => "a number".to_owned(),
        Value::String(_) => "a text".to_owned(),
        Value::Array(items) => format!("a list of {} items", items.len()),
        Value::Object(object) => format!("an object of {} keys", object.len()),
        Value::Raw(_) => "unread JSON".to_owned(),
    }
}

/// Finds a record object whose keys the value does not hold in the order the original states them. serde tells it from
/// any other object: it is written as a map, the others as structs, whose members have an order of their own.
pub fn records_in_order(value: &impl Serialize, original: &Value) -> Result<(), Fault> {
    value.serialize(Order(original))
}

/// Follows a value that is written with the original beside it.
struct Order<'a>(&'a Value);

macro_rules! scalars {
    ($($method:ident $kind:ty)*) => {$(
        fn $method(self, _: $kind) -> Result<(), Fault> {
            Ok(())
        }
    )*};
}

impl<'a> Serializer for Order<'a> {
    type Ok = ();
    type Error = Fault;
    type SerializeSeq = Items<'a>;
    type SerializeTuple = Impossible<(), Fault>;
    type SerializeTupleStruct = Impossible<(), Fault>;
    type SerializeTupleVariant = Impossible<(), Fault>;
    type SerializeMap = Entries<'a>;
    type SerializeStruct = Members<'a>;
    type SerializeStructVariant = Impossible<(), Fault>;

    scalars!(serialize_bool bool serialize_i8 i8 serialize_i16 i16 serialize_i32 i32 serialize_i64 i64
        serialize_u8 u8 serialize_u16 u16 serialize_u32 u32 serialize_u64 u64 serialize_f32 f32
        serialize_f64 f64 serialize_char char serialize_str &str serialize_bytes &[u8]
        serialize_unit_struct &'static str);

    fn serialize_none(self) -> Result<(), Fault> {
        Ok(())
    }

    fn serialize_unit(self) -> Result<(), Fault> {
        Ok(())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Fault> {
        value.serialize(self)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, value: &T) -> Result<(), Fault> {
        value.serialize(self)
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Result<(), Fault> {
        Ok(())
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Items<'a>, Fault> {
        Ok(Items { originals: self.0.as_array().unwrap_or_default(), index: 0 })
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Entries<'a>, Fault> {
        let entries: Vec<_> = self.0.as_object().map(|object| object.iter().collect()).unwrap_or_default();
        Ok(Entries { originals: entries.into_iter(), current: None })
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Members<'a>, Fault> {
        Ok(Members(self.0))
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: &T,
    ) -> Result<(), Fault> {
        Err(unknown(variant))
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Fault> {
        Err(unknown("a tuple"))
    }

    fn serialize_tuple_struct(self, name: &'static str, _: usize) -> Result<Self::SerializeTupleStruct, Fault> {
        Err(unknown(name))
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Fault> {
        Err(unknown(variant))
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Fault> {
        Err(unknown(variant))
    }
}

/// A form no contract type has, so that a new one is not passed unchecked.
fn unknown(name: &str) -> Fault {
    Fault::new(format!("the order of {name} is not known here"))
}

struct Items<'a> {
    originals: &'a [Value],
    index: usize,
}

impl ser::SerializeSeq for Items<'_> {
    type Ok = ();
    type Error = Fault;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Fault> {
        let index = self.index;
        self.index += 1;
        value
            .serialize(Order(self.originals.get(index).unwrap_or(&Value::Undefined)))
            .map_err(|fault| fault.below(index))
    }

    fn end(self) -> Result<(), Fault> {
        Ok(())
    }
}

struct Entries<'a> {
    originals: std::vec::IntoIter<(&'a JsStr, &'a Value)>,
    /// The original entry whose key was written last.
    current: Option<(&'a JsStr, &'a Value)>,
}

impl ser::SerializeMap for Entries<'_> {
    type Ok = ();
    type Error = Fault;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Fault> {
        let key = jsjson::to_value(key).map_err(ser::Error::custom)?;
        self.current = self.originals.next();
        match self.current {
            Some((original, _)) if key.as_js() == Some(original) => Ok(()),
            _ => Err(Fault::new("the record's keys are reordered")),
        }
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Fault> {
        let (key, original) = self.current.take().ok_or_else(|| Fault::new("a value without a key"))?;
        value.serialize(Order(original)).map_err(|fault| fault.below(key.lossy()))
    }

    fn end(self) -> Result<(), Fault> {
        Ok(())
    }
}

struct Members<'a>(&'a Value);

impl ser::SerializeStruct for Members<'_> {
    type Ok = ();
    type Error = Fault;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, name: &'static str, value: &T) -> Result<(), Fault> {
        value.serialize(Order(self.0.member(name))).map_err(|fault| fault.below(name))
    }

    fn end(self) -> Result<(), Fault> {
        Ok(())
    }
}
