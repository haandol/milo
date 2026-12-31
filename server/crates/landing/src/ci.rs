//! Failed required CI: its single re-run and its repair.

use base::Result;
use connectors::source::CiFailure;
use cstore::{Pull, PullState, RemotePull, Role, Run, RunKind, RunStatus, User};
use ctx::Ctx;
use delivery::{RepairInput, flaky_on};
use domain::{CI_FAILURE_EXCERPT_CHARS, Code, recorded_checks_passed};
use js::prefix_utf16;
use jsjson::{Object, Value, obj};
use platform::hash;
use pull_tasks::PullTask;
use records::{Entry, listed, required};

use crate::checks::{
    allows_rerun, execution_of, failed_after_rerun, failing_required, had_rerun, has_restarted, is_behind,
    is_published,
};
use crate::landing::{ISOLATION_LEFT, Landing, Pass, code_of, crossed_isolation, is_active};
use crate::marks::{FLAKY_LEFT, Undone};
use crate::repository::Repository;

/// Why failing required CI is left to people once the request's allowance is used up.
const EXHAUSTED: &str = "요청 한도를 모두 써서 실패한 필수 CI를 사람에게 남깁니다.";
/// Why it is left to people after the work instructions of its round failed to render: the round never started and used
/// none of the request's rounds, and the same pinned template would fail again on the next pass.
const TEMPLATE_LEFT: &str = "작업 지침 템플릿 오류로 CI 수정 라운드를 시작하지 않아 사람에게 남깁니다.";
const UNCLEAR_COMMIT: &str = "Milo 커밋의 결과를 확인하고 있어 실패한 필수 CI의 수정을 기다립니다.";
const HUMAN_COMMITS: &str = "사람 커밋이 있어 실패한 필수 CI의 수정을 사람에게 남깁니다.";
const UNFINISHED: &str = "CI 수정 라운드를 마치지 못해 사람에게 남깁니다.";
const NOTHING_CHANGED: &str = "CI 수정 라운드가 바꾼 것이 없어 사람에게 남깁니다.";
const CHECKS_FAILED: &str = "CI 수정 결과가 등록 검사를 통과하지 못해 사람에게 남깁니다.";
const PUBLICATION_UNCLEAR: &str = "Milo 커밋의 결과를 확인하고 있어 다시 보내지 않습니다.";
const NOT_PUBLISHED: &str = "CI 수정 결과를 PR에 게시하지 못해 사람에게 남깁니다.";

impl Landing {
    /// Re-runs failed required CI of the current head once, where the profile allows it and the request has allowance
    /// left; without allowance the failure is left to people and nothing is re-run. Answers whether it sent the re-run.
    ///
    /// The attempt and the executions it replaces are recorded before anything is sent, so a lost answer never becomes a
    /// second re-run; the provider's answer names the checks it re-ran.
    pub(crate) async fn rerun_ci(&self, ctx: &Ctx, pass: &Pass<'_>, pull: &Entry<Pull>) -> Result<bool> {
        let (value, remote) = (&pull.value, &pull.value.remote);
        let failed = &failing_required(pass.profile, remote);
        if !allows_rerun(pass.profile) || had_rerun(value) || failed.is_empty() {
            return Ok(false);
        }
        let runs = listed::<Run>(ctx, &*self.context.store, Some(&value.project_id)).await?;
        if !self.has_allowance(ctx, value, &runs).await? {
            self.mark(ctx, pull, Undone::CiRepair, PullState::Exhausted, EXHAUSTED).await?;
            return Ok(false);
        }
        // The credential is read first, so a failed read never records a re-run that was not sent.
        let repository = &Repository::open(ctx, &self.context, pass.project).await?;
        let head = &remote.head_sha;
        let replaced: Object =
            failed.iter().map(|name| (name, Value::or_null(execution_of(remote, name)))).collect();
        let record = |rerun: Option<Vec<String>>| {
            let rerun = rerun.map(Value::from_iter);
            obj! { "headSha" => head, "names" => &**failed, "replaced" => &replaced, "rerun" => Value::or_null(rerun) }
        };
        self.record_rerun(ctx, &value.id, head, &record(None), None).await?;
        let rerun = self.send_rerun(ctx, pass, repository, remote, failed).await;
        self.record_rerun(ctx, &value.id, head, &record(rerun), Some(pass.admin)).await?;
        Ok(true)
    }

