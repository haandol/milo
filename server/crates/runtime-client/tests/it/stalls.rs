//! Stalled work: the step that reads the work judges it, never the session.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use base::Result;
use cruntime::{Nullable, RuntimeControlOperation as Operation, RuntimeWorkResultStalledProcess as StalledProcess};
use cstore::{RuntimeExecutionState as State, RuntimeExecutionUnanswered as Unanswered};
use domain::Code;
use jsjson::{Object, Value, obj};
use ports::Runner;
use rules::telemetry::AlarmMetrics;
use runtime_client::{Reply, RunnerOptions};

use crate::fixture::{
    Call, Fixture, ManualClock, Runtime, allowing, assert_infrastructure, assert_ordinary, assert_unresolved,
    background, change, change_result, following, locked, observation, pinned, running, saved, succeeded, work,
};

/// Modifying work with ten minutes left, of a run that pinned the stall time.
fn stall_work(stall_ms: f64) -> Object {
    pinned(work("change", 600_000.0), stall_ms)
}

fn stalled_result() -> Object {
    change_result().with("stalled", true).with("stalledProcess", "modifying")
}

/// Each read finds the model process quiet 40 seconds longer.
#[tokio::test]
async fn a_stall_is_ordered_only_once_the_process_was_quiet_for_the_pinned_stall_time() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let quiet_ms = AtomicI64::new(0);
    f.runtime.on(Operation::Status, move |runtime, call| {
        let quiet_ms = quiet_ms.fetch_add(40_000, Ordering::SeqCst) + 40_000;
        runtime.observe(&call.work_id(), |observed| observed.quiet_ms = Some(quiet_ms));
        runtime.normal(call)
    });
    f.runtime.on(Operation::Stall, |runtime, call| {
        runtime.completed(&call.work_id(), obj! { "result" => stalled_result() })
    });
    let answer = f.perform(stall_work(120_000.0), allowing(600_000.0)).await.unwrap();
    assert_eq!(answer.result.stalled, Some(true));
    assert_eq!(answer.result.stalled_process, Some(StalledProcess::Modifying));
    // No order at 40 or 80 seconds of quiet; one at 120, with the pinned stall time as its bound.
    let read = Operation::Status;
    assert_eq!(f.runtime.operations(), [Operation::Probe, Operation::Start, read, read, read, Operation::Stall]);
    assert_eq!(f.runtime.sent(Operation::Stall)[0].control.quiet_ms, Some(120_000));
    let record = f.record().await;
    assert_eq!((record.stall_ms, record.state), (120_000.0, State::Finished));
    assert!(record.unanswered.is_null());
}

/// While no conductor's step reads an execution nobody stops it, however quiet it is. The first step of the run's next
/// conductor judges the quiet time the session reports by the stall time pinned at the start.
#[tokio::test]
async fn the_next_conductors_first_step_judges_a_stall_nobody_judged_meanwhile() {
    for (quiet_ms, stops) in [(600_000, 1), (119_999, 0)] {
        let Some(f) = Fixture::new().await else { return };
        let record = running("live-work").with("stallMs", 120_000);
        f.put(&record).await;
        let followed = ["live-work".to_owned()].into();
        f.runner.recover(&background(), &followed, Arc::new(|_, _| {})).await.unwrap();
        assert_eq!(f.runtime.operations(), Vec::<Operation>::new());
        let mut observed = observation(&record);
        observed.quiet_ms = Some(quiet_ms);
        f.runtime.runs(observed.clone());
        let jobs = f.jobs.clone();
        let end = move |result: Object| -> Result<Reply> {
            let output = crate::fixture::output_of(&record, obj! { "result" => result });
            jobs.put_output("live-work", output.clone());
            Ok(Reply::Observation(succeeded(observed.clone(), &output)))
        };
        let stop = end.clone();
        f.runtime.on(Operation::Stall, move |_, _| stop(stalled_result()));
        // Work that is not stopped ends on its own at the second read.
        f.runtime.on(Operation::Status, move |runtime, call| {
            if runtime.count(Operation::Status) == 2 { end(change_result()) } else { runtime.normal(call) }
        });
        let answer = f.perform(stall_work(120_000.0), following("live-work")).await.unwrap();
        assert_eq!((answer.result.stalled == Some(true), f.runtime.count(Operation::Stall)), (stops == 1, stops));
        assert_eq!(f.runtime.start_count(), 0);
    }
}

