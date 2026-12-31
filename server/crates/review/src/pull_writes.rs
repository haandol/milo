//! When a write Milo sent to a pull request is read back, and why Milo does not merge one.

use cstore::{Operation, OperationKind, OperationState};
use delivery::{HELD_PULL_WORK, PullWorkStop, REVIEWING_PULL_WORK, head_key_prefix};
use ports::STOPPED_ADMISSION_MS;
use projects::may_have_applied;
use requests::EARLIER_ANALYSIS;

/// Why Milo does not merge a change its request no longer stands behind.
pub const fn merge_stopped(stop: PullWorkStop) -> &'static str {
    match stop {
        PullWorkStop::Cancelled => "원본 요청이 취소되었습니다.",
        PullWorkStop::Held => HELD_PULL_WORK,
        PullWorkStop::Reviewing => REVIEWING_PULL_WORK,
        PullWorkStop::Superseded => "같은 요청의 새 입력 개정이 있어 이 변경을 자동으로 병합하지 않습니다.",
        PullWorkStop::ParentUnconfirmed => {
            "상위 요청의 새 입력 개정을 담당자가 확인하기 전에는 이 하위 작업의 변경을 자동으로 병합하지 않습니다."
        }
        PullWorkStop::EarlierAnalysis => EARLIER_ANALYSIS,
    }
}

/// Whether the operation is a tier write Milo sent that may have left a tier label, tier comment or review request on a
/// pull request without Milo's record of it: one whose outcome is unknown, one still sent by an invocation that has
/// surely ended at `now`, or one the provider confirmed whose pull request record was never written. Reading it back
/// settles what it left there. A write that cannot have reached the provider left nothing.
pub fn unsettled_tier_write(operation: &Operation, now: f64) -> bool {
    if !operation.tier_write.is_value() || !may_have_applied(operation) {
        return false;
    }
    match operation.state {
        OperationState::Confirmed => operation.unrecorded == Some(true),
        OperationState::Unknown => true,
        OperationState::Sent => {
            operation.transmission_started && now - operation.updated_at >= STOPPED_ADMISSION_MS as f64
        }
        _ => false,
    }
}

/// Whether the operation is a merge of the pull request whose outcome is unclear; with a head, one of that head.
pub fn unclear_merge(operation: &Operation, pull_id: &str, head: Option<&str>) -> bool {
    let is_unclear = matches!(operation.state, OperationState::Sent | OperationState::Unknown);
    let is_of_head = |head| operation.key.starts_with(&head_key_prefix(pull_id, head));
    operation.kind == OperationKind::Merge
        && operation.target_id == pull_id
        && is_unclear
        && head.is_none_or(is_of_head)
}
