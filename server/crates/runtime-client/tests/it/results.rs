//! What an execution's end is taken for: its canonical output, or an outcome that stays unknown.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use cruntime::{
    ModelCall, Nullable, RuntimeControlOperation as Operation, RuntimeObservationPhase as ReportedPhase,
    RuntimeObservationState as ReportedState, RuntimeObservationUpload, RuntimeWorkResult,
};
use cstore::{RuntimeExecutionPhase as Phase, RuntimeExecutionState as State};
use domain::Code;
use jsjson::{Object, Value, obj};
use ports::{Lifecycle, ModelCallRound, Runner};
use runtime_client::{RunnerOptions, TransportFailure};
use tokio::sync::Semaphore;

use crate::fixture::{
    Fixture, OTHER_REVISION, Steps, allowing, assert_code, assert_infrastructure, assert_unresolved, background,
    change, following, leave, locked, over, perform, perform_in, pinned, review, running, step, told, until,
    until_answer, work,
};

fn kind_of(result: &RuntimeWorkResult) -> &'static str {
    result.candidate.kind.as_str()
}

/// The model calls of an execution, as its output states them and as they are reported.
pub fn model_calls() -> (Value, Vec<ModelCall>) {
    let text = r#"[{"model": "fixture-model", "startedAt": 1, "durationMs": 2, "inputTokens": 3, "outputTokens": 4,
        "input": [{"role": "user", "parts": [{"type": "text", "length": 18}]}], "output": [], "failed": false}]"#;
    (jsjson::parse(text).unwrap(), jsjson::decode(text.as_bytes()).unwrap())
}

#[tokio::test]
async fn the_reported_step_is_kept_while_the_execution_runs_and_cleared_once_it_ended() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let call = perform(&f.runner, change(), Lifecycle::default());
    until(|| f.runtime.start_count() == 1).await;
    let id = f.runtime.started().remove(0);
    let steps = [(ReportedPhase::Checking, Phase::Checking), (ReportedPhase::Evaluating, Phase::Evaluating)];
    for (reported, recorded) in steps {
        f.runtime.observe(&id, |observed| observed.phase = Nullable::Value(reported));
        until_answer(|| async {
            let record = f.record().await;
            record.state == State::Running && record.phase == Nullable::Value(recorded)
        })
        .await;
    }
    f.runtime.complete(&id, Object::new());
    assert_eq!(kind_of(&over(call).await.unwrap().result), "change");
    let record = f.record().await;
    assert_eq!((record.state, record.phase), (State::Finished, Nullable::Null));
}

#[tokio::test]
async fn a_lost_start_and_failing_status_reads_collect_the_original_result_without_another_start() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    f.runtime.on(Operation::Start, |runtime, call| {
        runtime.normal(call)?;
        Err(Code::ProviderUnavailable.error())
    });
    f.runtime.on(Operation::Status, |_, _| Err(Code::NotFound.error()));
    let (reads, runtime) = (AtomicUsize::new(0), f.runtime.clone());
    f.jobs.on_result(move |stored| {
        let is_third = reads.fetch_add(1, Ordering::SeqCst) == 2;
        Ok(if is_third { Some(runtime.complete(&runtime.started()[0], Object::new())) } else { stored })
    });
    assert_eq!(kind_of(&f.perform(change(), Lifecycle::default()).await.unwrap().result), "change");
    assert_eq!((f.runtime.count(Operation::Start), f.runtime.count(Operation::Cancel)), (1, 0));
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Finished, true));
    // The runtime never reported when it started.
    assert_eq!((record.active_ms, record.started_at), (Some(25.0), None));
}

/// The caller stops waiting for the call while its start is under way: the execution is still followed to its end.
#[tokio::test]
async fn an_execution_whose_caller_left_during_its_start_is_still_collected() {
    let Some(f) = Fixture::new().await else { return };
    let gate = Arc::new(Semaphore::new(0));
    let held = gate.clone();
    f.runtime.on_later(Operation::Start, move |runtime, call| {
        let held = held.clone();
        async move {
            held.acquire().await.unwrap().forget();
            runtime.normal(&call)
        }
    });
    leave(f.perform(change(), Lifecycle::default()), || f.runtime.count(Operation::Start) == 1).await;
    gate.add_permits(1);
    until_answer(|| async { f.record().await.collected == Some(true) }).await;
    assert_eq!((f.runtime.start_count(), f.runtime.count(Operation::Cancel)), (1, 0));
}

