//! The data a prompt carries: one line of JSON as `JSON.stringify` writes it.

use base::Result;
use jsjson::{Object, Value};
use serde::Serialize;

/// A value of the runtime's own types as data.
pub(crate) fn data<T: Serialize + ?Sized>(value: &T) -> Result<Value> {
    Ok(jsjson::to_value(value)?)
}

/// The object as the line of JSON a prompt carries.
pub(crate) fn line(object: Object) -> Result<String> {
    Ok(jsjson::stringify(&object.into())?)
}
