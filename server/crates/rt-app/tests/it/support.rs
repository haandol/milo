//! What the tests share: a job, the round that runs it, and the services around a runtime.

mod provider;
mod round;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base::system_now;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use cruntime::{
    CODEX_VERSION, RuntimeControl, RuntimeDiscard, RuntimeError, RuntimeProbeReadiness, RuntimeStart, TOOL_VERSION,
};
use futures::FutureExt;
use futures::future::BoxFuture;
use http::header::CONTENT_TYPE;
use http::{HeaderMap, Request, Response};
use httpc::{Client, HttpClient};
use rt_app::{Answer, Health, Options, Ping, Runtime, SESSION_HEADER, Server, Service, code_of};
use rt_gateway::{ResponsesKeyBackend, ResponsesKeyOptions};
use rt_grants::DevelopmentObjectStore;
use rt_task::Task;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

pub use provider::Provider;
pub use round::{Round, Work};

pub const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const OTHER_REVISION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub const SESSION: &str = "milo-runtime-fixture-session-00000001";
pub const MODEL: &str = "fixture-model";
pub const KEY: &str = "fixture-private-key";
pub const BUCKET: &str = "milo-private";

/// The most active time one execution can have.
pub const MAX_ACTIVE_MS: i64 = domain::FACTORY_MAX_ACTIVE_MINUTES * 60_000;

const OUTPUT_BYTES: i64 = 1_000_000;

pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// What the runtime writes for the value, as a client reads it.
pub fn json_of(value: &impl Serialize) -> Value {
    serde_json::from_str(&jsjson::encode(value).unwrap()).unwrap()
}

/// Whether the value has every member of `expected` with the same value. It may have more members; an array matches item
/// by item.
pub fn matches(value: &Value, expected: &Value) -> bool {
    match (value, expected) {
        (Value::Object(value), Value::Object(expected)) => {
            expected.iter().all(|(name, expected)| value.get(name).is_some_and(|value| matches(value, expected)))
        }
        (Value::Array(value), Value::Array(expected)) => {
            value.len() == expected.len()
                && value.iter().zip(expected).all(|(value, expected)| matches(value, expected))
        }
        _ => value == expected,
    }
}

#[track_caller]
pub fn assert_matches(value: &Value, expected: Value) {
    assert!(matches(value, &expected), "{value}\ndoes not match\n{expected}");
}

/// The code of what was refused.
pub fn refusal<T>(result: base::Result<T>) -> Option<RuntimeError> {
    result.err().and_then(|error| code_of(&error))
}

/// Polls until the condition holds.
pub async fn eventually<F: Future<Output = bool>>(condition: impl Fn() -> F) {
    let holds = async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), holds).await.expect("the condition never held");
}