#[tokio::test]
async fn an_upload_after_the_termination_is_awaited_without_a_cancel_or_an_early_stop() {
    let Some(f) = Fixture::new().await else { return };
    let output = Arc::<Mutex<Option<Bytes>>>::default();
    let (uploading, jobs) = (output.clone(), f.jobs.clone());
    f.runtime.on(Operation::Start, move |runtime, call| {
        runtime.normal(call)?;
        *locked(&uploading) = Some(jobs.take_output(&call.work_id()));
        runtime.observe(&call.work_id(), |observed| {
            observed.state = ReportedState::Running;
            observed.upload = None;
        });
        runtime.report(&call.work_id())
    });
    let (reads, runtime) = (AtomicUsize::new(0), f.runtime.clone());
    f.jobs.on_result(move |_| {
        assert_eq!(runtime.stops(), Vec::<String>::new());
        let is_uploaded = reads.fetch_add(1, Ordering::SeqCst) >= 2;
        Ok(locked(&output).clone().filter(|_| is_uploaded))
    });
    f.perform(change(), Lifecycle::default()).await.unwrap();
    assert_eq!((f.runtime.count(Operation::Cancel), f.runtime.stops().len()), (0, 1));
}

#[tokio::test]
async fn a_failed_stop_erases_neither_a_verified_result_nor_a_known_rejection() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.fail_stops("raw-stop-error");
    assert_eq!(kind_of(&f.perform(change(), Lifecycle::default()).await.unwrap().result), "change");

    let Some(f) = Fixture::new().await else { return };
    f.runtime.fail_stops("raw-stop-error");
    f.runtime.on(Operation::Start, |_, _| Err(TransportFailure::rejected(Code::NotReady).into()));
    assert_infrastructure(&f.perform(change(), Lifecycle::default()).await, Code::NotReady);
    let record = f.record().await;
    assert_eq!((record.terminated, record.active_ms), (true, Some(0.0)));
    assert_eq!(f.runtime.count(Operation::Cancel), 0);
}

#[tokio::test]
async fn a_permission_failure_is_kept_without_claiming_that_an_unknown_cleanup_was_safe() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let authority = f.authority.clone();
    f.runtime.on(Operation::Start, move |runtime, call| {
        authority.refuse(Code::Forbidden);
        runtime.normal(call)
    });
    f.runtime.on(Operation::Cancel, |_, _| Err(Code::ProviderUnavailable.error()));
    assert_unresolved(&f.perform(change(), Lifecycle::default()).await, Code::Forbidden);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Unknown, false));
}

/// A round that ended without a result fails the call with its error, a review answers, and a receiver that fails changes
/// neither: the calls are evidence only.
#[tokio::test]
async fn the_model_calls_of_every_output_are_reported_and_the_answer_stays_the_same() {
    let Some(f) = Fixture::new().await else { return };
    let (written, calls) = model_calls();
    let failing = obj! { "result" => Value::Null, "error" => "tool_unavailable", "modelCalls" => written.clone() };
    f.runtime.on(Operation::Start, move |runtime, call| {
        runtime.normal(call)?;
        runtime.completed(&call.work_id(), failing.clone())
    });
    let failed = Arc::new(Steps::allowing(60_000.0));
    assert_code(&f.perform(change(), told(&failed)).await, Code::ToolUnavailable);
    let round = |work_id: &str, model: Option<&str>, interrupted| ModelCallRound {
        work_id: work_id.to_owned(),
        model: model.map(str::to_owned),
        calls: calls.clone(),
        interrupted,
    };
    assert_eq!(failed.rounds(), [round(&failed.started()[0], None, true)]);

    let answering = obj! { "modelCalls" => written };
    f.runtime.on(Operation::Start, move |runtime, call| {
        runtime.normal(call)?;
        runtime.completed(&call.work_id(), answering.clone())
    });
    let reviewed = Arc::new(Steps::allowing(60_000.0));
    let answer = f.assess(review(Some("run")), told(&reviewed)).await.unwrap();
    assert_eq!(reviewed.rounds(), [round(&reviewed.started()[0], Some(&answer.model), false)]);

    let losing = Arc::new(Steps { loses_model_calls: true, ..Steps::allowing(60_000.0) });
    assert_eq!(kind_of(&f.perform(change(), told(&losing)).await.unwrap().result), "change");
}

