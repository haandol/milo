//! The rounds of a run's work, each admitted again: what a round begins from, its execution on the runner, and what follows
//! its answer.

use std::sync::{Arc, Mutex};

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{Baseline, Project, Run, RunKind, RunPhase, TicketSnapshot, WorkRequest, WorkRequestSource};
use ctx::Ctx;
use domain::{Code, code_of, ensure};
use jsjson::{Object, Value, obj};
use liquid::{TemplateRequest, work_instructions};
use platform::{EXCLUDED_CONTENT_REASON, source_credential};
use ports::{WorkDetached, infrastructure_failure};
use records::{Entry, put, required};
use reviewtier::{is_pull_task, is_workflow_run};
use rules::budget::{ended_active_ms, run_budget};
use runs_results::used_allowance;
use serde::Deserialize;
use store::{Redactor, atomic};

use crate::Runs;
use crate::callbacks::{Work, WorkCallbacks};
use crate::execution::Segment;
use crate::support::{InfrastructureRetry, named, replayed_request};

/// The summary of the incomplete candidate a baseline run records before its analysis.
const AWAITED_BASELINE: &str = "기준 코드의 전체 파일 목록을 확보했습니다. 분석 결과를 기다립니다.";

/// Why the analysis of a file is unknown until the baseline's result.
const AWAITED_ANALYSIS: &str = "분석 결과를 기다립니다.";

/// What a run's work does after a round.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Then {
    AnotherRound,
    End,
}

/// One round of workflow work, ready to begin.
pub(crate) struct Round<'a> {
    pub segment: &'a Arc<Segment>,
    pub project: &'a Entry<Project>,
    pub snapshot: &'a RuntimeSnapshot,
    pub run: Entry<Run>,
    /// A change run's phase; None for other work.
    pub phase: Option<RunPhase>,
    pub request: Option<Entry<WorkRequest>>,
    /// Whether the round already began in an earlier execution: it is neither admitted nor counted again.
    is_following: bool,
}

impl Round<'_> {
    /// Only a build is a round of the allowance: a plan or an evaluation uses active time but no round.
    pub(crate) fn is_build(&self) -> bool {
        self.phase == Some(RunPhase::Building)
    }

    /// The run's stage while the round runs.
    fn stage(&self) -> &'static str {
        match self.phase {
            Some(phase) if phase != RunPhase::Building => phase.as_str(),
            _ => self.run.value.kind.as_str(),
        }
    }

    /// The execution an earlier step started, which the round follows.
    fn attached(&self) -> Option<&str> {
        self.segment.step.attach.as_deref().filter(|_| self.is_following)
    }

    /// The active time and rounds the run had before the round. An infrastructure failure before the work starts gives back
    /// what the round used of them. A followed round already counted itself and began its active period when its execution
    /// started, so a lost execution gives both back as well.
    fn earlier_use(&self, now: f64) -> (f64, f64) {
        let run = &self.run.value;
        match self.attached() {
            Some(_) if self.is_build() => (run.active_ms, run.rounds - 1.0),
            Some(_) => (run.active_ms, run.rounds),
            None => (ended_active_ms(run, now), run.rounds),
        }
    }
}

impl Runs {
    /// One execution's work: the run's admission and source checks, its snapshot and readiness, and its rounds, each admitted
    /// again, until the run is no longer running or its result is not a change round.
    pub(crate) async fn execute_rounds(&self, segment: &Arc<Segment>) -> Result<()> {
        let (ctx, run_id, is_resuming) = (&segment.ctx, &*segment.run_id, segment.step.is_resuming);
        let run = self.required_run(ctx, run_id).await?;
        // A followed round's execution is already running: it is followed to its result whatever happens, and that result is
        // judged against admission and the source version before it is accepted.
        if !is_resuming {
            self.check_admission(ctx, &run, false).await?;
        }
        if is_pull_task(run.value.kind) {
            return self.execute_pull_task(segment).await;
        }
        ensure(is_workflow_run(run.value.kind), Code::InvalidInput)?;
        let project = required::<Project>(ctx, &*self.context.store, &run.value.project_id).await?;
        if !is_resuming {
            self.check_current_source(ctx, &run.value).await?;
        }
        let snapshot = self.work_snapshot(ctx, &project.value, &run.value, is_resuming).await?;
        self.check_work_ready(ctx, &run, &project.value.id, &snapshot).await?;
        if run.value.kind == RunKind::Baseline && named(&run.value.result_id).is_none() {
            self.record_awaited_baseline(ctx, &run.value, &snapshot).await?;
        }
        // The first round's source version was checked above.
        let mut then = self.next_round(segment, &project, &snapshot, true).await?;
        while then == Then::AnotherRound {
            then = self.next_round(segment, &project, &snapshot, false).await?;
        }
        Ok(())
    }