    /// Asks the provider for the re-run and answers the checks it re-ran.
    ///
    /// A refused request re-ran only what a read shows running again. An unclear one stays unclear (None) until a read
    /// shows every check restarted, or a later pass still shows the replaced executions.
    async fn send_rerun(
        &self,
        ctx: &Ctx,
        pass: &Pass<'_>,
        repository: &Repository<'_>,
        remote: &RemotePull,
        failed: &[String],
    ) -> Option<Vec<String>> {
        let Repository { source, project, credential } = repository;
        let authority = |ctx: Ctx| async move {
            self.context.project(&ctx, &pass.admin.id, &project.id, Role::Contributor).await.map(drop)
        };
        let sent = source.rerun_checks(ctx, &project.connection, credential, remote, failed, &authority).await;
        let error = match sent {
            Ok(answered) => return Some(failed.iter().filter(|name| answered.contains(name)).cloned().collect()),
            Err(error) => error,
        };
        let read = source.pull(ctx, (&project.connection).into(), credential, &remote.remote_id).await.ok();
        let shown = read.filter(|read| read.head_sha == remote.head_sha).map(|read| {
            let is_restarted = |name: &&String| has_restarted(&read, name, execution_of(remote, name));
            failed.iter().filter(is_restarted).cloned().collect::<Vec<_>>()
        });
        let is_refused = code_of(&error).is_some_and(|code| code != Code::OutcomeUnknown);
        if is_refused { Some(shown.unwrap_or_default()) } else { shown.filter(|shown| shown.len() == failed.len()) }
    }

    /// Opens one CI repair round for the current head once every failing required CI is ready for it: it still fails after
    /// the single re-run (`was_rerun`: this pass sent it), or the profile cannot or the provider did not re-run it. Answers
    /// whether a repair is open, so the pull request is not integrated meanwhile.
    ///
    /// A check flaky on the head (see [`flaky_on`]) is neither a reason for the round nor its input; while every failing
    /// check is flaky the failure is left to people. One head and failure open one round. A round that ended without a
    /// result leaves the failure to people, and a finished round whose follow-up was lost is published by the next pass.
    pub(crate) async fn repair_ci(
        &self,
        ctx: &Ctx,
        pass: &Pass<'_>,
        pull: &Entry<Pull>,
        was_rerun: bool,
    ) -> Result<bool> {
        let value = &pull.value;
        let head = &value.remote.head_sha;
        let mut failed = failing_required(pass.profile, &value.remote);
        let is_failing = !failed.is_empty();
        let flaky = flaky_on(value, head);
        failed.retain(|name| !flaky.contains(name));
        if is_failing && failed.is_empty() {
            self.mark(ctx, pull, Undone::CiRepair, PullState::Unresolved, FLAKY_LEFT).await?;
            return Ok(false);
        }
        self.unmark_flaky(ctx, pull).await?;
        let is_ready = |name: &String| !allows_rerun(pass.profile) || failed_after_rerun(value, name, was_rerun);
        // A pull request behind its target is integrated first; its new head then gets its own CI.
        if !is_failing || !failed.iter().all(is_ready) || is_behind(&value.remote) {
            return Ok(false);
        }

        let runs = listed::<Run>(ctx, &*self.context.store, Some(&pass.project.id)).await?;
        let rounds = || runs.iter().map(|run| &run.value).filter(|run| is_repair_of(run, &value.id));
        if rounds().any(|round| is_active(round.status)) {
            return Ok(true);
        }
        if !is_published(value) {
            // A person's commit after Milo's last publication is theirs: Milo neither repairs that head nor counts a round it
            // could never publish.
            let (state, reason) = if self.has_unclear_commit(ctx, value).await? {
                (PullState::OutcomeUnknown, UNCLEAR_COMMIT)
            } else {
                (PullState::HumanCommits, HUMAN_COMMITS)
            };
            self.mark(ctx, pull, Undone::CiRepair, state, reason).await?;
            return Ok(false);
        }
        // The head's round is followed again, never opened twice: one that ended without a result stays with people, and a
        // finished one whose follow-up was lost (a lost end hook, a restart) is published now, at most once, since its
        // publication is receipted per head. A round its request's hold stopped did not end the head's repair: once the ticket
        // is back the head gets its round again, and a finished round left unpublished while its request paused it is published
        // now.
        let on_head = rounds().filter(|round| {
            round.stage != "held" && round.pull_task.as_ref().is_some_and(|task| task.head_sha == *head)
        });
        if let Some(latest) = on_head.max_by(|a, b| a.created_at.total_cmp(&b.created_at)) {
            if Undone::CiRepair.state_on_head(value).is_none() {
                self.repaired(ctx, pass.admin, latest).await?;
            }
            return Ok(false);
        }
        if !self.has_allowance(ctx, value, &runs).await? {
            self.mark(ctx, pull, Undone::CiRepair, PullState::Exhausted, EXHAUSTED).await?;
            return Ok(false);
        }
        self.open_repair_round(ctx, pass, pull, &failed).await
    }

