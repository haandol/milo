//! Work outlives the step that runs it: a step leaves it running, and a later one follows it to the same result.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use cruntime::{RuntimeControlOperation as Operation, RuntimeObservationState as ReportedState};
use cstore::RuntimeExecutionState as State;
use domain::Code;
use jsjson::{Object, obj};
use ports::{Lifecycle, ModelCallRound, Runner};
use runtime_client::{Reply, TransportFailure};

use crate::fixture::{
    Fixture, OTHER_REVISION, Steps, allowing, assert_code, assert_detached, assert_infrastructure, background,
    change, ended, following, observation, over, perform, running, saved, step, told, until, work,
};
use crate::results::model_calls;
use crate::stores::Contended;

/// Following ends no session and prepares no grants before its result.
#[tokio::test]
async fn a_started_execution_is_left_running_and_a_later_step_collects_the_same_result() {
    let Some(f) = Fixture::new().await else { return };
    let (id, first) = f.left_running().await;
    // The caller recorded the execution before it was sent, and the step's end neither cancelled nor stopped it.
    assert_eq!((first.started(), f.runtime.stops()), (vec![id.clone()], vec![]));
    assert!(!f.record().await.terminated);
    f.runtime.complete(&id, Object::new());
    let later = Arc::new(Steps::allowing(60_000.0));
    let lifecycle = Lifecycle { attach: Some(id.clone()), ..told(&later) };
    let answer = f.perform(change(), lifecycle).await.unwrap();
    assert_eq!((answer.work_id, answer.result.candidate.kind.as_str()), (id, "change"));
    assert_eq!((f.runtime.start_count(), f.jobs.prepares()), (1, 1));
    assert_eq!((later.waits(), later.started().len(), later.rounds().len()), (0, 0, 0));
    assert_eq!(f.runtime.operations(), Vec::<Operation>::new());
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Finished, true));
}

#[tokio::test]
async fn the_model_calls_of_followed_work_go_to_the_step_that_collects_it() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("live-work");
    f.put(&record).await;
    let (written, calls) = model_calls();
    f.put_output(&record, obj! { "modelCalls" => written });
    let steps = Arc::new(Steps::allowing(60_000.0));
    let lifecycle = Lifecycle { attach: Some("live-work".to_owned()), ..told(&steps) };
    f.perform(change(), lifecycle).await.unwrap();
    let round = ModelCallRound {
        work_id: "live-work".to_owned(),
        model: Some("fixture-model".to_owned()),
        calls,
        interrupted: false,
    };
    assert_eq!(steps.rounds(), [round]);
}

/// The canonical store is briefly unreachable while the step checks authority again.
#[tokio::test]
async fn following_goes_on_when_authority_cannot_be_read_once() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let (detach, _end) = step();
    let lifecycle = Lifecycle { detach: Some(detach), ..allowing(60_000.0) };
    let call = perform(&f.runner, change(), lifecycle);
    until(|| f.runtime.start_count() == 1).await;
    let (checks, failed) = (f.authority.count(), AtomicUsize::new(0));
    f.authority.on_check(move || {
        let is_first = failed.fetch_add(1, Ordering::SeqCst) == 0;
        async move { if is_first { Err(base::err!("connection terminated unexpectedly")) } else { Ok(()) } }
    });
    until(|| f.authority.count() > checks + 1).await;
    let id = f.runtime.started().remove(0);
    f.runtime.complete(&id, Object::new());
    assert_eq!(over(call).await.unwrap().work_id, id);
    assert_eq!((f.runtime.count(Operation::Cancel), f.record().await.state), (0, State::Finished));
}

#[tokio::test]
async fn a_refused_authority_stops_the_work() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let call = perform(&f.runner, change(), allowing(60_000.0));
    until(|| f.runtime.start_count() == 1).await;
    f.authority.refuse(Code::Forbidden);
    assert_code(&over(call).await, Code::Forbidden);
    assert_eq!(f.runtime.count(Operation::Cancel), 1);
    assert!(f.record().await.terminated);
}

/// The session runs another revision now, which refuses the exact status of this execution outright.
#[tokio::test]
async fn an_execution_whose_session_a_release_replaced_ended_and_its_round_is_retried() {
    let Some(f) = Fixture::new().await else { return };
    f.put(&running("replaced")).await;
    f.runtime.on(Operation::Status, |_, _| Err(TransportFailure::rejected(Code::NotReady).into()));
    assert_infrastructure(&f.perform(change(), following("replaced")).await, Code::NotReady);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Finished, true));
    // Nothing of it remains to cancel.
    assert_eq!(f.runtime.operations(), [Operation::Status]);
}

/// An execution of an earlier release's runtime can be collected, and its status can no longer be read.
#[tokio::test]
async fn an_execution_on_a_replaced_target_is_collected_or_its_round_retried() {
    for is_uploaded in [true, false] {
        let Some(f) = Fixture::new().await else { return };
        let record = saved("old-work", obj! { "imageRevision" => OTHER_REVISION, "state" => "running" });
        f.put(&record).await;
        if is_uploaded {
            f.put_output(&record, obj! {});
        }
        let answer = f.perform(change(), following("old-work")).await;
        if is_uploaded {
            assert_eq!(answer.unwrap().work_id, "old-work");
        } else {
            assert_infrastructure(&answer, Code::NotReady);
        }
        assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
    }
}

