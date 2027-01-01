//! A session's job, from its start to its uploaded output.

use std::sync::Arc;
use std::time::Duration;

use cruntime::{RuntimeError, RuntimeObservationPhase, RuntimeProbeReadiness};
use rt_app::{PORT, Service};
use rt_grants::validate_grants;
use rt_task::Outcome;
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use crate::support::{
    Harness, KEY, MAX_ACTIVE_MS, OTHER_REVISION, REVISION, Round, SESSION, Setup, Work, assert_matches, control_of,
    digest, eventually, json_of, matches, pass, perform, perform_within, policy, probe, ready, refusal, work_input,
};

#[tokio::test]
async fn a_start_answers_before_its_work_and_only_actual_work_counts_as_active() {
    assert_eq!(PORT, 8080);
    let hold = CancellationToken::new();
    let work = Arc::new(Work { hold: hold.clone(), ..Work::default() });
    let runtime = Harness::with(work.clone(), Setup { input: perform(60_000), ..Setup::default() }).await;
    assert!(!runtime.is_busy().await);
    assert_matches(&runtime.start_job().await, json!({ "state": "starting", "startedAt": null, "activeMs": 0 }));
    eventually(|| async { work.inputs().len() == 1 }).await;
    pass(Duration::from_secs(30)).await;
    assert_matches(&runtime.status().await, json!({ "state": "starting", "startedAt": null, "activeMs": 0 }));
    assert_eq!(runtime.key_loads(), 0, "the model key was read before the native isolation was ready");
    assert!(runtime.is_busy().await);
    hold.cancel();
    runtime.running().await;
    pass(Duration::from_secs(30)).await;
    let active = runtime.status().await["activeMs"].as_i64().unwrap();
    assert!((30_000..60_000).contains(&active), "{active}");
    assert!(runtime.provider.uploads().is_empty());
    work.release();
    assert_matches(
        &runtime.settled().await,
        json!({ "state": "succeeded", "terminated": true, "activeMs": 10, "upload": { "confirmed": true } }),
    );
    assert!(!runtime.is_busy().await);
}

