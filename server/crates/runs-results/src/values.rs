//! JSON values as the acceptance of a result reads them.

use base::Result;
use domain::Code;
use jsjson::{Object, Value};
use platform::hash;
use serde::de::DeserializeOwned;

/// The items of a JSON list; none for a value that is no list.
pub(crate) fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap_or_default()
}

/// A JSON string as text; empty for any other value.
pub(crate) fn text(value: &Value) -> String {
    value.as_js().map(|text| text.well_formed().into_owned()).unwrap_or_default()
}

pub(crate) fn is_text(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| *value == *text)
}

/// The value, null when it is absent.
pub(crate) fn or_null(value: &Value) -> Value {
    if value.is_nullish() { Value::Null } else { value.clone() }
}

/// The JSON object a contract states a value to be; `invalid_input` for anything else.
pub(crate) fn object(value: &Value) -> Result<&Object> {
    Ok(value.as_object().ok_or(Code::InvalidInput)?)
}

/// The value as one of the contract's types; None when it is null, absent or none of the type.
pub(crate) fn read<T: DeserializeOwned>(value: &Value) -> Option<T> {
    if value.is_nullish() { None } else { jsjson::from_value(value.clone()).ok() }
}

/// The items of a JSON list as one of the contract's types, none for a null or absent one. A list that is none of the
/// type is `invalid_input`, never a shorter list: what a build changed and what its checks said decide what becomes of it.
pub(crate) fn read_list<T: DeserializeOwned>(value: &Value) -> Result<Vec<T>> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    Ok(jsjson::from_value(value.clone()).map_err(|_| Code::InvalidInput)?)
}

/// The id of a record kept once for what `identity` names, whoever records it: the start of its hash.
pub(crate) fn derived_id(identity: Object) -> String {
    const LENGTH: usize = 36;
    let mut id = hash(identity);
    id.truncate(LENGTH);
    id
}
