//! One session's runtime: the operations its caller controls it by.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::{Error, Result};
use cruntime::{
    CODEX_VERSION, DiscardHook, Nullable, ProbeFailure, ProbeFailureStage, RuntimeControl,
    RuntimeControlOperation as Operation, RuntimeDiscard, RuntimeError, RuntimeObservation,
    RuntimeObservationState as State, RuntimeProbe, RuntimeProbeReadiness, RuntimeStart, RuntimeStartOperation,
    TOOL_VERSION,
};
use ctx::{CancelGuard, Ctx};
use fingerprint::fingerprint;
use jsjson::JsStr;
use regex::Regex;
use rt_gateway::{Backend, Gateway, probe_model};
use rt_grants::validate_grants;
use rt_process::{RuntimeFailure, TERMINATION_GRACE, spawn_apart};
use rt_sandbox::sandbox::FailedStep;
use rt_task::Task;
use tokio::sync::{Mutex as AsyncMutex, OnceCell};

use crate::errors::{code_of, failed_step};
use crate::journal::{Journal, is_hex};
use crate::removal::Removal;
use crate::service::{Answer, Ping, Service};
use crate::slot::Slot;

/// The most time of one readiness probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a control waits for the end of the removal it asked for. A longer removal goes on, and a later control asks
/// how it ended.
const REMOVAL_ANSWER: Duration = Duration::from_secs(5);

/// The longest model name a probe can answer, in UTF-16 code units.
const MODEL_LENGTH: usize = 200;

/// The form of an AgentCore session identifier the runtime accepts.
pub(crate) static SESSION: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,255}$"));

/// What a [`Runtime`] is made of.
pub struct Options {
    /// The built image's source revision, from its sealed revision file.
    pub revision: String,
    /// The configured model; with an empty one the runtime is not ready.
    pub model: String,
    /// Runs the rounds, probes the isolation and removes cached workspaces.
    pub task: Arc<dyn Task>,
    /// Which signed object URLs a start may name.
    pub grants: rt_grants::Options,
    /// Authenticates model requests. It is probed only after the native sandbox probe; without one the model is not
    /// ready.
    pub model_backend: Option<Arc<dyn Backend>>,
    /// The session's journal; None keeps none.
    pub state_file: Option<PathBuf>,
}

/// The work runtime of one AgentCore session, which has one immutable work slot for its whole life.
pub struct Runtime {
    pub(crate) options: Options,
    /// Ends the probes and removals when the runtime closes; the job has a context of its own.
    lifecycle: Ctx,
    stop: CancelGuard,
    /// Held while a session is bound or a job starts: the session sees these one at a time.
    serial: AsyncMutex<()>,
    /// Held while the journal is written.
    writing: AsyncMutex<()>,
    /// Whether the journal could be read, once it was.
    restored: OnceLock<Result<()>>,
    state: Mutex<Session>,
}

#[derive(Default)]
struct Session {
    /// The only session the runtime serves, once it is bound to it.
    id: Option<String>,
    slot: Option<Arc<Slot>>,
    closing: bool,
    /// What the last passed probe found, a round's included.
    readiness: Option<RuntimeProbeReadiness>,
    /// The probe in flight, which concurrent probes share.
    probing: Option<Arc<OnceCell<RuntimeProbe>>>,
    /// The workspace removal in flight, or one that ended and whose caller was not told yet.
    removal: Option<Removal>,
}

impl Session {
    fn is_removing(&self) -> bool {
        self.removal.as_ref().is_some_and(Removal::is_running)
    }
}

