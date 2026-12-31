//! The runner and what its parts share.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use artifacts::{Artifacts, Prepared};
use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use cruntime::{
    CODEX_VERSION, Kind, RuntimeCheckResult, RuntimeControl, RuntimeControlOperation as Operation, RuntimeDiscard,
    RuntimeProbe, RuntimeReviewResult, TOOL_VERSION,
};
use cstore::RuntimeExecution;
use ctx::{CancelGuard, Ctx, Settled};
use domain::{Code, ensure, fail};
use futures::future::BoxFuture;
use jsjson::{JsStr, Object, obj};
use ports::{
    CheckedReadiness, CollectedRounds, Lifecycle, Observation, Recovery, Runner, Scope, ToolReadiness,
    WorkDetached, WorkResult, WorkspaceOwner,
};
use rules::telemetry::AlarmMetrics;
use tokio_util::task::TaskTracker;

use crate::failures::{abortable, code_of, live};
use crate::jobs::{Answer, Job};
use crate::places::{Place, Places};
use crate::readiness;
use crate::records::{ExecutionStore, Records};
use crate::recovery::Recovering;
use crate::sessions::stopped_use;
use crate::transport::{PROBE_TIMEOUT_MS, Reply, TERMINATION_MS, Transport};

/// The pause between two status reads of the work a call follows.
const POLL_MS: u64 = 500;

/// The installation's concurrency when its settings name none.
const DEFAULT_CAPACITY: usize = 10;

/// The clock, in milliseconds since the epoch.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The job objects the runner prepares an execution's input in and reads its output from.
#[async_trait]
pub trait JobArtifacts: Send + Sync {
    /// Stores the input of a job and grants the runtime to read it and to write the job's output.
    async fn prepare(&self, ctx: &Ctx, work_id: &str, input: Bytes) -> Result<Prepared>;

    /// The output at the key; None while there is none.
    async fn result(&self, ctx: &Ctx, key: &str) -> Result<Option<Bytes>>;
}

#[async_trait]
impl JobArtifacts for Artifacts {
    async fn prepare(&self, ctx: &Ctx, work_id: &str, input: Bytes) -> Result<Prepared> {
        Artifacts::prepare(self, ctx, work_id, input).await
    }

    async fn result(&self, ctx: &Ctx, key: &str) -> Result<Option<Bytes>> {
        Artifacts::result(self, ctx, key).await
    }
}

/// Checks that the scope still allows its work: the actor, project, run and request. A public failure other than
/// `provider_unavailable` is a refusal; any other failure means that authority could not be read now.
pub type Authorize = Arc<dyn Fn(Ctx, Scope) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// What a runner is made with.
#[derive(Clone)]
pub struct RunnerOptions {
    pub now: Clock,
    /// How many runtime sessions may run at once: the installation's concurrency, so every admitted run can execute.
    pub capacity: usize,
    /// A new version 4 UUID, which names an execution, a probe or a removal.
    pub new_id: Arc<dyn Fn() -> Result<String> + Send + Sync>,
    /// Where work that is stopped because its status reads went unanswered is counted.
    pub alarms: AlarmMetrics,
    /// The pause between two reads.
    #[doc(hidden)]
    pub poll: Duration,
    /// How long ending an execution may take.
    #[doc(hidden)]
    pub termination: Duration,
}

impl RunnerOptions {
    /// The system clock, the default concurrency and no alarm metrics.
    pub fn new(new_id: impl Fn() -> Result<String> + Send + Sync + 'static) -> RunnerOptions {
        RunnerOptions {
            now: Arc::new(base::system_now),
            capacity: DEFAULT_CAPACITY,
            new_id: Arc::new(new_id),
            alarms: AlarmMetrics::default(),
            poll: Duration::from_millis(POLL_MS),
            termination: Duration::from_millis(TERMINATION_MS),
        }
    }
}

/// The [`Runner`] over the AgentCore Code Runtime: it starts each execution once with fixed grants, follows it by its
/// exact identity, records it in the canonical store and never guesses an outcome it cannot establish. One permit pool
/// covers every kind of work; an execution whose end is unresolved keeps its place until its end is confirmed.
///
/// Each call runs as a task of its own, so its writes and its cleanup happen even when nobody waits for its answer. Its
/// context ends it.
pub struct AgentCoreRunner(Arc<Shared>);

