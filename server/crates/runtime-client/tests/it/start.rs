//! An execution is started at most once, and one that never started is told apart from one that may have.
//!
//! A call records its execution as prepared, then marks it sent and sends it. Another process may settle the prepared
//! record as never started in between: a later step that follows it (the retry of a state machine's task whose first
//! invocation still runs), or the read of a run's executions that confirms an unclear end. The late call then sends
//! nothing.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base::Result;
use cruntime::{RuntimeControlOperation as Operation, RuntimeError};
use cstore::RuntimeExecutionState as State;
use domain::Code;
use jsjson::Object;
use ports::{Lifecycle, Observation, Runner, StartRefused};
use runtime_client::{Reply, TransportFailure};

use crate::fixture::{
    Fixture, Steps, allowing, assert_code, assert_detached, assert_infrastructure, assert_ordinary,
    assert_unresolved, background, change, change_of, following, leave, locked, over, perform, ready_probe, step,
    told, until, until_answer, with_run,
};
use crate::stores::{Contended, HeldBack, Recording};

#[track_caller]
fn assert_refused<T>(answer: &Result<T>) {
    assert_code(answer, Code::Conflict);
    assert!(answer.as_ref().is_err_and(|error| error.has::<StartRefused>()), "{:?}", answer.as_ref().err());
}

/// The one execution ended without having been sent.
async fn assert_never_sent(f: &Fixture) {
    let record = f.record().await;
    assert_eq!(f.runtime.start_count(), 0);
    assert_eq!((record.state, record.terminated, record.active_ms), (State::Finished, true, Some(0.0)));
}

/// The state machine retried the task: its invocation follows the recorded execution, which is still prepared, settles it
/// and answers an infrastructure failure, so its run waits for a retry.
#[tokio::test]
async fn a_call_sends_nothing_once_a_later_step_settled_its_record_as_never_started() {
    let Some(f) = Fixture::new().await else { return };
    let (later, answers) = (f.other_runner(), Arc::new(Mutex::new(Vec::new())));
    let answered = answers.clone();
    let store = Recording::new(f.store.clone(), move |id| {
        let (later, answered) = (later.clone(), answered.clone());
        async move {
            let answer = later.perform(&background(), change(), &following(&id)).await;
            locked(&answered).push(answer);
        }
    });
    let late = f.runner_on(store, f.options());
    assert_refused(&late.perform(&background(), change(), &allowing(60_000.0)).await);
    assert_infrastructure(&locked(&answers)[0], Code::NotReady);
    assert_never_sent(&f).await;
}

/// The run was marked as having an unconfirmed end: its never-sent execution is settled, and the run's end counts as
/// established.
#[tokio::test]
async fn a_call_sends_nothing_once_reading_its_runs_executions_settled_its_record() {
    let Some(f) = Fixture::new().await else { return };
    let (reader, seen) = (f.other_runner(), Arc::new(Mutex::new(Vec::new())));
    let answered = seen.clone();
    let store = Recording::new(f.store.clone(), move |_| {
        let (reader, answered) = (reader.clone(), answered.clone());
        async move {
            let observed = reader.observe(&background(), "run", Arc::new(|_, _| {})).await;
            locked(&answered).push(observed.unwrap());
        }
    });
    let late = f.runner_on(store, f.options());
    assert_refused(&late.perform(&background(), change(), &allowing(60_000.0)).await);
    assert_eq!(*locked(&seen), [Observation::Ended]);
    assert_never_sent(&f).await;
}

/// A read of the run's executions, or a later step, read the record while it was prepared, and settles it only after the
/// call marked it sent: it changes nothing, and takes the execution for the running one it is.
#[tokio::test]
async fn a_record_that_was_marked_sent_is_never_settled_as_never_started() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let slow = HeldBack::new(f.store.clone());
    let settling = f.runner_on(slow.clone(), f.options());
    let calls = Arc::<Mutex<Option<_>>>::default();
    let (begun, read) = (calls.clone(), slow.clone());
    let store = Recording::new(f.store.clone(), move |id| {
        let (settling, begun, read) = (settling.clone(), begun.clone(), read.clone());
        async move {
            let observer = settling.clone();
            let observing =
                tokio::spawn(async move { observer.observe(&background(), "run", Arc::new(|_, _| {})).await });
            let later = perform(&settling, change(), following(&id));
            until(|| read.waiting() == 2).await;
            *locked(&begun) = Some((observing, later));
        }
    });
    let call = perform(&f.runner_on(store, f.options()), change(), allowing(60_000.0));
    until_answer(|| async { f.records().await.iter().any(|record| record.state == State::Running) }).await;
    let (observing, later) = locked(&calls).take().unwrap();
    slow.release();
    assert_eq!(over(observing).await.unwrap(), Observation::Running);
    let id = f.runtime.started().remove(0);
    until(|| f.runtime.count(Operation::Status) > 0).await;
    assert!(!f.record().await.terminated);
    f.runtime.complete(&id, Object::new());
    assert_eq!((over(call).await.unwrap().work_id, over(later).await.unwrap().work_id), (id.clone(), id));
    assert_eq!((f.runtime.start_count(), f.runtime.count(Operation::Cancel)), (1, 0));
}