#[tokio::test]
async fn a_status_answers_the_step_the_running_work_reports() {
    let work = Arc::new(Work { phase: Some(RuntimeObservationPhase::Checking), ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    runtime.start_job().await;
    let checking = json!({ "state": "running", "phase": "checking" });
    eventually(|| async { matches(&runtime.status().await, &checking) }).await;
    work.release();
    assert_matches(&runtime.settled().await, json!({ "state": "succeeded", "terminated": true }));
}

#[tokio::test]
async fn equal_starts_are_one_job_and_altered_ones_are_refused() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    let start = json_of(&runtime.start);
    let (first, second) = tokio::join!(runtime.call(&start), runtime.call(&start));
    assert_eq!((first.0, second.0), (200, 200));
    eventually(|| async { work.inputs().len() == 1 }).await;
    let altered = runtime.changed_start(|start| {
        let expires_at = &mut start["output"]["expiresAt"];
        *expires_at = (expires_at.as_i64().unwrap() + 1).into();
    });
    let mut other_revision = control_of(&runtime.start, "status");
    other_revision["expectedRevision"] = OTHER_REVISION.into();
    let mut other_job = control_of(&runtime.start, "cancel");
    other_job["workId"] = "other-work".into();
    let mut other_input = control_of(&runtime.start, "cancel");
    other_input["inputDigest"] = "b".repeat(64).into();
    for (control, code) in
        [(altered, "conflict"), (other_revision, "not_ready"), (other_job, "conflict"), (other_input, "conflict")]
    {
        assert_eq!(runtime.call(&control).await, (409, json!({ "version": 1, "error": code })), "{control}");
    }
    let cancel = control_of(&runtime.start, "cancel");
    assert_eq!(runtime.call_as(&cancel, "another-runtime-session").await.0, 409);
    work.release();
    let settled = runtime.settled().await;
    assert_eq!(settled["state"], "succeeded");
    assert_eq!(runtime.start_job().await, settled);
    assert_eq!((work.inputs().len(), runtime.provider.reads(), runtime.provider.uploads().len()), (1, 1, 1));
}

#[tokio::test]
async fn an_output_has_the_calls_the_gateway_recorded_without_the_key_and_the_text() {
    let work = Arc::new(Work { requests: 1, ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    work.release();
    runtime.start_job().await;
    runtime.settled().await;
    let output = runtime.output();
    assert_eq!(output["result"], json_of(&Work::result(json!({}))));
    let parts = json!([{ "type": "text", "length": "Fix the guide.".len() }]);
    assert_matches(
        &output["modelCalls"],
        json!([{ "model": "fixture-model", "input": [{ "role": "user", "parts": parts }], "output": [], "failed": false }]),
    );
    let uploaded = &runtime.provider.uploads()[0];
    assert!(!uploaded.contains(KEY) && !uploaded.contains("Fix the guide."), "{uploaded}");
}

/// Work whose model calls used the tokens left in its allowance stops as it does at the end of its active time: the
/// gateway refuses its later calls, and its result keeps what it did, marked interrupted, with the usage the gateway
/// counted where Codex reported less.
#[tokio::test]
async fn work_that_used_its_tokens_stops() {
    let work = Arc::new(Work { requests: 2, ..Work::default() });
    let runtime =
        Harness::with(work.clone(), Setup { input: perform_within(60_000, 100), ..Setup::default() }).await;
    runtime.start_job().await;
    assert_matches(&runtime.settled().await, json!({ "state": "failed", "error": "budget_exhausted" }));
    assert_eq!(work.answered(), [200, 403]);
    let usage = json!({ "inputTokens": 120, "outputTokens": 30, "totalTokens": 150 });
    assert_matches(
        &runtime.output(),
        json!({
            "error": "budget_exhausted", "terminated": true, "result": { "interrupted": true, "usage": usage },
        }),
    );
}

/// A stopped work's usage is never fewer than the tokens its model calls used: what Codex reported stands when it is
/// more, and what the gateway counted stands when it is more or when Codex reported none, whichever part of the
/// allowance ended the work.
#[tokio::test]
async fn the_usage_of_stopped_work_is_the_larger_count() {
    let counted = json!({ "inputTokens": 120, "outputTokens": 30, "totalTokens": 150 });
    let more = json!({ "inputTokens": 200, "outputTokens": 50, "totalTokens": 250 });
    let less = json!({ "inputTokens": 1, "outputTokens": 2 });
    for (reported, expected, ends_by_tokens) in [
        (more.clone(), more, true),
        (less, counted.clone(), true),
        (Value::Null, counted.clone(), true),
        (Value::Null, counted, false),
    ] {
        let outcome = Work::ended(Work::result(json!({ "usage": reported })));
        let work = Arc::new(Work { requests: 1, outcome, ..Work::default() });
        let input = if ends_by_tokens { perform_within(60_000, 100) } else { perform(60_000) };
        let runtime = Harness::with(work.clone(), Setup { input, ..Setup::default() }).await;
        runtime.start_job().await;
        if !ends_by_tokens {
            eventually(|| async { work.answered().len() == 1 }).await;
            assert_eq!(runtime.status().await["state"], "running");
            pass(Duration::from_secs(60)).await;
        }
        runtime.settled().await;
        assert_matches(
            &runtime.output(),
            json!({ "error": "budget_exhausted", "terminated": true, "result": { "usage": expected } }),
        );
    }
}

#[tokio::test]
async fn an_output_is_bound_to_its_job_input_and_revision_and_the_observation_has_no_secret() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    work.release();
    runtime.start_job().await;
    let settled = runtime.settled().await;
    let (work_id, input_digest) = (&runtime.start.work_id, &runtime.start.input.sha256);
    assert_matches(
        &runtime.output(),
        json!({
            "workId": work_id, "inputDigest": input_digest, "revision": REVISION, "activeMs": 10, "terminated": true,
            "error": null, "result": json_of(&Work::result(json!({}))),
        }),
    );
    let uploaded = &runtime.provider.uploads()[0];
    let upload = json!({ "confirmed": true, "sha256": digest(uploaded), "bytes": uploaded.len() });
    assert_eq!(settled["upload"], upload);
    let observation = settled.to_string();
    for private in [KEY, "Policy", &runtime.start.input.url, "candidate", "fields"] {
        assert!(!observation.contains(private), "{observation}");
    }
    let (path, authorization) = &runtime.provider.model_requests()[0];
    assert_eq!((&**path, &**authorization), ("/v1/models/fixture-model", "Bearer fixture-private-key"));
}

#[tokio::test]
async fn a_cancel_answers_the_proven_end_and_the_interrupted_result_is_uploaded() {
    let outcome = Work::ended(Work::result(json!({ "interrupted": true })));
    let runtime = Harness::start(Arc::new(Work { outcome, ..Work::default() })).await;
    runtime.start_job().await;
    runtime.running().await;
    let (status, cancelled) = runtime.call(&control_of(&runtime.start, "cancel")).await;
    assert_eq!(status, 200);
    assert_matches(
        &cancelled,
        json!({ "state": "cancelled", "terminated": true, "upload": { "confirmed": true } }),
    );
    assert_eq!(runtime.settled().await, cancelled);
    assert_matches(
        &runtime.output(),
        json!({ "error": "cancelled", "terminated": true, "result": { "interrupted": true } }),
    );
}

/// The model that had not answered yet is no tool that failed.
#[tokio::test]
async fn work_cancelled_while_its_model_is_checked_is_cancelled() {
    let setup = Setup { model_gate: CancellationToken::new(), ..Setup::default() };
    let runtime = Harness::with(Work::of(Round::Works), setup).await;
    runtime.start_job().await;
    while runtime.provider.model_requests().is_empty() {
        sleep(Duration::from_millis(5)).await;
    }
    let (_, cancelled) = runtime.call(&control_of(&runtime.start, "cancel")).await;
    assert_matches(&cancelled, json!({ "state": "cancelled", "error": "cancelled", "terminated": true }));
}

/// The result of work that ended with an error or was cut short is never one of finished work.
#[tokio::test]
async fn a_proven_end_without_an_error_gets_the_one_its_result_shows() {
    for (outcome, code) in [
        (Outcome { result: None, ..Work::ended(Work::result(json!({}))) }, "internal_error"),
        (Work::ended(Work::result(json!({ "interrupted": true }))), "invalid_input"),
        (
            Outcome { error: Some(RuntimeError::ProviderUnavailable), ..Work::ended(Work::result(json!({}))) },
            "provider_unavailable",
        ),
    ] {
        let is_empty = outcome.result.is_none();
        let work = Arc::new(Work { outcome, ..Work::default() });
        let runtime = Harness::start(work.clone()).await;
        work.release();
        runtime.start_job().await;
        assert_matches(&runtime.settled().await, json!({ "state": "failed", "error": code, "terminated": true }));
        let output = runtime.output();
        assert_eq!(output["error"], code);
        assert_eq!(output["result"].is_null(), is_empty);
        assert!(is_empty || output["result"]["interrupted"] == true, "{output}");
    }
}

#[tokio::test]
async fn an_end_that_was_not_proven_stays_unknown_and_nothing_is_uploaded() {
    let outcome = Outcome {
        error: Some(RuntimeError::OutcomeUnknown),
        terminated: false,
        active_ms: 20,
        ..Work::ended(Work::result(json!({})))
    };
    let work = Arc::new(Work { outcome, ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    runtime.start_job().await;
    work.release();
    let unknown = json!({
        "state": "unknown", "terminated": false, "error": "outcome_unknown", "upload": null, "completedAt": null,
    });
    assert_matches(&runtime.settled().await, unknown.clone());
    assert_matches(&runtime.start_job().await, unknown);
    assert!(runtime.is_busy().await);
    assert_eq!((work.inputs().len(), runtime.provider.uploads().len()), (1, 0));
}

#[tokio::test]
async fn an_upload_without_an_answer_is_neither_repeated_nor_called_confirmed() {
    let work = Work::of(Round::Works);
    let runtime = Harness::with(work.clone(), Setup { loses_answers: true, ..Setup::default() }).await;
    work.release();
    runtime.start_job().await;
    let unknown = json!({ "state": "unknown", "terminated": true, "error": "outcome_unknown", "upload": null });
    assert_matches(&runtime.settled().await, unknown.clone());
    assert_matches(&runtime.start_job().await, unknown);
    assert_eq!(runtime.provider.uploads().len(), 1);
}

#[tokio::test]
async fn a_job_is_final_only_once_its_upload_is_confirmed() {
    let upload_gate = CancellationToken::new();
    let work = Work::of(Round::Works);
    let setup = Setup { upload_gate: upload_gate.clone(), ..Setup::default() };
    let runtime = Harness::with(work.clone(), setup).await;
    work.release();
    runtime.start_job().await;
    eventually(|| async { runtime.provider.uploads().len() == 1 }).await;
    assert_matches(
        &runtime.status().await,
        json!({ "state": "running", "terminated": true, "upload": null, "activeMs": 10 }),
    );
    assert!(runtime.is_busy().await);
    upload_gate.cancel();
    assert_matches(&runtime.settled().await, json!({ "state": "succeeded", "upload": { "confirmed": true } }));
}

#[tokio::test]
async fn controls_outside_the_protocol_reach_no_object_and_no_work() {
    let runtime = Harness::start(Work::of(Round::Works)).await;
    for (member, value) in [("version", json!(2)), ("operation", json!("exec")), ("apiKey", json!("untrusted"))] {
        let start = runtime.changed_start(|start| start[member] = value);
        assert_eq!(runtime.call(&start).await.0, 400, "{member}");
    }
    assert_eq!(runtime.call(&control_of(&runtime.start, "status")).await.0, 404);
    assert_eq!((runtime.provider.reads(), runtime.key_loads()), (0, 0));
}

#[tokio::test]
async fn an_input_becomes_work_only_with_its_digest_and_size() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    runtime.provider.set_input(json!({ "kind": "perform", "work": work_input("baseline", 5_000) }).to_string());
    runtime.start_job().await;
    assert_matches(
        &runtime.settled().await,
        json!({ "state": "failed", "error": "invalid_input", "terminated": true, "startedAt": null }),
    );
    assert_matches(&runtime.output(), json!({ "error": "invalid_input", "result": null, "activeMs": 0 }));
    assert_eq!((work.inputs().len(), runtime.key_loads()), (0, 0));
}

#[tokio::test]
async fn grants_for_other_objects_or_without_limits_are_refused() {
    let runtime = Harness::start(Work::of(Round::Works)).await;
    let refused = refusal(validate_grants(&runtime.start, &rt_grants::Options::default()));
    assert_eq!(refused, Some(RuntimeError::InvalidInput), "a loopback URL without the tests' option");
    let unlimited = policy(runtime.start.output.expires_at, json!([]));
    let field = |name: &'static str, value: &str| {
        runtime.changed_start(|start| start["output"]["fields"][name] = value.into())
    };
    for start in [
        runtime.changed_start(|start| {
            start["input"]["url"] = format!("{}/jobs/other/input.json", runtime.provider.url()).into();
        }),
        field("acl", "public-read"),
        field("key", "jobs/other/output.json"),
        field("Policy", &unlimited),
    ] {
        assert_eq!(runtime.call(&start).await.0, 400, "{start}");
    }
    assert_eq!(runtime.provider.reads(), 0);
}

#[tokio::test]
async fn an_allowance_up_to_the_service_capacity_stands_and_a_larger_one_never_becomes_work() {
    let work = Work::of(Round::Works);
    let input = perform(300 * 60_000);
    let runtime = Harness::with(work.clone(), Setup { input, ..Setup::default() }).await;
    work.release();
    runtime.start_job().await;
    assert_eq!(runtime.settled().await["state"], "succeeded");
    assert_eq!(work.inputs()[0].work.as_ref().unwrap().remaining_ms, 300.0 * 60_000.0);

    let input = perform(MAX_ACTIVE_MS + 1);
    let oversized = Harness::with(Work::of(Round::Works), Setup { input, ..Setup::default() }).await;
    oversized.start_job().await;
    assert_matches(
        &oversized.settled().await,
        json!({ "state": "failed", "error": "invalid_input", "startedAt": null, "activeMs": 0 }),
    );
    assert_eq!(oversized.key_loads(), 0);
}

/// Work pinned to another model or Codex CLI than the image's never runs in it, nor work whose output grant ends before
/// the work may.
#[tokio::test]
async fn work_this_runtime_cannot_finish_never_starts() {
    for (pinned, value) in [("model", "another-model"), ("toolVersion", "0.0.1")] {
        let mut input = perform(5_000);
        input["work"]["run"][pinned] = value.into();
        let work = Work::of(Round::Works);
        let runtime = Harness::with(work.clone(), Setup { input, ..Setup::default() }).await;
        runtime.start_job().await;
        assert_matches(
            &runtime.settled().await,
            json!({ "state": "failed", "error": "not_ready", "terminated": true, "startedAt": null }),
        );
        assert!(work.inputs().is_empty());
    }
    let work = Work::of(Round::Works);
    let mut runtime = Harness::start(work.clone()).await;
    // The work's five seconds and the grace of its end are more than what is left of the grant.
    let expires_at = base::system_now() + 30_000;
    runtime.start.output.expires_at = expires_at;
    let fields = crate::support::output_fields("work-001", expires_at, None);
    runtime.start.output.fields = serde_json::from_value(fields).unwrap();
    runtime.start_job().await;
    assert_matches(&runtime.settled().await, json!({ "state": "failed", "error": "invalid_input" }));
    assert!(work.inputs().is_empty());
}

#[tokio::test]
async fn work_whose_image_lacks_a_pinned_writer_never_starts() {
    let other = || Some("0.10.0".to_owned());
    for reported in [
        RuntimeProbeReadiness { adr_writer: other(), ..ready() },
        RuntimeProbeReadiness { adr_writer: None, ..ready() },
        RuntimeProbeReadiness { ontology_writer: other(), ..ready() },
        RuntimeProbeReadiness { ontology_writer: None, ..ready() },
    ] {
        let runtime = Harness::start(Arc::new(Work { reported, ..Work::default() })).await;
        runtime.start_job().await;
        assert_matches(
            &runtime.settled().await,
            json!({ "state": "failed", "error": "tool_unavailable", "terminated": true, "startedAt": null }),
        );
        assert_eq!(runtime.key_loads(), 0);
    }
}

#[tokio::test]
async fn the_model_key_is_read_once_for_a_round() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    runtime.start_job().await;
    runtime.running().await;
    work.release();
    assert_matches(&runtime.settled().await, json!({ "state": "succeeded", "terminated": true }));
    assert_eq!(runtime.key_loads(), 1);
}

#[tokio::test]
async fn a_task_that_ignores_its_cancel_is_unknown_after_the_grace_and_blocks_no_other_control() {
    let work = Work::of(Round::IgnoresCancel);
    let runtime = Harness::with(work.clone(), Setup { input: perform(60_000), ..Setup::default() }).await;
    let runtime = Arc::new(runtime);
    runtime.start_job().await;
    runtime.running().await;
    let cancel = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.call(&control_of(&runtime.start, "cancel")).await }
    });
    eventually(|| async { work.cancels() == 1 }).await;
    pass(Duration::from_secs(25)).await;
    assert!(runtime.is_busy().await);
    assert_eq!(runtime.status().await["state"], "running");
    assert!(!cancel.is_finished());
    pass(Duration::from_secs(5)).await;
    let unknown = json!({ "state": "unknown", "terminated": false, "error": "outcome_unknown" });
    assert_matches(&cancel.await.unwrap().1, unknown.clone());
    // What the task answers after all changes nothing.
    work.release();
    assert_matches(&runtime.call(&control_of(&runtime.start, "cancel")).await.1, unknown);
    assert!(runtime.provider.uploads().is_empty());
}