/// What the runner's calls share.
pub struct Shared {
    pub records: Records,
    pub artifacts: Arc<dyn JobArtifacts>,
    pub transport: Arc<dyn Transport>,
    authorize: Authorize,
    pub new_id: Arc<dyn Fn() -> Result<String> + Send + Sync>,
    pub alarms: AlarmMetrics,
    pub poll: Duration,
    pub termination: Duration,
    pub places: Arc<Places>,
    /// Ends when the runner closes, and every call with it.
    shutdown: Ctx,
    stop: CancelGuard,
    /// The calls under way.
    calls: TaskTracker,
    admission: Mutex<Admission>,
    /// The readiness this runner last recorded, so an unchanged report is not written again.
    pub recorded: Mutex<Option<CheckedReadiness>>,
}

#[derive(Default)]
pub struct Admission {
    /// The runner takes no more work.
    pub is_stopping: bool,
    /// The recovery under way, which every caller meanwhile shares.
    pub recovery: Option<Recovering>,
}

impl AgentCoreRunner {
    /// The runner of the store's execution records, the job artifacts and the transport's runtime, which checks each
    /// execution's scope with `authorize`.
    pub fn new(
        store: Arc<dyn ExecutionStore>,
        artifacts: Arc<dyn JobArtifacts>,
        transport: Arc<dyn Transport>,
        authorize: Authorize,
        options: RunnerOptions,
    ) -> AgentCoreRunner {
        let RunnerOptions { now, capacity, new_id, alarms, poll, termination } = options;
        let (shutdown, stop) = Ctx::background().with_cancel();
        AgentCoreRunner(Arc::new(Shared {
            records: Records { store, now },
            artifacts,
            transport,
            authorize,
            new_id,
            alarms,
            poll,
            termination,
            places: Places::new(capacity),
            shutdown,
            stop,
            calls: TaskTracker::new(),
            admission: Mutex::default(),
            recorded: Mutex::default(),
        }))
    }

    /// Stops admitting work, ends the calls under way, those that wait for a place included, and waits until their
    /// bounded cleanup and any recovery under way are over.
    pub async fn close(&self) {
        let shared = &self.0;
        let recovery = {
            let mut admission = shared.admission();
            admission.is_stopping = true;
            admission.recovery.clone()
        };
        shared.stop.cancel();
        shared.calls.close();
        shared.calls.wait().await;
        if let Some(recovery) = recovery {
            let _ = recovery.await;
        }
    }

    async fn run(
        &self,
        ctx: &Ctx,
        kind: Kind,
        input: Object,
        scope: Scope,
        lifecycle: &Lifecycle,
    ) -> Result<Answer> {
        self.0.run(ctx, Job { kind, input, scope, lifecycle: lifecycle.clone() }).await
    }
}

/// The scope a value names by `projectId`, `actorId` and `run`.
fn scope_of(holder: Option<&Object>, run: &str) -> Scope {
    let text = |name: &str| holder.map(|holder| holder.text(name)).unwrap_or_default();
    Scope {
        project_id: text("projectId"),
        actor_id: text("actorId"),
        run_id: holder.and_then(|holder| holder.string(run)).map(|id| id.well_formed().into_owned()),
    }
}

/// The runtime input of a review or check task and the scope the task names, which is not sent.
fn task(kind: Kind, mut task: Object) -> (Object, Scope) {
    let scope = task.delete("scope");
    let mut input = obj! { "kind" => kind.as_str() };
    input.extend(task);
    (input, scope_of(scope.as_ref().and_then(|scope| scope.as_object()), "runId"))
}

#[async_trait]
impl Runner for AgentCoreRunner {
    /// Nothing is ready when the runtime cannot be reached or is not ready. A health probe executes no repository work and
    /// takes no place, so a full work queue never blocks it; what it reports is recorded as each execution's probe is.
    async fn readiness(&self, ctx: &Ctx) -> Result<ToolReadiness> {
        Ok(self.0.probe_readiness(ctx).await.unwrap_or_default())
    }

