//! Which session each task runs in, and the removal of an ended request's workspace.

use std::collections::HashSet;
use std::sync::LazyLock;

use cruntime::{
    HookResult, HookResultHook, HookResultStatus, Kind, RuntimeControlOperation as Operation, RuntimeDiscard,
    RuntimeInput, RuntimeReviewEvidenceSessionProfileStage as RunKind, RuntimeWorkInput,
    RuntimeWorkInputPhase as WorkPhase,
};
use cstore::RuntimeExecutionProcess as Process;
use domain::Code;
use jsjson::{Object, Value, obj};
use ports::{Lifecycle, Runner, WorkspaceOwner};
use regex::Regex;
use runtime_client::{Reply, Target, TransportFailure, change_session, process_of, session_for, stop_token};

use crate::fixture::{
    Fixture, IMAGE_REVISION, assert_code, background, change_of, over, perform, recorded, review, running, saved,
    until, work,
};

static CHANGE_SESSION: LazyLock<Regex> = LazyLock::new(|| Regex::new("^milo-change-[0-9a-f]{48}$").unwrap());

fn input(kind: Kind) -> RuntimeInput {
    RuntimeInput::new(kind)
}

fn round(kind: RunKind, request: Option<&str>, phase: Option<WorkPhase>) -> RuntimeInput {
    let mut work: RuntimeWorkInput =
        jsjson::decode(crate::fixture::work(kind.as_str(), 60_000.0).to_json().as_bytes()).unwrap();
    work.run.request_id = request.map(str::to_owned);
    work.phase = phase;
    RuntimeInput { work: Some(work), ..input(Kind::Perform) }
}

fn assert_own(sessions: &[&str]) {
    assert_eq!(sessions.iter().collect::<HashSet<_>>().len(), sessions.len(), "{sessions:?}");
    assert!(sessions.iter().all(|session| session.starts_with("milo-work-")), "{sessions:?}");
}

/// The session storage carries the request's workspace between its rounds; other work never sees it.
#[test]
fn a_requests_modifying_rounds_share_a_session_and_every_other_task_has_its_own() {
    let first = session_for(&round(RunKind::Change, Some("request-1"), None), "work-1");
    assert_eq!(session_for(&round(RunKind::Change, Some("request-1"), None), "work-2"), first);
    // A name AgentCore accepts, derived from identifiers only.
    assert!(CHANGE_SESSION.is_match(&first) && first.len() >= 33 && !first.contains("request-1"), "{first}");
    assert_ne!(session_for(&round(RunKind::Change, Some("request-2"), None), "work-3"), first);
    let baseline = session_for(&round(RunKind::Baseline, None, None), "work-4");
    let [assess, again, check] = [(Kind::Assess, "work-5"), (Kind::Assess, "work-6"), (Kind::Check, "work-7")]
        .map(|(kind, id)| session_for(&input(kind), id));
    assert_own(&[&baseline, &assess, &again, &check]);
    // A change run without a request shares its own run's session.
    assert_eq!(session_for(&round(RunKind::Change, None, None), "x"), change_session("project", "run"));
}

/// Neither a plan nor an evaluation reaches the request's workspace.
#[test]
fn builds_use_the_requests_session_and_plans_and_evaluations_their_own() {
    let phase = |phase, id| session_for(&round(RunKind::Change, Some("request-1"), phase), id);
    let build = phase(Some(WorkPhase::Build), "w1");
    assert_eq!((build.as_str(), CHANGE_SESSION.is_match(&build)), (phase(None, "w2").as_str(), true));
    assert_own(&[
        &phase(Some(WorkPhase::Plan), "w3"),
        &phase(Some(WorkPhase::Evaluate), "w4"),
        &phase(Some(WorkPhase::Evaluate), "w5"),
    ]);
}

#[test]
fn a_change_run_names_the_model_process_of_its_phase() {
    let change = |phase| process_of(&round(RunKind::Change, None, phase));
    assert_eq!(change(Some(WorkPhase::Plan)), Some(Process::Planning));
    assert_eq!(change(Some(WorkPhase::Evaluate)), Some(Process::Evaluating));
    assert_eq!(change(Some(WorkPhase::Build)), Some(Process::Modifying));
    assert_eq!(change(None), Some(Process::Modifying));
    assert_eq!(process_of(&round(RunKind::Baseline, None, None)), None);
    assert_eq!(process_of(&input(Kind::Assess)), None);
}

/// A session outlives a release, so its name is the recorded one.
#[test]
fn change_sessions_are_named_as_recorded() {
    let recorded = recorded("typescript-runtime.json");
    let sessions = recorded.array("changeSessions").unwrap();
    assert!(!sessions.is_empty());
    for case in sessions {
        let case = case.as_object().unwrap();
        assert_eq!(change_session(&case.text("projectId"), &case.text("owner")), case.text("session"));
    }
}

/// A repeated stop of one execution is the same request, whichever release repeats it.
#[test]
fn a_stop_is_named_as_recorded() {
    let recorded = recorded("typescript-runtime.json");
    let tokens = recorded.array("stopTokens").unwrap();
    assert!(!tokens.is_empty());
    for case in tokens {
        let case = case.as_object().unwrap();
        let target = Target {
            arn: case.text("arn"),
            qualifier: case.text("qualifier"),
            revision: IMAGE_REVISION.to_owned(),
        };
        assert_eq!(stop_token(&target, &case.text("session"), None), case.text("clientToken"));
    }
}

