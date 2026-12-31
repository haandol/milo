use std::sync::Arc;

use base::{Error, Result};
use cstore::{
    Operation, OperationKind, OperationState, Profile, Project, ProjectReviewMode, Pull, PullState,
    RemotePullState, Run, RunKind, RunPullTask, RunStatus, User,
};
use ctx::Ctx;
use delivery::{Delivery, PullWorkStop, TicketWaits, head_key_prefix, pull_work_reason, pull_work_stops};
use domain::{Code, Failure, IN_FLIGHT_STATUSES, bootstrap_change};
use platform::Context;
use pull_tasks::PullTaskQueue;
use records::{Entry, listed, required, stored};
use reviewtier::review_mode;
use rules::budget::{run_budget, used};

use crate::checks::{is_behind, is_published};
use crate::marks::Undone;

/// Why Milo leaves a head to people after one of its modifying rounds crossed its isolation.
pub(crate) const ISOLATION_LEFT: &str = "수정 라운드에서 실행 격리를 벗어난 쓰기가 감지되어 이 head의 통합과 CI 수정을 사람에게 남깁니다. 수동 검토가 필요합니다.";

/// Lands Milo pull requests in apply mode: it re-runs failed required CI once per head, repairs required CI that still
/// fails in a counted round, and integrates a target that moved, directly when the changes do not overlap and through a
/// counted conflict-resolution round when they do.
///
/// Everything stays inside the request's allowance; nothing is force-pushed or overwritten. None of it happens while the
/// request does not stand behind the pull request's change (see [`pull_work_stops`]); a hold only pauses it until the
/// ticket is back.
pub struct Landing {
    pub(crate) context: Arc<Context>,
    pub(crate) delivery: Arc<Delivery>,
    pub(crate) tasks: Arc<dyn PullTaskQueue>,
    pub(crate) tickets: Arc<dyn TicketWaits>,
}

/// One landing pass: the project, its adopted profile and the administrator it acts for.
pub(crate) struct Pass<'a> {
    pub admin: &'a User,
    pub project: &'a Project,
    pub profile: &'a Profile,
}

/// What decides first whether landing may act on an open pull request's current head.
enum Gate {
    /// Landing is disabled, or the pull request is closed, a draft or a bootstrap change.
    Off,
    /// One of Milo's rounds of this kind on the head crossed its isolation.
    Crossed(RunKind),
    /// The request no longer stands behind the change.
    Stopped(Vec<PullWorkStop>),
    /// Landing may act; with the runs of the project.
    Open(Vec<Entry<Run>>),
}

impl Landing {
    /// Landing that publishes its commits through `delivery` and has its rounds admitted by `tasks`.
    pub fn new(
        context: Arc<Context>,
        delivery: Arc<Delivery>,
        tasks: Arc<dyn PullTaskQueue>,
        tickets: Arc<dyn TicketWaits>,
    ) -> Landing {
        Landing { context, delivery, tasks, tickets }
    }

    /// One landing pass over an open Milo pull request.
    ///
    /// A head on which one of Milo's modifying rounds crossed its isolation is left to people for manual review: nothing is
    /// re-run, repaired, integrated or resolved for it, also when that round's own follow-up was lost.
    pub async fn consider(&self, ctx: &Ctx, admin: &User, project: &Project, pull: &Entry<Pull>) -> Result<()> {
        let store = &*self.context.store;
        let profile = &required::<Profile>(ctx, store, &project.profile_id).await?.value;
        match self.gate(ctx, project, profile, &pull.value).await? {
            Gate::Off => return Ok(()),
            Gate::Crossed(kind) => {
                let undone = if kind == RunKind::PullLand { Undone::Integration } else { Undone::CiRepair };
                return self.mark(ctx, pull, undone, PullState::Unresolved, ISOLATION_LEFT).await;
            }
            Gate::Stopped(stops) => return self.pause(ctx, pull, profile, pull_work_reason(&stops)).await,
            Gate::Open(_) => {}
        }
        let unpaused = self.unpause(ctx, pull).await?;
        let pull = unpaused.as_ref().unwrap_or(pull);
        let pass = &Pass { admin, project, profile };
        let was_rerun = self.rerun_ci(ctx, pass, pull).await?;
        let current = &required::<Pull>(ctx, store, &pull.value.id).await?;
        let is_repairing = Box::pin(self.repair_ci(ctx, pass, current, was_rerun)).await?;
        if !is_repairing && is_behind(&pull.value.remote) {
            Box::pin(self.integrate_target(ctx, pass, pull)).await?;
        }
        Ok(())
    }