#[tokio::test]
async fn a_quiet_model_process_stops_only_on_an_order_that_finds_it_that_quiet() {
    let work = Work::of(Round::WaitsForTheModel);
    let runtime = Harness::with(work.clone(), Setup { input: perform(600_000), ..Setup::default() }).await;
    runtime.start_job().await;
    eventually(|| async {
        let status = runtime.status().await;
        status["state"] == "running" && status["quietMs"].is_i64()
    })
    .await;
    let stall = |quiet_ms: i64| {
        let mut order = control_of(&runtime.start, "stall");
        order["quietMs"] = quiet_ms.into();
        order
    };
    let mut other = stall(60_000);
    other["workId"] = "work-002".into();
    assert_eq!(runtime.call(&other).await.0, 409);
    assert_eq!(runtime.call(&stall(59_999)).await.0, 400, "shorter than the shortest stall time");
    // The runtime times no stall itself, and an order that comes too early changes nothing.
    assert_matches(&runtime.call(&stall(60_000)).await.1, json!({ "state": "running", "terminated": false }));
    assert_eq!(work.stalls(), 0);
    pass(Duration::from_secs(60)).await;
    assert!(runtime.status().await["quietMs"].as_i64().unwrap() >= 60_000);
    assert_eq!(work.stalls(), 0);
    runtime.call(&stall(60_000)).await;
    assert_matches(&runtime.settled().await, json!({ "state": "succeeded", "terminated": true, "quietMs": null }));
    assert_eq!(work.stalls(), 1);
    assert_matches(&runtime.output()["result"], json!({ "stalled": true, "stalledProcess": "modifying" }));
}

