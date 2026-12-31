//! The places for runtime sessions, which every kind of work shares, and how closing the runner ends their calls.

use std::sync::Arc;
use std::time::Duration;

use cruntime::{RuntimeControlOperation as Operation, RuntimeError, RuntimeObservationState as ReportedState};
use domain::Code;
use jsjson::{Object, obj};
use ports::{Lifecycle, Recovery, Runner};
use runtime_client::{Reply, RunnerOptions};
use tokio::sync::Semaphore;

use crate::fixture::{
    Fixture, Steps, allowing, assert_code, assert_detached, assert_unresolved, assess, background, change,
    following, over, perform, perform_in, review, running, saved, step, told, until,
};

/// Many times the pause between two looks for a place, on a clock that stands still while any work is under way.
const LONG: Duration = Duration::from_millis(50);

#[tokio::test]
async fn tool_readiness_is_reported_while_every_place_is_taken() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let work = perform(&f.runner, change(), Lifecycle::default());
    let reviewing = assess(&f.runner, review(None), Lifecycle::default());
    until(|| f.runtime.start_count() == 2).await;
    let readiness = f.runner.readiness(&background()).await.unwrap();
    assert!(readiness.runtime && readiness.model_configured);
    assert_eq!((f.runtime.start_count(), f.records().await.len()), (2, 2));
    f.runner.close().await;
    // Both calls were ended by the close: each answers what its execution left.
    assert_eq!(over(work).await.unwrap().result.interrupted, Some(true));
    assert_code(&over(reviewing).await, Code::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn work_and_reviews_share_the_places_and_closing_ends_a_waiting_call_before_it_starts() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let first = perform(&f.runner, change(), Lifecycle::default());
    let second = assess(&f.runner, review(None), Lifecycle::default());
    until(|| f.runtime.start_count() == 2).await;
    let queued = Arc::new(Steps::allowing(60_000.0));
    let third = perform(&f.runner, change(), told(&queued));
    tokio::time::sleep(LONG).await;
    assert_eq!((queued.waits(), queued.started().len(), third.is_finished()), (1, 0, false));
    f.runner.close().await;
    let _ = (over(first).await, over(second).await);
    assert_code(&over(third).await, Code::Cancelled);
    assert_eq!((f.runtime.start_count(), queued.started().len()), (2, 0));
    assert_code(&f.perform(change(), Lifecycle::default()).await, Code::NotReady);
}

/// A step that ends while its work waits for a place leaves nothing behind.
#[tokio::test]
async fn a_step_that_ends_while_its_work_waits_for_a_place_starts_nothing() {
    let Some(f) = Fixture::new().await else { return };
    let runner = f.runner_with(RunnerOptions { capacity: 0, ..f.options() });
    let (detach, end) = step();
    let steps = Arc::new(Steps::allowing(60_000.0));
    let call = perform(&runner, change(), Lifecycle { detach: Some(detach), ..told(&steps) });
    until(|| steps.waits() == 1).await;
    end.cancel();
    assert_detached(&over(call).await);
    assert_eq!((f.runtime.operations(), f.records().await.len()), (vec![], 0));
}

/// The call's own end wins over the step's: it is the caller's stop, not a detached step.
#[tokio::test(start_paused = true)]
async fn a_call_that_ends_with_its_step_was_stopped_by_its_caller() {
    let Some(f) = Fixture::new().await else { return };
    let runner = f.runner_with(RunnerOptions { capacity: 0, poll: LONG, ..f.options() });
    let ((detach, end_step), (ctx, end)) = (step(), step());
    let lifecycle = Lifecycle { detach: Some(detach), ..allowing(60_000.0) };
    let call = perform_in(&ctx, &runner, change(), lifecycle);
    // Within the first pause between two looks for a place.
    tokio::time::sleep(LONG / 2).await;
    end_step.cancel();
    end.cancel();
    assert_code(&over(call).await, Code::Cancelled);
}

/// The product's pause between two reads of the work.
#[tokio::test(start_paused = true)]
async fn the_status_of_the_work_is_read_twice_a_second() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    let poll = RunnerOptions::new(|| Ok(String::new())).poll;
    assert_eq!(poll, Duration::from_millis(500));
    let runner = f.runner_with(RunnerOptions { poll, ..f.options() });
    let started = tokio::time::Instant::now();
    f.runtime.on(Operation::Status, |runtime, call| {
        if runtime.count(Operation::Status) == 3 {
            runtime.complete(&call.work_id(), Object::new());
        }
        runtime.normal(call)
    });
    runner.perform(&background(), change(), &following(&id)).await.unwrap();
    assert_eq!((f.runtime.count(Operation::Status), started.elapsed()), (3, poll * 3));
}

