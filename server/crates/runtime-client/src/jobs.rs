//! One call's work: it starts an execution at most once, follows it to its output, and answers what that says.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use base::{Error, Result};
use bytes::Bytes;
use cruntime::{
    Kind, RuntimeCheckResult, RuntimeControl, RuntimeControlOperation as Operation, RuntimeError, RuntimeInput,
    RuntimeObservationState as ReportedState, RuntimeOutput, RuntimeProbe, RuntimeResult,
    RuntimeReviewEvidenceSessionProfileStage as RunKind, RuntimeReviewResult, RuntimeWorkResult,
    RuntimeWorkResultStalledProcess as StalledProcess,
};
use cstore::{Document, RuntimeExecution, RuntimeExecutionProcess as Process, RuntimeExecutionState as State};
use ctx::Ctx;
use domain::{Code, FACTORY_STALL_MS, contended, ensure, fail};
use jsjson::{Object, Value, obj};
use ports::{
    ClientFailure, INFRASTRUCTURE, Lifecycle, ModelCallRound, Scope, StepCallbacks, WorkDetached, WorkResult,
    contract_runtime_input,
};
use rt_grants::ObjectKind;
use rules::telemetry::AlarmMetric;

use crate::deadline::{Deadline, budget};
use crate::executions::{Execution, command, digest_of, stall_order, unanswered};
use crate::failures::{
    abortable, as_public, code_of, infrastructure, is_follow_fatal, live, public_code, rejection,
};
use crate::protocol::control_value;
use crate::runner::Shared;
use crate::sessions::{is_shared, process_of, session_for};

/// What one call asks of the runtime.
pub struct Job {
    pub kind: Kind,
    /// The runtime input of that kind, a JSON value.
    pub input: Object,
    pub scope: Scope,
    pub lifecycle: Lifecycle,
}

/// What a call's execution answered.
pub enum Answer {
    Work(WorkResult),
    Review(RuntimeReviewResult),
    Check(RuntimeCheckResult),
}

/// A call's new execution until its record exists, and what a failure of the current step means.
struct Attempt {
    id: String,
    session: String,
    /// The session was used, so it is stopped at the end.
    has_used_session: bool,
    /// The runtime's own readiness, grants or start is in progress: a failure there, before the work may have started, is
    /// an infrastructure failure the scheduler retries.
    is_infrastructure_step: bool,
    /// From the caller's admission until the start is sent: a step that ends here may have been overtaken by a later one,
    /// whose execution may already run in the session their request shares.
    is_unsent: bool,
    /// What the runtime reported before the work was admitted.
    ready: Option<RuntimeProbe>,
    execution: Option<Execution>,
}

/// What following an execution found of its output.
enum Collected {
    /// None yet: the step reads the work's status.
    Nothing,
    /// It is collected and its authority holds.
    Confirmed,
    /// It is collected, but its authority could not be read: the step reads it again.
    Unconfirmed,
}

impl Job {
    /// The allowance the input states, a code work round's in its member `work`; not a number when it states none.
    fn remaining_ms(&self) -> f64 {
        let holder = if self.kind == Kind::Perform { self.input.object("work") } else { Some(&self.input) };
        holder.and_then(|holder| holder.number("remainingMs")).unwrap_or(f64::NAN)
    }

    /// The kind of run a work input is for, empty for other work.
    fn run_kind(&self) -> String {
        let kind = self.input.member("work").member("run").member("kind").as_js();
        kind.map(|kind| kind.lossy().into_owned()).unwrap_or_default()
    }

    /// The input as it is sent, with what the execution may use now. A run the step recorded since replaces the one the
    /// input was built with.
    fn admitted(&self, allowance_ms: f64, tokens: Option<f64>, run: Option<Object>) -> Object {
        let mut input = self.input.clone();
        if self.kind != Kind::Perform {
            input.set("remainingMs", allowance_ms);
            return input;
        }
        let Some(work) = input.object_mut("work") else { return input };
        work.set("remainingMs", allowance_ms);
        if let Some(tokens) = tokens {
            work.set("remainingTokens", js::max(0.0, tokens));
        }
        let Some(run) = run else { return input };
        work.set("run", run);
        contract_runtime_input(input)
    }

    fn detach(&self) -> Option<&Ctx> {
        self.lifecycle.detach.as_ref()
    }

    /// Whether the caller's step ended.
    fn is_detached(&self) -> bool {
        self.detach().is_some_and(Ctx::is_ended)
    }