#[tokio::test]
async fn a_cached_workspace_is_removed_with_its_hook_and_never_while_work_runs() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    let discard =
        |hook: Value| json!({ "version": 1, "operation": "discard", "expectedRevision": REVISION, "hook": hook });
    let hook = json!({ "script": "docker compose down", "timeoutMs": 30_000 });
    runtime.start_job().await;
    assert_eq!(runtime.call(&discard(hook.clone())).await, (409, json!({ "version": 1, "error": "conflict" })));
    assert!(work.discards().is_empty());
    work.release();
    runtime.settled().await;
    let removed = json!({
        "version": 1, "sessionId": SESSION, "revision": REVISION, "discarded": true,
        "hook": { "hook": "beforeRemove", "status": "passed", "durationMs": 3, "output": "stopped" },
    });
    assert_eq!(runtime.call(&discard(hook)).await, (200, removed));
    let ran = work.discards().pop().unwrap().unwrap();
    assert_eq!((&*ran.script, ran.timeout_ms), ("docker compose down", 30_000));
    // The hook is the adopted profile's own: nothing else is accepted in its place.
    assert_eq!(runtime.call(&discard(json!({ "script": "", "timeoutMs": 30_000 }))).await.0, 400);
    assert_eq!(work.discards().len(), 1);
}

