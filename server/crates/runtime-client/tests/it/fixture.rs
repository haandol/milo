//! The runner over a canonical store of the test's own and stand-ins for the runtime and the job objects. They prove
//! the runner's decisions, not that S3 or AgentCore accepts what it sends.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use artifacts::Prepared;
use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use cruntime::{
    CODEX_VERSION, RuntimeControl, RuntimeControlOperation as Operation, RuntimeError, RuntimeObservation,
    RuntimeObservationState as ReportedState, RuntimeObservationUpload, RuntimeProbe, RuntimeProbeReadiness,
    RuntimeReviewResult, RuntimeStartInput, RuntimeStartOutput, TOOL_VERSION,
};
use cstore::RuntimeExecution;
use ctx::{CancelGuard, Ctx};
use domain::Code;
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::{Object, Value, obj};
use ports::{Allowance, ClientFailure, Lifecycle, ModelCallRound, Runner, Scope, StepCallbacks, WorkResult};
use rt_grants::ObjectKind;
use runtime_client::{
    AgentCoreRunner, Authorize, Clock, ExecutionStore, JobArtifacts, Reply, RunnerOptions, Target, Transport,
};
use sha2::{Digest, Sha256};
use store::{Kind, Store, atomic};
use storetest::Table;
use tokio::task::JoinHandle;

pub const IMAGE_REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const OTHER_REVISION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub const RUNTIME_ARN: &str = "local:fixture-runtime";

/// The pause between reads in these tests, so following an execution takes milliseconds.
const POLL: Duration = Duration::from_millis(2);

/// How long a test waits for what must happen before it fails.
const PATIENCE: Duration = Duration::from_secs(20);

pub fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn background() -> Ctx {
    Ctx::background()
}

pub fn digest_of(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

pub fn input_key(id: &str) -> String {
    rt_grants::key(id, ObjectKind::Input).unwrap()
}

pub fn output_key(id: &str) -> String {
    rt_grants::key(id, ObjectKind::Output).unwrap()
}

/// A file of recorded behaviour.
pub fn recorded(name: &str) -> Object {
    let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    parsed(&std::fs::read_to_string(path).unwrap())
}

fn parsed(text: &str) -> Object {
    jsjson::parse(text).unwrap().as_object().unwrap().clone()
}

/// A code work input of a run of the kind, which leaves it the time.
pub fn work(kind: &str, remaining_ms: f64) -> Object {
    let text = r#"{
        "run": {"id": "run", "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1, "kind": "KIND",
            "requestId": null, "logicalKey": "fixture", "actorId": "actor", "originalActorId": "actor", "resumedBy": [],
            "status": "running", "stage": "KIND", "reason": null, "sourceSha": "REVISION", "baselineId": null,
            "ontologyId": null,
            "profile": {"id": "run", "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1,
                "name": "Fixture", "checks": [], "requiredCi": [], "limits": {"activeMs": REMAINING, "rounds": 3},
                "stages": ["KIND"], "harnessInstructions": "", "extensions": [], "compatible": true, "validated": true,
                "parentId": null},
            "decisionIds": [], "decisionRevisions": [], "basis": "fixture", "activeMs": 0, "rounds": 1,
            "activeSince": 1, "cancelRequested": false, "predecessorId": null, "changes": [], "checks": [],
            "attempts": [], "model": null, "toolVersion": null, "usage": null, "resultId": null},
        "remainingMs": REMAINING,
        "project": {"id": "project", "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1,
            "name": "Fixture", "status": "active", "profileId": "run", "baselineId": null, "ontologyEnabled": false,
            "authorityEpoch": 1},
        "snapshot": {"sha": "REVISION", "complete": true, "files": []},
        "request": {"title": "Fixture", "body": "Fixed request"},
        "decisions": [], "ontology": null, "previousFailure": null
    }"#;
    let remaining = jsjson::format_number(remaining_ms);
    parsed(&text.replace("KIND", kind).replace("REMAINING", &remaining).replace("REVISION", IMAGE_REVISION))
}

/// Modifying work of a change run with a minute left.
pub fn change() -> Object {
    work("change", 60_000.0)
}

/// The work with a member of its run set.
pub fn with_run(mut work: Object, member: &str, value: impl Into<Value>) -> Object {
    work.object_mut("run").unwrap().set(member, value);
    work
}

/// Modifying work of a round of the request.
pub fn change_of(request: &str) -> Object {
    with_run(change(), "requestId", request)
}

/// The work of a run that pinned the stall time.
pub fn pinned(work: Object, stall_ms: f64) -> Object {
    with_run(work, "execution", obj! { "stallMs" => stall_ms, "readTimeoutMs" => 5_000, "maxTurns" => 1 })
}