    /// Whether the step ends once a status read answered that the work runs on (see [`Lifecycle::glance`]).
    fn is_glance(&self) -> bool {
        self.lifecycle.glance && self.detach().is_some()
    }

    fn step(&self) -> Option<&dyn StepCallbacks> {
        self.lifecycle.callbacks.as_deref()
    }

    /// Hands the output's model calls to the step; one that panics never changes the answer.
    fn report(&self, round: impl FnOnce() -> ModelCallRound) {
        if let Some(step) = self.step() {
            let _ = catch_unwind(AssertUnwindSafe(|| step.model_calls(round())));
        }
    }
}

/// The runtime input as the contract reads it, with its JSON text; `invalid_input` when the contract refuses it.
fn read_input(input: &Object) -> Result<(RuntimeInput, Bytes)> {
    let body = Bytes::from(input.to_json());
    let read = cruntime::decode(&body).map_err(|_| Code::InvalidInput)?;
    Ok((read, body))
}

/// Refuses work pinned to a model or tool version the runtime no longer has (`not_ready`).
fn ensure_pinned(probe: &RuntimeProbe, input: &RuntimeInput) -> Result<()> {
    let Some(work) = input.work.as_ref().filter(|_| input.kind == Kind::Perform) else { return Ok(()) };
    let is_model_kept = work.run.model.as_ref().is_none_or(|model| *model == probe.model);
    let is_tool_kept = work.run.tool_version.is_none() || work.run.tool_version == probe.readiness.codex;
    ensure(is_model_kept && is_tool_kept, Code::NotReady)
}

/// The quiet time a pinned stall time judges by where one is needed even with the judgement of a quiet process off (0):
/// the factory rules' default.
fn stall_limit(stall_ms: f64) -> f64 {
    if stall_ms > 0.0 { stall_ms } else { FACTORY_STALL_MS.default as f64 }
}

/// Whether the record is an execution closed before its start was sent: ended without having run and without an output.
fn was_never_sent(record: &RuntimeExecution) -> bool {
    record.state == State::Finished
        && record.terminated
        && record.started_at.is_none()
        && record.active_ms == Some(0.0)
        && record.collected != Some(true)
}

/// Why a call without an answer ended: its own allowance ran out, its caller stopped, or the error.
fn primary_of(error: Error, has_expired: bool, outer: &Ctx) -> Error {
    if has_expired {
        Code::BudgetExhausted.error()
    } else if outer.is_ended() {
        Code::Cancelled.error()
    } else {
        as_public(error)
    }
}

/// The result as the contract's document of the type defines it.
fn result_as<T: Document>(result: &RuntimeResult) -> Result<T> {
    let text = jsjson::encode(result).map_err(|_| Code::Conflict)?;
    Ok(cruntime::decode(text.as_bytes()).map_err(|_| Code::Conflict)?)
}

impl Shared {
    /// Runs the call's work, or follows the execution an earlier step started for it.
    pub async fn run(self: &Arc<Self>, ctx: &Ctx, job: Job) -> Result<Answer> {
        let shared = self.clone();
        match job.lifecycle.attach.clone() {
            // The execution was sent already: a caller that stopped cancels it rather than leaving it unwatched.
            Some(id) => self.track(ctx, |outer| async move { shared.reattach(&outer, &id, &job).await }).await,
            None => {
                self.track(ctx, |outer| async move {
                    live(&outer)?;
                    shared.start(&outer, &job).await
                })
                .await
            }
        }
    }