    /// Fails with `conflict` when the branch moved away from the source version the run was admitted with, and returns a ready
    /// request to confirmation against the current source first. A review judges what it was given and a benchmark replay works
    /// from its case's historical source.
    pub(crate) async fn check_current_source(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        if run.kind == RunKind::Review || run.benchmark.is_some() {
            return Ok(());
        }
        let branch_sha = &self.branch_now(ctx, run).await?;
        if *branch_sha == run.source_sha {
            return Ok(());
        }
        if let Some(request_id) = named(&run.request_id) {
            let confirming = atomic(&*self.context.store, ctx, |ctx| async move {
                self.confirm_premises(&ctx, request_id, &run.actor_id, branch_sha).await
            });
            confirming.await?;
        }
        domain::fail(Code::Conflict)
    }

    /// The run's source as its work receives it: a file whose content holds a credential of the project keeps none of it.
    async fn work_snapshot(
        &self,
        ctx: &Ctx,
        project: &Project,
        run: &Run,
        is_resuming: bool,
    ) -> Result<Arc<RuntimeSnapshot>> {
        let store = &*self.context.store;
        let credential = store.secret(ctx, &project.id, &project.connection.credential_id).await?;
        let credential = source_credential(credential);
        let read = match self.run_snapshot(ctx, project, &credential, &run.source_sha, is_resuming).await {
            Ok(read) => read,
            // A followed round keeps running whatever this read answers: a provider that does not answer now leaves it to the
            // next step, which reads again, rather than ending a run whose work is still going.
            Err(error) if is_resuming && code_of(&error) == Code::ProviderUnavailable => Err(WorkDetached)?,
            Err(error) => return Err(error),
        };
        Ok(without_credentials(&store.redactor(ctx, &project.id).await?, read))
    }

    /// Admits and executes one round. Every round is admitted again: current authority and basis, a ready request for code work
    /// that no newer input revision replaced, the admitted source version and a round left in the allowance.
    async fn next_round(
        &self,
        segment: &Arc<Segment>,
        project: &Entry<Project>,
        snapshot: &RuntimeSnapshot,
        is_first: bool,
    ) -> Result<Then> {
        let ctx = &segment.ctx;
        let run = self.required_run(ctx, &segment.run_id).await?;
        ensure(is_workflow_run(run.value.kind), Code::InvalidInput)?;
        let is_following = is_first && segment.step.is_resuming;
        // A plan, a re-plan and every build start further work, which a newer input revision of the request stops before any
        // code is written on the replaced one; an evaluation finishes the admitted build.
        if !is_following {
            self.check_admission(ctx, &run, false).await?;
            self.check_daily_tokens(ctx, &run.value).await?;
        }
        if !is_first {
            self.check_current_source(ctx, &run.value).await?;
        }
        let phase = (run.value.kind == RunKind::Change).then(|| run.value.phase.unwrap_or(RunPhase::Planning));
        // A followed execution is reached even when the work was stopped meanwhile, so that it is cancelled rather than left
        // running unwatched.
        let is_attached = is_following && segment.step.attach.is_some();
        ensure(is_attached || !segment.execution.is_aborted(), Code::Cancelled)?;
        // An improvement request's evaluation is the benchmark comparison of the definition it built: the run waits for it, as
        // for external CI, and its verdict continues the run.
        if phase == Some(RunPhase::Evaluating) && run.value.improvement.is_some() {
            let follower = self.follower().ok_or(Code::NotReady)?;
            return follower.evaluate_improvement(ctx, &run.value.id).await.map(|()| Then::End);
        }
        let request = self.request_of(ctx, &run.value).await?;
        self.execute_round(Round { segment, project, snapshot, run, phase, request, is_following }).await
    }