/// An unsent execution, one closed before it was sent, or one that was never recorded did not start.
#[tokio::test]
async fn following_an_execution_that_never_started_is_an_infrastructure_failure() {
    let unsent = saved("unsent", obj! { "state" => "prepared" });
    let closed = saved("unsent", obj! { "state" => "finished", "terminated" => true, "activeMs" => 0 });
    for record in [Some(unsent), Some(closed), None] {
        let Some(f) = Fixture::new().await else { return };
        if let Some(record) = &record {
            f.put(record).await;
        }
        assert_infrastructure(&f.perform(change(), following("unsent")).await, Code::NotReady);
        assert_eq!((f.runtime.operations(), f.jobs.prepares()), (vec![], 0));
        if record.is_some() {
            let record = f.record().await;
            assert_eq!((record.state, record.terminated), (State::Finished, true));
        }
    }
}

/// A caller names an execution, and what it names is not its own.
#[tokio::test]
async fn an_execution_of_other_work_is_not_followed() {
    let others =
        [obj! { "runId" => "other-run" }, obj! { "projectId" => "other-project" }, obj! { "kind" => "assess" }];
    for other in others {
        let Some(f) = Fixture::new().await else { return };
        f.put(&saved("live-work", other)).await;
        assert_code(&f.perform(change(), following("live-work")).await, Code::Conflict);
        assert_eq!((f.runtime.operations(), f.record().await.revision), (vec![], 1.0));
    }
}

#[tokio::test]
async fn an_execution_is_followed_by_one_call_at_a_time() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let call = perform(&f.runner, change(), allowing(60_000.0));
    until(|| f.runtime.start_count() == 1).await;
    let id = f.runtime.started().remove(0);
    assert_code(&f.perform(change(), following(&id)).await, Code::Conflict);
    f.runtime.complete(&id, Object::new());
    assert_eq!(over(call).await.unwrap().work_id, id);
}

/// The cancelled execution's own result comes back as an interrupted round, as for any cancelled call.
#[tokio::test]
async fn followed_work_whose_caller_already_stopped_is_cancelled_and_not_left_unwatched() {
    let Some(f) = Fixture::new().await else { return };
    let record = running("live-work");
    f.put(&record).await;
    f.runtime.runs(observation(&record));
    f.jobs.put_input("live-work", obj! { "kind" => "perform", "work" => change() });
    let answer = f.runner.perform(&ended(), change(), &following("live-work")).await.unwrap();
    assert_eq!((answer.work_id.as_str(), answer.result.interrupted), ("live-work", Some(true)));
    assert_eq!(f.runtime.count(Operation::Cancel), 1);
}

/// A result already there is collected instead of being left for a step that may come just as late.
#[tokio::test]
async fn a_late_step_still_collects_a_result_that_is_already_there() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    f.runtime.complete(&id, Object::new());
    let late = Lifecycle { detach: Some(ended()), ..following(&id) };
    assert_eq!(f.perform(change(), late).await.unwrap().work_id, id);
    assert_eq!(f.runtime.operations(), Vec::<Operation>::new());
}

#[tokio::test]
async fn a_late_step_ends_after_one_read_while_the_work_still_runs() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let late = Lifecycle { detach: Some(ended()), ..following(&id) };
    assert_detached(&f.perform(change(), late).await);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![Operation::Status], vec![]));
    assert!(!f.record().await.terminated);
}

/// The lifecycle as a conductor's step has it, whose own time never ends in these tests.
fn glancing(lifecycle: Lifecycle) -> (Lifecycle, ctx::CancelGuard) {
    let (detach, end) = step();
    (Lifecycle { detach: Some(detach), glance: true, ..lifecycle }, end)
}

/// One start and one status read, and the work keeps running for the next step.
#[tokio::test]
async fn a_glancing_step_ends_once_the_work_it_started_answers_that_it_runs() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let (lifecycle, _end) = glancing(allowing(60_000.0));
    assert_detached(&f.perform(change(), lifecycle).await);
    assert_eq!(f.runtime.operations(), [Operation::Probe, Operation::Start, Operation::Status]);
    assert_eq!((f.record().await.terminated, f.runtime.stops()), (false, vec![]));
}

#[tokio::test]
async fn a_glancing_step_reads_the_running_work_it_follows_once_and_collects_ended_work() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let (lifecycle, _end) = glancing(following(&id));
    assert_detached(&f.perform(change(), lifecycle).await);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![Operation::Status], vec![]));
    assert!(!f.record().await.terminated);
    f.runtime.complete(&id, Object::new());
    let (lifecycle, _end) = glancing(following(&id));
    assert_eq!(f.perform(change(), lifecycle).await.unwrap().work_id, id);
}

