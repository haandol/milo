//! What a restarted runtime knows of its session.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use base::system_now;
use cruntime::RuntimeError;
use fingerprint::fingerprint;
use rt_app::{Health, Options, Runtime, Service};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::support::{
    Harness, KEY, MODEL, OTHER_REVISION, REVISION, Round, SESSION, Setup, Work, assert_matches, control,
    control_of, eventually, json_of, key_backend, perform, refusal,
};

/// The runtime a restart makes for the harness's session.
fn restarted(harness: &Harness, revision: &str, state_file: &Path, work: Arc<Work>) -> Arc<Runtime> {
    let runtime = Runtime::new(Options {
        revision: revision.to_owned(),
        model: MODEL.to_owned(),
        task: work,
        grants: harness.grants.clone(),
        model_backend: Some(Arc::new(key_backend(harness.provider.url(), harness.key_loads.clone()))),
        state_file: Some(state_file.to_owned()),
    });
    Arc::new(runtime.unwrap())
}

/// The journal of the harness's job with this observation.
fn journal_of(harness: &Harness, observation: Value) -> Value {
    let mut job = json!({
        "version": 1, "sessionId": SESSION, "workId": harness.start.work_id,
        "inputDigest": harness.start.input.sha256, "revision": REVISION, "startedAt": null, "completedAt": null,
        "activeMs": 0, "terminated": false, "error": null, "upload": null, "quietMs": null,
    });
    job.as_object_mut().unwrap().extend(observation.as_object().unwrap().clone());
    let fingerprint = fingerprint(&harness.start).unwrap();
    json!({ "version": 1, "sessionId": SESSION, "fingerprint": fingerprint, "observation": job })
}

#[tokio::test]
async fn an_unfinished_job_is_unknown_after_a_restart_and_never_runs_again() {
    let directory = tempfile::tempdir().unwrap();
    let state_file = directory.path().join("session.json");
    let harness = Harness::start(Work::of(Round::Works)).await;
    for (state, started_at, terminated, active_ms) in [
        ("starting", None, false, 0),
        ("running", Some(system_now() - 100), false, 100),
        // The work ended, but nobody knows whether its output arrived.
        ("running", Some(system_now() - 100), true, 0),
    ] {
        let job = json!({ "state": state, "startedAt": started_at, "terminated": terminated });
        fs::write(&state_file, journal_of(&harness, job).to_string()).unwrap();
        let work = Work::of(Round::Works);
        let runtime = restarted(&harness, REVISION, &state_file, work.clone());
        let start = control(json_of(&harness.start));
        let answer = json_of(&runtime.clone().invoke(start, SESSION).await.unwrap());
        assert_matches(
            &answer,
            json!({ "state": "unknown", "error": "outcome_unknown", "terminated": terminated, "upload": null }),
        );
        let active = answer["activeMs"].as_i64().unwrap();
        assert!(active >= active_ms && (active == 0) == (active_ms == 0), "{answer}");
        // A cancel has nothing to stop and nothing to wait for.
        let cancel = control(control_of(&harness.start, "cancel"));
        assert_eq!(json_of(&runtime.clone().invoke(cancel, SESSION).await.unwrap())["state"], "unknown");
        runtime.close().await;
        assert!(work.inputs().is_empty());
        let saved = fs::read_to_string(&state_file).unwrap();
        assert!(!saved.contains(&harness.start.input.url) && !saved.contains("Policy"), "{saved}");
    }
    assert_eq!((harness.key_loads(), harness.provider.reads()), (0, 0));
}

#[tokio::test]
async fn a_finished_job_is_kept_for_its_session_and_revision_alone() {
    let directory = tempfile::tempdir().unwrap();
    let state_file = directory.path().join("state").join("session.json");
    let work = Work::of(Round::Works);
    let setup = Setup { state_file: Some(state_file.clone()), ..Setup::default() };
    let harness = Harness::with(work.clone(), setup).await;
    work.release();
    harness.start_job().await;
    let settled = harness.settled().await;
    assert_eq!(settled["state"], "succeeded");
    harness.runtime.close().await;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&state_file), mode(state_file.parent().unwrap())), (0o600, 0o700));
    assert_eq!(fs::read_dir(state_file.parent().unwrap()).unwrap().count(), 1);
    let saved = fs::read_to_string(&state_file).unwrap();
    for private in [&harness.start.input.url, "Policy", "phase", KEY] {
        assert!(!saved.contains(private), "{saved}");
    }

    let restart = |revision| restarted(&harness, revision, &state_file, Work::of(Round::Works));
    let status = control(control_of(&harness.start, "status"));
    let runtime = restart(REVISION);
    assert_eq!(json_of(&runtime.clone().invoke(status.clone(), SESSION).await.unwrap()), settled);
    assert_eq!(runtime.ping().await.status, Health::Healthy);
    let other_session = runtime.clone().invoke(status.clone(), "another-session").await;
    assert_eq!(refusal(other_session), Some(RuntimeError::Conflict));

    let mut other_revision = status.clone();
    other_revision.expected_revision = OTHER_REVISION.to_owned();
    let runtime = restart(OTHER_REVISION);
    for _ in 0..2 {
        let refused = refusal(runtime.clone().invoke(other_revision.clone(), SESSION).await);
        assert_eq!(refused, Some(RuntimeError::OutcomeUnknown));
    }
    assert_eq!(fs::read_to_string(&state_file).unwrap(), saved);
}