    /// While the installation's runs recorded its daily token cap within the window, no further plan, build or evaluation
    /// starts: the work waits with what it did for the window to fall.
    async fn check_daily_tokens(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        if !self.reaches_daily_tokens(&self.listed_runs(ctx, None).await?) {
            return Ok(());
        }
        Err(InfrastructureRetry {
            code: Code::BudgetExhausted,
            active_ms: ended_active_ms(run, self.now()),
            rounds: run.rounds,
            is_window: true,
        })?
    }

    /// The run's request; None for work of no request.
    pub(crate) async fn request_of(&self, ctx: &Ctx, run: &Run) -> Result<Option<Entry<WorkRequest>>> {
        match named(&run.request_id) {
            Some(id) => required::<WorkRequest>(ctx, &*self.context.store, id).await.map(Some),
            None => Ok(None),
        }
    }

    /// One round of the run: its phase's instructions and input, the runner's execution and the acceptance of its result.
    async fn execute_round(&self, mut round: Round<'_>) -> Result<Then> {
        let segment = round.segment;
        let ctx = &segment.ctx;
        let used = used_allowance(ctx, &self.context, &round.run.value).await?;
        let is_counted_before = round.is_following && round.is_build();
        let earlier_rounds = if is_counted_before { used.rounds - 1.0 } else { used.rounds };
        let has_round = earlier_rounds < run_budget(&round.run.value).limits.rounds;
        ensure(!round.is_build() || has_round, Code::BudgetExhausted)?;
        let (active_ms, rounds) = round.earlier_use(self.now());

        let harness = self.instructions(ctx, &round, earlier_rounds).await?;
        round.run = self.begin_round(ctx, &round).await?;
        let input = self.round_input(ctx, &round, &harness).await?;
        let callbacks = WorkCallbacks {
            segment: segment.clone(),
            stage: round.stage(),
            work: Work::Round { is_counted: round.is_build(), harness },
            parked: Mutex::default(),
        };
        let lifecycle = callbacks.lifecycle(round.attached().map(str::to_owned));
        let runner = self.context.runner.as_ref().ok_or(Code::NotReady)?;
        let answer = match runner.perform(&segment.signalled(), input, &lifecycle).await {
            Ok(answer) => answer,
            Err(failure) => match infrastructure_failure(&failure) {
                // The runner confirms the work never started: it is retried later instead of failing.
                Some(code) if !segment.execution.is_aborted() => {
                    Err(InfrastructureRetry { code, active_ms, rounds, is_window: false })?
                }
                _ => return Err(failure),
            },
        };
        self.accept_answer(&round, &self.answer_object(&answer)?).await
    }

    /// The work instructions of the round. Those from the repository's factory definition body are a strict template over the
    /// request's ticket and the attempt; an administrator's own instructions are plain text. A benchmark replay renders its
    /// case's request, as fixed for the case. A template renders before the round begins, so a template error ends the run
    /// without starting Codex or consuming a round.
    async fn instructions(&self, ctx: &Ctx, round: &Round<'_>, earlier_rounds: f64) -> Result<String> {
        let request = match &round.request {
            Some(request) => Some(TemplateRequest::from(&request.value)),
            None => {
                let replayed = replayed_request(ctx, &self.context, round.run.object()).await?;
                replayed.map(case_request).transpose()?
            }
        };
        work_instructions(&round.run.value, request, earlier_rounds, &|| self.context.now())
    }

