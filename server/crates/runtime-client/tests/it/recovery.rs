//! Executions that no call follows: after a restart, once a run's end is unclear, and once nothing awaits them.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cruntime::RuntimeControlOperation as Operation;
use cstore::RuntimeExecutionState as State;
use domain::Code;
use jsjson::{Object, obj};
use ports::{CollectedRounds, Lifecycle, ModelCallRound, Observation, Recovery, Runner};
use runtime_client::{RunnerOptions, TransportFailure, change_session};
use tokio::sync::Semaphore;

use crate::fixture::{
    Fixture, OTHER_REVISION, assert_code, background, change, change_of, following, leave, locked, observation,
    over, perform, running, saved, until, until_answer,
};
use crate::results::model_calls;

fn nobody() -> CollectedRounds {
    Arc::new(|_, _| {})
}

fn executions(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// The runner whose cleanup is over soon when it gets no answer.
fn impatient(f: &Fixture) -> Arc<runtime_client::AgentCoreRunner> {
    f.runner_with(RunnerOptions { termination: Duration::from_millis(50), ..f.options() })
}

#[tokio::test]
async fn an_execution_that_its_run_follows_keeps_running_and_is_named() {
    let Some(f) = Fixture::new().await else { return };
    f.put(&running("live-work")).await;
    let recovered = f.runner.recover(&background(), &executions(&["live-work"]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery { terminated: true, followed: vec!["live-work".to_owned()] });
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
    assert_eq!(f.record().await.revision, 1.0);
    // One that no run follows is ended, and stays uncertain until its end is confirmed.
    let recovered = impatient(&f).recover(&background(), &executions(&["other-work"]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery::default());
    assert_eq!(f.runtime.count(Operation::Cancel), 1);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Unknown, false));
}

#[tokio::test]
async fn an_execution_nobody_follows_is_cancelled_exactly_and_its_result_collected() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("live-work");
    f.put(&record).await;
    f.runtime.runs(observation(&record));
    f.jobs.put_input("live-work", obj! { "kind" => "perform", "work" => change() });
    let recovered = f.runner.recover(&background(), &executions(&[]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery { terminated: true, followed: vec![] });
    assert_eq!(
        (f.runtime.operations(), f.runtime.stops()),
        (vec![Operation::Cancel], vec![record.text("sessionId")])
    );
    let record = f.record().await;
    assert_eq!((record.state, record.terminated, record.collected), (State::Finished, true, Some(true)));
}

/// It was recorded and never sent: it is closed without a control.
#[tokio::test]
async fn a_never_sent_execution_is_closed_without_a_control() {
    let Some(f) = Fixture::new().await else { return };
    f.put(&saved("unsent", obj! { "state" => "prepared" })).await;
    let recovered = f.runner.recover(&background(), &executions(&["unsent"]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery { terminated: true, followed: vec![] });
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
    let record = f.record().await;
    assert_eq!((record.state, record.terminated, record.active_ms), (State::Finished, true, Some(0.0)));
}

#[tokio::test]
async fn an_output_on_the_recorded_image_is_collected_without_retargeting_or_restarting_it() {
    let Some(f) = Fixture::new().await else { return };
    let target =
        obj! { "imageRevision" => OTHER_REVISION, "runtimeArn" => "local:previous", "qualifier" => "previous" };
    let record = saved("old-work", target);
    f.put(&record).await;
    f.put_output(&record, obj! {});
    let recovered = f.runner.recover(&background(), &executions(&[]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery { terminated: true, followed: vec![] });
    let stored = f.record().await;
    assert_eq!((stored.state, stored.terminated, stored.active_ms), (State::Finished, true, Some(80.0)));
    assert_eq!((stored.started_at, stored.completed_at), (None, None));
    assert_eq!((f.runtime.operations(), f.runtime.stops(), f.jobs.prepares()), (vec![], vec![], 0));
}

#[tokio::test]
async fn an_unresolved_execution_of_an_earlier_image_stays_uncertain_and_the_new_one_is_not_asked() {
    let Some(f) = Fixture::new().await else { return };
    f.put(&saved("old-work", obj! { "imageRevision" => OTHER_REVISION })).await;
    let recovered = f.runner.recover(&background(), &executions(&["old-work"]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery::default());
    let record = f.record().await;
    assert_eq!((record.terminated, record.active_ms, f.runtime.operations()), (false, None, vec![]));
}

/// A record whose keys or digest are not its own job's names no execution to end.
#[tokio::test]
async fn a_record_of_another_jobs_objects_is_left_as_it_is() {
    let foreign = [
        obj! { "outputKey" => crate::fixture::output_key("other-work") },
        obj! { "inputKey" => crate::fixture::input_key("other-work") },
    ];
    for changes in foreign {
        let Some(f) = Fixture::new().await else { return };
        f.put(&saved("live-work", changes)).await;
        let recovered = f.runner.recover(&background(), &executions(&[]), nobody()).await.unwrap();
        assert_eq!((recovered, f.runtime.operations()), (Recovery::default(), vec![]));
        assert_eq!(f.record().await.revision, 1.0);
        let observed = f.runner.observe(&background(), "run", nobody()).await.unwrap();
        assert_eq!(observed, Observation::Unknown);
    }
}

/// Every caller meanwhile gets the one recovery's answer, and closing the runner waits for it.
#[tokio::test]
async fn a_recovery_under_way_is_shared() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("live-work");
    f.put(&record).await;
    f.runtime.runs(observation(&record));
    f.jobs.put_input("live-work", obj! { "kind" => "perform", "work" => change() });
    let gate = Arc::new(Semaphore::new(0));
    let held = gate.clone();
    f.runtime.on_later(Operation::Cancel, move |runtime, call| {
        let held = held.clone();
        async move {
            held.acquire().await.unwrap().forget();
            runtime.normal(&call)
        }
    });
    let recover = || {
        let runner = f.runner.clone();
        tokio::spawn(async move { runner.recover(&background(), &HashSet::new(), nobody()).await.unwrap() })
    };
    let first = recover();
    until(|| f.runtime.count(Operation::Cancel) == 1).await;
    let second = recover();
    let runner = f.runner.clone();
    let closing = tokio::spawn(async move { runner.close().await });
    // Once the runner is closing it recovers nothing more, and answers that nothing is established.
    crate::fixture::until_answer(|| async {
        f.runner.observe(&background(), "run", nobody()).await.unwrap() == Observation::Unknown
    })
    .await;
    assert_eq!(over(recover()).await, Recovery::default());
    assert!(!closing.is_finished());
    gate.add_permits(1);
    let ended = Recovery { terminated: true, followed: vec![] };
    assert_eq!((over(first).await, over(second).await), (ended.clone(), ended));
    over(closing).await;
    assert_eq!(f.runtime.count(Operation::Cancel), 1);
}

#[tokio::test]
async fn an_execution_ended_by_its_output_is_confirmed_without_a_control() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    f.runtime.complete(&id, Object::new());
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Ended);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Finished, true));
}

