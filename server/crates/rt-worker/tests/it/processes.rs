//! The real task drives the real worker executable, on the stand-in for the isolation.

// The isolation is refused on every other system.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cruntime::{
    DiscardHook, HookResultHook, HookResultStatus, RuntimeError, RuntimeInput, RuntimeObservationPhase,
    RuntimeProbeReadiness,
};
use ctx::Ctx;
use jsjson::Object;
use rt_process::{Pid, RuntimeFailure};
use rt_task::{Options, Outcome, ProcessTask, RoundHooks, Task};
use rustix::process::{Signal, kill_process};
use tokio::time::sleep;

use crate::command::WORKER;
use crate::fixture::{Fixture, GATEWAY, HOOK_OUTPUT, assert_gone, check, holding_check, readiness};

fn task(fixture: &Fixture, workspace_cache: Option<PathBuf>) -> ProcessTask {
    ProcessTask::new(Options {
        model: "fixture-model".to_owned(),
        sandbox: fixture.sandbox.clone(),
        worker: vec![WORKER.to_owned()],
        workspace_cache,
    })
}

fn input(input: Object) -> RuntimeInput {
    cruntime::decode_as("runtimeInput", input.to_json().as_bytes()).unwrap()
}

/// What the task told its round, and the gateway it answered.
struct Round {
    gateway: &'static str,
    told: Mutex<Vec<&'static str>>,
}

impl Round {
    fn new(gateway: &'static str) -> Arc<Round> {
        Arc::new(Round { gateway, told: Mutex::default() })
    }

    fn told(&self) -> Vec<&'static str> {
        self.told.lock().unwrap().clone()
    }
}

#[async_trait]
impl RoundHooks for Round {
    async fn ready(&self, _: &Ctx, _: RuntimeProbeReadiness) -> Result<String> {
        self.told.lock().unwrap().push("ready");
        Ok(self.gateway.to_owned())
    }

    fn started(&self, _: i64) {
        self.told.lock().unwrap().push("started");
    }

    fn phase(&self, _: RuntimeObservationPhase) {}
}

#[track_caller]
fn assert_ended_with(outcome: &Outcome, error: RuntimeError) {
    assert_eq!((outcome.error, outcome.terminated), (Some(error), true), "{outcome:?}");
}

#[tokio::test]
async fn a_probe_answers_the_readiness_of_the_workers_isolation() {
    let fixture = Fixture::new();
    let probed = task(&fixture, None).probe(&Ctx::background()).await.unwrap();
    assert_eq!(probed, readiness());
    assert!(fixture.launcher.launched_with("app-server"));
}

#[tokio::test]
async fn without_the_namespace_tools_neither_a_probe_nor_a_round_becomes_ready() {
    let fixture = Fixture::without_bubblewrap();
    let task = task(&fixture, None);
    let error = task.probe(&Ctx::background()).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::ToolUnavailable));
    let round = Round::new(GATEWAY);
    let outcome = task.run(&Ctx::background(), input(check(&["/bin/true"], 60_000)), round.clone()).await;
    assert_ended_with(&outcome, RuntimeError::ToolUnavailable);
    assert!(outcome.result.is_none() && round.told().is_empty());
}

#[tokio::test]
async fn a_round_runs_its_check_and_answers_its_result() {
    let fixture = Fixture::new();
    let round = Round::new(GATEWAY);
    let input = input(check(&["/bin/true"], 60_000));
    let outcome = task(&fixture, None).run(&Ctx::background(), input, round.clone()).await;
    assert_eq!((outcome.error, outcome.terminated), (None, true));
    assert_eq!(outcome.result.unwrap().checks.unwrap().len(), 1);
    assert_eq!(round.told(), ["ready", "started"]);
}

#[tokio::test]
async fn a_removal_runs_its_hook_in_the_workers_isolation() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let hook = DiscardHook { script: "echo stopping".to_owned(), timeout_ms: 5_000, tools: None };
    let removed = task(&fixture, Some(cache.clone())).discard(&Ctx::background(), Some(hook)).await.unwrap();
    let hook = removed.hook.unwrap();
    assert_eq!((hook.hook, hook.status), (HookResultHook::BeforeRemove, HookResultStatus::Passed));
    assert_eq!(hook.output, HOOK_OUTPUT);
    assert!(removed.discarded && !cache.join("workspace").exists());
    assert!(fixture.launcher.launched_with("echo stopping"));
}

#[tokio::test]
async fn a_cancelled_round_ends_with_everything_it_started() {
    let fixture = Fixture::new();
    let (ctx, stop) = Ctx::background().with_cancel();
    let round = Round::new(GATEWAY);
    let task = task(&fixture, None);
    let cancel = async {
        let process = fixture.launcher.held().await;
        stop.cancel();
        process
    };
    let run = task.run(&ctx, input(holding_check(60_000)), round.clone());
    // A worker that had to be killed would leave an unknown outcome.
    let (outcome, process) = tokio::join!(run, cancel);
    assert_ended_with(&outcome, RuntimeError::Cancelled);
    assert!(outcome.active_ms > 0);
    assert_eq!(round.told(), ["ready", "started"]);
    assert_gone(process);
}

/// The number of the process that started this one.
fn parent(process: i32) -> Pid {
    let status = std::fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    let parent = status.lines().find_map(|line| line.strip_prefix("PPid:")).unwrap();
    Pid::from_raw(parent.trim().parse().unwrap()).unwrap()
}

#[tokio::test]
async fn a_worker_that_is_killed_leaves_nothing_it_started_running() {
    let (fixture, ctx) = (Fixture::new(), Ctx::background());
    let task = task(&fixture, None);
    let kill = async {
        let process = fixture.launcher.held().await;
        kill_process(parent(process), Signal::KILL).unwrap();
        process
    };
    let run = task.run(&ctx, input(holding_check(60_000)), Round::new(GATEWAY));
    let (outcome, process) = tokio::join!(run, kill);
    assert_eq!((outcome.error, outcome.terminated), (Some(RuntimeError::OutcomeUnknown), false));
    // The system's own init process waits for it, a moment later.
    for _ in 0..1_000 {
        if !Path::new(&format!("/proc/{process}")).exists() {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("{process} still runs");
}

#[tokio::test]
async fn a_gateway_the_worker_refuses_ends_the_round_before_it_starts() {
    let fixture = Fixture::new();
    let round = Round::new("http://127.0.0.1:1/v1/files");
    let input = input(check(&["/bin/true"], 60_000));
    let outcome = task(&fixture, None).run(&Ctx::background(), input, round.clone()).await;
    assert_ended_with(&outcome, RuntimeError::Cancelled);
    assert!(outcome.result.is_none());
    assert_eq!(round.told(), ["ready"]);
}
