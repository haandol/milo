//! The evidence of a round's model calls in its output.

use base::Result;
use cruntime::{ModelCall, RuntimeOutput};
use rt_modelcalls::{validate, without_messages};
use serde::Serialize;

/// The output with the round's model calls while they are valid. Within `max_bytes` the calls' message metadata gives way
/// first, oldest calls first, so every call stays; only an output that cannot hold every call even without messages goes
/// without them. This evidence never changes the result it describes, so calls the output cannot carry leave it as it
/// was.
pub(crate) fn with_model_calls(output: RuntimeOutput, recorded: Vec<ModelCall>, max_bytes: i64) -> RuntimeOutput {
    let Ok(Some(calls)) = fitting(&output, recorded, max_bytes) else { return output };
    let extended = RuntimeOutput { model_calls: Some(calls), ..output };
    if carries(&extended, max_bytes) { extended } else { RuntimeOutput { model_calls: None, ..extended } }
}

/// The calls with as many messages as fit into the output beside its result; None when there is no valid call or even
/// the calls without messages do not fit.
fn fitting(output: &RuntimeOutput, mut calls: Vec<ModelCall>, max_bytes: i64) -> Result<Option<Vec<ModelCall>>> {
    if calls.is_empty() || validate(&calls).is_err() {
        return Ok(None);
    }
    // The output with an empty list, a comma between each two calls, and each call.
    let mut total = size(output)? + r#","modelCalls":[]"#.len() as i64 + calls.len() as i64 - 1;
    for call in &calls {
        total += size(call)?;
    }
    for call in &mut calls {
        if total <= max_bytes {
            break;
        }
        let bare = without_messages(call);
        total += size(&bare)? - size(call)?;
        *call = bare;
    }
    Ok((total <= max_bytes).then_some(calls))
}

/// The value's bytes in the output as it is uploaded.
fn size(value: &impl Serialize) -> Result<i64> {
    Ok(jsjson::encode(value)?.len() as i64)
}

/// Whether the output is a valid one of at most `max_bytes`.
fn carries(output: &RuntimeOutput, max_bytes: i64) -> bool {
    jsjson::encode(output).is_ok_and(|text| {
        text.len() as i64 <= max_bytes && cruntime::validate("runtimeOutput", text.as_bytes()).is_ok()
    })
}
