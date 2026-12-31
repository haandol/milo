//! The model calls of one work round, recorded as the trusted model gateway forwards them: every call's model, token
//! usage, duration and outcome, with the metadata of the request messages it added and of its response: each message's
//! role and parts, each part's length, tool names and call ids, the exit codes tools report and the files patch-style
//! tool calls change. No message text, tool argument, tool answer or reasoning is ever recorded.
//!
//! The records are the runtime contract's own [`ModelCall`](cruntime::ModelCall). Lengths count UTF-16 code units.

mod messages;
mod record;
mod recorder;
mod stream;
mod tools;

pub use record::{
    CALL_MESSAGES_MAX, CALL_RECORD_MAX_BYTES, CALLS_MAX, CHANGED_FILES_MAX, MESSAGE_PARTS_MAX, PATH_MAX, validate,
    without_messages,
};
pub use recorder::{Capture, Recorder};