/// Lets this much time pass at once for everything in the test's Tokio runtime.
pub async fn pass(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

/// The readiness of the image with its pinned tools, before the model was asked.
pub fn ready() -> RuntimeProbeReadiness {
    RuntimeProbeReadiness {
        runtime: true,
        codex: Some(CODEX_VERSION.to_owned()),
        adr_writer: Some(TOOL_VERSION.to_owned()),
        ontology_writer: Some(TOOL_VERSION.to_owned()),
        ..RuntimeProbeReadiness::default()
    }
}

/// The work of a change round: one file whose answer the change turns from before to after.
pub fn work_input(kind: &str, remaining_ms: i64) -> Value {
    let now = system_now();
    let entity = |id: &str, members: Value| {
        let mut entity =
            json!({ "id": id, "projectId": "fixture-project", "revision": 1, "createdAt": now, "updatedAt": now });
        entity.as_object_mut().unwrap().extend(members.as_object().unwrap().clone());
        entity
    };
    let profile = entity(
        "fixture-work",
        json!({
            "name": "Fixture",
            "checks": [{ "name": "actual answer", "command": ["grep", "-q", "after", "answer.txt"] }],
            "requiredCi": [], "limits": { "activeMs": remaining_ms, "rounds": 3 }, "stages": [kind],
            "harnessInstructions": "", "extensions": [], "compatible": true, "validated": true, "parentId": null,
        }),
    );
    json!({
        "run": entity("fixture-work", json!({
            "kind": kind, "requestId": null, "logicalKey": "fixture", "actorId": "user", "originalActorId": "user",
            "resumedBy": [], "status": "running", "stage": kind, "reason": null, "sourceSha": REVISION,
            "baselineId": null, "ontologyId": null, "profile": profile, "decisionIds": [], "decisionRevisions": [],
            "basis": "fixture", "activeMs": 0, "rounds": 1, "activeSince": now, "cancelRequested": false,
            "predecessorId": null, "changes": [], "checks": [], "attempts": [], "model": null, "toolVersion": null,
            "usage": null, "resultId": null,
        })),
        "remainingMs": remaining_ms,
        "project": entity("fixture-project", json!({
            "name": "Fixture", "status": "active", "profileId": "fixture-work", "baselineId": null,
            "ontologyEnabled": false, "authorityEpoch": 1,
        })),
        "snapshot": {
            "sha": REVISION, "complete": true,
            "files": [{
                "path": "answer.txt", "content": "before", "digest": digest("before"), "encoding": "utf8",
                "kind": "text", "reason": null, "mode": "100644",
            }],
        },
        "request": { "title": "Update answer", "body": "Change before to after." },
        "decisions": [], "ontology": null, "previousFailure": null,
    })
}

pub fn perform(remaining_ms: i64) -> Value {
    json!({ "kind": "perform", "work": work_input("change", remaining_ms) })
}

/// A job of this input whose model calls may use this many tokens.
pub fn perform_within(remaining_ms: i64, tokens: i64) -> Value {
    let mut input = perform(remaining_ms);
    input["work"]["remainingTokens"] = tokens.into();
    input
}

/// A POST policy as its base64 text.
pub fn policy(expires_at: i64, conditions: Value) -> String {
    let expiration = js::iso_string(expires_at as f64);
    BASE64_STANDARD.encode(json!({ "expiration": expiration, "conditions": conditions }).to_string())
}

pub fn control(control: Value) -> RuntimeControl {
    cruntime::decode(control.to_string().as_bytes()).unwrap()
}

pub fn probe() -> Value {
    json!({ "version": 1, "operation": "probe", "expectedRevision": REVISION })
}

/// The control of a job that only names it.
pub fn control_of(start: &RuntimeStart, operation: &str) -> Value {
    json!({
        "version": 1, "operation": operation, "workId": start.work_id, "inputDigest": start.input.sha256,
        "expectedRevision": REVISION,
    })
}

/// Sends one request on a connection of its own.
pub async fn send(
    request: http::request::Builder,
    body: impl Into<Bytes>,
) -> Result<Response<Bytes>, httpc::Error> {
    let answer = HttpClient::new(httpc::Options::default()).send(request.body(body.into()).unwrap()).await?;
    let (head, body) = answer.into_parts();
    Ok(Response::from_parts(head, body.read_all(1 << 20).await.unwrap()))
}

pub fn url(address: SocketAddr, path: &str) -> String {
    format!("http://{address}{path}")
}

pub async fn ping(address: SocketAddr) -> Result<Value, httpc::Error> {
    let answer = send(Request::get(url(address, "/ping")), "").await?;
    assert_eq!(answer.status(), 200);
    Ok(serde_json::from_slice(answer.body()).unwrap())
}

/// Sends a control as AgentCore does, with these headers beside its content type.
pub async fn post(address: SocketAddr, control: &Value, headers: &[(&str, &str)]) -> (u16, Value) {
    let mut request = Request::post(url(address, "/invocations")).header(CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let answer = send(request, control.to_string()).await.unwrap();
    (answer.status().as_u16(), serde_json::from_slice(answer.body()).unwrap())
}

/// What a [`Harness`] is set up with.
pub struct Setup {
    pub input: Value,
    /// The bucket of a development object store; None makes the job's URLs those of a test.
    pub bucket: Option<&'static str>,
    /// Whether the store closes the connection of an upload it received instead of answering it.
    pub loses_answers: bool,
    /// The store answers no upload before this is cancelled.
    pub upload_gate: CancellationToken,
    /// The provider answers nothing about its model before this is cancelled.
    pub model_gate: CancellationToken,
    pub state_file: Option<PathBuf>,
}

impl Default for Setup {
    fn default() -> Setup {
        let open = CancellationToken::new();
        open.cancel();
        Setup {
            input: perform(5_000),
            bucket: None,
            loses_answers: false,
            upload_gate: open.clone(),
            model_gate: open,
            state_file: None,
        }
    }
}

/// A runtime behind its HTTP surface, with its object store, its model provider and the start of its job.
pub struct Harness {
    pub provider: Provider,
    pub start: RuntimeStart,
    pub runtime: Arc<Runtime>,
    pub server: Server,
    pub grants: rt_grants::Options,
    pub key_loads: Arc<AtomicUsize>,
}

impl Harness {
    pub async fn start(task: Arc<dyn Task>) -> Harness {
        Harness::with(task, Setup::default()).await
    }

    pub async fn with(task: Arc<dyn Task>, setup: Setup) -> Harness {
        let input = setup.input.to_string();
        let gates = (setup.upload_gate, setup.model_gate);
        let provider = Provider::start(&input, setup.bucket, setup.loses_answers, gates).await;
        let origin = provider.url();
        let root = setup.bucket.map(|bucket| format!("/{bucket}"));
        let development_object_store = setup
            .bucket
            .map(|bucket| DevelopmentObjectStore { origin: origin.to_owned(), bucket: bucket.to_owned() });
        let grants =
            rt_grants::Options { allow_local_test_urls: true, development_object_store, ..Default::default() };
        let key_loads = Arc::<AtomicUsize>::default();
        let runtime = Runtime::new(Options {
            revision: REVISION.to_owned(),
            model: MODEL.to_owned(),
            task,
            grants: grants.clone(),
            model_backend: Some(Arc::new(key_backend(origin, key_loads.clone()))),
            state_file: setup.state_file,
        });
        let runtime = Arc::new(runtime.unwrap());
        let expires_at = system_now() + MAX_ACTIVE_MS + 120_000;
        let start = cruntime::decode(
            json!({
                "version": 1, "operation": "start", "expectedRevision": REVISION, "workId": "work-001",
                "input": {
                    "url": format!("{origin}{}/jobs/work-001/input.json", root.as_deref().unwrap_or_default()),
                    "sha256": digest(&input), "bytes": input.len(), "expiresAt": expires_at,
                },
                "output": {
                    "url": format!("{origin}{}", root.as_deref().unwrap_or("/")),
                    "expiresAt": expires_at, "maxBytes": OUTPUT_BYTES,
                    "fields": output_fields("work-001", expires_at, setup.bucket),
                },
            })
            .to_string()
            .as_bytes(),
        );
        let server = serve(runtime.clone(), None).await;
        Harness { provider, start: start.unwrap(), runtime, server, grants, key_loads }
    }

    pub fn key_loads(&self) -> usize {
        self.key_loads.load(Ordering::SeqCst)
    }

    pub async fn call_as(&self, control: &Value, session_id: &str) -> (u16, Value) {
        post(self.server.address(), control, &[(SESSION_HEADER, session_id)]).await
    }

    pub async fn call(&self, control: &Value) -> (u16, Value) {
        self.call_as(control, SESSION).await
    }

    pub async fn start_job(&self) -> Value {
        let (status, answer) = self.call(&json_of(&self.start)).await;
        assert_eq!(status, 200, "{answer}");
        answer
    }

    /// The start of the job with a change.
    pub fn changed_start(&self, change: impl FnOnce(&mut Value)) -> Value {
        let mut start = json_of(&self.start);
        change(&mut start);
        start
    }

    pub async fn status(&self) -> Value {
        self.call(&control_of(&self.start, "status")).await.1
    }

    pub async fn is_busy(&self) -> bool {
        match ping(self.server.address()).await.unwrap()["status"].as_str() {
            Some("HealthyBusy") => true,
            Some("Healthy") => false,
            other => panic!("{other:?}"),
        }
    }

    pub async fn running(&self) {
        eventually(|| async { self.status().await["state"] == "running" }).await;
    }

    /// The job's observation once its upload is confirmed or its outcome is unknown.
    pub async fn settled(&self) -> Value {
        eventually(|| async {
            let status = self.status().await;
            !status["upload"].is_null() || status["state"] == "unknown"
        })
        .await;
        self.status().await
    }

    /// The one output the store received, a valid one.
    pub fn output(&self) -> Value {
        let uploads = self.provider.uploads();
        assert_eq!(uploads.len(), 1);
        cruntime::validate("runtimeOutput", uploads[0].as_bytes()).unwrap();
        serde_json::from_str(&uploads[0]).unwrap()
    }
}

/// The form fields that let a job upload its output.
pub fn output_fields(work_id: &str, expires_at: i64, bucket: Option<&str>) -> Value {
    let key = format!("jobs/{work_id}/output.json");
    let mut conditions = vec![json!({ "key": key }), json!(["content-length-range", 0, OUTPUT_BYTES])];
    conditions.extend(bucket.map(|bucket| json!({ "bucket": bucket })));
    json!({ "key": key, "Policy": policy(expires_at, conditions.into()) })
}

/// A backend for the provider that counts how often its key is read.
pub fn key_backend(origin: &str, key_loads: Arc<AtomicUsize>) -> ResponsesKeyBackend {
    ResponsesKeyBackend::new(ResponsesKeyOptions {
        model: MODEL.to_owned(),
        load_key: Arc::new(move || {
            key_loads.fetch_add(1, Ordering::SeqCst);
            Ok(KEY.to_owned())
        }),
        endpoint: Some(format!("{origin}/v1/")),
        allow_local_test_urls: true,
    })
}

pub async fn serve(service: Arc<dyn Service>, bearer_token: Option<&str>) -> Server {
    Server::listen(service, ([127, 0, 0, 1], 0).into(), bearer_token).await.unwrap()
}

/// One value of a header, which the answer must have.
pub fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers[name].to_str().unwrap()
}

type Answering = dyn Fn() -> BoxFuture<'static, base::Result<Answer>> + Send + Sync;
type Closing = dyn Fn() -> BoxFuture<'static, ()> + Send + Sync;

/// A service that does what its closures do.
pub struct Fake {
    pub invoke: Box<Answering>,
    pub close: Box<Closing>,
}

impl Default for Fake {
    fn default() -> Fake {
        Fake {
            invoke: Box::new(|| std::future::ready(Ok(Answer::Discard(RuntimeDiscard::default()))).boxed()),
            close: Box::new(|| std::future::ready(()).boxed()),
        }
    }
}

#[async_trait]
impl Service for Fake {
    async fn invoke(self: Arc<Self>, _: RuntimeControl, _: &str) -> base::Result<Answer> {
        (self.invoke)().await
    }

    async fn ping(&self) -> Ping {
        Ping { status: Health::Healthy, time_of_last_update: 1 }
    }

    async fn close(&self) {
        (self.close)().await;
    }
}
