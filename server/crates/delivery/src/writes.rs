//! What a receipt says of a write whose outcome is unclear, and who may settle it.

use cstore::{Operation, OperationKind, OperationState, Pull};
use domain::SETTLEABLE_WRITES;
use jsjson::{Object, obj, parse};
use ports::STOPPED_ADMISSION_MS;

/// Whether the write's outcome is unclear: it is still sent, or unknown.
pub(crate) fn is_unclear(operation: &Operation) -> bool {
    matches!(operation.state, OperationState::Sent | OperationState::Unknown)
}

/// Whether an administrator may settle the write: one that carries a commit (see [`SETTLEABLE_WRITES`]) and whose
/// outcome is unclear.
pub(crate) fn is_settleable(operation: &Operation) -> bool {
    SETTLEABLE_WRITES.contains(&operation.kind) && is_unclear(operation)
}

/// Whether an administrator may settle the write as a merge Milo sent whose outcome is unclear. Such a merge keeps every
/// other merge of its head from being sent until a read shows its outcome or an administrator settles it as not applied.
pub(crate) fn is_settleable_merge(operation: &Operation) -> bool {
    operation.kind == OperationKind::Merge && is_unclear(operation)
}

/// Whether an administrator may settle the write whose outcome is unclear: one that carries a commit and records its
/// intent, or a merge Milo sent.
pub(crate) fn may_settle(operation: &Operation) -> bool {
    (is_settleable(operation) && operation.intent.is_value()) || is_settleable_merge(operation)
}

/// The writes that carry a commit, whose outcome is unclear and that an administrator may settle, as a management screen
/// shows them: what was written to which target, its state and revision, never its content. Each is id, kind, targetId,
/// state, revision, updatedAt.
pub fn unsettled_writes<'a>(operations: impl IntoIterator<Item = &'a Operation>) -> Vec<Object> {
    operations.into_iter().filter(|operation| is_settleable(operation)).map(shown).collect()
}

/// The merges whose outcome is unclear, in the form of [`unsettled_writes`]; the target is the pull request.
pub fn unsettled_merges<'a>(operations: impl IntoIterator<Item = &'a Operation>) -> Vec<Object> {
    operations.into_iter().filter(|operation| is_settleable_merge(operation)).map(shown).collect()
}

fn shown(operation: &Operation) -> Object {
    obj! {
        "id" => &operation.id,
        "kind" => operation.kind.as_str(),
        "targetId" => &operation.target_id,
        "state" => operation.state.as_str(),
        "revision" => operation.revision,
        "updatedAt" => operation.updated_at,
    }
}

/// Every head Milo itself published on the pull request's branch: its published heads, or its one published head when it
/// records no list.
pub(crate) fn recorded_heads(pull: &Pull) -> Vec<String> {
    match &pull.published_heads {
        Some(heads) => heads.clone(),
        None => pull.published_head_sha.iter().filter(|head| !head.is_empty()).cloned().collect(),
    }
}

/// Whether a write that is still sent was sent by an invocation that has surely ended at `now`.
fn is_abandoned(operation: &Operation, now: i64) -> bool {
    operation.transmission_started && is_past_admission(operation, now)
}

/// Whether the receipt was last recorded so long before `now` that no invocation from then can still run.
pub(crate) fn is_past_admission(operation: &Operation, now: i64) -> bool {
    now as f64 - operation.updated_at >= STOPPED_ADMISSION_MS as f64
}

/// Whether reading the operation back may still record a Milo commit on its pull request (None when it has none): an
/// integration or CI repair commit no administrator settled whose outcome is unknown, one still sent by an invocation
/// that has surely ended at `now`, or one confirmed whose head is neither the head it was written onto nor one the pull
/// request records yet. A result that is not JSON names no head.
pub fn unsettled_commit(operation: &Operation, pull: Option<&Pull>, now: i64) -> bool {
    if !matches!(operation.kind, OperationKind::Integrate | OperationKind::CiRepair)
        || operation.settlement.is_value()
    {
        return false;
    }
    match operation.state {
        OperationState::Unknown => true,
        OperationState::Sent => is_abandoned(operation, now),
        OperationState::Confirmed => pull.is_some_and(|pull| confirms_unrecorded_head(operation, pull)),
        OperationState::Failed => false,
    }
}

fn confirms_unrecorded_head(operation: &Operation, pull: &Pull) -> bool {
    let result = operation.result.as_deref().and_then(|result| parse(result).ok()).unwrap_or_default();
    let head = result.member("headSha");
    if !head.truthy() {
        return false;
    }
    let is_head = |sha: &str| head.as_js().is_some_and(|head| head == sha);
    let written_onto = operation.intent.get().and_then(|intent| intent.head.as_deref());
    !written_onto.is_some_and(is_head) && !recorded_heads(pull).iter().any(|sha| is_head(sha))
}

/// Whether no invocation can still be sending the admitted write at `now`, so a read of it settles a stopped write rather
/// than racing a live one: its answer was lost (unknown), or it started transmission at least [`STOPPED_ADMISSION_MS`]
/// ago and is still sent.
pub(crate) fn stopped_write(receipt: &Operation, now: i64) -> bool {
    match receipt.state {
        OperationState::Unknown => true,
        OperationState::Sent => is_abandoned(receipt, now),
        OperationState::Confirmed | OperationState::Failed => false,
    }
}