/// Glancing is a way for a step to end sooner; a call without a step's end follows its work to the result.
#[tokio::test]
async fn glancing_without_a_step_to_end_changes_nothing() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let call = perform(&f.runner, change(), Lifecycle { glance: true, ..following(&id) });
    until(|| f.runtime.count(Operation::Status) > 2).await;
    f.runtime.complete(&id, Object::new());
    assert_eq!(over(call).await.unwrap().work_id, id);
}

/// The stall judgement counts the unanswered reads, and the first answer ends both that count and the step.
#[tokio::test]
async fn a_glancing_step_reads_on_while_the_session_leaves_its_reads_unanswered() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    f.runtime.on(Operation::Status, |runtime, call| {
        if runtime.count(Operation::Status) <= 2 {
            Err(Code::ProviderUnavailable)?;
        }
        runtime.normal(call)
    });
    let (lifecycle, _end) = glancing(following(&id));
    assert_detached(&f.perform(change(), lifecycle).await);
    assert_eq!((f.runtime.count(Operation::Status), f.runtime.stops()), (3, vec![]));
    assert!(f.record().await.unanswered.is_null());
}

/// The runtime reports that it does not know what became of the work: following it further would not tell.
#[tokio::test]
async fn work_whose_state_the_runtime_does_not_know_is_stopped() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    f.runtime.observe(&id, |observed| observed.state = ReportedState::Unknown);
    let answer = f.perform(change(), following(&id)).await.unwrap();
    // The cancellation was answered with a result, which settles the outcome.
    assert_eq!((answer.work_id, f.runtime.count(Operation::Cancel)), (id, 1));
}

/// The records of the work a step follows meet contention: the work is neither cancelled nor given up for it.
#[tokio::test]
async fn followed_work_outlives_the_contention_of_its_record() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let (store, losses) = Contended::new(f.store.clone());
    let runner = f.runner_on(store, f.options());
    // The first status reads fail, so the step writes that the execution is unknown, and loses that write twice.
    f.runtime.on(Operation::Status, |runtime, call| {
        if runtime.count(Operation::Status) <= 4 {
            Err(Code::ProviderUnavailable)?;
        }
        runtime.normal(call)
    });
    losses.store(2, Ordering::SeqCst);
    let call = perform(&runner, change(), following(&id));
    until(|| f.runtime.count(Operation::Status) > 4).await;
    losses.store(3, Ordering::SeqCst);
    f.runtime.complete(&id, Object::new());
    assert_eq!(over(call).await.unwrap().work_id, id);
    assert_eq!((f.runtime.count(Operation::Cancel), f.runtime.start_count()), (0, 1));
    assert_eq!(losses.load(Ordering::SeqCst), 0);
    let record = f.record().await;
    assert_eq!((record.state, record.collected), (State::Finished, Some(true)));
}

/// The start got no answer and the write of that is lost to contention: the execution may run, so it is followed.
#[tokio::test]
async fn an_unanswered_start_whose_record_meets_contention_is_followed_all_the_same() {
    let Some(f) = Fixture::new().await else { return };
    let losses = Arc::<AtomicU32>::default();
    let runner = f.runner_on(Contended::losing(f.store.clone(), &losses), f.options());
    f.runtime.on(Operation::Start, move |runtime, call| {
        runtime.normal(call)?;
        losses.store(1, Ordering::SeqCst);
        Err(TransportFailure::uncertain(Code::ProviderUnavailable))?
    });
    let answer = runner.perform(&background(), change(), &allowing(60_000.0)).await.unwrap();
    assert_eq!((vec![answer.work_id], f.runtime.count(Operation::Cancel)), (f.runtime.started(), 0));
}

/// The time the input leaves bounds following, too.
#[tokio::test]
async fn followed_work_is_ended_once_its_time_ran_out() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let answer = f.perform(work("change", 200.0), following(&id)).await.unwrap();
    assert_eq!((answer.work_id, answer.result.interrupted), (id.clone(), Some(true)));
    assert_eq!((f.runtime.count(Operation::Cancel), f.runtime.stops().len()), (1, 1));
    // An execution without an answer to its cancellation keeps an unknown outcome, whose cause was the time.
    let Some(f) = Fixture::new().await else { return };
    f.put(&running("live-work")).await;
    f.runtime.on(Operation::Status, |_, _| Err(Code::ProviderUnavailable.error()));
    let answer = f.perform(work("change", 200.0), following("live-work")).await;
    crate::fixture::assert_unresolved(&answer, Code::BudgetExhausted);
}

/// A runtime that answers a control with something else than an observation answered nothing of the execution.
#[tokio::test]
async fn an_answer_that_is_no_observation_is_not_taken_for_one() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    f.runtime.on(Operation::Status, |runtime, call| {
        if runtime.count(Operation::Status) == 1 {
            return Ok(Reply::Probe(crate::fixture::ready_probe()));
        }
        runtime.completed(&call.work_id(), Object::new())
    });
    assert_eq!(f.perform(change(), following(&id)).await.unwrap().work_id, id);
    // It was answered, so the read does not count as unanswered.
    assert!(!f.record().await.unanswered.is_value());
}
