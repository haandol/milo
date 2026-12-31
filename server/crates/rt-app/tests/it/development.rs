//! The development host's sessions.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cruntime::{RuntimeError, RuntimeStart};
use rt_app::{DevelopmentHost, DevelopmentOptions, Health, ModelAccess, Service, SessionTask};
use rt_grants::{DevelopmentObjectStore, validate_grants};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::support::{
    BUCKET, Harness, KEY, MODEL, REVISION, Round, SESSION, Setup, Work, assert_matches, control, control_of,
    eventually, json_of, output_fields, probe, refusal,
};

fn object_store(origin: &str) -> DevelopmentObjectStore {
    DevelopmentObjectStore { origin: origin.to_owned(), bucket: BUCKET.to_owned() }
}

/// The options of a host without a model, whose key reads are counted.
fn options(state_root: &Path, key_loads: &Arc<AtomicUsize>) -> DevelopmentOptions {
    let key_loads = key_loads.clone();
    DevelopmentOptions {
        revision: REVISION.to_owned(),
        model: String::new(),
        model_access: ModelAccess::Key {
            load_key: Arc::new(move || {
                key_loads.fetch_add(1, Ordering::SeqCst);
                Ok(KEY.to_owned())
            }),
            endpoint: None,
            allow_local_test_urls: false,
        },
        model_catalog: None,
        object_store: object_store("http://objects:9000"),
        state_root: state_root.to_owned(),
        task: SessionTask::Worker(vec!["/nonexistent/worker".to_owned()]),
    }
}

#[tokio::test]
async fn sessions_are_apart_and_without_a_model_no_secret_is_read() {
    let state = tempfile::tempdir().unwrap();
    let key_loads = Arc::<AtomicUsize>::default();
    let host = Arc::new(DevelopmentHost::new(options(state.path(), &key_loads)).unwrap());
    for session in [SESSION, "another-session"] {
        let answer = host.clone().invoke(control(probe()), session).await.unwrap();
        assert_matches(
            &json_of(&answer),
            json!({ "model": "", "error": "not_ready", "readiness": { "modelConfigured": false } }),
        );
    }
    assert_eq!(key_loads.load(Ordering::SeqCst), 0);
    let invalid = host.clone().invoke(control(probe()), "../invalid").await;
    assert_eq!(refusal(invalid), Some(RuntimeError::InvalidInput));
    let journals = fs::read_dir(state.path().join("sessions")).unwrap();
    let sessions: Vec<Value> = journals
        .map(|journal| serde_json::from_slice(&fs::read(journal.unwrap().path()).unwrap()).unwrap())
        .map(|journal: Value| journal["sessionId"].clone())
        .collect();
    assert_eq!(sessions.len(), 2);
    assert!(sessions.contains(&json!(SESSION)) && sessions.contains(&json!("another-session")), "{sessions:?}");
    assert_eq!(host.ping().await.status, Health::Healthy);
    host.close().await;
    assert_eq!(refusal(host.invoke(control(probe()), SESSION).await), Some(RuntimeError::NotReady));
}

#[tokio::test]
async fn an_object_store_is_a_plain_http_origin() {
    let state = tempfile::tempdir().unwrap();
    let with = |origin: &str| {
        let options = options(state.path(), &Arc::default());
        DevelopmentHost::new(DevelopmentOptions { object_store: object_store(origin), ..options })
    };
    with("http://objects:9000").unwrap();
    for origin in [
        "https://objects:9000",
        "http://objects:9000/",
        "http://user:pass@objects:9000",
        "HTTP://OBJECTS:9000",
        "objects:9000",
        "",
    ] {
        assert_eq!(refusal(with(origin)), Some(RuntimeError::InvalidInput), "{origin}");
    }
}

