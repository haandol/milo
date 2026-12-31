//! What must hold before an execution is started, and what of its input is fixed then.

use std::sync::{Arc, Mutex};

use cruntime::{RuntimeControlOperation as Operation, RuntimeError};
use cstore::RuntimeExecutionState as State;
use domain::Code;
use jsjson::{Object, Value, obj};
use ports::{Lifecycle, Runner, Scope};
use runtime_client::{MAX_ACTIVE_MS, Reply};
use store::Kind;
use tokio::sync::Semaphore;

use crate::fixture::{
    Fixture, IMAGE_REVISION, RUNTIME_ARN, Steps, allowing, assert_code, assert_detached, background, change, ended,
    locked, over, perform, ready_probe, review, step, told, until, with_run, work,
};

#[tokio::test]
async fn the_probe_answers_before_the_work_is_charged_and_the_refreshed_allowance_is_frozen() {
    let Some(f) = Fixture::new().await else { return };
    let gate = Arc::new(Semaphore::new(0));
    let held = gate.clone();
    f.runtime.on_later(Operation::Probe, move |runtime, call| {
        let held = held.clone();
        async move {
            held.acquire().await.unwrap().forget();
            runtime.normal(&call)
        }
    });
    let steps = Arc::new(Steps::allowing(12_345.0));
    let call = perform(&f.runner, change(), told(&steps));
    until(|| f.runtime.operations().len() == 1).await;
    assert_eq!((steps.waits(), steps.started().len(), f.jobs.prepares()), (1, 0, 0));
    gate.add_permits(1);
    assert_eq!(over(call).await.unwrap().result.candidate.kind.as_str(), "change");
    assert_eq!(steps.started(), f.runtime.started());
    assert_eq!(f.jobs.inputs()[0].object("work").unwrap().number("remainingMs"), Some(12_345.0));
}

/// The tokens left in the caller's allowance travel with the frozen work for its model gateway; without an answer the work
/// carries no token limit.
#[tokio::test]
async fn the_tokens_left_in_the_allowance_are_frozen_with_the_work() {
    for (tokens, frozen) in [(Some(777.0), Some(777.0)), (Some(-5.0), Some(0.0)), (None, None)] {
        let Some(f) = Fixture::new().await else { return };
        let steps = Arc::new(Steps { tokens, ..Steps::allowing(12_345.0) });
        f.perform(change(), told(&steps)).await.unwrap();
        assert_eq!(f.jobs.inputs()[0].object("work").unwrap().number("remainingTokens"), frozen);
    }
}

/// The caller records the round in its run when it is told that the execution starts, so the runtime works with the run
/// as it is recorded then. Of it, too, only what the runtime contract defines is sent.
#[tokio::test]
async fn the_run_recorded_at_the_start_replaces_the_one_the_input_was_built_with() {
    let Some(f) = Fixture::new().await else { return };
    let recorded = with_run(with_run(change(), "rounds", 2), "conductorNotes", "not of the contract");
    let steps = Arc::new(Steps { run: recorded.object("run").cloned(), ..Steps::allowing(60_000.0) });
    f.perform(change(), told(&steps)).await.unwrap();
    let inputs = f.jobs.inputs();
    let sent = inputs[0].object("work").unwrap().object("run").unwrap();
    assert_eq!(sent.number("rounds"), Some(2.0));
    assert_eq!(sent.get("conductorNotes"), None);
    let mut expected = change();
    expected.object_mut("run").unwrap().set("rounds", 2);
    assert_eq!(Some(sent), expected.object("run"));
    // Without a newer run the input's own is sent.
    f.perform(change(), allowing(60_000.0)).await.unwrap();
    assert_eq!(f.jobs.inputs()[1].object("work").unwrap().object("run"), change().object("run"));
}

/// The refreshed run is pinned to a model the runtime no longer has: nothing is sent.
#[tokio::test]
async fn a_run_recorded_at_the_start_that_pins_another_model_is_refused() {
    let Some(f) = Fixture::new().await else { return };
    let recorded = with_run(change(), "model", "a-different-model");
    let steps = Arc::new(Steps { run: recorded.object("run").cloned(), ..Steps::allowing(60_000.0) });
    assert_code(&f.perform(change(), told(&steps)).await, Code::NotReady);
    assert_eq!((f.jobs.prepares(), f.runtime.start_count()), (0, 0));
}