/// A pull request review for a run, or for none.
pub fn review(run: Option<&str>) -> Object {
    let text = r#"{
        "snapshot": {"sha": "REVISION", "complete": true, "files": []},
        "pull": {"remoteId": "1", "url": "https://example.test/1", "branch": "topic", "baseBranch": "main",
            "headSha": "REVISION", "baseSha": "REVISION", "state": "open", "draft": false, "title": "Fixture",
            "files": [], "complete": true, "labels": [], "checks": [], "approvalsSatisfied": null,
            "protectionSatisfied": null, "conflict": null, "mergeQueued": false},
        "rubric": null, "ontology": null, "request": null, "behaviors": [], "remainingMs": 60000
    }"#;
    let scope = obj! { "projectId" => "project", "actorId" => "actor", "runId" => Value::or_null(run) };
    parsed(&text.replace("REVISION", IMAGE_REVISION)).with("scope", scope)
}

/// The result of a runtime input that went well.
pub fn result_of(input: &Object) -> Object {
    let base = obj! {
        "model" => "fixture-model",
        "toolVersion" => CODEX_VERSION,
        "usage" => obj! { "inputTokens" => 1, "outputTokens" => 2 },
    };
    match input.text("kind").as_str() {
        "assess" => {
            let review = r#"{"perspectives": [], "similar": [], "fixedCategories": [], "newStructure": null,
                "newIntegration": null, "newDependency": null,
                "weakening": {"weakens": null, "reasons": [], "evidence": []}, "defects": [], "importance": "unknown",
                "importanceEvidence": [], "effects": [], "fastLane": null, "uncertainties": []}"#;
            return base.with("review", parsed(review));
        }
        "check" => return obj! { "checks" => Vec::<Value>::new() },
        _ => {}
    }
    let work = input.object("work").unwrap();
    let empty = Vec::<Value>::new;
    if work.object("run").unwrap().text("kind") == "baseline" {
        let candidate = obj! {
            "kind" => "baseline",
            "summary" => "Partial coverage",
            "coverage" => empty(),
            "changes" => empty(),
            "conflicts" => empty(),
            "toolVersion" => TOOL_VERSION,
        };
        return base.with("candidate", candidate);
    }
    let candidate = obj! {
        "kind" => "change",
        "changes" => empty(),
        "checks" => empty(),
        "summary" => "Fixture changes",
        "scopeChanged" => false,
    };
    let result = base.with("candidate", candidate);
    if work.text("phase") != "plan" {
        return result;
    }
    result.with("plan", obj! { "scenarios" => empty(), "notes" => "", "scenarioProblems" => empty() })
}

/// The result of modifying work that went well.
pub fn change_result() -> Object {
    result_of(&obj! { "kind" => "perform", "work" => change() })
}

/// The values with the changes set over them.
pub fn changed(mut value: Object, changes: Object) -> Object {
    value.extend(changes);
    value
}

/// An execution record as an earlier process left it, with the changes set over it.
pub fn saved(id: &str, changes: Object) -> Object {
    let record = obj! {
        "id" => id,
        "projectId" => "project",
        "actorId" => "actor",
        "runId" => "run",
        "revision" => 0,
        "createdAt" => 1,
        "updatedAt" => 1,
        "kind" => "perform",
        "runtimeArn" => RUNTIME_ARN,
        "qualifier" => "local",
        "imageRevision" => IMAGE_REVISION,
        "sessionId" => format!("milo-work-{id}"),
        "inputKey" => input_key(id),
        "inputDigest" => "d".repeat(64),
        "outputKey" => output_key(id),
        "stallMs" => 300_000,
        "process" => Value::Null,
        "state" => "unknown",
        "terminated" => false,
        "activeMs" => Value::Null,
        "startedAt" => Value::Null,
        "completedAt" => Value::Null,
    };
    changed(record, changes)
}

/// The record of an execution that runs.
pub fn running(id: &str) -> Object {
    saved(id, obj! { "state" => "running", "startedAt" => 5 })
}

/// The output of the record's execution, which ended with a change, with the changes set over it.
pub fn output_of(record: &Object, changes: Object) -> Bytes {
    let output = obj! {
        "version" => 1,
        "workId" => record.text("id"),
        "inputDigest" => record.text("inputDigest"),
        "revision" => record.text("imageRevision"),
        "activeMs" => 80,
        "terminated" => true,
        "result" => change_result(),
        "error" => Value::Null,
    };
    changed(output, changes).to_json().into()
}