#[tokio::test]
async fn a_journal_that_is_not_one_leaves_the_outcome_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let state_file = directory.path().join("session.json");
    let harness = Harness::start(Work::of(Round::Works)).await;
    let whole = journal_of(&harness, json!({ "state": "succeeded", "terminated": true }));
    let changed = |member: &str, value: Value| {
        let mut journal = whole.clone();
        journal[member] = value;
        journal.to_string()
    };
    let mut without_observation = whole.clone();
    without_observation.as_object_mut().unwrap().remove("observation");
    let whole_text = whole.to_string();
    for journal in [
        "",
        "null",
        &whole_text[..whole_text.len() - 1],
        &without_observation.to_string(),
        &changed("version", json!(2)),
        &changed("sessionId", json!("")),
        &changed("sessionId", json!("x".repeat(257))),
        &changed("fingerprint", json!("abc")),
        &changed("observation", json!({})),
        &changed("grants", json!({})),
    ] {
        fs::write(&state_file, journal).unwrap();
        let runtime = restarted(&harness, REVISION, &state_file, Work::of(Round::Works));
        let refused = runtime.clone().invoke(control(json_of(&harness.start)), SESSION).await;
        assert_eq!(refusal(refused), Some(RuntimeError::OutcomeUnknown), "{journal}");
        assert_eq!(fs::read_to_string(&state_file).unwrap(), journal);
    }
    fs::write(&state_file, whole_text).unwrap();
    let runtime = restarted(&harness, REVISION, &state_file, Work::of(Round::Works));
    let kept = runtime.clone().invoke(control(json_of(&harness.start)), SESSION).await.unwrap();
    assert_eq!(json_of(&kept)["state"], "succeeded");
}

/// A session that never had a job may start one after a restart.
#[tokio::test]
async fn a_session_without_a_job_starts_one_after_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let state_file = directory.path().join("session.json");
    let harness = Harness::start(Work::of(Round::Works)).await;
    let status = control(control_of(&harness.start, "status"));
    let runtime = restarted(&harness, REVISION, &state_file, Work::of(Round::Works));
    assert_eq!(refusal(runtime.invoke(status, SESSION).await), Some(RuntimeError::NotFound));
    let saved: Value = serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(saved, json!({ "version": 1, "sessionId": SESSION, "fingerprint": null, "observation": null }));

    let work = Work::of(Round::Works);
    let runtime = restarted(&harness, REVISION, &state_file, work.clone());
    let start = control(json_of(&harness.start));
    assert_eq!(json_of(&runtime.clone().invoke(start, SESSION).await.unwrap())["state"], "starting");
    eventually(|| async { work.inputs().len() == 1 }).await;
    runtime.close().await;
}

/// A job whose start the journal does not hold would run again after a restart, so it never begins.
#[tokio::test]
async fn a_job_that_cannot_be_recorded_does_not_run() {
    let directory = tempfile::tempdir().unwrap();
    let state_file = directory.path().join("session.json");
    // The next journal is written here before it takes the place of the earlier one.
    fs::create_dir(directory.path().join("session.json.next")).unwrap();
    let work = Work::of(Round::Works);
    let setup = Setup { state_file: Some(state_file), ..Setup::default() };
    let harness = Harness::with(work.clone(), setup).await;
    let start = json_of(&harness.start);
    assert_eq!(harness.call(&start).await, (503, json!({ "version": 1, "error": "internal_error" })));
    assert_eq!(harness.call(&start).await, (409, json!({ "version": 1, "error": "outcome_unknown" })));
    assert_matches(&harness.status().await, json!({ "state": "unknown", "error": "outcome_unknown" }));
    assert_eq!((work.inputs().len(), harness.provider.reads()), (0, 0));
}

/// Work a restart could not account for stops, and its output stays where it is.
#[tokio::test]
async fn work_whose_journal_is_lost_stops_without_an_upload() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let hold = CancellationToken::new();
    let work = Arc::new(Work { hold: hold.clone(), ..Work::default() });
    let setup = Setup { input: perform(60_000), state_file: Some(state.join("session.json")), ..Setup::default() };
    let harness = Harness::with(work.clone(), setup).await;
    harness.start_job().await;
    eventually(|| async { work.inputs().len() == 1 }).await;
    fs::rename(&state, directory.path().join("lost")).unwrap();
    fs::write(&state, "").unwrap();
    hold.cancel();
    assert_matches(
        &harness.settled().await,
        json!({ "state": "unknown", "error": "outcome_unknown", "terminated": true, "upload": null }),
    );
    assert!(harness.provider.uploads().is_empty());
}
