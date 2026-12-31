//! The removal of the cached workspaces of requests that ended.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::{Result, err};
use cruntime::{
    HookResult, HookResultHook, HookResultStatus, RuntimeCheckResult, RuntimeDiscard, RuntimeReviewResult,
};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::{Object, Value, obj};
use ports::{CollectedRounds, Lifecycle, Recovery, Runner, ToolReadiness, Unsupported, WorkResult, WorkspaceOwner};
use runs::discard_ended_workspaces;
use tokio::sync::Barrier;

use crate::scene::{NOW, Scene, context};

/// One answer to a removal.
pub type Removal = Box<dyn Fn() -> Result<RuntimeDiscard> + Send + Sync>;

/// A runner that only removes workspaces, answering in turn and then as it last did, and notes for which owner and with which
/// hook it was asked. Without an answer it removes none, as a runner without workspace removal.
#[derive(Default)]
pub struct Discards {
    calls: Mutex<Vec<(WorkspaceOwner, Option<String>)>>,
    answers: Vec<Removal>,
    /// Waited at before each answer, so that removals overlap.
    meeting: Option<Barrier>,
}

impl Discards {
    pub fn answering(answers: Vec<Removal>) -> Discards {
        Discards { answers, ..Discards::default() }
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    /// The answer to the next removal; None when it has none.
    fn answer(&self, owner: &WorkspaceOwner, hook: Option<Object>) -> Option<Result<RuntimeDiscard>> {
        let mut calls = self.calls.lock().unwrap();
        let answer = self.answers.get(calls.len()).or(self.answers.last());
        calls.push((owner.clone(), hook.map(|hook| hook.to_json())));
        answer.map(|answer| answer())
    }

    /// The hooks it was asked to run.
    fn hooks(&self) -> Vec<Option<String>> {
        self.calls.lock().unwrap().iter().map(|(_, hook)| hook.clone()).collect()
    }
}

#[async_trait]
impl Runner for Discards {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        unimplemented!("it only removes workspaces")
    }

    async fn perform(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<WorkResult> {
        unimplemented!("it only removes workspaces")
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        unimplemented!("it only removes workspaces")
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        unimplemented!("it only removes workspaces")
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        unimplemented!("it only removes workspaces")
    }

    async fn discard_workspace(
        &self,
        _: &Ctx,
        owner: &WorkspaceOwner,
        hook: Option<Object>,
    ) -> Result<RuntimeDiscard> {
        let answer = self.answer(owner, hook);
        if let Some(meeting) = &self.meeting {
            meeting.wait().await;
        }
        answer.ok_or(Unsupported)?
    }
}

impl Scene {
    async fn discard(&self) {
        discard_ended_workspaces(&Ctx::background(), &self.context).await.unwrap();
    }