#[tokio::test]
async fn a_runtime_without_the_pinned_tools_is_refused_before_the_work_is_charged() {
    let mut in_error = ready_probe();
    in_error.error = Some(RuntimeError::NotReady);
    let mut other_codex = ready_probe();
    other_codex.readiness.codex = Some("codex-cli 0.1.0".to_owned());
    let mut other_ontology = ready_probe();
    other_ontology.readiness.ontology_writer = Some("0.10.0".to_owned());
    let mut other_image = ready_probe();
    other_image.revision = "b".repeat(40);
    let mut no_model = ready_probe();
    no_model.model = " ".to_owned();
    let cases = [
        (in_error, change(), Code::NotReady),
        (other_codex, change(), Code::ToolUnavailable),
        (other_ontology, change(), Code::ToolUnavailable),
        (other_image, change(), Code::NotReady),
        (no_model, change(), Code::ToolUnavailable),
        (ready_probe(), with_run(change(), "model", "a-different-model"), Code::NotReady),
        (ready_probe(), with_run(change(), "toolVersion", "codex-cli 0.1.0"), Code::NotReady),
    ];
    for (probe, input, code) in cases {
        let Some(f) = Fixture::new().await else { return };
        f.runtime.on(Operation::Probe, move |_, _| Ok(Reply::Probe(probe.clone())));
        f.runtime.fail_stops("raw-provider-secret");
        let steps = Arc::new(Steps::allowing(1_000.0));
        assert_code(&f.perform(input, told(&steps)).await, code);
        assert_eq!((steps.started().len(), f.jobs.prepares(), f.records().await.len()), (0, 0, 0));
        // The probed session is not left running.
        assert_eq!(f.runtime.stops().len(), 1);
    }
}

/// A management screen shows the ADR tool as needing preparation.
#[tokio::test]
async fn a_missing_or_other_adr_writer_reports_no_tool_and_starts_no_work() {
    for version in [Some("0.10.0".to_owned()), None] {
        let Some(f) = Fixture::new().await else { return };
        let mut probe = ready_probe();
        probe.readiness.adr_writer = version;
        f.runtime.on(Operation::Probe, move |_, _| Ok(Reply::Probe(probe.clone())));
        assert_eq!(f.runner.readiness(&background()).await.unwrap(), Default::default());
        let steps = Arc::new(Steps::allowing(1_000.0));
        assert_code(&f.perform(work("baseline", 60_000.0), told(&steps)).await, Code::ToolUnavailable);
        assert_eq!((steps.started().len(), f.jobs.prepares(), f.runtime.start_count()), (0, 0, 0));
    }
}

#[tokio::test]
async fn work_whose_authority_is_refused_at_first_reaches_no_runtime() {
    let Some(f) = Fixture::new().await else { return };
    f.authority.refuse(Code::Forbidden);
    assert_code(&f.perform(change(), Lifecycle::default()).await, Code::Forbidden);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
}

/// The scope is the work's own: of its run, or of the task without one.
#[tokio::test]
async fn the_scope_of_the_work_is_checked_before_each_transmission() {
    let Some(f) = Fixture::new().await else { return };
    let scope = |run_id: Option<&str>| Scope {
        project_id: "project".to_owned(),
        actor_id: "actor".to_owned(),
        run_id: run_id.map(str::to_owned),
    };
    f.perform(change(), Lifecycle::default()).await.unwrap();
    let checked = f.authority.scopes();
    // Before the probe, the preparation, the record, the start, and with each read of the work.
    assert!(checked.len() >= 6, "{checked:?}");
    assert!(checked.iter().all(|checked| *checked == scope(Some("run"))), "{checked:?}");
    f.assess(review(None), Lifecycle::default()).await.unwrap();
    assert!(f.authority.scopes()[checked.len()..].iter().all(|checked| *checked == scope(None)));
}

#[tokio::test]
async fn an_allowance_no_execution_can_have_is_refused_before_anything_is_prepared() {
    let too_long = MAX_ACTIVE_MS as f64 + 1.0;
    let cases = [(too_long, Code::NotReady), (0.0, Code::BudgetExhausted), (f64::NAN, Code::BudgetExhausted)];
    for (allowance_ms, code) in cases {
        let Some(f) = Fixture::new().await else { return };
        assert_code(&f.perform(change(), allowing(allowance_ms)).await, code);
        assert_eq!((f.jobs.prepares(), f.runtime.start_count()), (0, 0));
    }
}

/// The caller undoes its round reservation when it is told that the work waits; nothing more is reported.
#[tokio::test]
async fn work_with_more_time_than_the_service_has_is_refused_after_waiting_without_a_probe() {
    let too_long = MAX_ACTIVE_MS as f64 + 1.0;
    for (remaining_ms, code) in [(too_long, Code::NotReady), (0.0, Code::BudgetExhausted)] {
        let Some(f) = Fixture::new().await else { return };
        let steps = Arc::new(Steps::allowing(too_long));
        assert_code(&f.perform(work("change", remaining_ms), told(&steps)).await, code);
        assert_eq!((steps.waits(), steps.started().len()), (1, 0));
        assert_eq!((f.runtime.operations(), f.jobs.prepares()), (vec![], 0));
    }
}