#[tokio::test]
async fn nothing_is_sent_once_a_close_wins_the_race_with_the_preparation() {
    let Some(f) = Fixture::new().await else { return };
    let gate = Arc::new(Semaphore::new(0));
    let held = gate.clone();
    f.jobs.before_prepare(move || {
        let held = held.clone();
        async move {
            held.acquire().await.unwrap().forget();
            Ok(())
        }
    });
    let call = perform(&f.runner, change(), Lifecycle::default());
    until(|| f.jobs.prepares() == 1).await;
    f.runner.close().await;
    gate.add_permits(1);
    assert_code(&over(call).await, Code::Cancelled);
    // The preparation went on to its own end, which nothing used.
    until(|| f.jobs.inputs().len() == 1).await;
    assert_eq!((f.runtime.start_count(), f.records().await.len()), (0, 0));
}

/// A review has no run: only its record tells the next process that it may still hold a session.
#[tokio::test(start_paused = true)]
async fn the_places_of_reviews_whose_end_is_unknown_stay_taken_after_a_restart() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    for operation in [Operation::Start, Operation::Status, Operation::Cancel] {
        f.runtime.on(operation, |runtime, call| {
            if call.control.operation == Operation::Start {
                runtime.normal(call)?;
            }
            let mut observed = runtime.observed(&call.work_id()).unwrap();
            observed.state = ReportedState::Unknown;
            observed.error = Some(RuntimeError::OutcomeUnknown);
            Ok(Reply::Observation(observed))
        });
    }
    let reviews = [(); 2].map(|()| assess(&f.runner, review(None), Lifecycle::default()));
    for reviewing in reviews {
        assert_unresolved(&over(reviewing).await, Code::OutcomeUnknown);
    }
    let records = f.records().await;
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record.run_id.is_none() && !record.terminated), "{records:?}");

    let blocked = assess(&f.runner, review(None), Lifecycle::default());
    tokio::time::sleep(LONG).await;
    f.runner.close().await;
    assert_code(&over(blocked).await, Code::Cancelled);

    let replacement = f.other_runner();
    let recovered = replacement.recover(&background(), &Default::default(), Arc::new(|_, _| {})).await;
    assert_eq!(recovered.unwrap(), Recovery::default());
    let blocked = assess(&replacement, review(None), Lifecycle::default());
    tokio::time::sleep(LONG).await;
    replacement.close().await;
    assert_code(&over(blocked).await, Code::Cancelled);
    assert_eq!(f.runtime.start_count(), 2);
}

/// Every place is taken, one of them by the execution that is followed.
#[tokio::test]
async fn an_execution_is_followed_without_waiting_for_a_place_since_it_holds_one() {
    let Some(f) = Fixture::new().await else { return };
    for id in ["held-a", "held-b"] {
        f.put(&running(id)).await;
    }
    f.put_output(&saved("held-a", obj! {}), obj! {});
    assert_eq!(f.perform(change(), following("held-a")).await.unwrap().work_id, "held-a");
}

/// An administrator settled the end that a sweep could not confirm, which closed the record: the place is free for new work.
#[tokio::test]
async fn the_place_of_an_unresolved_execution_is_free_once_another_process_closed_its_record() {
    let Some(f) = Fixture::new().await else { return };
    let (id, _) = f.left_running().await;
    // The cancellation is acknowledged, and the work keeps running.
    f.runtime.on(Operation::Cancel, |runtime, call| runtime.report(&call.work_id()));
    let options = RunnerOptions { termination: Duration::from_millis(100), ..f.options() };
    let runner = f.runner_with(options);
    runner.sweep(&background(), &Default::default(), 0, Arc::new(|_, _| {})).await.unwrap();
    assert!(!f.record().await.terminated);
    let mut closed = f.stored().await;
    closed.set("state", "finished").set("terminated", true);
    f.put(&closed).await;
    f.runtime.normally(Operation::Cancel);
    // Of the two places, a new execution that keeps running takes one, and the other is free for one more meanwhile.
    let holding = perform(&runner, change(), Lifecycle::default());
    until(|| f.runtime.start_count() == 2).await;
    f.runtime.release();
    over(perform(&runner, change(), Lifecycle::default())).await.unwrap();
    assert_eq!(f.runtime.start_count(), 3);
    let held = f.runtime.started().remove(1);
    assert_ne!(held, id);
    f.runtime.complete(&held, Object::new());
    assert_eq!(over(holding).await.unwrap().work_id, held);
}
