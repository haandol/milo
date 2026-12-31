//! Text a person sends for a general record (the project state every member reads, the model's input, what Milo writes to
//! the provider) never carries one of the project's secrets: its sealed credentials and the installation's registered
//! values, as the store's redactor knows them. Two treatments keep it out, chosen per field: text whose meaning a
//! redaction would silently change is refused, and free prose is stored redacted.

use base::Result;
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Value};
use store::Redactor;

use crate::StateStore;

/// Refuses with `invalid_input` a value a person sent when any string in it, object keys included, holds one of the
/// project's secrets. It is for text a redaction would silently change the meaning of (names, globs, filters, category
/// definitions, identifiers), so nothing is stored instead.
///
/// Call it inside the write's transaction, after sealing any credential the same request brings: that credential then
/// counts, and the refusal rolls it back with the rest of the write.
pub async fn ensure_no_project_secret(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    value: &Value,
) -> Result<()> {
    let redactor = store.redactor(ctx, project_id).await?;
    ensure(!holds_secret(&redactor, value), Code::InvalidInput)
}

fn is_changed(redactor: &Redactor, text: &JsStr) -> bool {
    let text = text.well_formed();
    redactor.redact(&text) != text
}

/// JSON kept as bytes that cannot be read is taken to hold one.
fn holds_secret(redactor: &Redactor, value: &Value) -> bool {
    match value {
        Value::String(text) => is_changed(redactor, text),
        Value::Array(items) => items.iter().any(|item| holds_secret(redactor, item)),
        Value::Object(object) => {
            object.iter().any(|(key, member)| is_changed(redactor, key) || holds_secret(redactor, member))
        }
        Value::Raw(raw) => raw.parse().map_or(true, |value| holds_secret(redactor, &value)),
        Value::Null | Value::Undefined | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// The structured value a person sent with the project's secrets redacted from its free prose, as a decision's body is:
/// the string values of the properties `prose` names, directly or in arrays. A secret anywhere else (an identifier, a
/// path or glob, a digest, a name, an object key) would change what the value means once redacted, so the whole value
/// is refused with `invalid_input` instead.
pub async fn redact_prose(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    value: Value,
    prose: &[&str],
) -> Result<Value> {
    let redactor = store.redactor(ctx, project_id).await?;
    let redacted = redacted(&redactor, value, prose, false).ok_or(Code::InvalidInput)?;
    Ok(redacted)
}

/// None when the value holds a secret outside its prose. `in_prose` says whether its own strings are prose.
fn redacted(redactor: &Redactor, value: Value, prose: &[&str], in_prose: bool) -> Option<Value> {
    match value {
        Value::String(text) if !is_changed(redactor, &text) => Some(text.into()),
        Value::String(text) => in_prose.then(|| redactor.redact(&text.well_formed()).into()),
        Value::Array(items) => {
            let items = items.into_iter().map(|item| redacted(redactor, item, prose, in_prose));
            items.collect::<Option<Vec<Value>>>().map(Value::from)
        }
        Value::Object(mut object) => {
            for (key, member) in object.iter_mut() {
                if is_changed(redactor, key) {
                    return None;
                }
                let is_prose = prose.iter().any(|name| key == *name);
                *member = redacted(redactor, std::mem::take(member), prose, is_prose)?;
            }
            Some(object.into())
        }
        Value::Raw(raw) => redacted(redactor, raw.parse().ok()?, prose, in_prose),
        plain @ (Value::Null | Value::Undefined | Value::Bool(_) | Value::Number(_)) => Some(plain),
    }
}
