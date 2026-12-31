//! What becomes of the result a round's execution returned: it is accepted as its kind's candidate, preserved as evidence, or
//! refused.

use base::{Result, err};
use cruntime::RuntimeSnapshot;
use cstore::{
    BusinessVerificationVerdict, FileChange, Run, RunKind, RunPhase, RunStatus, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ModelOutputRejected, contended, ensure, fail, is_protected_path};
use jsjson::{Object, Value, obj, to_value};
use ports::WorkResult;
use pull_tasks::{StoredHook, hook_records};
use records::{Entry, put};
use review_domain::{BusinessChange, verify_business_change};
use rules::budget::{ended_active_time, run_budget};
use runs_results::{
    SCOPE_REVIEW, ordered_candidate, rate_limits_after, reported_hooks, round_usage, usage_after, used_allowance,
    verification_record,
};
use store::atomic;
use tickets::needs_ticket_review;
use work_domain::runs::round_progress;

use crate::Runs;
use crate::rounds::{Round, Then};
use crate::support::{
    INTERRUPTED_ROUND, ISOLATION_REASON, ISOLATION_ROUND, UNACCEPTED_ROUND, is_requeued, items, or_null,
};

const PRESERVED_ISOLATION: &str = "격리를 벗어난 쓰기가 감지된 라운드의 결과를 근거로만 보존했습니다.";
const PRESERVED_INTERRUPTED: &str = "중단된 실행의 부분 결과를 보존했습니다.";
const PRESERVED_UNACCEPTED: &str = "수락하지 않은 라운드의 결과를 근거로 보존했습니다.";

/// Why a counted build round is kept without being accepted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Its execution was interrupted: within the scope, its progress is where the resumed run starts.
    Interrupted,
    /// Its admission or source version no longer held when the model returned.
    Unaccepted,
}

impl Runs {
    /// A runner's work result as the JSON object the candidate results read, with the execution that produced it as its
    /// `workId`.
    pub(crate) fn answer_object(&self, answer: &WorkResult) -> Result<Object> {
        if let Some(result_object) = self.seams.get().and_then(|seams| seams.result_object.as_ref()) {
            return Ok(result_object(answer));
        }
        let Value::Object(mut result) = to_value(&answer.result)? else { return fail(Code::InternalError) };
        if !answer.work_id.is_empty() {
            result.set("workId", &answer.work_id);
        }
        Ok(result)
    }

    /// Records a round's result: preserved, refused or accepted as its kind's candidate.
    pub(crate) async fn accept_answer(&self, round: &Round<'_>, result: &Object) -> Result<Then> {
        let ctx = &round.segment.ctx;
        let run_id = &*round.segment.run_id;
        // A dispatch that reached the work resets the count of consecutive infrastructure failures.
        let reset = self.change_run(ctx, run_id, |current| {
            let is_counting = current.object().truthy("retry");
            let reset = || current.object().clone().with("retry", Value::Null).with("updatedAt", self.now());
            is_counting.then(reset)
        });
        reset.await?;
        let current = self.required_run(ctx, run_id).await?;
        let used = used_allowance(ctx, &self.context, &current.value).await?;
        let is_exhausted = used.active_ms >= run_budget(&round.run.value).limits.active_ms;
        let is_aborted = round.segment.execution.is_aborted();
        let is_interrupted = result.bool("interrupted") == Some(true);
        if is_interrupted || is_aborted || is_exhausted || current.value.cancel_requested {
            let is_kept = self.keep_stopped(round, result).await?;
            return match () {
                () if is_kept => Ok(Then::End),
                () if is_exhausted => fail(Code::BudgetExhausted),
                () if round.segment.execution.is_aborted() => fail(Code::Cancelled),
                () => fail(Code::ToolUnavailable),
            };
        }
        self.ensure_acceptable(round, result).await?;
        self.accept_candidate(round, result).await
    }

