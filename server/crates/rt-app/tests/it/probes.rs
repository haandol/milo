//! The runtime's readiness.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_credential_types::provider::{self, ProvideCredentials, error::CredentialsError};
use base::{Result, err};
use bytes::Bytes;
use cruntime::{RuntimeError, RuntimeProbeReadiness};
use ctx::Ctx;
use http::{Request, Response};
use httpc::Body;
use rt_app::{Options, Runtime, Service};
use rt_gateway::{Backend, bedrock};
use rt_process::RuntimeFailure;
use serde_json::json;

use crate::support::{
    Harness, MODEL, REVISION, Round, SESSION, Work, assert_matches, control, json_of, probe, ready,
};

#[tokio::test]
async fn a_passed_probe_checks_the_model_after_the_isolation_and_stands_while_work_runs() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    let (status, answer) = runtime.call(&probe()).await;
    assert_eq!(status, 200);
    assert_matches(
        &answer,
        json!({
            "version": 1, "revision": REVISION, "model": MODEL, "error": null,
            "readiness": { "runtime": true, "modelConfigured": true },
        }),
    );
    assert!(answer.get("failure").is_none(), "{answer}");
    assert_eq!((work.probes(), runtime.key_loads()), (1, 1));
    runtime.start_job().await;
    runtime.running().await;
    let (_, during_work) = runtime.call(&probe()).await;
    assert_matches(&during_work, json!({ "error": null, "readiness": { "modelConfigured": true } }));
    assert_eq!(work.probes(), 1);
    work.release();
    runtime.settled().await;
}

/// Work holds the session, so before its own readiness is known the runtime is not ready, and no second isolation is
/// probed beside it.
#[tokio::test]
async fn a_probe_beside_work_that_is_not_ready_yet_probes_nothing() {
    let hold = tokio_util::sync::CancellationToken::new();
    let work = Arc::new(Work { hold: hold.clone(), ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    runtime.start_job().await;
    let (_, answer) = runtime.call(&probe()).await;
    assert_matches(&answer, json!({ "error": "not_ready", "readiness": { "runtime": false } }));
    assert_eq!(work.probes(), 0);
    hold.cancel();
    work.release();
    runtime.settled().await;
}

#[tokio::test]
async fn an_image_without_its_adr_writer_is_not_ready_before_the_model_key_is_read() {
    for adr_writer in [Some("0.10.0"), None] {
        let probe_answer =
            move || Ok(RuntimeProbeReadiness { adr_writer: adr_writer.map(str::to_owned), ..ready() });
        let runtime = Harness::start(Arc::new(Work { probe: Box::new(probe_answer), ..Work::default() })).await;
        let (_, answer) = runtime.call(&probe()).await;
        assert_matches(
            &answer,
            json!({ "error": "tool_unavailable", "readiness": { "runtime": true, "modelConfigured": false } }),
        );
        assert_eq!(runtime.key_loads(), 0);
    }
}

#[tokio::test]
async fn an_isolation_that_cannot_start_fails_the_probe_and_the_work_before_the_model_key_is_read() {
    let runtime = Harness::start(Work::of(Round::CannotStart)).await;
    let (_, answer) = runtime.call(&probe()).await;
    assert_matches(
        &answer,
        json!({ "error": "tool_unavailable", "readiness": { "runtime": false, "modelConfigured": false } }),
    );
    runtime.start_job().await;
    assert_matches(
        &runtime.settled().await,
        json!({ "state": "failed", "error": "tool_unavailable", "terminated": true, "startedAt": null }),
    );
    assert_eq!(runtime.key_loads(), 0);
}

/// Concurrent probes share one, and one that panics is no answer for those that wait or come later.
#[tokio::test]
async fn a_probe_that_panics_does_not_block_the_next() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe_answer = {
        let calls = calls.clone();
        move || {
            assert!(calls.fetch_add(1, Ordering::SeqCst) > 0, "the first probe has a defect");
            Ok(ready())
        }
    };
    let work = Arc::new(Work { probe: Box::new(probe_answer), ..Work::default() });
    let runtime = runtime(work, None);
    let first = tokio::spawn(runtime.clone().invoke_probe()).await;
    assert!(first.is_err());
    let answer = tokio::time::timeout(std::time::Duration::from_secs(20), runtime.invoke_probe()).await.unwrap();
    assert_matches(&answer, json!({ "error": "not_ready", "readiness": { "runtime": true } }));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// A model backend that counts what it is asked, and whose model is unavailable.
#[derive(Default)]
struct Unavailable(AtomicUsize);

#[async_trait]
impl Backend for Unavailable {
    async fn probe(&self, _: &Ctx) -> Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(RuntimeFailure(RuntimeError::ToolUnavailable).into())
    }

    async fn respond(&self, _: &Ctx, _: Bytes) -> Result<Response<Body>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(err!("unavailable"))
    }
}

