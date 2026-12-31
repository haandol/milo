//! Executions no call follows: what a restart left, what a run's steps lost sight of, and what a request's end leaves.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use base::Result;
use cruntime::{
    DiscardHook, Nullable, RuntimeControl, RuntimeControlOperation as Operation, RuntimeDiscard,
    RuntimeObservationState as ReportedState,
};
use cstore::{RuntimeExecution, RuntimeExecutionKind as ExecutionKind, RuntimeExecutionState as State};
use ctx::{Ctx, Settled};
use domain::{Code, ensure, fail};
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::{Object, obj};
use ports::{CollectedRounds, ModelCallRound, Observation, Recovery, WorkspaceOwner};

use crate::executions::{Execution, command, ensure_identity, is_closed};
use crate::failures::{live, rejection};
use crate::runner::Shared;
use crate::sessions::change_session;
use crate::transport::{POLL_TIMEOUT_MS, Reply};

/// A recovery under way, whose result every caller shares.
pub type Recovering = futures::future::Shared<BoxFuture<'static, Result<Recovery>>>;

/// Takes the recovery off once it is over, however it ended.
struct Over(Arc<Shared>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.admission().recovery = None;
    }
}

/// Hands the model calls of an output that was collected without following its execution to `collected`, as an interrupted
/// round of the execution's run. Only the first collection of an output reports it: a record already collected before
/// was reported by whoever read it then. It never changes what the call does.
fn report_collected(before: &RuntimeExecution, execution: &Execution, collected: &CollectedRounds) {
    let is_first = before.collected != Some(true) && execution.record.collected == Some(true);
    let Some(output) = execution.output.as_ref().filter(|_| is_first) else { return };
    if output.model_calls.as_ref().is_some_and(|calls| !calls.is_empty()) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            collected(ModelCallRound::of(&before.id, output, true), before.run_id.as_deref());
        }));
    }
}

/// A removal's hook as the runtime contract reads it.
fn read_hook(hook: Option<Object>) -> Result<Nullable<DiscardHook>> {
    let Some(hook) = hook else { return Ok(Nullable::Null) };
    let hook = cruntime::decode_as("discardHook", hook.to_json().as_bytes());
    Ok(Nullable::Value(hook.map_err(|_| Code::InvalidInput)?))
}

impl Shared {
    /// Recovers fixed identities after a restart by reads and exact cancellation only; it never recreates grants or
    /// resends start. A live execution in `followed` is left running for its run to follow and named in the answer;
    /// every other unfinished execution is collected, or cancelled exactly and stopped, and stays unresolved until its
    /// end is confirmed. A recovery already under way is shared, and reports to its own `collected`; it runs until it
    /// ends or the runner closes, whatever `ctx` does.
    pub async fn recover(
        self: &Arc<Self>,
        ctx: &Ctx,
        followed: HashSet<String>,
        collected: CollectedRounds,
    ) -> Result<Recovery> {
        let recovering = {
            let mut admission = self.admission();
            if admission.is_stopping {
                return Ok(Recovery::default());
            }
            let begin = || {
                let (shared, ctx) = (self.clone(), ctx.without_cancel());
                let recovery = async move {
                    let _over = Over(shared.clone());
                    shared.recover_records(&ctx, &followed, &collected).await
                };
                Settled::spawn(recovery).join().boxed().shared()
            };
            admission.recovery.get_or_insert_with(begin).clone()
        };
        recovering.await
    }

    async fn recover_records(
        &self,
        ctx: &Ctx,
        followed: &HashSet<String>,
        collected: &CollectedRounds,
    ) -> Result<Recovery> {
        let mut recovery = Recovery { terminated: true, followed: Vec::new() };
        for record in self.records.list(ctx, None).await?.iter().filter(|record| !is_closed(record)) {
            if self.is_stopping() {
                recovery.terminated = false;
                break;
            }
            if self.places.is_live(&record.id) {
                recovery.terminated = false;
            } else if followed.contains(&record.id) && self.is_followable(record) {
                // An execution its run follows keeps running; following it collects and ends it.
                recovery.followed.push(record.id.clone());
            } else if !self.settle(ctx, record, true, collected).await {
                recovery.terminated = false;
            }
        }
        Ok(recovery)
    }

    /// Whether the record is a sent modifying execution on the current target, which a later controller can follow to its
    /// result.
    fn is_followable(&self, record: &RuntimeExecution) -> bool {
        record.kind == ExecutionKind::Perform && record.state != State::Prepared && self.is_on_target(record)
    }