    /// Keeps what a stopped round leaves. Answers whether the run's outcome is recorded with it: the run then waits for a
    /// decision's confirmation or for manual review instead of ending as the stop says.
    async fn keep_stopped(&self, round: &Round<'_>, result: &Object) -> Result<bool> {
        let (ctx, run_id) = (&round.segment.ctx, &*round.segment.run_id);
        let is_violated = result.bool("isolationViolated") == Some(true);
        let kind =
            result.member("candidate").member("kind").as_js().and_then(|kind| RunKind::parse(kind.to_str()?));
        if matches!(round.phase, Some(RunPhase::Planning | RunPhase::Evaluating)) {
            // A plan or an evaluation that crossed its isolation stops the run for manual review; otherwise an interrupted plan
            // or evaluation leaves nothing to keep, as the build it follows is the checkpoint.
            if is_violated && self.stop_phase(ctx, run_id, result).await? {
                round.segment.refuse_publication();
                return Ok(true);
            }
            // Its tokens were spent all the same.
            self.count_phase_usage(ctx, run_id, result).await?;
            return Ok(false);
        }
        match kind {
            // A round that crossed its isolation is never delivered, not even as a draft. A partial round that widened the
            // scope waits for decision confirmation instead of failing; one that crossed its isolation stops for manual
            // review.
            Some(RunKind::Change) => {
                if is_violated {
                    round.segment.refuse_publication();
                }
                self.preserve_round(round, result, Kept::Interrupted).await
            }
            Some(RunKind::Baseline | RunKind::Ontology | RunKind::Review) => {
                let candidate = candidate_of(result).ok_or_else(malformed_candidate)?;
                self.candidates.accept(ctx, run_id, &candidate, result, round.snapshot, true).await?;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// Checks that a complete round's admission still holds and, for a change, its source version; otherwise the changes and
    /// checks of a build stay on the run as evidence and the work stops. A plan or an evaluation has none of its own.
    async fn ensure_acceptable(&self, round: &Round<'_>, result: &Object) -> Result<()> {
        let (ctx, run_id) = (&round.segment.ctx, &*round.segment.run_id);
        ensure(!round.segment.execution.is_aborted(), Code::Cancelled)?;
        let checked = async {
            let run = self.required_run(ctx, run_id).await?;
            self.check_admission(ctx, &run, true).await?;
            if round.phase.is_none() {
                return Ok(());
            }
            let run = self.required_run(ctx, run_id).await?;
            self.check_current_source(ctx, &run.value).await
        };
        let Err(refusal) = checked.await else { return Ok(()) };
        if round.phase.is_some() && !contended(&refusal) {
            if round.is_build() {
                self.preserve_round(round, result, Kept::Unaccepted).await?;
            }
            round.segment.refuse_publication();
        }
        Err(refusal)
    }

    /// Accepts the complete round's candidate, and answers whether another round follows.
    async fn accept_candidate(&self, round: &Round<'_>, result: &Object) -> Result<Then> {
        let (ctx, run_id) = (&round.segment.ctx, &*round.segment.run_id);
        let Some(candidate) = candidate_of(result) else {
            // A ticket request's analysis is its ticket's review: an answer that does not read as one is a malformed model
            // answer, never a verdict, and is tried again within the request's limits.
            if round.run.value.kind == RunKind::Analysis
                && let Some(request) = self.request_of(ctx, &round.run.value).await?
                && needs_ticket_review(&self.context, &request.value)
            {
                Err(ModelOutputRejected::default())?
            }
            return Err(malformed_candidate());
        };
        let kind = round.run.value.kind;
        ensure(candidate.string("kind").is_some_and(|named| named == kind.as_str()), Code::InvalidInput)?;
        match round.phase {
            Some(RunPhase::Planning) => self.candidates.accept_plan(ctx, run_id, result).await?,
            Some(RunPhase::Evaluating) => {
                self.candidates.accept_evaluation(ctx, run_id, result, round.snapshot).await?;
            }
            _ => self.candidates.accept(ctx, run_id, &candidate, result, round.snapshot, false).await?,
        }
        round.segment.trace_reported(ctx).await;
        let run = self.required_run(ctx, run_id).await?.value;
        let continues = kind == RunKind::Change && run.status == RunStatus::Running;
        Ok(if continues { Then::AnotherRound } else { Then::End })
    }

    /// Adds the tokens of a plan or evaluation that ended without a result to its run, with the round's rate-limit windows; a
    /// run requeued meanwhile, or a result without usage, changes nothing.
    async fn count_phase_usage(&self, ctx: &Ctx, run_id: &str, result: &Object) -> Result<()> {
        let counted = self.change_run(ctx, run_id, |current| {
            let is_counted =
                current.value.kind == RunKind::Change && !is_requeued(&current.value) && result.truthy("usage");
            let counted =
                || with_phase_usage(current, current.object().clone(), result).with("updatedAt", self.now());
            is_counted.then(counted)
        });
        counted.await.map(drop)
    }

    /// Stops a change run whose plan or evaluation crossed its isolation for manual review: nothing of that phase becomes the
    /// run's, its tokens stay counted and the build it follows stays the checkpoint; the audit records `run.phase_stopped`.
    /// False when the work was requeued, or cancelled meanwhile (it then ends as cancelled).
    async fn stop_phase(&self, ctx: &Ctx, run_id: &str, result: &Object) -> Result<bool> {
        let store = &*self.context.store;
        let stopping = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            if run.kind != RunKind::Change || is_requeued(run) {
                return Ok(false);
            }
            let request = self.request_of(&ctx, run).await?;
            if !is_live(run, request.as_ref()) {
                return Ok(false);
            }
            let now = self.now();
            let stopped = ended_active_time(current.object().clone(), run, now);
            let stopped = with_phase_usage(&current, stopped, result);
            self.put_run(&ctx, stopped_for_isolation(stopped).with("updatedAt", now), run.revision).await?;
            store.audit(&ctx, &run.project_id, &run.actor_id, "run.phase_stopped", run_id, self.context.now())?;
            Ok(true)
        });
        stopping.await
    }

    /// Keeps a counted build round that is not accepted as the run's result: an interrupted execution, or one whose admission
    /// or source version no longer held when the model returned. Its changes and actual checks stay on the run and its attempts
    /// with a verification that remains unconfirmed, so the round does not vanish from the history.
    ///
    /// A round that changed files outside the reviewed scope, touched protected paths without an approved decision, or claimed
    /// that it needs a contract outside the scope keeps its changes on the attempt and returns a ready request to decision
    /// confirmation, as an accepted round would. Such an interrupted round that was not cancelled leaves the run waiting for that
    /// confirmation in `scope_review`, with its active time recorded; the answer says whether it does.
    ///
    /// A round whose runner saw it cross an isolation boundary is evidence only: the run keeps the changes, checks and
    /// checkpoint it had, the attempt keeps the round's changes, and a run that was not cancelled stops in
    /// `isolation_violation` for manual review (answered true). A result whose candidate is not a change round, and a run
    /// requeued meanwhile, keep nothing (false). The audit records `run.round_recorded`.
    async fn preserve_round(&self, round: &Round<'_>, result: &Object, kept: Kept) -> Result<bool> {
        let (ctx, run_id, store) = (&round.segment.ctx, &*round.segment.run_id, &*self.context.store);
        let candidate =
            candidate_of(result).filter(|candidate| candidate.member("kind").as_js().is_some_and(is_change));
        let Some(candidate) = candidate else { return Ok(false) };
        let is_violated = result.bool("isolationViolated") == Some(true);
        let owner = self.required_run(ctx, run_id).await?.value;
        let hooks = &reported_hooks(ctx, store, &owner, result.member("hooks")).await?;
        let files: Vec<FileChange> =
            jsjson::from_value(candidate.member("changes").clone()).map_err(|_| Code::InvalidInput)?;
        let partial = &PartialRound { candidate, files, result, kept, is_violated };
        let preserving = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            if run.kind != RunKind::Change || is_requeued(run) {
                return Ok(false);
            }
            let judged = partial.judge(&current, round.snapshot);
            let request = self.request_of(&ctx, run).await?;
            let is_live = is_live(run, request.as_ref());
            let counted = used_allowance(&ctx, &self.context, run).await?.rounds;
            let mut record = partial.record(&current, &judged, counted, hooks);
            let now = self.now();
            let waits = judged.is_outside && kept == Kept::Interrupted && is_live && !is_violated;
            let stops = is_violated && is_live;
            if waits || stops {
                record = ended_active_time(record, run, now);
            }
            if waits {
                record
                    .set("status", RunStatus::AwaitingUser.as_str())
                    .set("stage", "scope_review")
                    .set("reason", SCOPE_REVIEW);
            }
            if stops {
                record = stopped_for_isolation(record);
            }
            self.put_run(&ctx, record.with("updatedAt", now), run.revision).await?;
            // What a round that crossed its isolation claims about the scope is not a basis for a decision.
            if judged.is_outside && !is_violated {
                self.return_to_decision(&ctx, request.as_ref(), now).await?;
            }
            store.audit(&ctx, &run.project_id, &run.actor_id, "run.round_recorded", run_id, self.context.now())?;
            Ok(waits || stops)
        });
        preserving.await
    }

    /// Returns a ready request to decision confirmation, inside the caller's transaction.
    async fn return_to_decision(&self, ctx: &Ctx, request: Option<&Entry<WorkRequest>>, now: f64) -> Result<()> {
        let Some(request) = request.filter(|request| request.value.state == WorkRequestState::Ready) else {
            return Ok(());
        };
        let returned = request.object().clone().with("state", WorkRequestState::NeedsDecision.as_str());
        let returned = returned.with("updatedAt", now);
        put::<WorkRequest>(ctx, &*self.context.store, returned, request.value.revision).await.map(drop)
    }
}

