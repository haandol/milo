//! The reviews and re-checks tier processing has admitted for the exact state of a pull request.

use base::Result;
use cstore::{Project, Pull, Run, RunKind, RunPullTask, RunStatus, User, WorkRequest};
use ctx::Ctx;
use domain::{Code, IN_FLIGHT_STATUSES};
use pull_tasks::PullTask;
use records::{Entry, listed, required};

use crate::automation::{Automation, code_of};

const CHECK_UNFINISHED: &str = "새 head의 개발 검사를 마치지 못했습니다: ";
const REVIEW_UNFINISHED: &str = "리뷰 작업을 마치지 못했습니다: ";
const BUDGET_EXHAUSTED: &str = "요청의 누적 한도가 소진되었습니다.";
const REQUEST_CANCELLED: &str = "요청이 취소되었습니다.";

/// Where the review or re-check of one exact state stands.
pub(crate) enum TaskOutcome {
    Pending,
    Done(Box<Entry<Run>>),
    /// It cannot start or finish, with why.
    Stopped(String),
}

impl Automation {
    /// The review or re-check for exactly this state of the pull request, admitted when there is none.
    ///
    /// One that its request's hold stopped did not end: it is pending while the request waits for its ticket, and the same
    /// state is reviewed or checked again once the ticket is back.
    pub(crate) async fn task(
        &self,
        ctx: &Ctx,
        actor: &User,
        project: &Project,
        pull: &Pull,
        kind: RunKind,
        fingerprint: &str,
    ) -> Result<TaskOutcome> {
        let is_for_state = |task: &RunPullTask| task.pull_id == pull.id && task.fingerprint == fingerprint;
        let runs = listed::<Run>(ctx, &*self.context.store, Some(&project.id)).await?;
        let of_state = runs
            .into_iter()
            .filter(|run| run.value.kind == kind && run.value.pull_task.as_ref().is_some_and(is_for_state));
        // The first of those created last.
        let latest = of_state
            .reduce(|latest, run| if run.value.created_at > latest.value.created_at { run } else { latest });
        if let Some(latest) = latest
            && let Some(outcome) = self.standing(ctx, latest, kind).await?
        {
            return Ok(outcome);
        }
        self.admit(ctx, actor, project, pull, kind, fingerprint).await
    }

    /// Where the latest run of the state stands; None when the state is to be reviewed or checked again.
    async fn standing(&self, ctx: &Ctx, latest: Entry<Run>, kind: RunKind) -> Result<Option<TaskOutcome>> {
        let run = &latest.value;
        if run.status == RunStatus::Completed {
            return Ok(Some(TaskOutcome::Done(Box::new(latest))));
        }
        if is_active(run.status) {
            return Ok(Some(TaskOutcome::Pending));
        }
        if run.status == RunStatus::Cancelled && run.stage == "held" {
            let is_waiting = self.waits_for_ticket(ctx, run).await?;
            return Ok(is_waiting.then_some(TaskOutcome::Pending));
        }
        let unfinished = if kind == RunKind::PullReview { REVIEW_UNFINISHED } else { CHECK_UNFINISHED };
        let why = run.reason.as_ref().unwrap_or(&run.stage);
        Ok(Some(TaskOutcome::Stopped(format!("{unfinished}{why}"))))
    }

    async fn waits_for_ticket(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        let Some(id) = run.request_id.as_deref().filter(|id| !id.is_empty()) else { return Ok(false) };
        let request = required::<WorkRequest>(ctx, &*self.context.store, id).await?.value;
        self.tickets.waits_for_ticket(ctx, &request).await
    }

    async fn admit(
        &self,
        ctx: &Ctx,
        actor: &User,
        project: &Project,
        pull: &Pull,
        kind: RunKind,
        fingerprint: &str,
    ) -> Result<TaskOutcome> {
        let task = PullTask {
            pull_id: pull.id.clone(),
            kind,
            head_sha: pull.remote.head_sha.clone(),
            base_sha: pull.remote.base_sha.clone(),
            fingerprint: fingerprint.to_owned(),
            failures: None,
        };
        let run = match self.tasks.enqueue_pull_task(ctx, actor, &project.id, task).await {
            Ok(run) => Entry::<Run>::read(run)?,
            Err(error) => {
                return match code_of(&error) {
                    Some(Code::BudgetExhausted) => Ok(TaskOutcome::Stopped(BUDGET_EXHAUSTED.to_owned())),
                    Some(Code::Cancelled) => Ok(TaskOutcome::Stopped(REQUEST_CANCELLED.to_owned())),
                    _ => Err(error),
                };
            }
        };
        let is_done = run.value.status == RunStatus::Completed;
        Ok(if is_done { TaskOutcome::Done(Box::new(run)) } else { TaskOutcome::Pending })
    }
}

/// Whether a run is still queued or under way.
fn is_active(status: RunStatus) -> bool {
    IN_FLIGHT_STATUSES.contains(&status) || status == RunStatus::AwaitingUser
}