#[tokio::test]
async fn a_run_that_no_longer_awaits_the_execution_sends_nothing() {
    let Some(f) = Fixture::new().await else { return };
    let steps = Arc::new(Steps { refuses_sending: true, ..Steps::allowing(60_000.0) });
    assert_refused(&f.perform(change(), told(&steps)).await);
    assert_never_sent(&f).await;
}

/// The late call shares its session with the execution the later step then started, so it leaves the session alone: a
/// retried step never stops a session in progress.
#[tokio::test]
async fn an_overtaken_call_leaves_the_session_its_request_shares() {
    for is_recorded in [false, true] {
        let Some(f) = Fixture::new().await else { return };
        f.runtime.hold();
        let later = f.other_runner();
        // The later step starts the round's execution and ends while it runs.
        let start = move || {
            let later = later.clone();
            async move {
                let (detach, _end) = step();
                let lifecycle = Lifecycle { detach: Some(detach), glance: true, ..allowing(60_000.0) };
                assert_detached(&later.perform(&background(), change_of("request-1"), &lifecycle).await);
            }
        };
        let (runner, lifecycle) = if is_recorded {
            let settling = f.other_runner();
            let store = Recording::new(f.store.clone(), move |id| {
                let (settling, start) = (settling.clone(), start.clone());
                async move {
                    let answer = settling.perform(&background(), change_of("request-1"), &following(&id)).await;
                    assert_infrastructure(&answer, Code::NotReady);
                    start().await;
                }
            });
            (f.runner_on(store, f.options()), allowing(60_000.0))
        } else {
            let steps = Steps::starting_after(move || {
                let start = start.clone();
                async move {
                    start().await;
                    Err(Code::Conflict.error())
                }
            });
            (f.runner.clone(), told(&Arc::new(steps)))
        };
        let answer = runner.perform(&background(), change_of("request-1"), &lifecycle).await;
        assert_code(&answer, Code::Conflict);
        assert_eq!((f.runtime.start_count(), f.runtime.stops()), (1, vec![]), "recorded: {is_recorded}");
    }
}

/// An execution whose sent mark was lost to contention never started: the call answers the contention, not a refused start,
/// and following it later is an infrastructure failure, which starts the round again.
#[tokio::test]
async fn a_call_whose_sent_mark_is_lost_to_contention_sends_nothing_and_is_started_again() {
    let Some(f) = Fixture::new().await else { return };
    let losses = Arc::<AtomicU32>::default();
    let next = losses.clone();
    // Only the transaction after the one that records the execution loses.
    let recording = Recording::new(f.store.clone(), move |_| {
        next.store(1, Ordering::SeqCst);
        std::future::ready(())
    });
    let runner = f.runner_on(Contended::losing(recording, &losses), f.options());
    let answer = runner.perform(&background(), change(), &allowing(60_000.0)).await;
    let error = answer.as_ref().err().unwrap();
    assert!(domain::contended(error) && !error.has::<StartRefused>(), "{error:?}");
    let id = f.record().await.id;
    assert_infrastructure(&f.perform(change(), following(&id)).await, Code::NotReady);
    assert_eq!((f.runtime.start_count(), f.runtime.count(Operation::Status)), (0, 0));
}

/// The caller stops waiting for the call right after its execution was recorded: the call goes on to its own ending, which
/// sends nothing and closes the record.
#[tokio::test]
async fn a_call_nobody_waits_for_any_more_still_ends_the_execution_it_recorded() {
    let Some(f) = Fixture::new().await else { return };
    let created = Arc::<AtomicUsize>::default();
    let (seen, (ctx, end)) = (created.clone(), step());
    let end = Arc::new(Mutex::new(Some(end)));
    let store = Recording::new(f.store.clone(), move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        drop(locked(&end).take());
        std::future::ready(())
    });
    let runner = f.runner_on(store, f.options());
    leave(runner.perform(&ctx, change(), &allowing(60_000.0)), || created.load(Ordering::SeqCst) == 1).await;
    until_answer(|| async { f.record().await.terminated }).await;
    assert_never_sent(&f).await;
}