/// A build round that is kept without being accepted.
struct PartialRound<'a> {
    candidate: Object,
    files: Vec<FileChange>,
    result: &'a Object,
    kept: Kept,
    /// The runner saw the round cross an isolation boundary.
    is_violated: bool,
}

/// What the control service finds of a kept round.
struct Judged {
    verified: Object,
    is_outside: bool,
}

impl PartialRound<'_> {
    /// What joins the reasons of the round's verification.
    fn note(&self) -> &'static str {
        match self.kept {
            Kept::Unaccepted => UNACCEPTED_ROUND,
            Kept::Interrupted if self.is_violated => ISOLATION_ROUND,
            Kept::Interrupted => INTERRUPTED_ROUND,
        }
    }

    fn summary(&self) -> &'static str {
        match self.kept {
            _ if self.is_violated => PRESERVED_ISOLATION,
            Kept::Interrupted => PRESERVED_INTERRUPTED,
            Kept::Unaccepted => PRESERVED_UNACCEPTED,
        }
    }

    fn judge(&self, run: &Entry<Run>, snapshot: &RuntimeSnapshot) -> Judged {
        let (changes, checks) = (self.candidate.member("changes"), self.candidate.member("checks"));
        let mut verification = verify_business_change(&BusinessChange {
            analysis: run.object().member("analysisSnapshot"),
            profile: run.object().member("profile"),
            snapshot,
            changes,
            checks,
            workflow_complete: false,
            assessment: &Value::Undefined,
            probes: &Value::Undefined,
            plan_revision: None,
            accepted: false,
        });
        verification.reasons.push(self.note().to_owned());
        let is_undecided = run.value.decision_ids.is_empty();
        let is_outside = self.candidate.bool("scopeChanged") == Some(true)
            || verification.verdict == BusinessVerificationVerdict::Violated
            || self.files.iter().any(|change| is_undecided && is_protected_path(&change.path));
        Judged { verified: verification_record(&verification, checks, &Value::Null), is_outside }
    }

    /// The run's record with the round as its attempt `round`. An interrupted round in scope keeps its progress for the resumed
    /// run; anything else stays evidence.
    fn record(&self, run: &Entry<Run>, judged: &Judged, round: f64, hooks: &[StoredHook]) -> Object {
        let (result, is_violated) = (self.result, self.is_violated);
        let (changes, checks) = (self.candidate.member("changes"), self.candidate.member("checks"));
        let advances = self.kept == Kept::Interrupted && !judged.is_outside && !is_violated;
        let progress = round_progress(run.value.checkpoint.get(), &self.files, round, advances);
        let observations = match result.member("workflowObservations") {
            none if none.is_nullish() => Value::Array(Vec::new()),
            observations => observations.clone(),
        };
        let when = |condition: bool, value: &dyn Fn() -> Value| if condition { value() } else { Value::Undefined };
        let present = |key: &str| when(result.truthy(key), &|| result.member(key).clone());
        let attempt = obj! {
            "round" => round,
            "checks" => checks,
            "summary" => self.summary(),
            "workflowObservations" => &observations,
            "businessVerification" => &judged.verified,
            // Changes outside the approved scope, or of a round that crossed its isolation, stay reviewable without becoming
            // what the run delivers or where a later round starts.
            "changes" => when(judged.is_outside || is_violated, &|| changes.clone()),
            "isolationViolated" => when(is_violated, &|| true.into()),
            "hooks" => when(!hooks.is_empty(), &|| hook_records(hooks)),
            "start" => obj! {
                "round" => Value::or_null(progress.start.round),
                "digest" => progress.start.digest,
            },
            "roundPaths" => progress.round_paths,
            "workspace" => present("workspace"),
            "workId" => present("workId"),
        };
        let mut attempts = items(run.object().member("attempts")).to_vec();
        attempts.push(attempt.into());

        let mut record = run.object().clone();
        if !is_violated {
            record
                .set("changes", changes)
                .set("checks", checks)
                .set("businessVerification", &judged.verified)
                .set("workflowObservations", observations);
        }
        let checkpoint = match progress.checkpoint.filter(|_| advances) {
            Some(reached) => obj! { "round" => round, "digest" => reached.digest, "changes" => changes }.into(),
            None => or_null(run.object().member("checkpoint")),
        };
        record
            .set("checkpoint", checkpoint)
            .set("attempts", attempts)
            .set("model", result.member("model"))
            .set("toolVersion", result.member("toolVersion"))
            // The round's tokens were spent even though its result is not the run's.
            .set("usage", round_usage(run, result))
            .set("rateLimits", rate_limits_after(run, result.member("rateLimits")));
        record
    }
}