#[tokio::test]
async fn no_stall_is_ordered_when_the_pinned_stall_time_turned_the_judgement_off() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    // The model process stays quiet far past any stall time, and the work ends on its own.
    f.runtime.on(Operation::Status, |runtime, call| {
        let reads = runtime.count(Operation::Status) as i64;
        runtime.observe(&call.work_id(), |observed| observed.quiet_ms = Some(900_000 * reads));
        if reads == 3 { runtime.completed(&call.work_id(), Object::new()) } else { runtime.normal(call) }
    });
    let answer = f.perform(stall_work(0.0), allowing(600_000.0)).await.unwrap();
    assert_eq!((answer.result.stalled, f.runtime.count(Operation::Stall)), (None, 0));
    let record = f.record().await;
    assert_eq!((record.stall_ms, record.state), (0.0, State::Finished));
}

/// The clock of these tests when the work starts.
const START: i64 = 1_000_000;

/// A runtime that stopped answering once its work started: every read, and every cancellation unless `on_cancel` answers
/// it, fails after 30 seconds of the clock.
fn silence(runtime: &Runtime, clock: &ManualClock, on_cancel: Option<fn(&Runtime, &Call) -> Result<Reply>>) {
    runtime.hold();
    let unanswered = |clock: &ManualClock| {
        let clock = clock.clone();
        move |_: &Runtime, _: &Call| {
            clock.advance(30_000);
            Err(Code::ProviderUnavailable.error())
        }
    };
    runtime.on(Operation::Status, unanswered(clock));
    match on_cancel {
        Some(answer) => runtime.on(Operation::Cancel, answer),
        None => runtime.on(Operation::Cancel, unanswered(clock)),
    }
}

/// Four reads of 30 seconds each leave the two-minute stall time unanswered; then the step stops the work, and the stop is
/// counted when it is judged.
#[tokio::test]
async fn a_session_that_leaves_its_reads_unanswered_for_the_stall_time_is_stopped_with_an_unknown_end() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    let lines = Arc::<std::sync::Mutex<Vec<String>>>::default();
    let into = lines.clone();
    let alarms = AlarmMetrics::to("milo", move |line| locked(&into).push(line.to_owned()));
    let runner = f.runner_with(RunnerOptions { now: clock.clock(), alarms, ..f.options() });
    silence(&f.runtime, &clock, None);
    let answer = runner.perform(&background(), stall_work(120_000.0), &allowing(600_000.0)).await;
    assert_unresolved(&answer, Code::OutcomeUnknown);
    assert_eq!((f.runtime.count(Operation::Status), f.runtime.count(Operation::Cancel)), (4, 1));
    assert_eq!(f.runtime.stops().len(), 1);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Unknown, false));
    assert_eq!(record.unanswered, Nullable::Value(Unanswered { ms: 120_000.0, at: 1_120_000.0 }));
    let lines = locked(&lines);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let document = jsjson::parse(&lines[0]).unwrap();
    assert_eq!(document.member("UnansweredReadStops").as_number(), Some(1.0));
    assert_eq!(document.member("_aws").member("Timestamp").as_number(), Some(1_120_000.0));
}

/// Ten reads of 30 seconds each reach the default five minutes; a stall time of 0 never stops the work at once.
#[tokio::test]
async fn unanswered_reads_stop_the_work_at_the_default_stall_time_when_the_judgement_is_off() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    silence(&f.runtime, &clock, None);
    let answer = f.runner_at(&clock).perform(&background(), stall_work(0.0), &allowing(600_000.0)).await;
    assert_unresolved(&answer, Code::OutcomeUnknown);
    assert_eq!(f.runtime.count(Operation::Status), 10);
    let record = f.record().await;
    assert_eq!((record.stall_ms, record.unanswered.get().unwrap().ms), (0.0, 300_000.0));
}

/// Each read waits 30 seconds for nothing, and the authority read before the next one takes a second.
#[tokio::test]
async fn a_steps_pauses_between_unanswered_reads_count() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    let has_started = Arc::<AtomicBool>::default();
    let (waiting, checking) = (clock.clone(), has_started.clone());
    f.authority.on_check(move || {
        if checking.load(Ordering::SeqCst) {
            waiting.advance(1_000);
        }
        std::future::ready(Ok(()))
    });
    silence(&f.runtime, &clock, None);
    f.runtime.on(Operation::Start, move |runtime, call| {
        has_started.store(true, Ordering::SeqCst);
        runtime.normal(call)
    });
    let answer = f.runner_at(&clock).perform(&background(), stall_work(120_000.0), &allowing(600_000.0)).await;
    assert_unresolved(&answer, Code::OutcomeUnknown);
    assert_eq!(f.runtime.count(Operation::Status), 4);
    assert_eq!(f.record().await.unanswered.get().unwrap().ms, 123_000.0);
}