/// What the runtime reports of the record's execution while it runs.
pub fn observation(record: &Object) -> RuntimeObservation {
    RuntimeObservation {
        version: 1,
        session_id: record.text("sessionId"),
        work_id: record.text("id"),
        input_digest: record.text("inputDigest"),
        revision: IMAGE_REVISION.to_owned(),
        started_at: Some(5),
        active_ms: 1,
        ..RuntimeObservation::new(ReportedState::Running)
    }
}

/// The observation once the execution ended with the output uploaded.
pub fn succeeded(observed: RuntimeObservation, output: &[u8]) -> RuntimeObservation {
    let upload =
        RuntimeObservationUpload { confirmed: true, sha256: digest_of(output), bytes: output.len() as i64 };
    RuntimeObservation {
        state: ReportedState::Succeeded,
        terminated: true,
        quiet_ms: None,
        upload: Some(upload),
        ..observed
    }
}

type PrepareHook = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;
type ResultHook = Arc<dyn Fn(Option<Bytes>) -> Result<Option<Bytes>> + Send + Sync>;

/// The job objects, kept in memory.
#[derive(Clone, Default)]
pub struct Jobs(Arc<Mutex<JobObjects>>);

#[derive(Default)]
struct JobObjects {
    inputs: Vec<(String, Object)>,
    outputs: HashMap<String, Bytes>,
    prepares: usize,
    before_prepare: Option<PrepareHook>,
    on_result: Option<ResultHook>,
}

impl Jobs {
    /// Runs before each input is stored; its failure is the failure to store it.
    pub fn before_prepare<F>(&self, hook: impl Fn() -> F + Send + Sync + 'static)
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        locked(&self.0).before_prepare = Some(Arc::new(move || hook().boxed()));
    }

    /// Answers each read of an output, given what is stored.
    pub fn on_result(&self, hook: impl Fn(Option<Bytes>) -> Result<Option<Bytes>> + Send + Sync + 'static) {
        locked(&self.0).on_result = Some(Arc::new(hook));
    }

    /// How many inputs were asked to be stored.
    pub fn prepares(&self) -> usize {
        locked(&self.0).prepares
    }

    /// The inputs stored, in order.
    pub fn inputs(&self) -> Vec<Object> {
        locked(&self.0).inputs.iter().map(|(_, input)| input.clone()).collect()
    }

    pub fn put_input(&self, id: &str, input: Object) {
        locked(&self.0).inputs.push((id.to_owned(), input));
    }

    fn input(&self, id: &str) -> Object {
        let jobs = locked(&self.0);
        jobs.inputs.iter().find(|(owner, _)| owner == id).expect("the execution's input").1.clone()
    }

    pub fn put_output(&self, id: &str, output: Bytes) {
        locked(&self.0).outputs.insert(output_key(id), output);
    }

    /// Takes the execution's output away again.
    pub fn take_output(&self, id: &str) -> Bytes {
        locked(&self.0).outputs.remove(&output_key(id)).expect("the execution's output")
    }
}

#[async_trait]
impl JobArtifacts for Jobs {
    async fn prepare(&self, _ctx: &Ctx, work_id: &str, input: Bytes) -> Result<Prepared> {
        let before = {
            let mut jobs = locked(&self.0);
            jobs.prepares += 1;
            jobs.before_prepare.clone()
        };
        if let Some(before) = before {
            before().await?;
        }
        let value = jsjson::parse_bytes(&input).unwrap().as_object().unwrap().clone();
        self.put_input(work_id, value);
        let (input_key, output_key) = (input_key(work_id), output_key(work_id));
        let bucket = "https://private.s3.us-east-1.amazonaws.com/";
        let expires_at = base::system_now() + 9 * 60 * 60 * 1000;
        let mut fields = cruntime::Record::new();
        fields.set("key", output_key.clone());
        fields.set("Policy", "secret-output-policy".to_owned());
        Ok(Prepared {
            input: RuntimeStartInput {
                url: format!("{bucket}{input_key}?signed=secret-input-grant"),
                sha256: digest_of(&input),
                bytes: input.len() as i64,
                expires_at,
            },
            output: RuntimeStartOutput { url: bucket.to_owned(), fields, expires_at, max_bytes: 1_000_000 },
            input_key,
            output_key,
            input_version: String::new(),
        })
    }

    async fn result(&self, _ctx: &Ctx, key: &str) -> Result<Option<Bytes>> {
        let (stored, hook) = {
            let jobs = locked(&self.0);
            (jobs.outputs.get(key).cloned(), jobs.on_result.clone())
        };
        match hook {
            Some(hook) => hook(stored),
            None => Ok(stored),
        }
    }
}

/// One control the runner sent.
#[derive(Clone)]
pub struct Call {
    pub ctx: Ctx,
    pub session: String,
    pub control: RuntimeControl,
}