impl Runtime {
    /// A revision or model outside the runtime contract is `invalid_input`.
    pub fn new(options: Options) -> Result<Runtime> {
        if !is_hex(&options.revision, 40) || JsStr::new(&options.model).length() > MODEL_LENGTH {
            return Err(fail(RuntimeError::InvalidInput));
        }
        let (lifecycle, stop) = Ctx::background().with_cancel();
        Ok(Runtime {
            options,
            lifecycle,
            stop,
            serial: AsyncMutex::default(),
            writing: AsyncMutex::default(),
            restored: OnceLock::new(),
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, Session> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn slot(&self) -> Option<Arc<Slot>> {
        self.state().slot.clone()
    }

    /// Whether the session's job has not settled, or a control still has to collect how a removal ended.
    pub(crate) fn is_busy(&self) -> bool {
        let state = self.state();
        state.removal.is_some() || state.slot.as_ref().is_some_and(|slot| slot.is_busy())
    }

    /// Whether the slot holds another job than `work_id` whose end is confirmed, and no removal runs.
    pub(crate) async fn is_finished_other(&self, work_id: &str) -> bool {
        let slot = {
            let state = self.state();
            state.slot.clone().filter(|_| !state.is_removing())
        };
        match slot {
            Some(slot) => slot.is_finished_other(work_id).await,
            None => false,
        }
    }

    /// Restores the session's journal once and binds the runtime to the session, its only one.
    async fn bind(&self, session_id: &str) -> Result<()> {
        self.restored.get_or_init(|| self.restore()).clone()?;
        if !SESSION.is_match(session_id) {
            return Err(fail(RuntimeError::InvalidInput));
        }
        {
            let mut state = self.state();
            match &state.id {
                Some(bound) if bound == session_id => return Ok(()),
                Some(_) => return Err(fail(RuntimeError::Conflict)),
                None => state.id = Some(session_id.to_owned()),
            }
        }
        self.persist().await
    }

    /// Reads the journal. One that cannot be read or belongs to another revision is an unknown outcome, for every later
    /// control. A job it holds is never run again.
    fn restore(&self) -> Result<()> {
        let unknown = RuntimeFailure(RuntimeError::OutcomeUnknown);
        let Some(path) = &self.options.state_file else { return Ok(()) };
        let Some(journal) = Journal::read(path).map_err(|error| unknown.caused_by(error))? else { return Ok(()) };
        let job = journal.fingerprint.zip(journal.observation);
        if job.as_ref().is_some_and(|(_, observation)| observation.revision != self.options.revision) {
            return Err(unknown.into());
        }
        let mut state = self.state();
        state.id = Some(journal.session_id);
        state.slot = job.map(|(fingerprint, observation)| Arc::new(Slot::restored(fingerprint, observation)));
        Ok(())
    }

    /// Writes the journal durably, after every write that began earlier. A runtime that serves no session yet has none.
    pub(crate) async fn persist(&self) -> Result<()> {
        let Some(path) = self.options.state_file.clone() else { return Ok(()) };
        let _writing = self.writing.lock().await;
        let journal = {
            let state = self.state();
            let Some(id) = &state.id else { return Ok(()) };
            let job = state.slot.as_ref().map(|slot| (slot.fingerprint.clone(), slot.recorded()));
            Journal::new(id.clone(), job)
        };
        tokio::task::spawn_blocking(move || journal.write(&path)).await?
    }

    /// The slot when it holds exactly the job and input a control names.
    fn named(&self, work_id: &str, input_digest: &str) -> Result<Arc<Slot>> {
        let slot = self.slot().ok_or_else(|| fail(RuntimeError::NotFound))?;
        if slot.is_for(work_id, input_digest) { Ok(slot) } else { Err(fail(RuntimeError::Conflict)) }
    }

    /// Binds the slot to the start. The same start again answers the slot's observation; any other conflicts. A new
    /// slot's grants are checked and its journal is written before it answers, and its work runs after: the answer comes
    /// before any object is read. A running removal refuses it.
    async fn start(self: Arc<Self>, start: RuntimeStart) -> Result<RuntimeObservation> {
        let _serial = self.serial.lock().await;
        let fingerprint = fingerprint(&start).map_err(|_| fail(RuntimeError::InvalidInput))?;
        let (slot, running) = {
            // Held until the slot is set: a runtime that closes meanwhile finds the job and cancels it.
            let mut state = self.state();
            if let Some(slot) = &state.slot {
                let is_same = slot.fingerprint == fingerprint;
                return if is_same { Ok(slot.observation()) } else { Err(fail(RuntimeError::Conflict)) };
            }
            if state.closing {
                return Err(fail(RuntimeError::NotReady));
            }
            if state.is_removing() {
                return Err(fail(RuntimeError::Conflict));
            }
            validate_grants(&start, &self.options.grants)?;
            let observation = RuntimeObservation {
                version: 1,
                session_id: state.id.clone().unwrap_or_default(),
                work_id: start.work_id.clone(),
                input_digest: start.input.sha256.clone(),
                revision: self.options.revision.clone(),
                ..RuntimeObservation::new(State::Starting)
            };
            let slot = Arc::new(Slot::new(fingerprint, observation));
            state.removal = None;
            state.slot = Some(slot.clone());
            let running = slot.running();
            (slot, running)
        };
        if let Err(error) = self.persist().await {
            slot.mark_unknown();
            return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).caused_by(error));
        }
        // The round reads and checks a document of many megabytes, and the runtime answers its controls meanwhile.
        spawn_apart(self.clone().run_round(slot.clone(), start, running));
        Ok(slot.observation())
    }

    /// Stops the job's work and waits for its end at most the termination grace; how a work that did not end by then
    /// ends is unknown.
    async fn cancel(&self, slot: &Slot) -> RuntimeObservation {
        if !slot.is_terminated() {
            slot.stop();
        }
        if tokio::time::timeout(TERMINATION_GRACE, slot.wait_ended()).await.is_err() {
            slot.give_up();
        }
        slot.observation()
    }

    /// Removes the session's cached workspace, after its `before_remove` hook, once its request ended. Work that still
    /// runs in the session refuses it; the session's finished work is untouched.
    ///
    /// A hook may run for longer than any control: while the removal runs on it is itself such work, and refuses every
    /// control that comes for it until one collects how it ended.
    async fn discard(&self, hook: Option<DiscardHook>) -> Result<RuntimeDiscard> {
        let (session_id, removal) = {
            let mut state = self.state();
            if state.closing {
                return Err(fail(RuntimeError::NotReady));
            }
            if state.slot.as_ref().is_some_and(|slot| !slot.is_terminated()) {
                return Err(fail(RuntimeError::Conflict));
            }
            let start = || Removal::start(self.options.task.clone(), self.lifecycle.clone(), hook);
            (state.id.clone().unwrap_or_default(), state.removal.get_or_insert_with(start).clone())
        };
        let ended = tokio::time::timeout(REMOVAL_ANSWER, removal.ended()).await;
        let ended = ended.map_err(|_| fail(RuntimeError::Conflict))?;
        self.state().removal.take_if(|kept| kept.is_same(&removal));
        let ended = ended?;
        Ok(RuntimeDiscard {
            version: 1,
            session_id,
            revision: self.options.revision.clone(),
            discarded: ended.discarded,
            hook: ended.hook,
        })
    }

    /// Answers whether the runtime is ready. Without a configured model, or while work or a removal runs in the session, it
    /// is not ready without a probe; once the session has a job, what the last passed probe found stands. Otherwise the task's
    /// native probe runs first, and only a ready isolation lets the model be probed. Concurrent probes share one.
    async fn probe(&self) -> Result<RuntimeProbe> {
        let probing = {
            let mut state = self.state();
            if state.closing {
                return Err(fail(RuntimeError::NotReady));
            }
            let is_ready = !self.options.model.trim().is_empty() && !state.is_removing();
            if let (true, Some(_), Some(readiness)) = (is_ready, &state.slot, &state.readiness) {
                return Ok(self.probe_answer(readiness.clone(), None));
            }
            if !is_ready || state.slot.as_ref().is_some_and(|slot| !slot.is_terminated()) {
                let not_ready = fail(RuntimeError::NotReady);
                return Ok(self.probe_answer(RuntimeProbeReadiness::default(), Some(&not_ready)));
            }
            state.probing.get_or_insert_default().clone()
        };
        // A probe that panics leaves the cell empty, and the next caller probes again.
        Ok(probing.get_or_init(|| self.run_probe()).await.clone())
    }

    async fn run_probe(&self) -> RuntimeProbe {
        let ctx = self.lifecycle.with_timeout(PROBE_TIMEOUT);
        let (readiness, checked) = match self.options.task.probe(&ctx).await {
            Ok(readiness) => {
                let checked = self.check(&ctx, &readiness).await;
                (readiness, checked)
            }
            Err(error) => (RuntimeProbeReadiness::default(), Err(error)),
        };
        let mut state = self.state();
        state.probing = None;
        if let Err(error) = checked {
            return self.probe_answer(readiness, Some(&error));
        }
        let readiness = RuntimeProbeReadiness { model_configured: true, ..readiness };
        state.readiness = Some(readiness.clone());
        self.probe_answer(readiness, None)
    }

    /// Checks what the native probe found and then the model, whose failure is named as the probe's model step.
    async fn check(&self, ctx: &Ctx, readiness: &RuntimeProbeReadiness) -> Result<()> {
        require_readiness(readiness)?;
        self.probe_model(ctx).await.map(drop).map_err(|error| {
            let code = code_of(&error).unwrap_or(RuntimeError::ToolUnavailable);
            RuntimeFailure(code).caused_by(FailedStep(ProbeFailure::new(ProbeFailureStage::Model)))
        })
    }

    fn probe_answer(&self, readiness: RuntimeProbeReadiness, failure: Option<&Error>) -> RuntimeProbe {
        RuntimeProbe {
            version: 1,
            revision: self.options.revision.clone(),
            model: self.options.model.clone(),
            readiness,
            error: failure.map(|error| code_of(error).unwrap_or(RuntimeError::ToolUnavailable)),
            failure: Nullable::or_absent(failure.and_then(failed_step)),
        }
    }

    /// Probes the model and answers the backend that serves it.
    async fn probe_model(&self, ctx: &Ctx) -> Result<&Arc<dyn Backend>> {
        let backend = self.options.model_backend.as_ref().ok_or_else(|| fail(RuntimeError::NotReady))?;
        probe_model(ctx, &**backend).await?;
        Ok(backend)
    }

    /// Starts the loopback model gateway of a round whose worker passed its native probe with this readiness, once the
    /// model passed its own.
    pub(crate) async fn open_gateway(&self, ctx: &Ctx, readiness: RuntimeProbeReadiness) -> Result<Gateway> {
        require_readiness(&readiness)?;
        if ctx.is_ended() {
            return Err(fail(RuntimeError::Cancelled));
        }
        let backend = self.probe_model(ctx).await?;
        let gateway = Gateway::start(ctx, &self.options.model, backend.clone()).await?;
        self.state().readiness = Some(RuntimeProbeReadiness { model_configured: true, ..readiness });
        Ok(gateway)
    }
}

#[async_trait]
impl Service for Runtime {
    async fn invoke(self: Arc<Self>, control: RuntimeControl, session_id: &str) -> Result<Answer> {
        if cruntime::check("runtimeControl", &jsjson::to_value(&control)?).is_err() {
            return Err(fail(RuntimeError::InvalidInput));
        }
        if control.expected_revision != self.options.revision {
            return Err(fail(RuntimeError::NotReady));
        }
        {
            let _serial = self.serial.lock().await;
            self.bind(session_id).await?;
        }
        match control.operation {
            Operation::Probe => self.probe().await.map(Answer::Probe),
            Operation::Discard => self.discard(control.hook.into_option()).await.map(Answer::Discard),
            Operation::Start => {
                let start = RuntimeStart {
                    version: control.version,
                    operation: RuntimeStartOperation::Start,
                    work_id: stated(control.work_id)?,
                    expected_revision: control.expected_revision,
                    input: stated(control.input)?,
                    output: stated(control.output)?,
                };
                self.start(start).await.map(Answer::Observation)
            }
            Operation::Status | Operation::Cancel | Operation::Stall => {
                let slot = self.named(&stated(control.work_id)?, &stated(control.input_digest)?)?;
                Ok(Answer::Observation(match control.operation {
                    Operation::Cancel => self.cancel(&slot).await,
                    Operation::Stall => stall(&slot, stated(control.quiet_ms)?),
                    _ => slot.observation(),
                }))
            }
        }
    }