/// The runtime reports the work ended while its output is not uploaded yet.
#[tokio::test]
async fn an_execution_whose_termination_the_runtime_reports_is_confirmed_by_its_status_alone() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    f.runtime.terminate(&id);
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Ended);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![Operation::Status], vec![]));
    assert!(f.record().await.terminated);
}

#[tokio::test]
async fn a_run_is_running_while_its_work_runs_and_unknown_when_it_cannot_be_read() {
    let Some(f) = Fixture::new().await else { return };
    f.left_running().await;
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Running);
    f.runtime.on(Operation::Status, |_, _| Err(TransportFailure::uncertain(Code::ProviderUnavailable).into()));
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Unknown);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![Operation::Status; 2], vec![]));
    assert!(!f.record().await.terminated);
    // Another run's executions are not read.
    assert_eq!(f.runner.observe(&background(), "another-run", nobody()).await.unwrap(), Observation::Ended);
    assert_eq!(f.runtime.count(Operation::Status), 2);
    // The release that replaced the session ended its execution.
    f.runtime.on(Operation::Status, |_, _| Err(TransportFailure::rejected(Code::NotReady).into()));
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Ended);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Finished, true));
}

/// This process follows the work: it runs, whatever a read of it would say.
#[tokio::test]
async fn a_run_whose_work_this_process_follows_is_running() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let call = perform(&f.runner, change(), following(&id));
    until(|| f.runtime.count(Operation::Status) > 0).await;
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Running);
    f.runtime.complete(&id, Object::new());
    over(call).await.unwrap();
}

/// An earlier execution of a request, never confirmed ended, that no run follows any more, in the session the request's
/// current round runs in.
#[tokio::test]
async fn an_old_execution_in_a_shared_session_is_cancelled_without_stopping_the_round_running_there() {
    let Some(f) = Fixture::new().await else { return };
    let session = change_session("project", "request-1");
    let earlier = obj! { "sessionId" => &session, "state" => "running", "startedAt" => 5 };
    f.put(&saved("earlier", earlier)).await;
    f.runtime.hold();
    let round = perform(&f.runner, change_of("request-1"), Lifecycle::default());
    until(|| f.runtime.start_count() == 1).await;
    let current = f.runtime.started().remove(0);
    assert_eq!(f.runtime.start_sessions(), [&*session]);
    // The dispatcher's pass runs in another process.
    let dispatcher = impatient(&f);
    dispatcher.sweep(&background(), &executions(&[&current]), 5 * 60_000, nobody()).await.unwrap();
    let cancelled: Vec<_> = f.runtime.sent(Operation::Cancel).iter().map(|call| call.work_id()).collect();
    assert_eq!((cancelled, f.runtime.stops()), (vec!["earlier".to_owned()], vec![]));
    assert!(!f.runtime.observed(&current).unwrap().terminated);
    f.runtime.complete(&current, Object::new());
    assert_eq!(over(round).await.unwrap().work_id, current);
}

