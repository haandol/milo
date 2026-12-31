//! The operation a launch names.

use std::path::PathBuf;

use base::{Result, bail};
use cruntime::{DiscardHook, RuntimeInput};
use jsjson::{Object, Value};
use rt_sandbox::sandbox::Options;
use serde::de::DeserializeOwned;

pub(crate) struct Launch {
    pub operation: Operation,
    /// The model the work uses.
    pub model: String,
    /// The isolation the worker builds.
    pub sandbox: Options,
    /// Where one request's modifying workspace stays between its rounds; None means session storage is off.
    pub workspace_cache: Option<PathBuf>,
}

pub(crate) enum Operation {
    /// Answers the readiness of the isolation.
    Probe,
    /// Removes the cached workspace, after the hook if there is one.
    Discard(Option<DiscardHook>),
    /// Runs a round of the input.
    Work(RuntimeInput),
}

impl Launch {
    /// Reads the launch order. An input or a hook outside the contract is refused, and so is a launch without the member
    /// `input`, which is null when there is none.
    pub fn read(mut order: Object) -> Result<Launch> {
        let input: Option<RuntimeInput> = match order.delete("input") {
            Some(Value::Null) => None,
            Some(input) => Some(document("runtimeInput", input)?),
            None => bail!("a launch without an input"),
        };
        let operation = match (input, order.delete("discard")) {
            (Some(input), _) => Operation::Work(input),
            (None, Some(hook)) => Operation::Discard(document("discardHook", hook)?),
            (None, None) => Operation::Probe,
        };
        let Some(sandbox @ Value::Object(_)) = order.delete("sandbox") else { bail!("a launch without a sandbox") };
        let cache = order.text("workspaceCache");
        Ok(Launch {
            operation,
            model: order.text("model"),
            sandbox: jsjson::from_value(sandbox)?,
            workspace_cache: Some(cache).filter(|cache| !cache.is_empty()).map(PathBuf::from),
        })
    }
}

/// A valid instance of the named contract document.
fn document<T: DeserializeOwned>(name: &str, value: Value) -> Result<T> {
    cruntime::check(name, &value)?;
    Ok(jsjson::from_value(value)?)
}