    /// Ends one unfinished execution nobody follows: a never-sent one is closed, a finished one's result is collected and
    /// its session stopped, anything else is cancelled exactly and stopped. True once its end is confirmed. The model
    /// calls of an output it collects go to `collected`.
    async fn settle(
        &self,
        ctx: &Ctx,
        record: &RuntimeExecution,
        stops_session: bool,
        collected: &CollectedRounds,
    ) -> bool {
        let mut execution = Execution::sent(record.clone());
        let is_ended = match self.settle_execution(ctx, record, &mut execution, stops_session).await {
            Ok(is_ended) => is_ended,
            Err(_) => {
                if !execution.is_terminated {
                    self.places.unresolve(&record.id);
                }
                execution.is_terminated
            }
        };
        report_collected(record, &execution, collected);
        is_ended
    }

    async fn settle_execution(
        &self,
        ctx: &Ctx,
        record: &RuntimeExecution,
        execution: &mut Execution,
        stops_session: bool,
    ) -> Result<bool> {
        ensure_identity(record)?;
        if record.state == State::Prepared {
            let is_closed = self.records.close_unsent(ctx, record).await?;
            if is_closed {
                self.places.end(&record.id);
            }
            return Ok(is_closed);
        }
        let grace = &self.grace(ctx);
        if self.collect(grace, execution).await? {
            if stops_session && self.is_on_target(record) {
                self.stop_session(grace, &record.session_id, &record.id).await;
            }
            return Ok(true);
        }
        if self.is_on_target(record) {
            self.end(grace, execution, stops_session).await;
        }
        if execution.is_terminated {
            self.places.end(&record.id);
        } else {
            self.places.unresolve(&record.id);
        }
        Ok(execution.is_terminated)
    }

    /// Cancels one execution of an earlier step exactly, whatever `ctx` does, and ends it as its own call would: within the
    /// termination grace, with its result collected and its session stopped. Answers whether its end is confirmed: one never
    /// sent never ran, one of a replaced target lost its session, and one a call of this process follows is that call's to
    /// end.
    pub async fn cancel(self: &Arc<Self>, ctx: &Ctx, id: String, collected: CollectedRounds) -> Result<bool> {
        let shared = self.clone();
        self.track(&ctx.without_cancel(), |ctx| async move {
            if shared.places.is_live(&id) {
                return Ok(false);
            }
            let mut found = shared.records.find(&ctx, &id).await?;
            if let Some(record) = found.as_ref().filter(|record| record.state == State::Prepared) {
                if shared.records.close_unsent(&ctx, record).await? {
                    shared.places.end(&id);
                    return Ok(true);
                }
                // Its own call marked it sent meanwhile: it is cancelled like any sent execution.
                found = shared.records.find(&ctx, &id).await?;
            }
            match found.filter(|record| !is_closed(record)) {
                Some(record) => shared.cancel_sent(&ctx, record, &collected).await,
                None => Ok(true),
            }
        })
        .await
    }

    async fn cancel_sent(&self, ctx: &Ctx, record: RuntimeExecution, collected: &CollectedRounds) -> Result<bool> {
        ensure_identity(&record)?;
        let _place = self.places.follow(&record.id);
        let (grace, mut execution) = (&self.grace(ctx), Execution::sent(record.clone()));
        let is_on_target = self.is_on_target(&record);
        if is_on_target {
            self.end(grace, &mut execution, true).await;
        } else {
            let _ = self.collect(grace, &mut execution).await;
        }
        report_collected(&record, &execution, collected);
        Ok(execution.is_terminated || !is_on_target)
    }

    /// Reads every unfinished execution of the run again by its output and exact status only; it never sends start, cancel
    /// or stop. An execution whose output is collected, whose termination the runtime reports, that was never sent, or
    /// whose session a release replaced has ended. Running when one is seen still running (or this process follows it),
    /// unknown when one cannot be read now, ended otherwise.
    pub async fn observe_run(
        self: &Arc<Self>,
        ctx: &Ctx,
        run_id: String,
        collected: CollectedRounds,
    ) -> Result<Observation> {
        if self.is_stopping() {
            return Ok(Observation::Unknown);
        }
        let shared = self.clone();
        self.track(ctx, |ctx| async move {
            let records = shared.records.list(&ctx.without_cancel(), None).await?;
            let mut answer = Observation::Ended;
            for record in &records {
                if record.run_id.as_ref() != Some(&run_id) || is_closed(record) {
                    continue;
                }
                match shared.observe_record(&ctx, record, &collected).await {
                    Ok(Observation::Ended) => {}
                    Ok(Observation::Running) => return Ok(Observation::Running),
                    Ok(Observation::Unknown) | Err(_) => answer = Observation::Unknown,
                }
            }
            Ok(answer)
        })
        .await
    }