#[tokio::test]
async fn an_old_execution_whose_result_is_there_is_closed_and_its_own_session_stopped() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("ended-long-ago");
    f.put(&record).await;
    f.put_output(&record, obj! {});
    f.runner.sweep(&background(), &executions(&[]), 5 * 60_000, nobody()).await.unwrap();
    let stored = f.record().await;
    assert_eq!((stored.state, stored.terminated), (State::Finished, true));
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec!["milo-work-ended-long-ago".to_owned()]));
}

/// A step that starts work may not have told its run yet.
#[tokio::test]
async fn a_young_execution_is_never_swept() {
    let Some(f) = Fixture::new().await else { return };
    let created_at = base::system_now() - 4 * 60_000;
    f.put(&running("young").with("createdAt", created_at)).await;
    f.runner.sweep(&background(), &executions(&[]), 5 * 60_000, nobody()).await.unwrap();
    assert_eq!((f.runtime.operations(), f.record().await.revision), (vec![], 1.0));
}

/// The caller stops waiting for the pass while it cancels an execution: that is still ended and recorded.
#[tokio::test]
async fn a_sweep_whose_caller_left_still_ends_the_executions() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("live-work");
    f.put(&record).await;
    f.runtime.runs(observation(&record));
    f.jobs.put_input("live-work", obj! { "kind" => "perform", "work" => change() });
    let gate = Arc::new(Semaphore::new(0));
    let held = gate.clone();
    f.runtime.on_later(Operation::Cancel, move |runtime, call| {
        let held = held.clone();
        async move {
            held.acquire().await.unwrap().forget();
            runtime.normal(&call)
        }
    });
    let sweep = async { f.runner.sweep(&background(), &executions(&[]), 5 * 60_000, nobody()).await };
    leave(sweep, || f.runtime.count(Operation::Cancel) == 1).await;
    gate.add_permits(1);
    until_answer(|| async { f.record().await.collected == Some(true) }).await;
}

/// The one who reads an output first reports its rounds; every later read, by any path, reports nothing more.
#[tokio::test]
async fn an_output_nobody_followed_is_reported_once_as_an_interrupted_round_of_its_run() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("unclear");
    f.put(&record).await;
    let (written, calls) = model_calls();
    // The outcome stays unknown although the output is there, so its record is read again.
    f.put_output(&record, obj! { "modelCalls" => written, "error" => "outcome_unknown" });
    let seen = Arc::<Mutex<Vec<(ModelCallRound, Option<String>)>>>::default();
    let into = seen.clone();
    let collected: CollectedRounds =
        Arc::new(move |round, run_id| locked(&into).push((round, run_id.map(str::to_owned))));
    let observed = f.runner.observe(&background(), "run", collected.clone()).await.unwrap();
    assert_eq!(observed, Observation::Ended);
    let round = ModelCallRound {
        work_id: "unclear".to_owned(),
        model: Some("fixture-model".to_owned()),
        calls,
        interrupted: true,
    };
    let reported = [(round, Some("run".to_owned()))];
    assert_eq!(*locked(&seen), reported);
    let stored = f.record().await;
    assert_eq!((stored.state, stored.terminated, stored.collected), (State::Unknown, true, Some(true)));
    f.runner.observe(&background(), "run", collected.clone()).await.unwrap();
    f.runner.sweep(&background(), &executions(&[]), 0, collected.clone()).await.unwrap();
    f.runner.recover(&background(), &executions(&[]), collected).await.unwrap();
    assert_eq!(*locked(&seen), reported);
}

/// The receiver of the rounds panics: the execution is collected all the same.
#[tokio::test]
async fn a_lost_report_never_changes_what_a_read_establishes() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("unclear");
    f.put(&record).await;
    f.put_output(&record, obj! { "modelCalls" => model_calls().0 });
    let losing: CollectedRounds = Arc::new(|_, _| panic!("trace unavailable"));
    assert_eq!(f.runner.observe(&background(), "run", losing).await.unwrap(), Observation::Ended);
    assert_eq!(f.record().await.state, State::Finished);
}

/// A runner that is closing answers what establishes nothing, and starts no reads.
#[tokio::test]
async fn a_closed_runner_establishes_nothing() {
    let Some(f) = Fixture::new().await else { return };
    f.put(&running("live-work")).await;
    f.runner.close().await;
    assert_eq!(f.runner.observe(&background(), "run", nobody()).await.unwrap(), Observation::Unknown);
    let recovered = f.runner.recover(&background(), &executions(&["live-work"]), nobody()).await.unwrap();
    assert_eq!(recovered, Recovery::default());
    f.runner.sweep(&background(), &executions(&[]), 0, nobody()).await.unwrap();
    assert_code(&f.perform(change(), following("live-work")).await, Code::NotReady);
    assert_eq!((f.runtime.operations(), f.record().await.revision), (vec![], 1.0));
}