impl Call {
    pub fn work_id(&self) -> String {
        self.control.work_id.clone().expect("a control about an execution")
    }
}

type Handler = Arc<dyn Fn(Runtime, Call) -> BoxFuture<'static, Result<Reply>> + Send + Sync>;
type StopHook = Arc<dyn Fn(Option<&str>) + Send + Sync>;

/// A runtime that runs each execution it is asked to start, and completes it at once unless it is held.
#[derive(Clone)]
pub struct Runtime(Arc<RuntimeState>);

struct RuntimeState {
    target: Target,
    jobs: Jobs,
    sessions: Mutex<Sessions>,
}

#[derive(Default)]
struct Sessions {
    calls: Vec<Call>,
    starts: Vec<Call>,
    observed: HashMap<String, RuntimeObservation>,
    stops: Vec<String>,
    is_held: bool,
    handlers: BTreeMap<Operation, Handler>,
    on_stop: Option<StopHook>,
    stop_failure: Option<&'static str>,
}

pub fn ready_probe() -> RuntimeProbe {
    RuntimeProbe {
        version: 1,
        revision: IMAGE_REVISION.to_owned(),
        model: "fixture-model".to_owned(),
        readiness: RuntimeProbeReadiness {
            runtime: true,
            codex: Some(CODEX_VERSION.to_owned()),
            adr_writer: Some(TOOL_VERSION.to_owned()),
            ontology_writer: Some(TOOL_VERSION.to_owned()),
            model_configured: true,
        },
        ..RuntimeProbe::default()
    }
}