#[tokio::test]
async fn incomplete_work_is_answered_as_interrupted_but_an_incomplete_review_is_never_an_assessment() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.on(Operation::Start, |runtime, call| {
        runtime.normal(call)?;
        runtime.completed(&call.work_id(), obj! { "error" => "budget_exhausted" })
    });
    let answer = f.perform(work("baseline", 60_000.0), Lifecycle::default()).await.unwrap();
    assert_eq!((kind_of(&answer.result), answer.result.interrupted), ("baseline", Some(true)));
    assert_code(&f.assess(review(None), Lifecycle::default()).await, Code::BudgetExhausted);
}

/// A check run answers the runtime's own execution of the checks.
#[tokio::test]
async fn checks_answer_what_the_runtime_ran() {
    let Some(f) = Fixture::new().await else { return };
    let check = obj! {
        "snapshot" => review(None).member("snapshot").clone(),
        "checks" => jsjson::arr![obj! { "name" => "unit", "command" => jsjson::arr!["npm", "test"], "kind" => "test" }],
        "remainingMs" => 60_000,
        "scope" => obj! { "projectId" => "project", "actorId" => "actor", "runId" => "run" },
    };
    let answer = f.runner.check(&background(), check, &Lifecycle::default()).await.unwrap();
    assert!(answer.checks.is_empty());
    // The scope is the control side's own: the runtime is not sent it.
    assert_eq!(f.jobs.inputs()[0].get("scope"), None);
    assert_eq!(f.record().await.kind.as_str(), "check");
}

#[tokio::test]
async fn the_reported_upload_is_checked_before_a_result_is_answered() {
    let digest = |upload: &mut RuntimeObservationUpload| upload.sha256 = "f".repeat(64);
    let size = |upload: &mut RuntimeObservationUpload| upload.bytes += 1;
    let forgeries: [fn(&mut RuntimeObservationUpload); 2] = [digest, size];
    for forge in forgeries {
        let Some(f) = Fixture::new().await else { return };
        f.runtime.on(Operation::Start, move |runtime, call| {
            runtime.normal(call)?;
            runtime.observe(&call.work_id(), |observed| forge(observed.upload.as_mut().unwrap()));
            runtime.report(&call.work_id())
        });
        assert_unresolved(&f.perform(change(), Lifecycle::default()).await, Code::Conflict);
    }
}

/// An object at the record's output key is no result by being there: one of another job, input or image, of another kind of
/// work, or one that does not say its work ended, ends no execution.
#[tokio::test]
async fn a_forged_output_object_is_never_a_result() {
    let forgeries = [
        obj! { "workId" => "other-work" },
        obj! { "inputDigest" => "e".repeat(64) },
        obj! { "revision" => OTHER_REVISION },
        obj! { "terminated" => false },
        obj! { "result" => obj! { "checks" => Vec::<Value>::new() } },
    ];
    for forgery in forgeries {
        let Some(f) = Fixture::new().await else { return };
        let record = running("live-work");
        f.put(&record).await;
        f.put_output(&record, forgery.clone());
        assert_unresolved(&f.perform(change(), following("live-work")).await, Code::Conflict);
        assert_ne!(f.record().await.state, State::Finished, "{}", forgery.to_json());
    }
}