fn runtime(work: Arc<Work>, model_backend: Option<Arc<dyn Backend>>) -> Arc<Runtime> {
    let options = Options {
        revision: REVISION.to_owned(),
        model: MODEL.to_owned(),
        task: work,
        grants: rt_grants::Options::default(),
        model_backend,
        state_file: None,
    };
    Arc::new(Runtime::new(options).unwrap())
}

trait InvokeProbe {
    fn invoke_probe(self) -> impl Future<Output = serde_json::Value> + Send;
}

impl InvokeProbe for Arc<Runtime> {
    async fn invoke_probe(self) -> serde_json::Value {
        json_of(&self.invoke(control(probe()), SESSION).await.unwrap())
    }
}

#[tokio::test]
async fn a_failed_model_probe_is_named_as_the_model_step() {
    let answer = runtime(Work::of(Round::Works), Some(Arc::new(Unavailable::default()))).invoke_probe().await;
    assert_matches(
        &answer,
        json!({
            "error": "tool_unavailable", "failure": { "stage": "model", "exitCode": null, "timedOut": false },
            "readiness": { "runtime": true, "modelConfigured": false },
        }),
    );
}

/// An identity that counts how often it is asked for, and has none.
#[derive(Debug, Default)]
struct Identity(Arc<AtomicUsize>);

impl ProvideCredentials for Identity {
    fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        self.0.fetch_add(1, Ordering::SeqCst);
        provider::future::ProvideCredentials::ready(Err::<Credentials, _>(CredentialsError::not_loaded("none")))
    }
}

#[tokio::test]
async fn neither_bedrock_nor_its_credentials_are_touched_when_the_isolation_fails() {
    let backend = Arc::new(Unavailable::default());
    let answer = runtime(Work::of(Round::CannotStart), Some(backend.clone())).invoke_probe().await;
    assert_eq!(answer["error"], "tool_unavailable");
    assert_eq!(backend.0.load(Ordering::SeqCst), 0);

    let touched = Arc::<AtomicUsize>::default();
    let client = {
        let touched = touched.clone();
        move |_: Request<Bytes>| {
            touched.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Err(httpc::Error::unsent(err!("no network"))))
        }
    };
    let bedrock = bedrock::Model::with_identity(
        "ap-northeast-2",
        bedrock::DEFAULT_MODEL,
        Identity(touched.clone()),
        Arc::new(client),
    );
    let bedrock: Arc<dyn Backend> = Arc::new(bedrock.unwrap());
    let answer = runtime(Work::of(Round::CannotStart), Some(bedrock.clone())).invoke_probe().await;
    assert_eq!(answer["error"], "tool_unavailable");
    assert_eq!(touched.load(Ordering::SeqCst), 0);
    // With a ready isolation the same backend is asked, so the counter does count.
    let answer = runtime(Work::of(Round::Works), Some(bedrock)).invoke_probe().await;
    assert_eq!(answer["failure"]["stage"], "model");
    assert!(touched.load(Ordering::SeqCst) > 0);
}
