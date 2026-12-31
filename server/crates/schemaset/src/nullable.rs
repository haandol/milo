use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A contract field that may be absent and may be null, and keeps the two apart as JavaScript does: an absent one is
/// left out of the JSON (with `skip_serializing_if = "Nullable::is_absent"`), a null one writes null.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Nullable<T> {
    #[default]
    Absent,
    Null,
    Value(T),
}

impl<T> Nullable<T> {
    /// The value, or null when there is none.
    pub fn or_null(value: Option<T>) -> Nullable<T> {
        value.map_or(Nullable::Null, Nullable::Value)
    }

    /// The value, or absent when there is none.
    pub fn or_absent(value: Option<T>) -> Nullable<T> {
        value.map_or(Nullable::Absent, Nullable::Value)
    }

    pub fn is_absent(&self) -> bool {
        matches!(self, Nullable::Absent)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Nullable::Null)
    }

    /// Whether there is a value.
    pub fn is_value(&self) -> bool {
        matches!(self, Nullable::Value(_))
    }

    /// The value; None when absent or null.
    pub fn get(&self) -> Option<&T> {
        if let Nullable::Value(value) = self { Some(value) } else { None }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        if let Nullable::Value(value) = self { Some(value) } else { None }
    }

    /// The value; None when absent or null.
    pub fn into_option(self) -> Option<T> {
        if let Nullable::Value(value) = self { Some(value) } else { None }
    }

    pub fn as_ref(&self) -> Nullable<&T> {
        match self {
            Nullable::Absent => Nullable::Absent,
            Nullable::Null => Nullable::Null,
            Nullable::Value(value) => Nullable::Value(value),
        }
    }

    pub fn map<U>(self, map: impl FnOnce(T) -> U) -> Nullable<U> {
        match self {
            Nullable::Absent => Nullable::Absent,
            Nullable::Null => Nullable::Null,
            Nullable::Value(value) => Nullable::Value(map(value)),
        }
    }
}

impl<T: std::ops::Deref> Nullable<T> {
    /// The value borrowed as what it derefs to; None when absent or null.
    pub fn as_deref(&self) -> Option<&T::Target> {
        self.get().map(T::deref)
    }
}

impl<T> From<T> for Nullable<T> {
    fn from(value: T) -> Nullable<T> {
        Nullable::Value(value)
    }
}

impl<T: Serialize> Serialize for Nullable<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Nullable::Value(value) => value.serialize(serializer),
            Nullable::Absent | Nullable::Null => serializer.serialize_none(),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Nullable<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Nullable<T>, D::Error> {
        Option::deserialize(deserializer).map(Nullable::or_null)
    }
}