    async fn observe_record(
        &self,
        ctx: &Ctx,
        record: &RuntimeExecution,
        collected: &CollectedRounds,
    ) -> Result<Observation> {
        if self.places.is_live(&record.id) {
            return Ok(Observation::Running);
        }
        ensure_identity(record)?;
        if record.state == State::Prepared {
            if !self.records.close_unsent(ctx, record).await? {
                // Its call marked it sent meanwhile: it may run now.
                return Ok(Observation::Running);
            }
            self.places.end(&record.id);
            return Ok(Observation::Ended);
        }
        let mut execution = Execution::sent(record.clone());
        let bounded = &ctx.with_timeout(Duration::from_millis(POLL_TIMEOUT_MS));
        if let Ok(true) = self.collect(bounded, &mut execution).await {
            report_collected(record, &execution, collected);
            return Ok(Observation::Ended);
        }
        let settled = if record.terminated { Observation::Ended } else { Observation::Unknown };
        // Only the target that ran the execution can report its status.
        if !self.is_on_target(record) {
            return Ok(settled);
        }
        if let Err(error) = self.ask(bounded, &mut execution, command(record, Operation::Status)).await {
            // A session on another revision refuses an exact status outright: the release that replaced the session ended
            // the execution with it.
            if rejection(&error) != Some(Code::NotReady) {
                return Ok(settled);
            }
            self.records.save(ctx, record, obj! { "state" => "finished", "terminated" => true }).await?;
            self.places.end(&record.id);
            return Ok(Observation::Ended);
        }
        if execution.is_terminated {
            self.places.resolve(&record.id);
            return Ok(Observation::Ended);
        }
        let state = execution.observed.map(|observed| observed.state);
        Ok(match state {
            Some(ReportedState::Running | ReportedState::Starting) => Observation::Running,
            _ => Observation::Unknown,
        })
    }

    /// Ends the executions no step follows any more: every unfinished execution started more than `older_than_ms` ago that
    /// is not in `followed`. Without a resident controller nothing else would end the execution of a run that stopped
    /// while its work kept running, and it would hold a session for good. A request's modifying rounds share one session,
    /// so a session an execution still followed uses is never stopped: ending an older execution there cancels only that
    /// execution. Nothing ends a sweep but the runner's end.
    pub async fn sweep(
        &self,
        ctx: &Ctx,
        followed: &HashSet<String>,
        older_than_ms: i64,
        collected: &CollectedRounds,
    ) -> Result<()> {
        if self.is_stopping() {
            return Ok(());
        }
        let records = self.records.list(ctx, None).await?;
        let is_followed = |id: &str| followed.contains(id) || self.places.is_live(id);
        let used: HashSet<&str> = records
            .iter()
            .filter(|record| !record.terminated && is_followed(&record.id))
            .map(|record| record.session_id.as_str())
            .collect();
        for record in &records {
            if self.is_stopping() {
                return Ok(());
            }
            let is_recent = (self.records.now)() as f64 - record.created_at < older_than_ms as f64;
            if is_closed(record) || is_followed(&record.id) || is_recent {
                continue;
            }
            let stops_session = !used.contains(record.session_id.as_str());
            self.settle(ctx, record, stops_session, collected).await;
        }
        Ok(())
    }

    /// Removes the cached workspace of a request that ended, in that request's session, after the adopted profile's removal
    /// hook; the session is stopped afterwards. It is refused while an execution of the session may still run
    /// (`conflict`), and takes a free place only, never waiting for one (`not_ready`): it is only cleanup, and a later
    /// pass tries again.
    ///
    /// The runtime bounds the removal by the hook's own time and does not hold the control until its end. A removal that
    /// still runs is `not_ready` too and keeps its session, where a later pass collects how it ended.
    pub async fn discard_workspace(
        self: &Arc<Self>,
        ctx: &Ctx,
        owner: WorkspaceOwner,
        hook: Option<Object>,
    ) -> Result<RuntimeDiscard> {
        let shared = self.clone();
        self.track(ctx, |ctx| async move {
            live(&ctx)?;
            let session = change_session(&owner.project_id, &owner.request_id);
            let records = shared.records.list(&ctx.without_cancel(), Some(&owner.project_id)).await?;
            let is_used = records.iter().any(|record| record.session_id == session && !is_closed(record));
            ensure(!is_used, Code::Conflict)?;
            let _place = shared.free_place(&ctx).await?.ok_or(Code::NotReady)?;
            let id = (shared.new_id)()?;
            let discarded = shared.discard(&ctx, &session, hook).await;
            if discarded.as_ref().is_err_and(|error| rejection(error) == Some(Code::Conflict)) {
                return fail(Code::NotReady);
            }
            shared.stop_session(&shared.grace(&ctx), &session, &id).await;
            discarded
        })
        .await
    }

    async fn discard(&self, ctx: &Ctx, session: &str, hook: Option<Object>) -> Result<RuntimeDiscard> {
        let control = RuntimeControl { hook: read_hook(hook)?, ..self.control(Operation::Discard) };
        match self.invoke(ctx, session, control).await? {
            Reply::Discard(discarded) => Ok(discarded),
            Reply::Probe(_) | Reply::Observation(_) => fail(Code::ProviderUnavailable),
        }
    }
}