/// The session answers again in time to stop the work: what it built so far comes back interrupted.
fn interrupted(runtime: &Runtime, call: &Call) -> Result<Reply> {
    let result = change_result().with("interrupted", true);
    runtime.completed(&call.work_id(), obj! { "result" => result, "error" => "cancelled" })
}

#[tokio::test]
async fn a_round_ends_as_stalled_when_the_session_stopped_for_unanswered_reads_confirms_its_end() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    silence(&f.runtime, &clock, Some(interrupted));
    let answer = f.runner_at(&clock).perform(&background(), stall_work(120_000.0), &allowing(600_000.0)).await;
    let result = answer.unwrap().result;
    assert_eq!((result.stalled, result.stalled_process), (Some(true), Some(StalledProcess::Modifying)));
    assert_eq!((result.usage, result.interrupted), (None, None));
}

/// Its failure is its own, as when its model process stalled: neither an interrupted result nor a failure of the
/// infrastructure.
#[tokio::test]
async fn an_analysis_stopped_for_unanswered_reads_fails_as_a_stalled_one_does() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    silence(&f.runtime, &clock, Some(interrupted));
    let analysis = pinned(work("analysis", 600_000.0), 120_000.0);
    let answer = f.runner_at(&clock).perform(&background(), analysis, &allowing(600_000.0)).await;
    assert_ordinary(&answer, Code::ToolUnavailable);
}

#[tokio::test]
async fn a_stopped_session_that_confirms_an_end_without_a_result_retries_the_round() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    let without_result = |runtime: &Runtime, call: &Call| {
        runtime.completed(&call.work_id(), obj! { "result" => Value::Null, "error" => "cancelled" })
    };
    silence(&f.runtime, &clock, Some(without_result));
    let answer = f.runner_at(&clock).perform(&background(), stall_work(120_000.0), &allowing(600_000.0)).await;
    assert_infrastructure(&answer, Code::ProviderUnavailable);
}

/// An earlier conductor's reads went unanswered for 90 seconds, then no step read for five minutes. The next failed read
/// adds only itself, and an answer ends the count.
#[tokio::test]
async fn a_time_without_a_reading_step_never_counts_as_unanswered() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(START);
    let gap = obj! { "stallMs" => 120_000, "unanswered" => obj! { "ms" => 90_000, "at" => START - 300_000 } };
    let record = crate::fixture::changed(running("quiet-gap"), gap);
    f.put(&record).await;
    let mut observed = observation(&record);
    observed.quiet_ms = Some(1_000);
    f.runtime.runs(observed);
    f.jobs.put_input("quiet-gap", obj! { "kind" => "perform", "work" => change() });
    let (store, reading, reads) = (f.store.clone(), clock.clone(), Arc::<AtomicUsize>::default());
    f.runtime.on_later(Operation::Status, move |runtime, call| {
        let (store, reading) = (store.clone(), reading.clone());
        let is_first = reads.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            if is_first {
                reading.advance(1_000);
                Err(Code::ProviderUnavailable)?;
            }
            let stored = store.get(&background(), store::Kind::RuntimeExecutions, "quiet-gap").await?;
            let unanswered = stored.unwrap().object().unwrap().object("unanswered").cloned();
            assert_eq!(unanswered, Some(obj! { "ms" => 91_000, "at" => START + 1_000 }));
            runtime.completed(&call.work_id(), Object::new())
        }
    });
    let answer = f.runner_at(&clock).perform(&background(), change(), &following("quiet-gap")).await.unwrap();
    assert_eq!((answer.work_id.as_str(), f.runtime.count(Operation::Status)), ("quiet-gap", 2));
    let record = f.record().await;
    assert_eq!(
        (record.state, record.unanswered, f.runtime.count(Operation::Cancel)),
        (State::Finished, Nullable::Null, 0)
    );
}

/// The caller's own stop cut the read short: that says nothing about the session.
#[tokio::test]
async fn a_read_the_caller_cut_short_does_not_count_as_unanswered() {
    let Some(f) = Fixture::new().await else { return };
    let record = saved("live-work", obj! { "state" => "running", "startedAt" => 5 });
    f.put(&record).await;
    let (ctx, end) = crate::fixture::step();
    let end = Arc::new(std::sync::Mutex::new(Some(end)));
    f.runtime.on(Operation::Status, move |_, _| {
        drop(locked(&end).take());
        Err(Code::ProviderUnavailable.error())
    });
    let options = RunnerOptions { termination: std::time::Duration::from_millis(50), ..f.options() };
    let answer = f.runner_with(options).perform(&ctx, change(), &following("live-work")).await;
    assert_unresolved(&answer, Code::Cancelled);
    assert!(!f.record().await.unanswered.is_value());
}