    /// Asks for the repair round of the head, and answers whether it was admitted.
    ///
    /// The round starts from the verified head, receives each failing required CI with the provider's redacted, bounded
    /// failure text, and counts as a round of the request. An admission that was refused opened no round and is tried again
    /// on the next pass, unless the allowance is used up.
    async fn open_repair_round(
        &self,
        ctx: &Ctx,
        pass: &Pass<'_>,
        pull: &Entry<Pull>,
        failed: &[String],
    ) -> Result<bool> {
        let (value, head) = (&pull.value, &pull.value.remote.head_sha);
        let print = hash(obj! { "repair" => &value.id, "head" => head, "failed" => failed });
        let task = PullTask {
            pull_id: value.id.clone(),
            kind: RunKind::PullRepair,
            head_sha: head.clone(),
            base_sha: head.clone(),
            fingerprint: print,
            failures: Some(self.failures(ctx, pass, &value.remote, failed).await?),
        };
        match self.tasks.enqueue_pull_task(ctx, pass.admin, &pass.project.id, task).await {
            Ok(_) => self.record_repair_head(ctx, &value.id, head).await.map(|()| true),
            // A refused admission wrote nothing; only a used-up allowance ends it, every other refusal is retried.
            Err(error) if code_of(&error) == Some(Code::BudgetExhausted) => {
                self.mark(ctx, pull, Undone::CiRepair, PullState::Exhausted, EXHAUSTED).await?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// The failed checks as a repair round's task records them, each with what the provider says about its failure.
    async fn failures(
        &self,
        ctx: &Ctx,
        pass: &Pass<'_>,
        remote: &RemotePull,
        failed: &[String],
    ) -> Result<Vec<Value>> {
        let Repository { source, project, credential } =
            &Repository::open(ctx, &self.context, pass.project).await?;
        // Without the provider's text the repair still gets the failing names and their result.
        let reported = source.ci_failures(ctx, &project.connection, credential, remote, failed).await;
        let reported = reported.unwrap_or_default();
        let mut failures = Vec::with_capacity(failed.len());
        for name in failed {
            let text = failure_text(&reported, name);
            let text =
                if text.is_empty() { text } else { self.context.store.redact(ctx, &project.id, &text).await? };
            let excerpt = Some(prefix_utf16(text, CI_FAILURE_EXCERPT_CHARS)).filter(|excerpt| !excerpt.is_empty());
            let failure = obj! { "name" => name, "status" => "failed", "excerpt" => Value::or_null(excerpt) };
            failures.push(failure.into());
        }
        Ok(failures)
    }

    /// Follows an ended CI repair round: publishes a finished one as a new commit on the head it was admitted for, while
    /// the request still stands behind the pull request's change; otherwise the result waits, paused, for a later pass.
    ///
    /// Any other round leaves the head's failure to people: one that crossed its isolation for manual review, one the
    /// request's used-up allowance stopped as exhausted, and one that ended without a result or a passing change as
    /// unresolved, naming a template error when the round never started for one. A round its request's hold stopped leaves
    /// the head to a new round once the ticket is back.
    pub async fn repaired(&self, ctx: &Ctx, admin: &User, run: &Run) -> Result<()> {
        let Some(task) = run.pull_task.as_ref().filter(|_| run.kind == RunKind::PullRepair) else { return Ok(()) };
        let Some(pull) = &self.pull_on_head(ctx, task).await? else { return Ok(()) };
        let leave = |state, reason| self.mark(ctx, pull, Undone::CiRepair, state, reason);
        if crossed_isolation(run) {
            return leave(PullState::Unresolved, ISOLATION_LEFT).await;
        }
        if run.stage == "budget_exhausted" {
            return leave(PullState::Exhausted, EXHAUSTED).await;
        }
        if run.stage == "held" || self.pause_while_stopped(ctx, pull).await? {
            return Ok(());
        }
        let unusable = if run.stage == "template_error" {
            Some(TEMPLATE_LEFT)
        } else if run.status != RunStatus::Completed {
            Some(UNFINISHED)
        } else if run.changes.is_empty() {
            Some(NOTHING_CHANGED)
        } else if !recorded_checks_passed(&run.profile.checks, &run.checks) {
            Some(CHECKS_FAILED)
        } else {
            None
        };
        if let Some(reason) = unusable {
            return leave(PullState::Unresolved, reason).await;
        }

        let Pull { project_id, id, .. } = &pull.value;
        let input = RepairInput { changes: &run.changes, round: Some(run) };
        let published = Box::pin(self.delivery.repair(ctx, admin, project_id, id, input)).await;
        let Err(error) = published else { return Ok(()) };
        // A commit whose answer was lost may be on the branch: it is read back, never published again.
        if code_of(&error) == Some(Code::OutcomeUnknown) {
            return leave(PullState::OutcomeUnknown, PUBLICATION_UNCLEAR).await;
        }
        // A stop that arrived right before sending pauses the publication instead of leaving it to people.
        let current = required::<Pull>(ctx, &*self.context.store, id).await?;
        if self.pause_while_stopped(ctx, &current).await? {
            return Ok(());
        }
        leave(PullState::Unresolved, NOT_PUBLISHED).await
    }
}

fn is_repair_of(run: &Run, pull_id: &str) -> bool {
    run.kind == RunKind::PullRepair && run.pull_task.as_ref().is_some_and(|task| task.pull_id == pull_id)
}

/// What the provider reported about the failure of the check, a line break between its texts.
fn failure_text(reported: &[CiFailure], name: &str) -> String {
    let texts = reported.iter().filter(|failure| failure.name == name).map(|failure| &*failure.text);
    texts.collect::<Vec<_>>().join("\n")
}