impl Runtime {
    fn new(jobs: Jobs) -> Runtime {
        let target = Target {
            arn: RUNTIME_ARN.to_owned(),
            qualifier: "local".to_owned(),
            revision: IMAGE_REVISION.to_owned(),
        };
        Runtime(Arc::new(RuntimeState { target, jobs, sessions: Mutex::default() }))
    }

    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        locked(&self.0.sessions)
    }

    /// Answers the operation in place of the runtime's own answer ([`Runtime::normal`]).
    pub fn on(
        &self,
        operation: Operation,
        answer: impl Fn(&Runtime, &Call) -> Result<Reply> + Send + Sync + 'static,
    ) {
        let handler = move |runtime: Runtime, call: Call| std::future::ready(answer(&runtime, &call)).boxed();
        self.sessions().handlers.insert(operation, Arc::new(handler));
    }

    /// As [`Runtime::on`], with an answer that takes its time.
    pub fn on_later<F>(&self, operation: Operation, answer: impl Fn(Runtime, Call) -> F + Send + Sync + 'static)
    where
        F: Future<Output = Result<Reply>> + Send + 'static,
    {
        self.sessions().handlers.insert(operation, Arc::new(move |runtime, call| answer(runtime, call).boxed()));
    }

    /// The runtime answers the operation itself again.
    pub fn normally(&self, operation: Operation) {
        self.sessions().handlers.remove(&operation);
    }

    /// Executions run on until the test completes them.
    pub fn hold(&self) {
        self.sessions().is_held = true;
    }

    /// Executions started from now on complete at once again.
    pub fn release(&self) {
        self.sessions().is_held = false;
    }

    /// Hears the use of each stopped session.
    pub fn on_stop(&self, hook: impl Fn(Option<&str>) + Send + Sync + 'static) {
        self.sessions().on_stop = Some(Arc::new(hook));
    }

    /// Every stop fails so.
    pub fn fail_stops(&self, failure: &'static str) {
        self.sessions().stop_failure = Some(failure);
    }

    /// The runtime's own answer to a control.
    pub fn normal(&self, call: &Call) -> Result<Reply> {
        let control = &call.control;
        match control.operation {
            Operation::Probe => return Ok(Reply::Probe(ready_probe())),
            Operation::Discard => return Err(Code::NotFound.error()),
            Operation::Cancel if self.observed(&call.work_id()).is_some() => {
                self.complete(&call.work_id(), obj! { "error" => "cancelled" });
            }
            Operation::Status | Operation::Stall | Operation::Cancel => {}
            Operation::Start => {
                let observed = RuntimeObservation {
                    version: 1,
                    session_id: call.session.clone(),
                    work_id: call.work_id(),
                    input_digest: control.input.as_ref().unwrap().sha256.clone(),
                    revision: IMAGE_REVISION.to_owned(),
                    started_at: Some(10),
                    active_ms: 1,
                    ..RuntimeObservation::new(ReportedState::Running)
                };
                let is_held = {
                    let mut sessions = self.sessions();
                    sessions.starts.push(call.clone());
                    sessions.observed.insert(call.work_id(), observed);
                    sessions.is_held
                };
                if !is_held {
                    self.complete(&call.work_id(), Object::new());
                }
            }
        }
        self.report(&call.work_id())
    }

    /// The observation the runtime has of the execution.
    pub fn report(&self, id: &str) -> Result<Reply> {
        Ok(Reply::Observation(self.observed(id).ok_or(Code::NotFound)?))
    }

    pub fn observed(&self, id: &str) -> Option<RuntimeObservation> {
        self.sessions().observed.get(id).cloned()
    }

    pub fn observe(&self, id: &str, change: impl FnOnce(&mut RuntimeObservation)) {
        change(self.sessions().observed.get_mut(id).expect("an execution of the runtime"));
    }

    /// An execution the runtime runs although nobody started it here.
    pub fn runs(&self, observed: RuntimeObservation) {
        self.sessions().observed.insert(observed.work_id.clone(), observed);
    }

    /// Uploads the execution's output, its result with the changes set over it, and reports its end.
    pub fn complete(&self, id: &str, changes: Object) -> Bytes {
        let input = self.0.jobs.input(id);
        let observed = self.observed(id).expect("a started execution");
        let output = obj! {
            "version" => 1,
            "workId" => id,
            "inputDigest" => observed.input_digest,
            "revision" => IMAGE_REVISION,
            "activeMs" => 25,
            "terminated" => true,
            "result" => result_of(&input),
            "error" => Value::Null,
        };
        let output = changed(output, changes);
        let body = Bytes::from(output.to_json());
        self.0.jobs.put_output(id, body.clone());
        let error = output.string("error").map(|error| RuntimeError::parse(&error.lossy()).unwrap());
        self.observe(id, |observed| {
            observed.state = match error {
                None => ReportedState::Succeeded,
                Some(RuntimeError::Cancelled) => ReportedState::Cancelled,
                Some(_) => ReportedState::Failed,
            };
            observed.active_ms = output.number("activeMs").unwrap() as i64;
            observed.terminated = true;
            observed.quiet_ms = None;
            observed.completed_at = Some(35);
            observed.error = error;
            observed.upload = Some(RuntimeObservationUpload {
                confirmed: true,
                sha256: digest_of(&body),
                bytes: body.len() as i64,
            });
        });
        body
    }

    /// Completes the execution as [`Runtime::complete`] does and answers what the runtime then reports.
    pub fn completed(&self, id: &str, changes: Object) -> Result<Reply> {
        self.complete(id, changes);
        self.report(id)
    }

    /// The execution ended, but its output is not uploaded yet.
    pub fn terminate(&self, id: &str) {
        self.complete(id, Object::new());
        self.0.jobs.take_output(id);
        self.observe(id, |observed| {
            observed.state = ReportedState::Running;
            observed.upload = None;
        });
    }

    pub fn operations(&self) -> Vec<Operation> {
        self.sessions().calls.iter().map(|call| call.control.operation).collect()
    }

    /// The controls of the operation the runner sent, in order.
    pub fn sent(&self, operation: Operation) -> Vec<Call> {
        self.sessions().calls.iter().filter(|call| call.control.operation == operation).cloned().collect()
    }

    pub fn count(&self, operation: Operation) -> usize {
        self.sent(operation).len()
    }

    /// Forgets the controls sent so far.
    pub fn forget_calls(&self) {
        self.sessions().calls.clear();
    }

    /// The executions that started, in order.
    pub fn started(&self) -> Vec<String> {
        self.sessions().starts.iter().map(Call::work_id).collect()
    }

    pub fn start_count(&self) -> usize {
        self.sessions().starts.len()
    }

    /// The sessions the executions started in, in order.
    pub fn start_sessions(&self) -> Vec<String> {
        self.sessions().starts.iter().map(|call| call.session.clone()).collect()
    }

    /// The sessions stopped, in order.
    pub fn stops(&self) -> Vec<String> {
        self.sessions().stops.clone()
    }
}

#[async_trait]
impl Transport for Runtime {
    fn target(&self) -> &Target {
        &self.0.target
    }

    async fn invoke(&self, ctx: &Ctx, session: &str, control: &RuntimeControl) -> Result<Reply> {
        let call = Call { ctx: ctx.clone(), session: session.to_owned(), control: control.clone() };
        let handler = {
            let mut sessions = self.sessions();
            sessions.calls.push(call.clone());
            sessions.handlers.get(&control.operation).cloned()
        };
        match handler {
            Some(handler) => handler(self.clone(), call).await,
            None => self.normal(&call),
        }
    }