#[tokio::test]
async fn grants_name_only_the_job_s_objects_in_the_one_store_and_bucket() {
    let work = Work::of(Round::Works);
    let runtime = Harness::with(work.clone(), Setup { bucket: Some(BUCKET), ..Setup::default() }).await;
    let origin = runtime.provider.url();
    let within = |origin: &str| rt_grants::Options {
        development_object_store: Some(object_store(origin)),
        ..rt_grants::Options::default()
    };
    validate_grants(&runtime.start, &within(origin)).unwrap();
    let refused = |start: &RuntimeStart, options| refusal(validate_grants(start, &options));
    let invalid = Some(RuntimeError::InvalidInput);
    assert_eq!(refused(&runtime.start, rt_grants::Options::default()), invalid);
    assert_eq!(refused(&runtime.start, within("http://other-objects:9000")), invalid);
    let mut other = runtime.start.clone();
    other.input.url = format!("{origin}/other/jobs/work-001/input.json");
    assert_eq!(refused(&other, within(origin)), invalid);
    work.release();
    runtime.start_job().await;
    assert_matches(&runtime.settled().await, json!({ "state": "succeeded", "upload": { "confirmed": true } }));
    assert_eq!(runtime.provider.uploads().len(), 1);
}

/// A host whose sessions' tasks the test keeps.
struct Host {
    host: Arc<DevelopmentHost>,
    tasks: Arc<Mutex<Vec<Arc<Work>>>>,
    _state: tempfile::TempDir,
}

impl Host {
    /// A host for the harness's object store and model provider.
    fn of(harness: &Harness) -> Host {
        Host::with(harness, || Work::of(Round::Works))
    }

    /// A host whose sessions have these tasks.
    fn with(harness: &Harness, make: impl Fn() -> Arc<Work> + Send + Sync + 'static) -> Host {
        let state = tempfile::tempdir().unwrap();
        let tasks = Arc::<Mutex<Vec<Arc<Work>>>>::default();
        let made = tasks.clone();
        let options = DevelopmentOptions {
            model: MODEL.to_owned(),
            model_access: ModelAccess::Key {
                load_key: Arc::new(|| Ok(KEY.to_owned())),
                endpoint: Some(format!("{}/v1/", harness.provider.url())),
                allow_local_test_urls: true,
            },
            object_store: object_store(harness.provider.url()),
            task: SessionTask::Made(Arc::new(move || {
                let work = make();
                made.lock().unwrap().push(work.clone());
                work
            })),
            ..options(state.path(), &Arc::default())
        };
        Host { host: Arc::new(DevelopmentHost::new(options).unwrap()), tasks, _state: state }
    }

    async fn start(&self, start: &RuntimeStart) -> base::Result<Value> {
        self.host.clone().invoke(control(json_of(start)), SESSION).await.map(|answer| json_of(&answer))
    }

    fn task(&self, number: usize) -> Arc<Work> {
        self.tasks.lock().unwrap()[number].clone()
    }

    async fn settled(&self, start: &RuntimeStart) -> Value {
        let status = || async {
            json_of(&self.host.clone().invoke(control(control_of(start, "status")), SESSION).await.unwrap())
        };
        eventually(|| async { !matches!(status().await["state"].as_str(), Some("starting" | "running")) }).await;
        status().await
    }
}

/// The start of the session's next job.
fn next(start: &RuntimeStart) -> RuntimeStart {
    let mut next = start.clone();
    next.work_id = "work-002".to_owned();
    next.input.url = start.input.url.replace("work-001", "work-002");
    let fields = output_fields("work-002", start.output.expires_at, Some(BUCKET));
    next.output.fields = serde_json::from_value(fields).unwrap();
    next
}