    async fn start(&self, outer: &Ctx, job: &Job) -> Result<Answer> {
        if let Some(step) = job.lifecycle.callbacks.clone() {
            let waiting = outer.clone();
            abortable(outer, async move { step.waiting(&waiting).await }).await?;
        }
        let remaining_ms = budget(job.remaining_ms())?;
        let (input, _) = read_input(&job.input)?;
        let mut place = self.place(outer, job.detach()).await?;
        let id = (self.new_id)()?;
        place.hold(&id);
        let mut attempt = Attempt {
            session: session_for(&input, &id),
            id,
            has_used_session: false,
            is_infrastructure_step: false,
            is_unsent: false,
            ready: None,
            execution: None,
        };
        let mut limit = Deadline::new(outer);
        let ended = self.send_and_follow(&mut attempt, &mut limit, job, &input, remaining_ms).await;
        let has_expired = limit.stop();

        let error = ended.err();
        let is_detached =
            error.as_ref().is_some_and(|error| error.has::<WorkDetached>()) && !has_expired && !outer.is_ended();
        let primary = error.map(|error| primary_of(error, has_expired, outer));
        let may_have_started = attempt.execution.as_ref().is_some_and(|execution| execution.may_have_started);
        // A detached execution keeps running for the next step; only work never sent is cleaned up.
        if !is_detached || !may_have_started {
            self.clean_up(outer, &mut attempt).await;
        }
        drop(place);
        if is_detached {
            Err(WorkDetached)?;
        }
        let is_running_on = !has_expired && !outer.is_ended();
        let Some(execution) = attempt.execution.filter(|execution| execution.may_have_started) else {
            let primary = primary.unwrap_or_else(|| Code::ProviderUnavailable.error());
            let retried = public_code(&primary).filter(|code| INFRASTRUCTURE.contains(code));
            return Err(match retried {
                Some(code) if attempt.is_infrastructure_step && is_running_on => infrastructure(code),
                _ => primary,
            });
        };
        if execution.is_lost && is_running_on {
            return Err(infrastructure(Code::NotReady));
        }
        self.answer(execution, primary, job, attempt.ready.as_ref())
    }

    /// Admits, records and sends the execution, and follows it. Every step comes before the next: once the caller recorded
    /// the execution it may be sent, once the record is marked sent it is sent once, and from then on it is followed
    /// whatever the runtime answered of it, unless the runtime surely refused it.
    async fn send_and_follow(
        &self,
        attempt: &mut Attempt,
        limit: &mut Deadline,
        job: &Job,
        input: &RuntimeInput,
        remaining_ms: f64,
    ) -> Result<()> {
        let ctx = &limit.ctx.clone();
        let (id, session) = (attempt.id.clone(), attempt.session.clone());
        ensure_attached(job)?;
        self.authorize(ctx, &job.scope).await?;
        attempt.has_used_session = true;
        attempt.is_infrastructure_step = true;
        let reply = self.invoke(ctx, &session, self.control(Operation::Probe)).await?;
        self.record_probe(ctx, &reply).await;
        let ready = attempt.ready.insert(self.ready(reply)?);
        attempt.is_infrastructure_step = false;
        ensure_pinned(ready, input)?;
        live(ctx)?;
        // Once the caller recorded the execution it is sent, whenever the caller's step ends.
        ensure_attached(job)?;
        attempt.is_unsent = true;

        // The step checks its admission again and refreshes what the execution may use.
        let mut allowance_ms = remaining_ms;
        let mut run = None;
        let mut tokens = None;
        if let Some(step) = &job.lifecycle.callbacks {
            let (started, waiting, work_id) = (step.clone(), ctx.clone(), id.clone());
            let allowance = abortable(ctx, async move { started.started(&waiting, &work_id).await }).await?;
            allowance_ms = budget(allowance.remaining_ms)?;
            run = allowance.run;
            let (step, waiting) = (step.clone(), ctx.clone());
            tokens = abortable(ctx, async move { step.tokens(&waiting).await }).await?;
        }
        limit.start(allowance_ms);
        let (admitted, body) = read_input(&job.admitted(allowance_ms, tokens, run))?;
        ensure_pinned(ready, &admitted)?;
        self.authorize(ctx, &job.scope).await?;

        attempt.is_infrastructure_step = true;
        let (artifacts, waiting, work_id, sent) = (self.artifacts.clone(), ctx.clone(), id.clone(), body.clone());
        let grants = abortable(ctx, async move { artifacts.prepare(&waiting, &work_id, sent).await }).await?;
        attempt.is_infrastructure_step = false;
        let input_digest = digest_of(&body);
        ensure(
            grants.input_key == rt_grants::key(&id, ObjectKind::Input)?
                && grants.output_key == rt_grants::key(&id, ObjectKind::Output)?
                && grants.input.bytes == body.len() as i64
                && grants.input.sha256 == input_digest,
            Code::Conflict,
        )?;
        let start = RuntimeControl {
            work_id: Some(id.clone()),
            input: Some(grants.input),
            output: Some(grants.output),
            ..self.control(Operation::Start)
        };
        let is_start = cruntime::check("runtimeStart", &control_value(&start).into()).is_ok();
        ensure(is_start, Code::ProviderUnavailable)?;
        live(ctx)?;
        self.authorize(ctx, &job.scope).await?;

        let record = self.new_record(&id, &session, input, &job.scope, &input_digest)?;
        let execution = attempt.execution.insert(Execution::prepared(self.records.create(ctx, record).await?));
        live(ctx)?;
        // Only the prepared record made above, still awaited by the current step and its run, becomes sent; one settled
        // meanwhile as never started is never sent.
        execution.record = self.records.mark_sent(ctx, &execution.record, job.step()).await?;
        live(ctx)?;
        self.authorize(ctx, &job.scope).await?;
        live(ctx)?;

        execution.may_have_started = true;
        attempt.is_unsent = false;
        if let Err(error) = self.ask(ctx, execution, start).await {
            if let Some(code) = rejection(&error) {
                execution.may_have_started = false;
                attempt.is_infrastructure_step = true;
                // The session still holds an earlier task: it is not ready for this one until it is stopped.
                return if code == Code::Conflict { fail(Code::NotReady) } else { Err(error) };
            }
            // The execution may run whether or not its record can be written: it is followed all the same.
            match self.records.save(ctx, &execution.record, obj! { "state" => "unknown" }).await {
                Ok(record) => execution.record = record,
                Err(error) if contended(&error) => {}
                Err(error) => return Err(error),
            }
        }
        self.follow(ctx, execution, &job.scope, job).await
    }