/// The runtime answers about something else than the execution that was asked about, or changes what it said of it: the
/// answer is not taken in.
#[tokio::test]
async fn an_observation_of_another_execution_is_a_conflict() {
    type Forge = fn(&mut cruntime::RuntimeObservation);
    let forgeries: [Forge; 6] = [
        |observed| observed.work_id = "other-work".to_owned(),
        |observed| observed.session_id = "milo-work-other".to_owned(),
        |observed| observed.input_digest = "e".repeat(64),
        |observed| observed.revision = OTHER_REVISION.to_owned(),
        |observed| observed.started_at = Some(6),
        // An ended state without a confirmed termination and upload.
        |observed| observed.state = ReportedState::Succeeded,
    ];
    for forge in forgeries {
        let Some(f) = Fixture::new().await else { return };
        let record = running("live-work");
        f.put(&record).await;
        let mut observed = crate::fixture::observation(&record);
        forge(&mut observed);
        for operation in [Operation::Status, Operation::Cancel] {
            let observed = observed.clone();
            f.runtime.on(operation, move |_, _| Ok(runtime_client::Reply::Observation(observed.clone())));
        }
        let options = RunnerOptions { termination: Duration::from_millis(50), ..f.options() };
        let answer = f.runner_with(options).perform(&background(), change(), &following("live-work")).await;
        assert_unresolved(&answer, Code::Conflict);
        assert_eq!(f.record().await.state, State::Unknown);
    }
}

#[tokio::test]
async fn the_callers_allowance_is_enforced_and_the_interrupted_candidate_kept() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let answer = f.perform(work("baseline", 300.0), Lifecycle::default()).await.unwrap();
    assert_eq!((kind_of(&answer.result), answer.result.interrupted), ("baseline", Some(true)));
    let record = f.record().await;
    assert_eq!((record.terminated, record.active_ms), (true, Some(25.0)));
    assert_eq!(f.runtime.count(Operation::Cancel), 1);
}

/// Turning the stall judgement off leaves the allowance as the bound of quiet work.
#[tokio::test]
async fn the_allowance_still_ends_quiet_work_whose_stall_judgement_is_off() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    f.runtime.on(Operation::Status, |runtime, call| {
        runtime.observe(&call.work_id(), |observed| observed.quiet_ms = Some(900_000));
        runtime.normal(call)
    });
    let answer = f.perform(pinned(work("change", 300.0), 0.0), Lifecycle::default()).await.unwrap();
    assert_eq!((answer.result.interrupted, answer.result.stalled), (Some(true), None));
    assert_eq!((f.runtime.count(Operation::Cancel), f.runtime.count(Operation::Stall)), (1, 0));
    assert!(f.record().await.terminated);
}

#[tokio::test]
async fn a_hung_cancel_is_bounded_by_the_cleanup_grace_and_leaves_the_end_unknown() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    f.runtime.on_later(Operation::Cancel, |_, call| async move { Err(call.ctx.done().await) });
    let runner = f.runner_with(RunnerOptions { termination: Duration::from_millis(300), ..f.options() });
    let (ctx, end) = step();
    let call = perform_in(&ctx, &runner, change(), Lifecycle::default());
    until(|| f.runtime.start_count() == 1).await;
    end.cancel();
    assert_unresolved(&over(call).await, Code::Cancelled);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Unknown, false));
    // The grace is over, and a stop would prove nothing.
    assert_eq!(f.runtime.stops(), Vec::<String>::new());
}

#[tokio::test]
async fn a_reported_unknown_outcome_is_no_incomplete_success() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.on(Operation::Start, |runtime, call| {
        runtime.normal(call)?;
        runtime.completed(&call.work_id(), obj! { "error" => "outcome_unknown" })
    });
    assert_unresolved(&f.perform(change(), Lifecycle::default()).await, Code::OutcomeUnknown);
    assert_eq!(f.record().await.state, State::Unknown);
}

/// The runtime reports the model and the tool it runs; a result by others is not its work's.
#[tokio::test]
async fn a_result_by_another_model_or_of_another_kind_of_run_is_a_conflict() {
    let baseline = crate::fixture::result_of(&obj! { "kind" => "perform", "work" => work("baseline", 1.0) });
    let results = [
        crate::fixture::change_result().with("model", "another-model"),
        crate::fixture::change_result().with("toolVersion", "codex-cli 0.1.0"),
        baseline,
    ];
    for result in results {
        let Some(f) = Fixture::new().await else { return };
        f.runtime.on(Operation::Start, move |runtime, call| {
            runtime.normal(call)?;
            runtime.completed(&call.work_id(), obj! { "result" => result.clone() })
        });
        assert_code(&f.perform(change(), allowing(60_000.0)).await, Code::Conflict);
    }
}