    async fn stop(&self, _ctx: &Ctx, session: &str, stopped_use: Option<&str>) -> Result<()> {
        let (hook, failure) = {
            let mut sessions = self.sessions();
            sessions.stops.push(session.to_owned());
            (sessions.on_stop.clone(), sessions.stop_failure)
        };
        if let Some(hook) = hook {
            hook(stopped_use);
        }
        match failure {
            Some(failure) => Err(base::err!("{failure}")),
            None => Ok(()),
        }
    }
}

type Check = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// The check of an execution's scope, which allows everything unless it is told otherwise.
#[derive(Clone, Default)]
pub struct Authority(Arc<Mutex<Checks>>);

#[derive(Default)]
struct Checks {
    scopes: Vec<Scope>,
    check: Option<Check>,
}

impl Authority {
    pub fn on_check<F>(&self, check: impl Fn() -> F + Send + Sync + 'static)
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        locked(&self.0).check = Some(Arc::new(move || check().boxed()));
    }

    /// Refuses every check so.
    pub fn refuse(&self, code: Code) {
        self.on_check(move || async move { Err(code.error()) });
    }

    pub fn count(&self) -> usize {
        self.scopes().len()
    }

    /// The scopes checked, in order.
    pub fn scopes(&self) -> Vec<Scope> {
        locked(&self.0).scopes.clone()
    }

    fn authorize(&self) -> Authorize {
        let checks = self.0.clone();
        Arc::new(move |_ctx, scope| {
            let mut checks = locked(&checks);
            checks.scopes.push(scope);
            match checks.check.clone() {
                Some(check) => check(),
                None => std::future::ready(Ok(())).boxed(),
            }
        })
    }
}

/// A clock that only the test moves.
#[derive(Clone)]
pub struct ManualClock(Arc<AtomicI64>);

impl ManualClock {
    pub fn at(ms: i64) -> ManualClock {
        ManualClock(Arc::new(AtomicI64::new(ms)))
    }

    pub fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }

    pub fn clock(&self) -> Clock {
        let now = self.0.clone();
        Arc::new(move || now.load(Ordering::SeqCst))
    }
}

type StepHook = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// A step that runs work.
#[derive(Default)]
pub struct Steps {
    pub allowance_ms: f64,
    pub run: Option<Object>,
    pub tokens: Option<f64>,
    /// Runs when an execution is about to start; its failure refuses the start.
    pub on_started: Option<StepHook>,
    /// The step no longer waits for the execution.
    pub refuses_sending: bool,
    /// Its receiver of model calls panics.
    pub loses_model_calls: bool,
    /// What the runner told it.
    pub told: Mutex<Told>,
}

#[derive(Default)]
pub struct Told {
    waits: usize,
    started: Vec<String>,
    rounds: Vec<ModelCallRound>,
}

impl Steps {
    pub fn allowing(allowance_ms: f64) -> Steps {
        Steps { allowance_ms, ..Steps::default() }
    }

    /// A step whose start is preceded by the hook, and refused by its failure.
    pub fn starting_after<F>(hook: impl Fn() -> F + Send + Sync + 'static) -> Steps
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        Steps { on_started: Some(Arc::new(move || hook().boxed())), ..Steps::allowing(60_000.0) }
    }

    pub fn waits(&self) -> usize {
        locked(&self.told).waits
    }

    pub fn started(&self) -> Vec<String> {
        locked(&self.told).started.clone()
    }

    pub fn rounds(&self) -> Vec<ModelCallRound> {
        locked(&self.told).rounds.clone()
    }
}

#[async_trait]
impl StepCallbacks for Steps {
    async fn waiting(&self, _ctx: &Ctx) -> Result<()> {
        locked(&self.told).waits += 1;
        Ok(())
    }

    async fn started(&self, _ctx: &Ctx, work_id: &str) -> Result<Allowance> {
        if let Some(hook) = &self.on_started {
            hook().await?;
        }
        locked(&self.told).started.push(work_id.to_owned());
        Ok(Allowance { remaining_ms: self.allowance_ms, run: self.run.clone() })
    }

    async fn tokens(&self, _ctx: &Ctx) -> Result<Option<f64>> {
        Ok(self.tokens)
    }

    async fn sending(&self, _ctx: &Ctx, _work_id: &str) -> Result<()> {
        domain::ensure(!self.refuses_sending, Code::NotFound)
    }

    fn model_calls(&self, round: ModelCallRound) {
        assert!(!self.loses_model_calls, "trace unavailable");
        locked(&self.told).rounds.push(round);
    }
}

/// The lifecycle of a new execution the steps run.
pub fn told(steps: &Arc<Steps>) -> Lifecycle {
    Lifecycle { callbacks: Some(steps.clone()), ..Lifecycle::default() }
}

/// The lifecycle of a new execution of a step that allows the time.
pub fn allowing(allowance_ms: f64) -> Lifecycle {
    told(&Arc::new(Steps::allowing(allowance_ms)))
}