#[tokio::test]
async fn a_cached_workspace_without_a_hook_is_removed_by_a_control_that_says_so() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    let mut discard = json!({ "version": 1, "operation": "discard", "expectedRevision": REVISION });
    assert_eq!(runtime.call(&discard).await.0, 400);
    discard["hook"] = Value::Null;
    let removed =
        json!({ "version": 1, "sessionId": SESSION, "revision": REVISION, "discarded": true, "hook": null });
    assert_eq!(runtime.call(&discard).await, (200, removed));
    assert_eq!(work.discards(), [None]);
}

/// The control of a removal without a hook.
fn removal() -> Value {
    json!({ "version": 1, "operation": "discard", "expectedRevision": REVISION, "hook": null })
}

/// The answer to a control, for which time passes, a client's most time for a poll at most.
async fn answer_in_time(runtime: &Harness, control: &Value) -> (u16, Value) {
    let passing = async {
        for _ in 0..100 {
            pass(Duration::from_millis(100)).await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        answer = runtime.call(control) => answer,
        () = passing => panic!("the control was not answered in time"),
    }
}

/// Nobody waits for the end of a hook on one open connection.
#[tokio::test]
async fn a_removal_outlasts_the_controls_that_ask_for_it_and_one_of_them_answers_how_it_ended() {
    let end = CancellationToken::new();
    let work = Arc::new(Work { removal: end.clone(), ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    let running = (409, json!({ "version": 1, "error": "conflict" }));
    for _ in 0..3 {
        assert_eq!(answer_in_time(&runtime, &removal()).await, running);
    }
    assert_eq!(work.discards().len(), 1, "a control starts no second removal beside it");
    // The session works: it is kept, not ready for a job, and takes none.
    assert!(runtime.is_busy().await);
    assert_matches(&runtime.call(&probe()).await.1, json!({ "error": "not_ready" }));
    assert_eq!(runtime.call(&json_of(&runtime.start)).await, running);
    assert_eq!((work.probes(), work.inputs().len()), (0, 0));
    end.cancel();
    let removed =
        json!({ "version": 1, "sessionId": SESSION, "revision": REVISION, "discarded": true, "hook": null });
    eventually(|| async { runtime.call(&probe()).await.1["error"] != "not_ready" }).await;
    assert!(runtime.is_busy().await, "how it ended is still to be collected");
    assert_eq!(runtime.call(&removal()).await, (200, removed.clone()));
    assert!(!runtime.is_busy().await);
    assert_eq!(work.discards().len(), 1);
    assert_eq!(runtime.call(&removal()).await, (200, removed));
    assert_eq!(work.discards().len(), 2, "how a removal ended is told once");
}

/// The next job makes the session a workspace of its own, and a removal after it is another one.
#[tokio::test]
async fn a_job_starts_after_a_removal_whose_end_nobody_asked_for() {
    let end = CancellationToken::new();
    let work = Arc::new(Work { removal: end.clone(), ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    assert_eq!(answer_in_time(&runtime, &removal()).await.0, 409);
    end.cancel();
    eventually(|| async { runtime.call(&json_of(&runtime.start)).await.0 == 200 }).await;
    work.release();
    runtime.settled().await;
    assert!(!runtime.is_busy().await);
    assert_eq!(runtime.call(&removal()).await.0, 200);
    assert_eq!(work.discards().len(), 2);
}

#[tokio::test]
async fn a_runtime_that_closes_ends_its_removal_first() {
    let work = Arc::new(Work { removal: CancellationToken::new(), ..Work::default() });
    let runtime = Harness::start(work.clone()).await;
    assert_eq!(answer_in_time(&runtime, &removal()).await.0, 409);
    runtime.runtime.close().await;
    assert_eq!(work.cancels(), 1);
    assert_eq!(runtime.call(&removal()).await, (409, json!({ "version": 1, "error": "not_ready" })));
}

/// A defect in a round's task costs the round its outcome and nothing else.
#[tokio::test]
async fn a_round_that_panics_is_unknown_and_the_runtime_goes_on() {
    let runtime = Harness::start(Work::of(Round::Panics)).await;
    runtime.start_job().await;
    assert_matches(
        &runtime.settled().await,
        json!({ "state": "unknown", "terminated": false, "error": "outcome_unknown", "upload": null }),
    );
    assert!(runtime.provider.uploads().is_empty());
    // The job is over: a cancel has nothing to wait for.
    assert_eq!(runtime.call(&control_of(&runtime.start, "cancel")).await.1["state"], "unknown");
}
