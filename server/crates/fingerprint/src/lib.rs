//! The runtime's digest of a JSON value, by which it recognizes a fixed input, an artifact, a source tree or a probe.

use base::{Result, bail};
use js::locale_compare;
use jsjson::{JsStr, Object, Value};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// The SHA-256, in hex, of the value's JSON text with every object's keys in canonical order. The canonical order is the
/// one a JavaScript object built from keys sorted by `String.prototype.localeCompare` keeps: keys that are array indices
/// first, in numeric order, then the others in collation order. A value without a JSON form, such as a NaN, has none.
pub fn fingerprint<T: Serialize + ?Sized>(value: &T) -> Result<String> {
    let text = jsjson::stringify(&canonical(&jsjson::to_value(value)?)?)?;
    Ok(hex::encode(Sha256::digest(text)))
}

fn canonical(value: &Value) -> Result<Value> {
    Ok(match value {
        Value::Number(number) if !number.is_finite() => bail!("a number without a JSON form has no fingerprint"),
        Value::String(text) => text.well_formed().into(),
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect::<Result<_>>()?),
        Value::Object(object) => {
            let mut members: Vec<(&JsStr, &Value)> = object.iter().collect();
            // Keys that collate equal keep the order of their bytes.
            members.sort_by(|(a, _), (b, _)| locale_compare(a, b).then_with(|| a.cmp(b)));
            // An object keeps array indices before every other key by itself.
            let mut sorted = Object::new();
            for (name, member) in members {
                sorted.set(name.well_formed(), canonical(member)?);
            }
            sorted.into()
        }
        _ => value.clone(),
    })
}