/// The lifecycle of a step that follows the execution.
pub fn following(id: &str) -> Lifecycle {
    Lifecycle { attach: Some(id.to_owned()), ..allowing(60_000.0) }
}

/// The end of a step, which the test decides.
pub fn step() -> (Ctx, CancelGuard) {
    background().with_cancel()
}

/// Makes the call and stops waiting for it once the condition holds.
pub async fn leave<T: std::fmt::Debug>(call: impl Future<Output = T>, is_time: impl Fn() -> bool) {
    tokio::select! {
        biased;
        () = until(is_time) => {}
        answer = call => panic!("the call ended before its caller left: {answer:?}"),
    }
}

/// The end of a step that already ended.
pub fn ended() -> Ctx {
    step().0
}

pub struct Fixture {
    pub store: Arc<Store>,
    pub jobs: Jobs,
    pub runtime: Runtime,
    pub authority: Authority,
    pub runner: Arc<AgentCoreRunner>,
    /// How many identities were drawn.
    drawn: Arc<AtomicU32>,
    pub table: Table,
}

impl Fixture {
    /// A runner with two places on a table of the test's own; None skips the test.
    pub async fn new() -> Option<Fixture> {
        let table = Table::create().await?;
        let store = apitest::store(&table);
        let (jobs, authority, drawn) = (Jobs::default(), Authority::default(), Arc::default());
        let runtime = Runtime::new(jobs.clone());
        let transport = Arc::new(runtime.clone());
        let runner = runner(store.clone(), &jobs, transport, &authority, options(&drawn));
        Some(Fixture { store, jobs, runtime, authority, runner, drawn, table })
    }

    pub fn options(&self) -> RunnerOptions {
        options(&self.drawn)
    }

    /// Another process's runner: it shares the store, the runtime and the job objects, not memory.
    pub fn runner_with(&self, options: RunnerOptions) -> Arc<AgentCoreRunner> {
        self.runner_on(self.store.clone(), options)
    }

    pub fn other_runner(&self) -> Arc<AgentCoreRunner> {
        self.runner_with(self.options())
    }

    /// A runner that reads the clock.
    pub fn runner_at(&self, clock: &ManualClock) -> Arc<AgentCoreRunner> {
        self.runner_with(RunnerOptions { now: clock.clock(), ..self.options() })
    }

    /// A runner whose records are kept in the store.
    pub fn runner_on(&self, store: Arc<dyn ExecutionStore>, options: RunnerOptions) -> Arc<AgentCoreRunner> {
        runner(store, &self.jobs, Arc::new(self.runtime.clone()), &self.authority, options)
    }

    /// A runner that reaches its runtime through the transport.
    pub fn runner_over(&self, transport: Arc<dyn Transport>) -> Arc<AgentCoreRunner> {
        runner(self.store.clone(), &self.jobs, transport, &self.authority, self.options())
    }

    pub async fn perform(&self, work: Object, lifecycle: Lifecycle) -> Result<WorkResult> {
        self.runner.perform(&background(), work, &lifecycle).await
    }

    pub async fn assess(&self, review: Object, lifecycle: Lifecycle) -> Result<RuntimeReviewResult> {
        self.runner.assess(&background(), review, &lifecycle).await
    }

    pub async fn records(&self) -> Vec<RuntimeExecution> {
        let raws = self.store.list(&background(), Kind::RuntimeExecutions, None).await.unwrap();
        raws.iter().map(|raw| cstore::decode(raw).unwrap()).collect()
    }

    /// The one execution record.
    pub async fn record(&self) -> RuntimeExecution {
        let mut records = self.records().await;
        assert_eq!(records.len(), 1, "the execution records: {records:?}");
        records.remove(0)
    }

    /// The one execution record as it is stored.
    pub async fn stored(&self) -> Object {
        let raws = self.store.list(&background(), Kind::RuntimeExecutions, None).await.unwrap();
        assert_eq!(raws.len(), 1, "the execution records: {raws:?}");
        raws[0].object().unwrap()
    }

    /// Stores an execution record as an earlier process, or an administrator, left it.
    pub async fn put(&self, record: &Object) {
        let expected = record.number("revision").unwrap() as i64;
        atomic(&*self.store, &background(), |ctx| async move {
            self.store.put(&ctx, Kind::RuntimeExecutions, record.to_json().into(), expected).await
        })
        .await
        .unwrap();
    }

    /// Stores the output of the record's execution (see [`output_of`]).
    pub fn put_output(&self, record: &Object, changes: Object) -> Bytes {
        let output = output_of(record, changes);
        self.jobs.put_output(&record.text("id"), output.clone());
        output
    }