/// The build rounds of one request share a session, so the host runs the next one once the last one ended.
#[tokio::test]
async fn a_session_s_next_job_runs_once_its_last_one_is_finished() {
    let harness = Harness::with(Work::of(Round::Works), Setup { bucket: Some(BUCKET), ..Setup::default() }).await;
    let host = Host::of(&harness);
    let (first, second) = (&harness.start, next(&harness.start));
    host.start(first).await.unwrap();
    assert_eq!(refusal(host.start(&second).await), Some(RuntimeError::Conflict), "beside running work");
    assert_eq!(host.host.ping().await.status, Health::HealthyBusy);
    host.task(0).release();
    let settled = host.settled(first).await;
    assert_eq!(settled["state"], "succeeded");
    // The finished job's own start is answered from its record, and an altered one is refused.
    assert_eq!(host.start(first).await.unwrap(), settled);
    let mut altered = first.clone();
    altered.output.max_bytes -= 1;
    assert_eq!(refusal(host.start(&altered).await), Some(RuntimeError::Conflict));
    assert_eq!(host.start(&second).await.unwrap()["state"], "starting");
    host.task(1).release();
    assert_matches(&host.settled(&second).await, json!({ "state": "succeeded", "workId": "work-002" }));
    assert_eq!((host.task(0).inputs().len(), host.task(1).inputs().len()), (1, 1));
    host.host.close().await;
}

#[tokio::test]
async fn a_session_keeps_a_job_whose_outcome_is_unknown() {
    let setup = Setup { bucket: Some(BUCKET), loses_answers: true, ..Setup::default() };
    let harness = Harness::with(Work::of(Round::Works), setup).await;
    let host = Host::of(&harness);
    host.start(&harness.start).await.unwrap();
    host.task(0).release();
    assert_eq!(host.settled(&harness.start).await["state"], "unknown");
    assert_eq!(refusal(host.start(&next(&harness.start)).await), Some(RuntimeError::Conflict));
    assert_eq!(host.tasks.lock().unwrap().len(), 1);
}

/// The next job's fresh runtime would end the removal in the middle.
#[tokio::test]
async fn a_session_keeps_its_runtime_while_its_removal_runs() {
    let harness = Harness::with(Work::of(Round::Works), Setup { bucket: Some(BUCKET), ..Setup::default() }).await;
    let end = CancellationToken::new();
    let removal = end.clone();
    let host = Host::with(&harness, move || Arc::new(Work { removal: removal.clone(), ..Work::default() }));
    host.start(&harness.start).await.unwrap();
    host.task(0).release();
    host.settled(&harness.start).await;
    let discard = json!({ "version": 1, "operation": "discard", "expectedRevision": REVISION, "hook": null });
    let removing = tokio::spawn(host.host.clone().invoke(control(discard), SESSION));
    eventually(|| async { host.task(0).discards().len() == 1 }).await;
    let second = next(&harness.start);
    assert_eq!(refusal(host.start(&second).await), Some(RuntimeError::Conflict));
    assert_eq!(host.host.ping().await.status, Health::HealthyBusy);
    end.cancel();
    removing.await.unwrap().unwrap();
    host.start(&second).await.unwrap();
    assert_eq!(host.tasks.lock().unwrap().len(), 2);
    assert_eq!(host.task(0).cancels(), 0);
    host.host.close().await;
}

/// A job that uploads is not finished, however certain its end is.
#[tokio::test]
async fn a_session_s_next_job_waits_for_the_upload_of_its_last_one() {
    let upload_gate = CancellationToken::new();
    let setup = Setup { bucket: Some(BUCKET), upload_gate: upload_gate.clone(), ..Setup::default() };
    let harness = Harness::with(Work::of(Round::Works), setup).await;
    let host = Host::of(&harness);
    host.start(&harness.start).await.unwrap();
    host.task(0).release();
    eventually(|| async { harness.provider.uploads().len() == 1 }).await;
    let second = next(&harness.start);
    assert_eq!(refusal(host.start(&second).await), Some(RuntimeError::Conflict));
    upload_gate.cancel();
    host.settled(&harness.start).await;
    host.start(&second).await.unwrap();
    assert_eq!(host.tasks.lock().unwrap().len(), 2);
    host.host.close().await;
}
