//! The model secret a development assembly reads its key from.

use std::path::PathBuf;
use std::sync::Arc;

use domain::Code;
use jsjson::{JsStr, is_space};

use crate::LoadKey;

/// The longest model secret that is read, in UTF-16 code units.
const MAX_LENGTH: usize = 64 * 1024;

/// Reads the development model secret, a JSON object of exactly an `apiKey` and the `model` it is for, and answers its
/// key. A secret cannot change the configured model: one for another model, a key that is empty or holds a space, and any
/// other shape are `not_ready`.
pub fn parse_model_secret(secret: &str, expected_model: &str) -> base::Result<String> {
    key(JsStr::new(secret), expected_model).ok_or_else(|| Code::NotReady.error())
}

fn key(secret: &JsStr, expected_model: &str) -> Option<String> {
    if secret.length() > MAX_LENGTH || JsStr::new(expected_model).trim().is_empty() {
        return None;
    }
    let secret = jsjson::parse(secret).ok()?;
    let secret = secret.as_object().filter(|members| members.len() == 2)?;
    if secret.string("model")? != expected_model {
        return None;
    }
    let key = secret.string("apiKey")?.trim();
    let is_key = !key.is_empty() && !key.code_points().any(is_space);
    is_key.then(|| key.well_formed().into_owned())
}

/// A key loader that reads and parses the model secret file each time. The development assembly calls it only after the
/// native sandbox probe, never from the task. A file that cannot be read or parsed is `not_ready`.
pub fn model_secret_file_loader(path: impl Into<PathBuf>, expected_model: impl Into<String>) -> LoadKey {
    let (path, expected_model) = (path.into(), expected_model.into());
    Arc::new(move || {
        let secret = std::fs::read(&path).map_err(|_| Code::NotReady)?;
        parse_model_secret(&js::valid_utf8(&secret), &expected_model)
    })
}
