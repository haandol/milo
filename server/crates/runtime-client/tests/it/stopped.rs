//! Executions of an earlier step whose caller stopped before it followed them: each is cancelled all the same.

use std::sync::{Arc, Mutex};

use cruntime::RuntimeControlOperation as Operation;
use cstore::RuntimeExecutionState as State;
use domain::Code;
use http::Request;
use httpc::testing::Server;
use jsjson::{Object, obj};
use ports::{CollectedRounds, ModelCallRound, Runner};
use runtime_client::{AwsTransport, Transport, TransportFailure};

use crate::aws::target;
use crate::controls::answer;
use crate::fixture::{
    Fixture, OTHER_REVISION, assert_code, change, ended, following, locked, observation, over, perform, running,
    saved, until,
};
use crate::local::transport;
use crate::results::model_calls;
use crate::services::{Requests, service};

fn nobody() -> CollectedRounds {
    Arc::new(|_, _| {})
}

impl Fixture {
    /// Runs the execution of the record in the runtime, as an earlier step left it.
    async fn runs(&self, record: &Object) {
        self.put(record).await;
        self.runtime.runs(observation(record));
        self.jobs.put_input(&record.text("id"), obj! { "kind" => "perform", "work" => change() });
    }

    /// Cancels the execution for a caller that already stopped.
    async fn cancel(&self, id: &str) -> base::Result<bool> {
        self.runner.cancel(&ended(), id, nobody()).await
    }
}

#[tokio::test]
async fn an_execution_is_cancelled_exactly_for_a_caller_that_already_stopped() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("live-work");
    f.runs(&record).await;
    f.runtime.on(Operation::Cancel, |runtime, call| {
        let calls = obj! { "error" => "cancelled", "modelCalls" => model_calls().0 };
        runtime.completed(&call.work_id(), calls)
    });
    let seen = Arc::<Mutex<Vec<(ModelCallRound, Option<String>)>>>::default();
    let into = seen.clone();
    let collected: CollectedRounds =
        Arc::new(move |round, run_id| locked(&into).push((round, run_id.map(str::to_owned))));
    assert!(f.runner.cancel(&ended(), "live-work", collected).await.unwrap());
    assert_eq!(
        (f.runtime.operations(), f.runtime.stops()),
        (vec![Operation::Cancel], vec![record.text("sessionId")])
    );
    let stored = f.record().await;
    assert_eq!((stored.state, stored.terminated, stored.collected), (State::Finished, true, Some(true)));
    // Nobody followed it, so its round is told here.
    let seen = locked(&seen);
    let [(round, run_id)] = &seen[..] else { panic!("{seen:?}") };
    assert_eq!((&*round.work_id, round.interrupted, run_id.as_deref()), ("live-work", true, Some("run")));
}

/// What the store keeps of it cannot be read now, which says nothing about whether it runs.
#[tokio::test]
async fn an_execution_whose_output_cannot_be_read_is_cancelled_all_the_same() {
    let Some(f) = Fixture::new().await else { return };
    f.runs(&running("live-work")).await;
    f.jobs.on_result(|_| Err(Code::ProviderUnavailable.error()));
    f.runtime.on(Operation::Cancel, |_, _| Err(TransportFailure::uncertain(Code::ProviderUnavailable).into()));
    assert!(!f.cancel("live-work").await.unwrap());
    assert_eq!(f.runtime.operations(), [Operation::Cancel]);
    let stored = f.record().await;
    assert_eq!((stored.state, stored.terminated), (State::Unknown, false));
}

#[tokio::test]
async fn an_execution_that_cannot_run_any_more_is_sent_no_control() {
    let replaced = obj! { "imageRevision" => OTHER_REVISION, "state" => "running", "startedAt" => 5 };
    let records = [
        saved("work", obj! { "state" => "prepared" }),
        saved("work", obj! { "state" => "finished", "terminated" => true }),
        saved("work", replaced),
        saved("another", Object::new()),
    ];
    for record in records {
        let Some(f) = Fixture::new().await else { return };
        f.put(&record).await;
        assert!(f.cancel("work").await.unwrap(), "{}", record.to_json());
        assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
    }
}

/// That call ends it when its own caller stops.
#[tokio::test]
async fn an_execution_a_call_of_the_process_follows_is_left_to_that_call() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let call = perform(&f.runner, change(), following(&id));
    until(|| f.runtime.count(Operation::Status) > 0).await;
    assert!(!f.cancel(&id).await.unwrap());
    assert_eq!(f.runtime.count(Operation::Cancel), 0);
    f.runtime.complete(&id, Object::new());
    over(call).await.unwrap();
}

#[tokio::test]
async fn a_closed_runner_cancels_nothing() {
    let Some(f) = Fixture::new().await else { return };
    f.runs(&running("live-work")).await;
    f.runner.close().await;
    assert_code(&f.cancel("live-work").await, Code::NotReady);
    assert!(f.runtime.operations().is_empty());
}

/// The operations a runtime was sent, by the body of each request, or the path of one without a control.
fn operations(requests: &Requests) -> Vec<String> {
    let requests = locked(requests);
    let operation = |request: &Request<bytes::Bytes>| {
        let body = jsjson::parse_bytes(request.body()).expect("a JSON body");
        let operation =
            body.as_object().and_then(|body| body.string("operation")).map(|name| name.lossy().into_owned());
        operation.unwrap_or_else(|| request.uri().path().rsplit('/').next().unwrap_or_default().to_owned())
    };
    requests.iter().map(operation).collect()
}

/// Fails unless the runtime behind the transport is sent the cancellation of an execution whose caller already stopped, both
/// by the call that follows the execution and by one that only cancels it.
async fn assert_cancels(f: &Fixture, transport: Arc<dyn Transport>, requests: &Requests, sent: &[&str]) {
    let target = transport.target();
    let on_target = obj! { "runtimeArn" => &target.arn, "qualifier" => &target.qualifier };
    let runner = f.runner_over(transport);
    for id in ["followed", "unfollowed"] {
        f.put(&crate::fixture::changed(running(id), on_target.clone())).await;
        if id == "followed" {
            // The runtime answers nothing of use, so the outcome stays unknown.
            assert_code(&runner.perform(&ended(), change(), &following(id)).await, Code::OutcomeUnknown);
        } else {
            assert!(!runner.cancel(&ended(), id, nobody()).await.unwrap());
        }
        assert_eq!(operations(requests), sent, "{id}");
        locked(requests).clear();
    }
}

const JSON: (&str, &str) = ("content-type", "application/json");

#[tokio::test]
async fn agentcore_is_sent_the_cancellation_of_a_caller_that_already_stopped() {
    let Some(f) = Fixture::new().await else { return };
    let (config, requests) = service(|_| Ok(answer(500, &[JSON], "{}")));
    let agentcore = Arc::new(AwsTransport::new(target(), &config).unwrap());
    assert_cancels(&f, agentcore, &requests, &["cancel", "stopruntimesession"]).await;
}

#[tokio::test]
async fn a_development_host_is_sent_the_cancellation_of_a_caller_that_already_stopped() {
    let Some(f) = Fixture::new().await else { return };
    let requests = Requests::default();
    let seen = requests.clone();
    let host = Server::start(move |request: Request<bytes::Bytes>| {
        locked(&seen).push(request);
        std::future::ready(Ok(answer(500, &[JSON], "{}")))
    })
    .await;
    assert_cancels(&f, Arc::new(transport(host.url())), &requests, &["cancel"]).await;
}