    /// The removal recorded on the request.
    async fn marker(&self) -> String {
        self.request().await.member("workspaceDiscard").to_json()
    }
}

fn removed(hook: Option<HookResult>) -> Removal {
    Box::new(move || Ok(RuntimeDiscard { discarded: true, hook: hook.clone(), ..RuntimeDiscard::default() }))
}

fn failed_hook(hook: HookResultHook, duration_ms: i64, output: &str) -> HookResult {
    let output = output.to_owned();
    HookResult { duration_ms, output, ..HookResult::new(hook, HookResultStatus::Failed) }
}

/// Sets the delivered pull request's state at its provider.
fn pull_is(kind: &str, record: &mut Object, state: &str) {
    if kind == "pulls" {
        record.object_mut("remote").unwrap().set("state", state);
    }
}

/// Changes the request's code work.
fn edit_change(kind: &str, record: &mut Object, edit: impl FnOnce(&mut Object)) {
    if kind == "runs" && record.text("kind") == "change" {
        edit(record);
    }
}

/// Sets the hooks of the profile the code work adopted, and its language tools when given.
fn adopt(kind: &str, record: &mut Object, hooks: Object, tools: Option<Object>) {
    edit_change(kind, record, |run| {
        let profile = run.object_mut("profile").unwrap();
        let mut factory = profile.object("factory").cloned().unwrap_or_default().with("hooks", &hooks);
        if let Some(tools) = &tools {
            factory.set("tools", tools);
        }
        profile.set("factory", factory);
    });
}

#[tokio::test]
async fn a_cache_is_removed_once_after_its_request_merged() {
    let Some(open) = Scene::start(|_, _| {}).await else { return };
    open.discard().await;
    assert_eq!(open.runner.calls(), 0, "open work keeps its cache for the next round");
    let merged = Scene::start(|kind, record| pull_is(kind, record, "merged")).await.unwrap();
    let before = merged.request().await;
    merged.discard().await;
    let owner = WorkspaceOwner { project_id: merged.project.clone(), request_id: merged.request.clone() };
    assert_eq!(*merged.runner.calls.lock().unwrap(), [(owner, None)]);
    // The record keeps its members in their order and gains the removal last, without a new time of change.
    let revision = before.number("revision").unwrap() + 1.0;
    let marker = obj! { "attempts" => 1.0, "at" => NOW, "discarded" => true, "hook" => Value::Null };
    let marked = before.with("revision", revision).with("workspaceDiscard", marker);
    assert_eq!(merged.request().await.to_json(), marked.to_json());
    merged.discard().await;
    assert_eq!(merged.runner.calls(), 1);
}

/// The hook's output is repository output: it is kept redacted and truncated.
#[tokio::test]
async fn the_removal_hook_the_request_was_worked_with_runs_first() {
    const SECRET: &str = "fixture-source-secret";
    let printed = format!("compose: {SECRET} {}", "x".repeat(20_000));
    let answer = removed(Some(failed_hook(HookResultHook::BeforeRemove, 12, &printed)));
    let closed = |kind: &str, record: &mut Object| {
        pull_is(kind, record, "closed");
        let hooks = obj! { "beforeRemove" => "docker compose down", "timeoutMs" => 5_000.0 };
        adopt(kind, record, hooks, None);
    };
    let Some(scene) = Scene::answering(closed, vec![answer]).await else { return };
    scene.discard().await;
    let asked = r#"{"script":"docker compose down","timeoutMs":5000}"#;
    assert_eq!(scene.runner.hooks(), [Some(asked.to_owned())]);
    let request = scene.request().await;
    let hook = request.object("workspaceDiscard").unwrap().object("hook").unwrap();
    let output = hook.text("output");
    assert_eq!((hook.text("hook"), hook.text("status")), ("beforeRemove".to_owned(), "failed".to_owned()));
    assert_eq!(hook.number("durationMs"), Some(12.0));
    assert!(output.len() < 10_000 && !output.contains(SECRET), "{} bytes: {output:.80}", output.len());
    assert!(output.starts_with("compose: "));
}

#[tokio::test]
async fn the_hook_runs_with_the_requests_language_tools_and_a_failed_installation_is_kept() {
    let failed = failed_hook(HookResultHook::InstallTools, 7, "registry unreachable");
    let closed = |kind: &str, record: &mut Object| {
        pull_is(kind, record, "closed");
        let hooks = obj! { "beforeRemove" => "python -m teardown", "timeoutMs" => 5_000.0 };
        adopt(kind, record, hooks, Some(obj! { "python" => "3.13" }));
    };
    let Some(scene) = Scene::answering(closed, vec![removed(Some(failed))]).await else { return };
    scene.discard().await;
    let asked = r#"{"script":"python -m teardown","timeoutMs":5000,"tools":{"python":"3.13"}}"#;
    assert_eq!(scene.runner.hooks(), [Some(asked.to_owned())]);
    let marker = r#"{"attempts":1,"at":1900000000000,"discarded":true,"hook":{"hook":"installTools","status":"failed","durationMs":7,"output":"registry unreachable"}}"#;
    assert_eq!(scene.marker().await, marker);
}

#[tokio::test]
async fn a_hook_without_a_timeout_of_its_own_has_the_default_one() {
    let merged = |kind: &str, record: &mut Object| {
        pull_is(kind, record, "merged");
        adopt(kind, record, obj! { "beforeRemove" => "make clean" }, None);
    };
    let Some(scene) = Scene::start(merged).await else { return };
    scene.discard().await;
    assert_eq!(scene.runner.hooks(), [Some(r#"{"script":"make clean","timeoutMs":60000}"#.to_owned())]);
}

#[tokio::test]
async fn a_cache_is_removed_once_the_code_work_failed_with_its_allowance_used_up() {
    for used in ["rounds", "activeMs"] {
        let failed = |kind: &str, record: &mut Object| {
            edit_change(kind, record, |run| {
                let limits = |holder: &str| run.object(holder)?.object("limits")?.number(used);
                let limit = limits("budget").or_else(|| limits("profile")).unwrap();
                run.set("status", "failed").set("stage", "checks_failed").set(used, limit);
                run.set("activeSince", Value::Null);
            });
        };
        let Some(scene) = Scene::start(failed).await else { return };
        scene.discard().await;
        assert_eq!(scene.runner.calls(), 1, "{used}");
    }
}

/// A failure that stopped on the allowance itself ends the request; one whose usage is not on record ends nothing.
#[tokio::test]
async fn failed_code_work_ends_the_request_only_with_its_allowance_gone() {
    let removals = async |stage: &'static str, usage: Option<(f64, f64)>| {
        let failed = move |kind: &str, record: &mut Object| {
            edit_change(kind, record, |run| {
                run.set("status", "failed").set("stage", stage);
                if let Some((rounds, active_ms)) = usage {
                    run.set("rounds", rounds).set("activeMs", active_ms);
                }
            });
        };
        let scene = Scene::start(failed).await?;
        scene.discard().await;
        Some(scene.runner.calls())
    };
    let Some(exhausted) = removals("budget_exhausted", None).await else { return };
    assert_eq!(exhausted, 1);
    assert_eq!(removals("checks_failed", Some((1.5, 1e12))).await, Some(0), "usage not on record");
    assert_eq!(removals("checks_failed", None).await, Some(0), "allowance left");
}

#[tokio::test]
async fn a_cache_is_removed_once_its_request_was_cancelled() {
    let cancelled = |kind: &str, record: &mut Object| {
        if kind == "requests" {
            record.set("state", "cancelled");
        }
    };
    let Some(scene) = Scene::start(cancelled).await else { return };
    scene.discard().await;
    assert_eq!(scene.runner.calls(), 1);
}

#[tokio::test]
async fn a_request_that_never_used_a_cache_is_left_alone() {
    let uncached = |kind: &str, record: &mut Object| {
        pull_is(kind, record, "merged");
        edit_change(kind, record, |run| {
            let mut attempts = run.array("attempts").unwrap().to_vec();
            for attempt in &mut attempts {
                attempt.as_object_mut().unwrap().set("workspace", obj! { "state" => "off" });
            }
            run.set("attempts", attempts);
        });
    };
    let Some(scene) = Scene::start(uncached).await else { return };
    scene.discard().await;
    assert_eq!(scene.runner.calls(), 0);
}

#[tokio::test]
async fn a_removal_is_given_up_after_three_unconfirmed_ones() {
    let answers: Vec<Removal> = vec![Box::new(|| Err(err!("The runtime was not ready.")))];
    let merged = |kind: &str, record: &mut Object| pull_is(kind, record, "merged");
    let Some(scene) = Scene::answering(merged, answers).await else { return };
    for _ in 0..5 {
        scene.discard().await;
    }
    assert_eq!(scene.runner.calls(), 3);
    assert_eq!(scene.marker().await, r#"{"attempts":3,"at":1900000000000,"discarded":null,"hook":null}"#);
}

/// Two passes that overlap, as of two dispatchers, both listed the request before either recorded its removal.
#[tokio::test]
async fn overlapping_passes_count_each_removal_and_keep_a_confirmed_one() {
    let merged = |kind: &str, record: &mut Object| pull_is(kind, record, "merged");
    let unconfirmed = || -> Removal { Box::new(|| Err(err!("The runtime was not ready."))) };
    // The runtime tells what it removed once; the other pass finds nothing left.
    let nothing_left = || -> Removal { Box::new(|| Ok(RuntimeDiscard::default())) };
    for (answers, attempts, discarded) in [
        (vec![unconfirmed(), unconfirmed()], 2, "null"),
        (vec![removed(None), unconfirmed()], 2, "true"),
        (vec![unconfirmed(), removed(None)], 2, "true"),
        (vec![removed(None), nothing_left()], 2, "true"),
        (vec![nothing_left(), removed(None)], 2, "true"),
    ] {
        let Some(scene) = Scene::start(merged).await else { return };
        let runner = Arc::new(Discards { meeting: Some(Barrier::new(2)), ..Discards::answering(answers) });
        let context = context(&scene.store, Some(runner.clone()));
        let ctx = Ctx::background();
        let (one, other) =
            tokio::join!(discard_ended_workspaces(&ctx, &context), discard_ended_workspaces(&ctx, &context));
        one.and(other).unwrap();
        assert_eq!(runner.calls(), 2);
        let marker = format!(r#"{{"attempts":{attempts},"at":{NOW},"discarded":{discarded},"hook":null}}"#);
        assert_eq!(scene.marker().await, marker);
    }
}

/// The runner refuses it as not ready, with no free session or the runtime not ready. One the runtime answered as not done is
/// done with.
#[tokio::test]
async fn a_refused_removal_waits_without_counting() {
    let answers: Vec<Removal> = vec![
        Box::new(|| fail(Code::NotReady)),
        Box::new(|| fail(Code::NotReady)),
        Box::new(|| Ok(RuntimeDiscard::default())),
    ];
    let merged = |kind: &str, record: &mut Object| pull_is(kind, record, "merged");
    let Some(scene) = Scene::answering(merged, answers).await else { return };
    for _ in 0..5 {
        scene.discard().await;
    }
    assert_eq!(scene.runner.calls(), 3);
    assert_eq!(scene.marker().await, r#"{"attempts":1,"at":1900000000000,"discarded":false,"hook":null}"#);
}

/// Each unanswered removal takes the runtime's whole time for one, which the pass has once.
#[tokio::test]
async fn a_runtime_that_does_not_answer_holds_a_pass_once() {
    let answers: Vec<Removal> =
        vec![Box::new(|| fail(Code::ProviderUnavailable)), Box::new(|| Ok(RuntimeDiscard::default()))];
    let merged = |kind: &str, record: &mut Object| pull_is(kind, record, "merged");
    let Some(scene) = Scene::answering(merged, answers).await else { return };
    scene.repeat_request().await;
    scene.discard().await;
    assert_eq!(scene.runner.calls(), 1);
    // Its failure is recorded, and both are done with once the runtime answers again.
    for _ in 0..2 {
        scene.discard().await;
    }
    assert_eq!(scene.runner.calls(), 3);
}

/// A reopened pull request works on in the same request: once that work ended too, its cache is removed again, whatever
/// became of the earlier removal, and only once.
#[tokio::test]
async fn work_that_went_on_after_the_removal_has_its_cache_removed_again() {
    for (discarded, attempts) in [(Some(true), 1.0), (None, 3.0)] {
        let worked_at = |at: i64| {
            move |kind: &str, record: &mut Object| {
                pull_is(kind, record, "merged");
                if kind == "requests" {
                    let marker = obj! {
                        "attempts" => attempts,
                        "at" => NOW - 2_000,
                        "discarded" => Value::or_null(discarded),
                        "hook" => Value::Null,
                    };
                    record.set("workspaceDiscard", marker);
                }
                edit_change(kind, record, |run| {
                    run.set("updatedAt", at);
                });
            }
        };
        let Some(before) = Scene::start(worked_at(NOW - 3_000)).await else { return };
        before.discard().await;
        assert_eq!(before.runner.calls(), 0, "{discarded:?}: no work went on");
        let after = Scene::start(worked_at(NOW - 1_000)).await.unwrap();
        for _ in 0..2 {
            after.discard().await;
        }
        assert_eq!(after.runner.calls(), 1, "{discarded:?}");
        let marker = r#"{"attempts":1,"at":1900000000000,"discarded":true,"hook":null}"#;
        assert_eq!(after.marker().await, marker, "{discarded:?}");
    }
}

#[tokio::test]
async fn work_that_may_still_run_keeps_its_cache() {
    for status in ["queued", "running", "awaiting_user", "awaiting_external", "unknown"] {
        let merged = |kind: &str, record: &mut Object| {
            pull_is(kind, record, "merged");
            edit_change(kind, record, |run| {
                run.set("status", status);
            });
        };
        let Some(scene) = Scene::start(merged).await else { return };
        scene.discard().await;
        assert_eq!(scene.runner.calls(), 0, "{status}");
    }
}

#[tokio::test]
async fn without_a_runner_that_removes_workspaces_nothing_changes() {
    let merged = |kind: &str, record: &mut Object| pull_is(kind, record, "merged");
    let Some(scene) = Scene::start(merged).await else { return };
    let runners: [Option<Arc<dyn Runner>>; 2] = [Some(Arc::new(Discards::default())), None];
    for runner in runners {
        discard_ended_workspaces(&Ctx::background(), &context(&scene.store, runner)).await.unwrap();
    }
    assert!(!scene.request().await.has("workspaceDiscard"));
}