    /// Whether landing integrates the target into the open pull request itself, or is doing so.
    ///
    /// It does in apply mode under an enabled administrator, with landing on, the head behind its target being the one Milo
    /// last published, its request standing behind the change, and nothing leaving that head's integration to people or
    /// waiting: no round crossed its isolation on it, no integration commit of it was refused or stays unclear, no pass
    /// recorded why it is not integrated, and a conflict round runs or the allowance has room for one.
    ///
    /// Meanwhile tier processing spends no re-check or review on the head that is to be replaced; once this no longer holds,
    /// that head is checked and reviewed as it is.
    pub async fn integrates(&self, ctx: &Ctx, project: &Project, pull: &Pull) -> Result<bool> {
        let context = &*self.context;
        let store = &*context.store;
        let left = Undone::Integration.state_on_head(pull);
        if review_mode(project) != ProjectReviewMode::Apply
            || !is_behind(&pull.remote)
            || !is_published(pull)
            || left.is_some_and(|state| state != PullState::Paused)
        {
            return Ok(false);
        }
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?.value;
        let Gate::Open(runs) = self.gate(ctx, project, &profile, pull).await? else { return Ok(false) };
        if context.administrator(ctx, &project.id).await?.is_none() {
            return Ok(false);
        }
        // An integration commit of this head that was refused, or whose outcome is still read back, is not left to wait on:
        // the head is reviewed as it is.
        let of_head = head_key_prefix(&pull.id, &pull.remote.head_sha);
        let operations = listed::<Operation>(ctx, store, Some(&project.id)).await?;
        let is_unsettled = operations.iter().map(|entry| &entry.value).any(|operation| {
            operation.kind == OperationKind::Integrate
                && operation.target_id == pull.id
                && operation.key.starts_with(&of_head)
                && operation.state != OperationState::Confirmed
        });
        if is_unsettled {
            return Ok(false);
        }
        let mut rounds = rounds_on_head(&runs, pull);
        let is_resolving = rounds.any(|round| round.kind == RunKind::PullLand && is_active(round.status));
        Ok(is_resolving || self.has_allowance(ctx, pull, &runs).await?)
    }

    async fn gate(&self, ctx: &Ctx, project: &Project, profile: &Profile, pull: &Pull) -> Result<Gate> {
        let store = &*self.context.store;
        let settings = profile.factory.as_ref().and_then(|factory| factory.landing.as_ref());
        let is_disabled = settings.and_then(|landing| landing.enabled) == Some(false);
        if is_disabled || !is_open(pull) || pull.remote.draft {
            return Ok(Gate::Off);
        }
        let delivered = required::<Run>(ctx, store, &pull.run_id).await?.value;
        // People land a bootstrap change, also once they took it out of draft.
        if bootstrap_change(delivered.kind, &delivered.profile.checks) {
            return Ok(Gate::Off);
        }
        let runs = listed::<Run>(ctx, store, Some(&project.id)).await?;
        if let Some(round) = rounds_on_head(&runs, pull).find(|round| crossed_isolation(round)) {
            return Ok(Gate::Crossed(round.kind));
        }
        let stops = pull_work_stops(ctx, store, &*self.tickets, &delivered, false).await?;
        Ok(if stops.is_empty() { Gate::Open(runs) } else { Gate::Stopped(stops) })
    }

    /// Whether the request that delivered the pull request has active time and rounds left for its landing, counted over
    /// the project's runs.
    pub(crate) async fn has_allowance(&self, ctx: &Ctx, pull: &Pull, runs: &[Entry<Run>]) -> Result<bool> {
        let delivered = required::<Run>(ctx, &*self.context.store, &pull.run_id).await?.value;
        let limits = run_budget(&delivered).limits;
        let used = used(runs.iter().map(|run| &run.value), &delivered, self.context.now() as f64)?;
        Ok(used.active_ms < limits.active_ms && used.rounds < limits.rounds)
    }

    /// Whether a Milo commit on the pull request, of an integration or a CI repair, started sending and still waits for its
    /// outcome; its head is then not taken for a person's (see [`Delivery::settle_commit`]).
    pub(crate) async fn has_unclear_commit(&self, ctx: &Ctx, pull: &Pull) -> Result<bool> {
        let operations = listed::<Operation>(ctx, &*self.context.store, Some(&pull.project_id)).await?;
        Ok(operations.iter().map(|entry| &entry.value).any(|operation| {
            matches!(operation.kind, OperationKind::Integrate | OperationKind::CiRepair)
                && operation.target_id == pull.id
                && match operation.state {
                    OperationState::Unknown => true,
                    OperationState::Sent => operation.transmission_started,
                    OperationState::Confirmed | OperationState::Failed => false,
                }
        }))
    }

    /// The task's pull request while it is open on the head the task was admitted for.
    pub(crate) async fn pull_on_head(&self, ctx: &Ctx, task: &RunPullTask) -> Result<Option<Entry<Pull>>> {
        let pull = stored::<Pull>(ctx, &*self.context.store, &task.pull_id).await?;
        Ok(pull.filter(|pull| is_open(&pull.value) && pull.value.remote.head_sha == task.head_sha))
    }
}

fn is_open(pull: &Pull) -> bool {
    pull.remote.state == RemotePullState::Open
}

/// Whether a run is still queued or under way.
pub(crate) fn is_active(status: RunStatus) -> bool {
    IN_FLIGHT_STATUSES.contains(&status) || status == RunStatus::AwaitingUser
}

/// Milo's CI repair and conflict-resolution rounds on the pull request's current head.
fn rounds_on_head<'a>(runs: &'a [Entry<Run>], pull: &'a Pull) -> impl Iterator<Item = &'a Run> {
    let is_on_head = |task: &RunPullTask| task.pull_id == pull.id && task.head_sha == pull.remote.head_sha;
    runs.iter().map(|run| &run.value).filter(move |run| {
        matches!(run.kind, RunKind::PullLand | RunKind::PullRepair)
            && run.pull_task.as_ref().is_some_and(is_on_head)
    })
}

/// Whether the trusted runner saw a round of the task cross an isolation boundary.
pub(crate) fn crossed_isolation(run: &Run) -> bool {
    run.attempts.iter().any(|attempt| attempt.isolation_violated == Some(true))
}

/// The public category of a failure; None for one that has none.
pub(crate) fn code_of(error: &Error) -> Option<Code> {
    error.find::<Failure>().map(|failure| failure.code)
}