    /// The record of an execution's exact job and target identity. It never holds the grants themselves.
    fn new_record(
        &self,
        id: &str,
        session: &str,
        input: &RuntimeInput,
        scope: &Scope,
        input_digest: &str,
    ) -> Result<Object> {
        let target = self.transport.target();
        let now = (self.records.now)();
        let work = input.work.as_ref().filter(|_| input.kind == Kind::Perform);
        let stall_ms = work
            .and_then(|work| work.run.execution.as_ref())
            .map_or(FACTORY_STALL_MS.default, |execution| execution.stall_ms);
        Ok(obj! {
            "id" => id,
            "projectId" => &scope.project_id,
            "actorId" => &scope.actor_id,
            "runId" => Value::or_null(scope.run_id.as_ref()),
            "revision" => 0,
            "createdAt" => now,
            "updatedAt" => now,
            "kind" => input.kind.as_str(),
            "runtimeArn" => &target.arn,
            "qualifier" => &target.qualifier,
            "imageRevision" => &target.revision,
            "sessionId" => session,
            "inputKey" => rt_grants::key(id, ObjectKind::Input)?,
            "inputDigest" => input_digest,
            "outputKey" => rt_grants::key(id, ObjectKind::Output)?,
            "stallMs" => stall_ms,
            "process" => Value::or_null(process_of(input).map(|process| process.as_str())),
            "state" => State::Prepared.as_str(),
            "terminated" => false,
            "activeMs" => Value::Null,
            "startedAt" => Value::Null,
            "completedAt" => Value::Null,
        })
    }

    /// Ends what the attempt left, within the termination grace, whatever ended the call.
    async fn clean_up(&self, outer: &Ctx, attempt: &mut Attempt) {
        let grace = &self.grace(outer);
        let stops_session = !attempt.is_unsent || !is_shared(&attempt.session);
        match &mut attempt.execution {
            Some(execution) => self.end(grace, execution, stops_session).await,
            None if attempt.has_used_session && stops_session => {
                self.stop_session(grace, &attempt.session, &attempt.id).await;
            }
            None => {}
        }
    }

