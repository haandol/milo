//! The bounds of a round's records and what makes them valid.

use base::{Result, ResultExt, bail};
use cruntime::{ModelCall, OUTPUT_MAX_BYTES};

/// The most bytes one call's record takes as JSON once it keeps no messages, its model name at full length included.
pub const CALL_RECORD_MAX_BYTES: usize = 1_536;

/// The most calls one round reports: the records of that many, without messages, fill at most half of an output.
/// Messages are what give way within the output's limit; a call never does.
pub const CALLS_MAX: usize = OUTPUT_MAX_BYTES / 2 / CALL_RECORD_MAX_BYTES;

/// The most messages a call keeps on each side, the request messages it added and its response; it keeps the latest.
pub const CALL_MESSAGES_MAX: usize = 16;

/// The most parts a recorded message keeps.
pub const MESSAGE_PARTS_MAX: usize = 16;

/// The most files a patch-style tool call lists; the others are only counted.
pub const CHANGED_FILES_MAX: usize = 64;

/// The longest path a changed file is listed with. A longer one is only counted, never cut, so no fragment of a secret
/// the control service redacts can survive a cut.
pub const PATH_MAX: usize = 1_000;

/// The call's record without its messages, marked so; a call that recorded no message stays as it is.
pub fn without_messages(call: &ModelCall) -> ModelCall {
    let recorded = !call.input.is_empty() || !call.output.is_empty();
    ModelCall {
        input: Vec::new(),
        output: Vec::new(),
        messages_omitted: if recorded { Some(true) } else { call.messages_omitted },
        model: call.model.clone(),
        earlier: call.earlier.clone(),
        ..*call
    }
}

/// Checks a round's model calls against the runtime contract's `modelCalls` document and the rules the contract states
/// only in code: a call marked without messages carries none, and a call's earlier messages are in a call before it.
pub fn validate(calls: &[ModelCall]) -> Result<()> {
    for (index, call) in calls.iter().enumerate() {
        if call.messages_omitted == Some(true) && !(call.input.is_empty() && call.output.is_empty()) {
            bail!("model call {index} is marked without messages but carries some");
        }
        if call.earlier.as_ref().is_some_and(|earlier| earlier.call >= index as i64) {
            bail!("model call {index} names an earlier call that is not before it");
        }
    }
    let calls = jsjson::to_value(calls)?;
    cruntime::check("modelCalls", &calls).context("model calls are not valid")
}