#[tokio::test]
async fn only_exact_sha1_and_sha256_source_identities_are_accepted() {
    let Some(f) = Fixture::new().await else { return };
    for (length, is_accepted) in [(40, true), (41, false), (63, false), (64, true)] {
        let sha = "a".repeat(length);
        let mut input = with_run(change(), "sourceSha", &*sha);
        input.object_mut("snapshot").unwrap().set("sha", &*sha);
        let answer = f.perform(input, Lifecycle::default()).await;
        if is_accepted {
            answer.unwrap();
        } else {
            assert_code(&answer, Code::InvalidInput);
        }
    }
    assert_eq!(f.runtime.start_count(), 2);
}

#[tokio::test]
async fn authority_refused_once_the_execution_is_recorded_sends_no_start_and_ends_its_record() {
    let Some(f) = Fixture::new().await else { return };
    let store = f.store.clone();
    f.authority.on_check(move || {
        let store = store.clone();
        async move {
            let records = store.list(&background(), Kind::RuntimeExecutions, None).await?;
            let is_sent = |record: &Object| record.text("state") == "sent";
            domain::ensure(!records.iter().any(|raw| is_sent(&raw.object().unwrap())), Code::Forbidden)
        }
    });
    f.runtime.fail_stops("stop also failed");
    assert_code(&f.perform(change(), Lifecycle::default()).await, Code::Forbidden);
    let record = f.record().await;
    assert_eq!(f.runtime.start_count(), 0);
    assert_eq!((record.state, record.terminated, record.active_ms), (State::Finished, true, Some(0.0)));
}

#[tokio::test]
async fn the_exact_job_and_target_are_recorded_before_the_start_and_no_grant_is() {
    let Some(f) = Fixture::new().await else { return };
    let store = f.store.clone();
    f.runtime.on_later(Operation::Start, move |runtime, call| {
        let store = store.clone();
        async move {
            let records = store.list(&background(), Kind::RuntimeExecutions, None).await?;
            let record = records[0].object().unwrap();
            let expected = obj! {
                "state" => "sent",
                "id" => call.work_id(),
                "sessionId" => &call.session,
                "inputDigest" => &call.control.input.as_ref().unwrap().sha256,
                "imageRevision" => IMAGE_REVISION,
                "runtimeArn" => RUNTIME_ARN,
                "startedAt" => Value::Null,
            };
            for (member, value) in expected.iter() {
                assert_eq!(record.get(member), Some(value));
            }
            runtime.normal(&call)
        }
    });
    f.perform(change(), Lifecycle::default()).await.unwrap();
    assert_eq!(f.runtime.start_count(), 1);
    let record = f.record().await;
    assert_eq!((record.state, record.terminated), (State::Finished, true));
    assert_eq!((record.active_ms, record.started_at, record.completed_at), (Some(25.0), Some(10.0), Some(35.0)));
    let text = f.stored().await.to_json();
    for forbidden in ["https://", "secret-input-grant", "secret-output-policy", "Policy", "expiresAt"] {
        assert!(!text.contains(forbidden), "the record keeps {forbidden}: {text}");
    }
}

#[tokio::test]
async fn nothing_starts_once_the_step_already_ended() {
    let Some(f) = Fixture::new().await else { return };
    let steps = Arc::new(Steps::allowing(60_000.0));
    let lifecycle = Lifecycle { detach: Some(ended()), ..told(&steps) };
    assert_detached(&f.perform(change(), lifecycle).await);
    assert_eq!((f.runtime.start_count(), steps.started().len(), f.records().await.len()), (0, 0, 0));
}

/// The step ends while the runtime is probed: the session it probed is stopped, and nothing was charged.
#[tokio::test]
async fn nothing_starts_once_the_step_ends_during_the_probe() {
    let Some(f) = Fixture::new().await else { return };
    let (detach, end) = step();
    let end = Arc::new(Mutex::new(Some(end)));
    f.runtime.on(Operation::Probe, move |runtime, call| {
        drop(locked(&end).take());
        runtime.normal(call)
    });
    let steps = Arc::new(Steps::allowing(60_000.0));
    let lifecycle = Lifecycle { detach: Some(detach), ..told(&steps) };
    assert_detached(&f.perform(change(), lifecycle).await);
    assert_eq!((f.runtime.start_count(), steps.started().len(), f.jobs.prepares()), (0, 0, 0));
    assert_eq!(f.runtime.stops().len(), 1);
}