    /// Starts an execution of the run `run` and leaves it running, as a step whose time ended does. The controls it sent
    /// are forgotten.
    pub async fn left_running(&self) -> (String, Arc<Steps>) {
        self.runtime.hold();
        let (detach, end) = step();
        let steps = Arc::new(Steps::allowing(60_000.0));
        let lifecycle = Lifecycle { detach: Some(detach), ..told(&steps) };
        let call = perform(&self.runner, change(), lifecycle);
        until(|| self.runtime.start_count() == 1).await;
        end.cancel();
        assert_detached(&over(call).await);
        self.runtime.forget_calls();
        (self.runtime.started().remove(0), steps)
    }
}

fn options(drawn: &Arc<AtomicU32>) -> RunnerOptions {
    let drawn = drawn.clone();
    let new_id = move || {
        let number = drawn.fetch_add(1, Ordering::SeqCst);
        Ok(format!("{number:08x}-0000-4000-8000-000000000000"))
    };
    RunnerOptions { capacity: 2, poll: POLL, ..RunnerOptions::new(new_id) }
}

fn runner(
    store: Arc<dyn ExecutionStore>,
    jobs: &Jobs,
    transport: Arc<dyn Transport>,
    authority: &Authority,
    options: RunnerOptions,
) -> Arc<AgentCoreRunner> {
    Arc::new(AgentCoreRunner::new(store, Arc::new(jobs.clone()), transport, authority.authorize(), options))
}

/// A code work call in the background.
pub fn perform(
    runner: &Arc<AgentCoreRunner>,
    work: Object,
    lifecycle: Lifecycle,
) -> JoinHandle<Result<WorkResult>> {
    perform_in(&background(), runner, work, lifecycle)
}

pub fn perform_in(
    ctx: &Ctx,
    runner: &Arc<AgentCoreRunner>,
    work: Object,
    lifecycle: Lifecycle,
) -> JoinHandle<Result<WorkResult>> {
    let (ctx, runner) = (ctx.clone(), runner.clone());
    tokio::spawn(async move { runner.perform(&ctx, work, &lifecycle).await })
}

/// A review call in the background.
pub fn assess(
    runner: &Arc<AgentCoreRunner>,
    review: Object,
    lifecycle: Lifecycle,
) -> JoinHandle<Result<RuntimeReviewResult>> {
    let runner = runner.clone();
    tokio::spawn(async move { runner.assess(&background(), review, &lifecycle).await })
}

/// The answer of a call in the background, which must end.
pub async fn over<T>(call: JoinHandle<T>) -> T {
    tokio::time::timeout(PATIENCE, call).await.expect("the call ends").expect("the call's task")
}

/// Waits until the condition holds.
pub async fn until(condition: impl Fn() -> bool) {
    until_answer(|| std::future::ready(condition())).await;
}

/// Waits until the condition, which takes a while to read, holds.
pub async fn until_answer<F: Future<Output = bool>>(condition: impl Fn() -> F) {
    let started = Instant::now();
    while !condition().await {
        assert!(started.elapsed() < PATIENCE, "the condition never held");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[track_caller]
pub fn assert_code<T>(answer: &Result<T>, code: Code) {
    match answer {
        Ok(_) => panic!("an answer instead of {code:?}"),
        Err(error) => assert_eq!(domain::code_of(error), code, "{error:?}"),
    }
}

/// The call failed with the public failure, which is not one its caller retries as an infrastructure failure.
#[track_caller]
pub fn assert_ordinary<T>(answer: &Result<T>, code: Code) {
    assert_code(answer, code);
    assert_eq!(answer.as_ref().err().and_then(ports::infrastructure_failure), None);
}

#[track_caller]
pub fn assert_infrastructure<T>(answer: &Result<T>, code: Code) {
    assert_eq!(
        answer.as_ref().err().and_then(ports::infrastructure_failure),
        Some(code),
        "{:?}",
        answer.as_ref().err()
    );
}

/// The call's outcome is unknown, and what went wrong first is kept.
#[track_caller]
pub fn assert_unresolved<T>(answer: &Result<T>, primary: Code) {
    assert_code(answer, Code::OutcomeUnknown);
    let failure = answer.as_ref().err().and_then(|error| error.find::<ClientFailure>());
    assert_eq!(failure, Some(&ClientFailure { primary: Some(primary) }));
}

#[track_caller]
pub fn assert_detached<T>(answer: &Result<T>) {
    assert!(is_detached(answer), "{:?}", answer.as_ref().err());
}

pub fn is_detached<T>(answer: &Result<T>) -> bool {
    answer.as_ref().is_err_and(|error| error.has::<ports::WorkDetached>())
}