    /// Follows a started execution until its canonical output is collected; it never resends start. Glancing, it ends as
    /// a detached step does once a status read answered that the work runs on.
    async fn follow(&self, ctx: &Ctx, execution: &mut Execution, scope: &Scope, job: &Job) -> Result<()> {
        // A step whose slice ended before it reached the work still reads the work once, so a result already there is
        // collected instead of being left for a step that may come just as late.
        let mut is_first = true;
        loop {
            live(ctx)?;
            if !std::mem::take(&mut is_first) {
                ensure_attached(job)?;
            }
            // Authority that could not be read is no refusal: the work keeps running and is checked again next poll.
            if !self.is_authorized(ctx, scope).await? {
                self.pause(ctx, job.detach()).await?;
                continue;
            }
            match self.follow_output(ctx, execution, scope, job.detach()).await {
                Ok(Collected::Confirmed) => return Ok(()),
                Ok(Collected::Unconfirmed) => continue,
                Ok(Collected::Nothing) => {}
                // A record lost to contention is written again by the next read, or the next step: the work goes on.
                Err(error) if contended(&error) => {
                    execution.output = None;
                    self.pause(ctx, job.detach()).await?;
                    continue;
                }
                Err(error) if is_follow_fatal(&error) => return Err(error),
                // Following again may overcome any other failure, so the status is read.
                Err(_) => {}
            }
            let runs_on = match self.read(ctx, execution).await {
                Err(error) if contended(&error) => {
                    self.pause(ctx, job.detach()).await?;
                    continue;
                }
                read => read?,
            };
            let is_unknown = execution
                .observed
                .as_ref()
                .is_some_and(|observed| observed.state == ReportedState::Unknown && !observed.terminated);
            ensure(!is_unknown, Code::OutcomeUnknown)?;
            if job.is_glance() && runs_on {
                Err(WorkDetached)?;
            }
            self.pause(ctx, job.detach()).await?;
        }
    }

    /// Collects the execution's output, when there is one, and checks its authority again.
    async fn follow_output(
        &self,
        ctx: &Ctx,
        execution: &mut Execution,
        scope: &Scope,
        detach: Option<&Ctx>,
    ) -> Result<Collected> {
        if execution.output.is_none() && !self.collect(ctx, execution).await? {
            return Ok(Collected::Nothing);
        }
        if self.is_authorized(ctx, scope).await? {
            return Ok(Collected::Confirmed);
        }
        self.pause(ctx, detach).await?;
        Ok(Collected::Unconfirmed)
    }

    /// Reads the execution's exact status once and, when the session reports its model process quiet for the pinned stall
    /// time, orders the stall. The conductor step, not the session, judges a stall; the session stops the process only if
    /// it is still that quiet, and a stall time of 0 turns the judgement off. Answers whether the work runs on with
    /// nothing for its follower to see through: the session answered that it is running and has not terminated, and no
    /// stall was ordered.
    async fn read(&self, ctx: &Ctx, execution: &mut Execution) -> Result<bool> {
        let read_at = (self.records.now)();
        let status = command(&execution.record, Operation::Status);
        let reply = self.invoke(ctx, &execution.record.session_id, status).await;
        let is_answered = reply.is_ok();
        let taken_in = match reply {
            Ok(reply) => self.observe(ctx, execution, reply).await,
            Err(error) => Err(error),
        };
        let is_read = taken_in.is_ok();
        if let Err(error) = taken_in {
            self.miss_status(ctx, execution, error, is_answered, read_at).await?;
        }
        let quiet_ms = execution.observed.as_ref().and_then(|observed| observed.quiet_ms).filter(|_| is_answered);
        let stall_ms = execution.record.stall_ms;
        if !execution.is_terminated && stall_ms > 0.0 && quiet_ms.is_some_and(|quiet| quiet as f64 >= stall_ms) {
            // The next status read judges again and handles whatever the session answers.
            let order = stall_order(&execution.record);
            let _ = self.ask(ctx, execution, order).await;
            return Ok(false);
        }
        let is_running =
            execution.observed.as_ref().is_some_and(|observed| observed.state == ReportedState::Running);
        Ok(is_read && !execution.is_terminated && is_running)
    }

    /// Records what a status read that brought no status means, or fails when the work is not followed any further.
    async fn miss_status(
        &self,
        ctx: &Ctx,
        execution: &mut Execution,
        error: Error,
        is_answered: bool,
        read_at: i64,
    ) -> Result<()> {
        // Only a session on another revision refuses an exact status outright: a release replaced the one that ran the
        // execution, which ended with it. The round is retried from the same start point.
        if rejection(&error) == Some(Code::NotReady) {
            let changes = obj! { "state" => "finished", "terminated" => true };
            execution.record = self.records.save(ctx, &execution.record, changes).await?;
            execution.is_terminated = true;
            execution.is_lost = true;
            self.places.confirm(&execution.record.id);
            return Err(infrastructure(Code::NotReady));
        }
        if contended(&error) || is_follow_fatal(&error) {
            return Err(error);
        }
        // A read that brought no status of the execution adds to the time the session left unanswered, unless this step's
        // own stop cut it short.
        let mut changes = obj! { "state" => "unknown" };
        let now = (self.records.now)();
        let span = (!is_answered && !ctx.is_ended()).then(|| unanswered(&execution.record, read_at, now));
        if let Some(span) = &span {
            changes.set("unanswered", obj! { "ms" => span.ms, "at" => span.at });
        }
        execution.record = self.records.save(ctx, &execution.record, changes).await?;
        // Reads left unanswered for the whole stall time stall the work: the step stops it, and an end it cannot confirm
        // within the grace leaves its outcome unknown.
        if span.is_some_and(|span| span.ms >= stall_limit(execution.record.stall_ms)) {
            execution.is_silent = true;
            self.alarms.record(&[(AlarmMetric::UnansweredReadStops, 1.0)], (self.records.now)() as f64);
            return fail(Code::OutcomeUnknown);
        }
        Ok(())
    }