    async fn ping(&self) -> Ping {
        Ping::now(self.is_busy())
    }

    async fn close(&self) {
        self.state().closing = true;
        self.stop.cancel();
        let removal = self.state().removal.clone();
        if let Some(removal) = removal {
            let _ = removal.ended().await;
        }
        if let Some(slot) = self.slot() {
            self.cancel(&slot).await;
        }
        // The journal write in progress is over once its lock is free.
        drop(self.writing.lock().await);
    }
}

/// What a control states; the contract requires it for the operations that read it.
fn stated<T>(member: Option<T>) -> Result<T> {
    member.ok_or_else(|| fail(RuntimeError::InvalidInput))
}

/// Passes the conductor step's stall order to the running model process: it stops as stalled only if it wrote nothing
/// for at least `quiet_ms` by now, and the work ends as with any stalled process.
fn stall(slot: &Slot, quiet_ms: i64) -> RuntimeObservation {
    if !slot.is_terminated() {
        slot.watch.stall(Duration::from_millis(quiet_ms.try_into().unwrap_or(0)));
    }
    slot.observation()
}

/// Accepts only a native runtime with the pinned Codex CLI, adr-writer and ontology-writer.
fn require_readiness(readiness: &RuntimeProbeReadiness) -> Result<()> {
    let is_pinned = readiness.codex.as_deref() == Some(CODEX_VERSION)
        && readiness.adr_writer.as_deref() == Some(TOOL_VERSION)
        && readiness.ontology_writer.as_deref() == Some(TOOL_VERSION);
    if readiness.runtime && is_pinned { Ok(()) } else { Err(fail(RuntimeError::ToolUnavailable)) }
}

/// The failure of the runtime with this code.
pub(crate) fn fail(code: RuntimeError) -> Error {
    RuntimeFailure(code).into()
}
