//! Why Milo leaves a request's open pull request to people.

use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunStatus, WorkRequest, WorkRequestHoldReason, WorkRequestState};
use ctx::Ctx;
use platform::StateStore;
use records::required;
use requests::{delivered_under_current_analysis, parent_revision_unconfirmed, successor_revision};

/// Why Milo pauses its own work on a held request's pull request; it continues once the ticket is back.
pub const HELD_PULL_WORK: &str = "티켓이 작업 상태 밖에 있어 요청이 보류 중입니다. 보류가 풀릴 때까지 Milo는 이 PR을 병합하거나 대상 브랜치를 통합하지 않고, 필수 CI를 다시 실행하거나 수정하지 않습니다. 사람은 직접 병합할 수 있습니다.";

/// Why Milo leaves its work on a pull request while the ticket is reviewed again after its label was taken off.
pub const REVIEWING_PULL_WORK: &str = "티켓의 리뷰됨 라벨이 떼어져 티켓을 다시 리뷰하고 있습니다. 리뷰가 끝날 때까지 Milo는 이 PR에 변경을 게시하거나 병합하지 않고, 대상 브랜치를 통합하거나 필수 CI를 다시 실행·수정하지 않습니다. 사람은 직접 병합할 수 있습니다.";

/// Why Milo leaves the pull request of a request that no longer admits its change to people.
pub const UNADMITTED_PULL_WORK: &str = "요청이 취소되었거나, 새 입력 개정·재분석·분해·결정이나 확인 대기로 이 PR을 만든 분석이 더 이상 요청의 현재 분석이 아니어서, Milo가 대상 브랜치 통합과 필수 CI 재실행·수정을 하지 않습니다.";

schemaset::text_enum! {
    /// Why Milo leaves a request's open pull request to people for now (see [`pull_work_stops`]).
    pub enum PullWorkStop {
        Cancelled = "cancelled",
        /// The ticket holds the request, or is already shown outside the adopted selection. Nothing is published for a
        /// request that is held; one whose ticket was only shown outside still gets its finished change published.
        Held = "held",
        /// A person took Milo's ticket review label off. Until the ticket's content passes its review again, nothing of
        /// the earlier review's work is published either.
        Reviewing = "reviewing",
        /// A newer input revision of the request is there.
        Superseded = "superseded",
        ParentUnconfirmed = "parent_unconfirmed",
        /// The request no longer stands on the analysis the change was made under.
        EarlierAnalysis = "earlier_analysis",
    }
}

impl PullWorkStop {
    /// Whether a stop of Milo's other work on the pull request leaves the publication of finished code work alone once the
    /// request is not held: waiting for the ticket does, and so does a newer input revision, whose own work updates the same
    /// pull request afterwards.
    pub(crate) fn lets_publication_continue(self) -> bool {
        matches!(self, PullWorkStop::Held | PullWorkStop::Reviewing | PullWorkStop::Superseded)
    }
}

/// The tickets feature's rule of the requests that wait for their ticket.
#[async_trait]
pub trait TicketWaits: Send + Sync {
    /// Whether the request starts no new work now: it is held, it is an edit recorded while Milo's ticket review label
    /// gated the ticket, or the ticket an event last showed is already outside the adopted profile's selection; a subtask
    /// waits while the request it was split from does.
    async fn waits_for_ticket(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool>;
}

/// The start of the key of every receipt Milo admits for one head of a pull request, such as a merge, an integration
/// commit or a review request. What follows names what else the write rested on, so the receipts of a head share it.
pub fn head_key_prefix(pull_id: &str, head: &str) -> String {
    format!("{pull_id}:{head}:")
}

/// Whether a run was stopped or ended without a confirmed end, so nothing more may rest on its work.
pub fn stopped_or_unconfirmed(run: &Run) -> bool {
    run.cancel_requested || run.stage == "termination_unknown" || run.status == RunStatus::Unknown
}

/// Why Milo, on its own, does nothing more to the open pull request that `delivered` made for its request than read it,
/// judge and show its tier and request its reviews: no merge, target integration, CI re-run, CI repair or
/// conflict-resolution round. Empty when it may.
///
/// The request must still stand behind the change. It is not cancelled. Neither its ticket holds it nor is the ticket
/// already shown outside the selection, which only pauses this work until the ticket is back. It is the newest input
/// revision, a subtask's parent revision is confirmed, and it is ready with the very analysis the change was made under.
/// So a split parent, a request that waits for a decision, an answer or a parent-revision confirmation, and a request
/// analysed again get none of it. A person's own merge is never blocked by it.
///
/// With `draft`, the change is to be published as a draft for manual review, which a request that waits for analysis or
/// decision confirmation under that very analysis still stands behind (see [`delivered_under_current_analysis`]). Work
/// without a request has nothing to stop it. The stops are in the order [`PullWorkStop`] lists them.
pub async fn pull_work_stops(
    ctx: &Ctx,
    store: &dyn StateStore,
    tickets: &dyn TicketWaits,
    delivered: &Run,
    draft: bool,
) -> Result<Vec<PullWorkStop>> {
    let Some(request_id) = delivered.request_id.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(Vec::new());
    };
    let request = &required::<WorkRequest>(ctx, store, request_id).await?.value;
    let mut stops = Vec::new();
    if request.state == WorkRequestState::Cancelled {
        stops.push(PullWorkStop::Cancelled);
    }
    if request.hold.get().is_some_and(|hold| hold.reason == WorkRequestHoldReason::Review) {
        stops.push(PullWorkStop::Reviewing);
    } else if tickets.waits_for_ticket(ctx, request).await? {
        stops.push(PullWorkStop::Held);
    }
    if successor_revision(ctx, store, request).await?.is_some() {
        stops.push(PullWorkStop::Superseded);
    }
    if parent_revision_unconfirmed(ctx, store, request).await? {
        stops.push(PullWorkStop::ParentUnconfirmed);
    }
    if !delivered_under_current_analysis(ctx, store, delivered, draft).await? {
        stops.push(PullWorkStop::EarlierAnalysis);
    }
    Ok(stops)
}

/// The reason shown for the target integration, CI re-run and repair Milo leaves undone for the stops: a hold alone
/// pauses the work until the ticket is back, a review after the label was taken off until it ends, and anything else no
/// longer admits the change at all.
pub fn pull_work_reason(stops: &[PullWorkStop]) -> &'static str {
    if stops.contains(&PullWorkStop::Reviewing) {
        REVIEWING_PULL_WORK
    } else if stops.iter().any(|stop| *stop != PullWorkStop::Held) {
        UNADMITTED_PULL_WORK
    } else {
        HELD_PULL_WORK
    }
}