    /// Checks a followed execution's authority again. A refusal (the actor, project, run or request no longer allows the
    /// work, or it was cancelled) fails and stops the work. A failure to read it, such as the canonical store being
    /// briefly unreachable, answers false and leaves the work running.
    async fn is_authorized(&self, ctx: &Ctx, scope: &Scope) -> Result<bool> {
        let Err(error) = self.authorize(ctx, scope).await else { return Ok(true) };
        let is_unread = matches!(public_code(&error), None | Some(Code::ProviderUnavailable));
        if is_unread && !ctx.is_ended() { Ok(false) } else { Err(error) }
    }

    /// The call's answer from its execution's end, given what ended the call before if something did. The output's model
    /// calls are reported first, whether the output answers a result or fails the call.
    fn answer(
        &self,
        execution: Execution,
        mut primary: Option<Error>,
        job: &Job,
        ready: Option<&RuntimeProbe>,
    ) -> Result<Answer> {
        let code = primary.as_ref().and_then(public_code);
        let Some(output) = &execution.output else { return Err(ClientFailure { primary: code })? };
        if output.model_calls.as_ref().is_some_and(|calls| !calls.is_empty()) {
            let is_interrupted = output.result.is_none() || output.error.is_some() || primary.is_some();
            job.report(|| ModelCallRound::of(&execution.record.id, output, is_interrupted));
        }
        if output.error == Some(RuntimeError::OutcomeUnknown) {
            Err(ClientFailure { primary: Some(code.unwrap_or(Code::OutcomeUnknown)) })?;
        }
        if code == Some(Code::OutcomeUnknown) {
            if execution.is_silent {
                return silent_stall(&execution.record, output).map(Answer::Work);
            }
            // An output whose end is known settles an unknown outcome.
            primary = None;
        }
        // Work that was stopped answers what it left.
        if let Some(error) = primary.take_if(|_| !matches!(code, Some(Code::Cancelled | Code::BudgetExhausted))) {
            return Err(error);
        }
        let Some(result) = &output.result else {
            let reported = output.error.map(code_of);
            let stopped = primary.as_ref().and(code);
            return fail(reported.or(stopped).unwrap_or(Code::ProviderUnavailable));
        };
        if job.kind == Kind::Perform {
            let is_interrupted = primary.is_some() || output.error.is_some();
            return work_result(&execution.record.id, result, &job.run_kind(), ready, is_interrupted)
                .map(Answer::Work);
        }
        if let Some(error) = primary {
            return Err(error);
        }
        if let Some(error) = output.error {
            return fail(code_of(error));
        }
        if job.kind == Kind::Assess {
            ensure(result.review.is_some(), Code::Conflict)?;
            return result_as(result).map(Answer::Review);
        }
        ensure(result.checks.is_some(), Code::Conflict)?;
        result_as(result).map(Answer::Check)
    }

    /// Follows the execution which an earlier step started for this call to the answer the original call would give; it
    /// never prepares grants or resends start. An execution that was never sent did not start, and one on a replaced
    /// runtime target lost its session without a result: both fail as infrastructure failures, so the work starts again
    /// from the same point.
    async fn reattach(&self, outer: &Ctx, id: &str, job: &Job) -> Result<Answer> {
        let reading = &outer.without_cancel();
        let mut found = self.records.find(reading, id).await?;
        if let Some(record) = &found {
            let is_this_call = record.run_id == job.scope.run_id
                && record.project_id == job.scope.project_id
                && record.kind.as_str() == job.kind.as_str();
            ensure(is_this_call && !self.places.is_live(id), Code::Conflict)?;
            if record.state == State::Prepared {
                if self.records.close_unsent(outer, record).await? {
                    self.places.confirm(id);
                    return Err(infrastructure(Code::NotReady));
                }
                // Its own call marked it sent meanwhile: it is followed like any sent execution.
                found = self.records.find(reading, id).await?;
            }
        }
        let Some(record) = found.filter(|record| record.state != State::Prepared && !was_never_sent(record)) else {
            return Err(infrastructure(Code::NotReady));
        };
        if !self.is_on_target(&record) {
            let collected = self.collect(outer, &mut Execution::sent(record.clone())).await;
            if !matches!(collected, Ok(true)) {
                return Err(infrastructure(Code::NotReady));
            }
        }
        self.follow_sent(outer, record, job).await
    }