/// The runtime's own readiness, grants and start: the work never ran, so its round is retried from the same point.
#[tokio::test]
async fn a_failure_of_the_runtime_before_the_work_starts_is_an_infrastructure_failure() {
    let mut in_error = ready_probe();
    in_error.error = Some(RuntimeError::NotReady);
    let mut other_codex = ready_probe();
    other_codex.readiness.codex = Some("codex-cli 0.1.0".to_owned());
    let refused = |code| move || Err(TransportFailure::rejected(code).into());
    let unanswered = || Err(TransportFailure::uncertain(Code::ProviderUnavailable).into());
    type Answer = Box<dyn Fn() -> Result<Reply> + Send + Sync>;
    let cases: [(Operation, Answer, Code); 6] = [
        (Operation::Probe, Box::new(move || Ok(Reply::Probe(in_error.clone()))), Code::NotReady),
        (Operation::Probe, Box::new(move || Ok(Reply::Probe(other_codex.clone()))), Code::ToolUnavailable),
        (Operation::Probe, Box::new(unanswered), Code::ProviderUnavailable),
        (Operation::Start, Box::new(refused(Code::ProviderUnavailable)), Code::ProviderUnavailable),
        (Operation::Start, Box::new(refused(Code::NotReady)), Code::NotReady),
        // The session still holds its finished task: it is not ready for this one until it is stopped.
        (Operation::Start, Box::new(refused(Code::Conflict)), Code::NotReady),
    ];
    for (operation, answer, code) in cases {
        let Some(f) = Fixture::new().await else { return };
        f.runtime.on(operation, move |_, _| answer());
        assert_infrastructure(&f.perform(change(), Lifecycle::default()).await, code);
        assert_eq!(f.runtime.count(Operation::Cancel), 0);
        assert!(f.records().await.iter().all(|record| record.terminated && record.active_ms == Some(0.0)));
    }
    let Some(f) = Fixture::new().await else { return };
    f.jobs.before_prepare(|| async { Err(Code::ProviderUnavailable.error()) });
    assert_infrastructure(&f.perform(change(), Lifecycle::default()).await, Code::ProviderUnavailable);
    assert_eq!((f.runtime.start_count(), f.records().await.len()), (0, 0));
}

/// A start that got no answer may run: it is followed, never sent again, and with no sign of the work its outcome is
/// unknown, so nothing else is started for it.
#[tokio::test]
async fn an_unanswered_start_is_neither_an_infrastructure_failure_nor_sent_again() {
    let Some(f) = Fixture::new().await else { return };
    for operation in [Operation::Start, Operation::Status, Operation::Cancel] {
        f.runtime.on(operation, |_, _| Err(TransportFailure::uncertain(Code::Forbidden).into()));
    }
    let answer = f.perform(change(), Lifecycle::default()).await;
    assert_unresolved(&answer, Code::Forbidden);
    assert_ordinary(&answer, Code::OutcomeUnknown);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated, f.runtime.count(Operation::Start)), (State::Unknown, false, 1));
}

#[tokio::test]
async fn admission_authority_and_pinned_version_failures_stay_ordinary_failures() {
    let Some(f) = Fixture::new().await else { return };
    let pinned = with_run(change(), "model", "a-different-model");
    assert_ordinary(&f.perform(pinned, Lifecycle::default()).await, Code::NotReady);

    let refusing = Steps::starting_after(|| async { Err(Code::NotReady.error()) });
    assert_ordinary(&f.perform(change(), told(&Arc::new(refusing))).await, Code::NotReady);

    // An explicit refusal of the request itself is not retried either.
    f.runtime.on(Operation::Start, |_, _| Err(TransportFailure::rejected(Code::InvalidInput).into()));
    assert_ordinary(&f.perform(change(), Lifecycle::default()).await, Code::InvalidInput);

    f.authority.refuse(Code::Forbidden);
    assert_ordinary(&f.perform(change(), Lifecycle::default()).await, Code::Forbidden);
    assert_eq!(f.runtime.start_count(), 0);
}

/// A request's rounds share a session, whose compute keeps its finished task until a stop. AgentCore processes one stop
/// for each token, so each round's stop is its own, and the next round can start.
#[tokio::test]
async fn a_requests_next_round_starts_after_a_lost_stop_of_its_session() {
    #[derive(Default)]
    struct Session {
        holds_task: bool,
        stopped_uses: Vec<String>,
        loses_next_stop: bool,
    }
    let Some(f) = Fixture::new().await else { return };
    let session = Arc::<Mutex<Session>>::default();
    let stopping = session.clone();
    f.runtime.on_stop(move |stopped_use| {
        let mut session = locked(&stopping);
        let stopped_use = stopped_use.expect("a shared session's use").to_owned();
        if std::mem::take(&mut session.loses_next_stop) || session.stopped_uses.contains(&stopped_use) {
            return;
        }
        session.stopped_uses.push(stopped_use);
        session.holds_task = false;
    });
    let starting = session.clone();
    f.runtime.on(Operation::Start, move |runtime, call| {
        if std::mem::replace(&mut locked(&starting).holds_task, true) {
            Err(TransportFailure::rejected(Code::Conflict))?;
        }
        runtime.normal(call)
    });
    let round = || f.perform(change_of("request-1"), Lifecycle::default());
    round().await.unwrap();
    round().await.unwrap();
    locked(&session).loses_next_stop = true;
    round().await.unwrap();
    // The refused round ran nothing and stopped the session itself, so its retry starts.
    assert_infrastructure(&round().await, Code::NotReady);
    round().await.unwrap();
}