    /// Records that the round begins: its stage, its count, and when its phase began.
    async fn begin_round(&self, ctx: &Ctx, round: &Round<'_>) -> Result<Entry<Run>> {
        let begun = self.change_run(ctx, &round.run.value.id, |current| {
            let is_new_round = round.is_build() && !round.is_following;
            let rounds = if is_new_round { current.value.rounds + 1.0 } else { current.value.rounds };
            let mut begun = current.object().clone().with("stage", round.stage()).with("rounds", rounds);
            // A change run's phase begins with its execution; one a later step follows began earlier.
            if round.phase.is_some() && round.attached().is_none() {
                begun.set("phaseSince", self.now());
            }
            Some(begun.with("updatedAt", self.now()))
        });
        begun.await?;
        let run = self.required_run(ctx, &round.run.value.id).await?;
        ensure(is_workflow_run(run.value.kind), Code::InvalidInput)?;
        Ok(run)
    }

    /// Records a baseline run's incomplete candidate before its analysis: the complete file list of its source, each file
    /// waiting for its result (or excluded, with why).
    async fn record_awaited_baseline(&self, ctx: &Ctx, run: &Run, snapshot: &RuntimeSnapshot) -> Result<()> {
        let store = &*self.context.store;
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, &run.id).await?;
            let coverage = snapshot.files.iter().map(|file| {
                let reason = file.reason.as_deref();
                let is_excluded = reason.is_some_and(|reason| !reason.is_empty());
                obj! {
                    "path" => &file.path,
                    "digest" => &file.digest,
                    "status" => if is_excluded { "excluded" } else { "unknown" },
                    "reason" => reason.unwrap_or(AWAITED_ANALYSIS),
                }
            });
            let none = || Value::Array(Vec::new());
            let mut baseline = self.context.new_entity(&run.project_id)?.object();
            baseline.extend(obj! {
                "sourceSha" => &run.source_sha,
                "adoptedSha" => Value::Null,
                "status" => "incomplete",
                "coverage" => coverage.collect::<Value>(),
                "changes" => none(),
                "conflicts" => none(),
                "summary" => AWAITED_BASELINE,
                "toolVersion" => "unknown",
                "runId" => &run.id,
                "ontologyId" => Value::Null,
                "pullId" => Value::Null,
                "adoptedBy" => Value::Null,
            });
            let baseline = put::<Baseline>(&ctx, store, baseline, 0.0).await?;
            let recorded = current.object().clone().with("resultId", baseline.value.id);
            self.put_run(&ctx, recorded, current.value.revision).await.map(drop)
        });
        recording.await
    }
}

/// The snapshot without the content of the files that hold a credential of the project.
fn without_credentials(redactor: &Redactor, mut snapshot: Arc<RuntimeSnapshot>) -> Arc<RuntimeSnapshot> {
    let holds_credential =
        |content: &Option<String>| content.as_deref().is_some_and(|content| redactor.redact(content) != content);
    let excluded = snapshot.files.iter().map(|file| holds_credential(&file.content));
    let excluded: Vec<bool> = excluded.collect();
    if excluded.contains(&true) {
        let files = &mut Arc::make_mut(&mut snapshot).files;
        for (file, _) in files.iter_mut().zip(excluded).filter(|(_, is_excluded)| *is_excluded) {
            file.content = None;
            file.reason = Some(EXCLUDED_CONTENT_REASON.to_owned());
        }
    }
    snapshot
}

/// What a work template reads of a benchmark replay's case request.
fn case_request(replayed: Object) -> Result<TemplateRequest> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CaseRequest {
        id: String,
        title: String,
        body: String,
        source: WorkRequestSource,
        created_at: f64,
        updated_at: f64,
        ticket: Option<TicketSnapshot>,
    }
    let read = jsjson::from_value(replayed.into()).map_err(|_| Code::InternalError)?;
    let CaseRequest { id, title, body, source, created_at, updated_at, ticket } = read;
    Ok(TemplateRequest { id, title, body, source, created_at, updated_at, ticket })
}