    /// Follows a sent execution to its answer within the call's allowance. Following takes no new place: the execution
    /// already holds its session. Detached, it leaves the execution running untouched.
    async fn follow_sent(&self, outer: &Ctx, record: RuntimeExecution, job: &Job) -> Result<Answer> {
        let place = self.places.follow(&record.id);
        let scope = Scope {
            project_id: record.project_id.clone(),
            actor_id: record.actor_id.clone(),
            run_id: record.run_id.clone(),
        };
        let mut execution = Execution::sent(record);
        let mut limit = Deadline::new(outer);
        let ended = match budget(job.remaining_ms()) {
            Ok(allowance_ms) => {
                limit.start(allowance_ms);
                let ctx = limit.ctx.clone();
                self.follow(&ctx, &mut execution, &scope, job).await
            }
            Err(error) => Err(error),
        };
        let has_expired = limit.stop();
        let error = ended.err();
        let is_detached =
            error.as_ref().is_some_and(|error| error.has::<WorkDetached>()) && !has_expired && !outer.is_ended();
        if is_detached {
            Err(WorkDetached)?;
        }
        let primary = error.map(|error| primary_of(error, has_expired, outer));
        self.end(&self.grace(outer), &mut execution, true).await;
        drop(place);
        if execution.is_lost && !has_expired && !outer.is_ended() {
            return Err(infrastructure(Code::NotReady));
        }
        self.answer(execution, primary, job, None)
    }
}

/// Fails when the caller's step ended.
fn ensure_attached(job: &Job) -> Result<()> {
    if job.is_detached() { Err(WorkDetached)? } else { Ok(()) }
}

/// The result of a code work round, which must be of the run's kind and, for an execution this call started, by the model
/// and tool the runtime reported.
fn work_result(
    work_id: &str,
    result: &RuntimeResult,
    run_kind: &str,
    ready: Option<&RuntimeProbe>,
    is_interrupted: bool,
) -> Result<WorkResult> {
    let is_of_kind = result.candidate.as_ref().is_some_and(|candidate| candidate.kind.as_str() == run_kind);
    let is_by_runtime = ready.is_none_or(|ready| {
        result.model.as_ref() == Some(&ready.model)
            && result.tool_version.is_some()
            && result.tool_version == ready.readiness.codex
    });
    ensure(is_of_kind && is_by_runtime, Code::Conflict)?;
    let mut result: RuntimeWorkResult = result_as(result)?;
    if is_interrupted {
        result.interrupted = Some(true);
    }
    Ok(WorkResult { result, work_id: work_id.to_owned() })
}

/// The answer of work the step stopped because its status reads went unanswered for the stall time, once its end is
/// confirmed: a change round ends as stalled by the process its phase ran, with what it left, as a stall the step ordered
/// does; other work fails as a stalled model process of its kind does; work that left no result is an infrastructure
/// failure, retried from the same start point.
fn silent_stall(record: &RuntimeExecution, output: &RuntimeOutput) -> Result<WorkResult> {
    let Some(result) = &output.result else { return Err(infrastructure(Code::ProviderUnavailable)) };
    let is_change = result.candidate.as_ref().is_some_and(|candidate| candidate.kind == RunKind::Change);
    let Some(process) = record.process.filter(|_| is_change) else { return fail(Code::ToolUnavailable) };
    let mut result: RuntimeWorkResult = result_as(result)?;
    result.interrupted = None;
    result.usage = None;
    result.stalled = Some(true);
    result.stalled_process = Some(match process {
        Process::Planning => StalledProcess::Planning,
        Process::Modifying => StalledProcess::Modifying,
        Process::Evaluating => StalledProcess::Evaluating,
    });
    Ok(WorkResult { result, work_id: record.id.clone() })
}