    /// With [`Lifecycle::attach`] it follows that execution, which an earlier step started, instead of starting new work.
    async fn perform(&self, ctx: &Ctx, work: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        let run = scope_of(work.object("run"), "id");
        let scope = Scope { run_id: Some(run.run_id.unwrap_or_default()), ..run };
        let input = obj! { "kind" => Kind::Perform.as_str(), "work" => work };
        match self.run(ctx, Kind::Perform, input, scope, lifecycle).await? {
            Answer::Work(result) => Ok(result),
            Answer::Review(_) | Answer::Check(_) => fail(Code::ProviderUnavailable),
        }
    }

    /// Shares the places with code work, and its scope is checked before each transmission.
    async fn assess(&self, ctx: &Ctx, review: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult> {
        let (input, scope) = task(Kind::Assess, review);
        match self.run(ctx, Kind::Assess, input, scope, lifecycle).await? {
            Answer::Review(result) => Ok(result),
            Answer::Work(_) | Answer::Check(_) => fail(Code::ProviderUnavailable),
        }
    }

    /// The result is the runtime's own execution, never a candidate's claim.
    async fn check(&self, ctx: &Ctx, check: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult> {
        let (input, scope) = task(Kind::Check, check);
        match self.run(ctx, Kind::Check, input, scope, lifecycle).await? {
            Answer::Check(result) => Ok(result),
            Answer::Work(_) | Answer::Review(_) => fail(Code::ProviderUnavailable),
        }
    }

    async fn recover(&self, ctx: &Ctx, followed: &HashSet<String>, collected: CollectedRounds) -> Result<Recovery> {
        self.0.recover(ctx, followed.clone(), collected).await
    }

    async fn sweep(
        &self,
        ctx: &Ctx,
        followed: &HashSet<String>,
        older_than_ms: i64,
        collected: CollectedRounds,
    ) -> Result<()> {
        let (shared, ctx, followed) = (self.0.clone(), ctx.without_cancel(), followed.clone());
        let sweep = async move { shared.sweep(&ctx, &followed, older_than_ms, &collected).await };
        Settled::spawn(sweep).join().await
    }

    async fn observe(&self, ctx: &Ctx, run_id: &str, collected: CollectedRounds) -> Result<Observation> {
        self.0.observe_run(ctx, run_id.to_owned(), collected).await
    }

    async fn cancel(&self, ctx: &Ctx, work_id: &str, collected: CollectedRounds) -> Result<bool> {
        self.0.cancel(ctx, work_id.to_owned(), collected).await
    }

    async fn recorded_readiness(&self, ctx: &Ctx) -> Result<Option<CheckedReadiness>> {
        let revision = &self.0.transport.target().revision;
        readiness::recorded_readiness(ctx, &*self.0.records.store, revision).await
    }

    async fn discard_workspace(
        &self,
        ctx: &Ctx,
        owner: &WorkspaceOwner,
        hook: Option<Object>,
    ) -> Result<RuntimeDiscard> {
        self.0.discard_workspace(ctx, owner.clone(), hook).await
    }
}

impl Shared {
    pub fn admission(&self) -> MutexGuard<'_, Admission> {
        self.admission.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_stopping(&self) -> bool {
        self.admission().is_stopping
    }

    /// Runs one call as a task that closing waits for, under a context that ends with `ctx` and when the runner closes. No
    /// call begins once the runner is closing (`not_ready`).
    pub async fn track<T, F, Fut>(&self, ctx: &Ctx, call: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Ctx) -> Fut,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let counted = {
            let admission = self.admission();
            ensure(!admission.is_stopping, Code::NotReady)?;
            self.calls.token()
        };
        let call = call(ctx.linked(&self.shutdown));
        let call = async move {
            let _counted = counted;
            call.await
        };
        Settled::spawn(call).join().await
    }

    /// A place for one runtime session, waited for while the installation has none free.
    pub async fn place(&self, ctx: &Ctx, detach: Option<&Ctx>) -> Result<Place> {
        loop {
            live(ctx)?;
            if detach.is_some_and(Ctx::is_ended) {
                Err(WorkDetached)?;
            }
            if let Some(place) = self.free_place(ctx).await? {
                return Ok(place);
            }
            self.pause(ctx, detach).await?;
        }
    }

    /// A place for one runtime session when one is free now.
    pub async fn free_place(&self, ctx: &Ctx) -> Result<Option<Place>> {
        let (records, waiting) = (self.records.clone(), ctx.clone());
        let executions = abortable(ctx, async move { records.list(&waiting, None).await }).await?;
        Ok(self.places.take(&executions))
    }

    /// Waits one poll. It fails with [`WorkDetached`] when the caller's step ends first, and as cancelled when the call
    /// does.
    pub async fn pause(&self, ctx: &Ctx, detach: Option<&Ctx>) -> Result<()> {
        let waiting = detach.map_or_else(|| ctx.clone(), |detach| ctx.linked(detach));
        if waiting.sleep(self.poll).await.is_ok() {
            return Ok(());
        }
        live(ctx)?;
        Err(WorkDetached)?
    }

    /// The time to end an execution in, whatever ended the call.
    pub fn grace(&self, ctx: &Ctx) -> Ctx {
        ctx.without_cancel().with_timeout(self.termination)
    }

    pub async fn authorize(&self, ctx: &Ctx, scope: &Scope) -> Result<()> {
        abortable(ctx, (self.authorize)(ctx.clone(), scope.clone())).await
    }

    /// A control of the target's runtime that is about no execution yet.
    pub fn control(&self, operation: Operation) -> RuntimeControl {
        RuntimeControl {
            version: 1,
            expected_revision: self.transport.target().revision.clone(),
            ..RuntimeControl::new(operation)
        }
    }

    /// Sends one control. It ends when `ctx` does even if the transport does not.
    pub async fn invoke(&self, ctx: &Ctx, session: &str, control: RuntimeControl) -> Result<Reply> {
        let (transport, waiting, session) = (self.transport.clone(), ctx.clone(), session.to_owned());
        abortable(ctx, async move { transport.invoke(&waiting, &session, &control).await }).await
    }

    /// Asks for the stop of the session that `id`, an execution or another single use of it, used; a failed stop changes
    /// nothing.
    pub async fn stop_session(&self, ctx: &Ctx, session: &str, id: &str) {
        let (transport, waiting) = (self.transport.clone(), ctx.clone());
        let (session, id) = (session.to_owned(), id.to_owned());
        let stop = async move { transport.stop(&waiting, &session, stopped_use(&session, &id)).await };
        let _ = abortable(ctx, stop).await;
    }

    /// Whether the record's execution ran on the transport's runtime and image.
    pub fn is_on_target(&self, record: &RuntimeExecution) -> bool {
        let target = self.transport.target();
        record.runtime_arn == target.arn
            && record.qualifier == target.qualifier
            && record.image_revision == target.revision
    }

    /// The runtime's probe once it answers for the target's revision, without an error and with every pinned tool ready.
    pub fn ready(&self, reply: Reply) -> Result<RuntimeProbe> {
        let Reply::Probe(probe) = reply else { return fail(Code::ProviderUnavailable) };
        ensure(probe.revision == self.transport.target().revision, Code::NotReady)?;
        if let Some(error) = probe.error {
            return fail(code_of(error));
        }
        let tools = &probe.readiness;
        let is_ready = !JsStr::new(&probe.model).trim().is_empty()
            && tools.runtime
            && tools.model_configured
            && tools.codex.as_deref() == Some(CODEX_VERSION)
            && tools.adr_writer.as_deref() == Some(TOOL_VERSION)
            && tools.ontology_writer.as_deref() == Some(TOOL_VERSION);
        ensure(is_ready, Code::ToolUnavailable)?;
        Ok(probe)
    }

    /// What the runtime's probe reports about its tools.
    async fn probe_readiness(self: &Arc<Self>, ctx: &Ctx) -> Result<ToolReadiness> {
        let shared = self.clone();
        let bounded = ctx.with_timeout(Duration::from_millis(PROBE_TIMEOUT_MS));
        self.track(&bounded, |ctx| async move {
            live(&ctx)?;
            let id = (shared.new_id)()?;
            let session = format!("milo-probe-{id}");
            let probed = match shared.invoke(&ctx, &session, shared.control(Operation::Probe)).await {
                Ok(reply) => {
                    shared.record_probe(&ctx, &reply).await;
                    shared.ready(reply)
                }
                Err(error) => Err(error),
            };
            shared.stop_session(&shared.grace(&ctx), &session, &id).await;
            Ok(probed?.readiness)
        })
        .await
    }
}