#[tokio::test]
async fn the_runner_starts_each_task_in_its_session() {
    let Some(f) = Fixture::new().await else { return };
    let phase = |phase: &str| change_of("request-1").with("phase", phase);
    let tasks =
        [change_of("request-1"), change_of("request-2"), work("baseline", 60_000.0), phase("plan"), phase("build")];
    for task in tasks {
        f.perform(task, Lifecycle::default()).await.unwrap();
    }
    f.assess(review(None), Lifecycle::default()).await.unwrap();
    let sessions = f.runtime.start_sessions();
    let [first, other, baseline, plan, build, reviewed] = &sessions[..] else { panic!("{sessions:?}") };
    assert_eq!((first, other), (&change_session("project", "request-1"), &change_session("project", "request-2")));
    assert_eq!(build, first);
    assert_own(&[baseline, plan, reviewed]);
    // Each round stopped the session it used.
    let stops: HashSet<String> = f.runtime.stops().into_iter().collect();
    assert!(sessions.iter().all(|session| stops.contains(session)), "{stops:?}");
}

fn owner() -> WorkspaceOwner {
    WorkspaceOwner { project_id: "project".to_owned(), request_id: "request-1".to_owned() }
}

fn hook() -> Object {
    obj! { "script" => "docker compose down", "timeoutMs" => 30_000 }
}

#[tokio::test]
async fn the_removal_hook_runs_in_the_requests_session_which_is_stopped_afterwards() {
    let Some(f) = Fixture::new().await else { return };
    let ran = HookResult {
        duration_ms: 4,
        output: "compose: no such service".to_owned(),
        ..HookResult::new(HookResultHook::BeforeRemove, HookResultStatus::Failed)
    };
    let hook_result = ran.clone();
    f.runtime.on(Operation::Discard, move |runtime, call| {
        assert_eq!(runtime.stops(), Vec::<String>::new());
        Ok(Reply::Discard(RuntimeDiscard {
            version: 1,
            session_id: call.session.clone(),
            revision: IMAGE_REVISION.to_owned(),
            discarded: true,
            hook: Some(hook_result.clone()),
        }))
    });
    let answer = f.runner.discard_workspace(&background(), &owner(), Some(hook())).await.unwrap();
    assert_eq!((answer.discarded, answer.hook), (true, Some(ran)));
    let sent = f.runtime.sent(Operation::Discard);
    let session = change_session("project", "request-1");
    assert_eq!((sent.len(), &sent[0].session), (1, &session));
    let expected = obj! {
        "expectedRevision" => IMAGE_REVISION,
        "operation" => "discard",
        "version" => 1,
        "hook" => hook(),
    };
    assert_eq!(jsjson::to_value(&sent[0].control).unwrap(), Value::from(expected));
    assert_eq!(f.runtime.stops(), [&*session]);
    // The request's modifying rounds use that same session.
    f.perform(change_of("request-1"), Lifecycle::default()).await.unwrap();
    assert_eq!(f.runtime.start_sessions(), [session]);
}

/// A failed removal leaves the session stopped all the same, and a later pass tries again.
#[tokio::test]
async fn a_failed_removal_still_stops_the_session() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.on(Operation::Discard, |_, _| Err(Code::ProviderUnavailable.error()));
    let answer = f.runner.discard_workspace(&background(), &owner(), None).await;
    assert_code(&answer, Code::ProviderUnavailable);
    assert_eq!(f.runtime.stops(), [change_session("project", "request-1")]);
    // A hook the runtime contract does not have is not sent.
    let answer = f.runner.discard_workspace(&background(), &owner(), Some(obj! { "script" => 1 })).await;
    assert_code(&answer, Code::InvalidInput);
    assert_eq!(f.runtime.count(Operation::Discard), 1);
}

/// A removal hook may run for longer than a control waits: stopping the session would end it in the middle.
#[tokio::test]
async fn a_session_whose_removal_still_runs_is_kept_for_a_later_pass() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.on(Operation::Discard, |_, _| Err(TransportFailure::rejected(Code::Conflict).into()));
    let answer = f.runner.discard_workspace(&background(), &owner(), Some(hook())).await;
    assert_code(&answer, Code::NotReady);
    assert_eq!(f.runtime.stops(), Vec::<String>::new());
    // A session on another revision, or one that closes, never becomes ready for it: the next pass needs a fresh one.
    f.runtime.on(Operation::Discard, |_, _| Err(TransportFailure::rejected(Code::NotReady).into()));
    assert_code(&f.runner.discard_workspace(&background(), &owner(), None).await, Code::NotReady);
    assert_eq!(f.runtime.stops(), [change_session("project", "request-1")]);
}

#[tokio::test]
async fn a_removal_is_refused_while_an_execution_of_the_request_may_run_in_its_session() {
    let Some(f) = Fixture::new().await else { return };
    f.runtime.hold();
    let round = perform(&f.runner, change_of("request-1"), Lifecycle::default());
    until(|| f.runtime.start_count() == 1).await;
    assert_code(&f.runner.discard_workspace(&background(), &owner(), None).await, Code::Conflict);
    f.runtime.complete(&f.runtime.started()[0], Object::new());
    over(round).await.unwrap();
    assert_eq!(f.runtime.count(Operation::Discard), 0);
}

/// It is only cleanup: it never waits for a place.
#[tokio::test]
async fn a_removal_is_refused_while_no_place_is_free() {
    let Some(f) = Fixture::new().await else { return };
    for id in ["held-a", "held-b"] {
        f.put(&running(id)).await;
    }
    assert_code(&f.runner.discard_workspace(&background(), &owner(), None).await, Code::NotReady);
    assert_eq!((f.runtime.operations(), f.runtime.stops()), (vec![], vec![]));
    // An ended execution of the session holds neither it nor a place.
    let ended =
        obj! { "sessionId" => change_session("project", "request-1"), "state" => "finished", "terminated" => true };
    f.put(&saved("ended", ended)).await;
    assert_code(&f.runner.discard_workspace(&background(), &owner(), None).await, Code::NotReady);
}