/// Whether neither the run nor its request was cancelled.
fn is_live(run: &Run, request: Option<&Entry<WorkRequest>>) -> bool {
    !run.cancel_requested && request.is_none_or(|request| request.value.state != WorkRequestState::Cancelled)
}

fn is_change(kind: &jsjson::JsStr) -> bool {
    *kind == *RunKind::Change.as_str()
}

/// The record of a run stopped for manual review because a round crossed its isolation.
fn stopped_for_isolation(record: Object) -> Object {
    record
        .with("status", RunStatus::Failed.as_str())
        .with("stage", "isolation_violation")
        .with("reason", ISOLATION_REASON)
}

/// The record with the tokens and rate-limit windows a plan or an evaluation reported.
fn with_phase_usage(run: &Entry<Run>, record: Object, result: &Object) -> Object {
    record
        .with("usage", usage_after(&run.value, result.member("usage")))
        .with("rateLimits", rate_limits_after(run, result.member("rateLimits")))
}

/// The result's candidate in the contract's member order; None when the runtime contract does not accept it.
fn candidate_of(result: &Object) -> Option<Object> {
    let candidate = result.member("candidate");
    cruntime::check("candidate", candidate).ok()?;
    candidate.as_object().map(ordered_candidate)
}

/// A candidate the contract refuses where the work needs one: no public failure, so the work ends with `internal_error`.
fn malformed_candidate() -> base::Error {
    err!("the work result's candidate does not read as a candidate")
}
