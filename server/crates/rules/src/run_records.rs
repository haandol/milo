//! Rules over the records a run keeps of its rounds.

use jsjson::{Object, Value};

/// What a change run's next round starts from, applied on the base commit.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeStart {
    pub round: Value,
    pub changes: Value,
}

/// The start of a change run's next round, read from the run's record: its checkpoint's round and changes, as the
/// record holds them, or a null round and no changes (the base commit itself) while the run has no checkpoint.
pub fn change_start(run: &Object) -> ChangeStart {
    match run.object("checkpoint") {
        Some(checkpoint) => {
            ChangeStart { round: checkpoint.member("round").clone(), changes: checkpoint.member("changes").clone() }
        }
        None => ChangeStart { round: Value::Null, changes: Value::Array(Vec::new()) },
    }
}
