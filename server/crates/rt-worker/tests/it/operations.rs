//! What the worker does for each launch. It runs in this process, on the stand-in for the isolation.

// The isolation is refused on every other system.
#![cfg(target_os = "linux")]

use base::system_now;
use cruntime::RuntimeProbeReadiness;
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use rt_sandbox::hooks::PROXY_SOCKET;

use crate::fixture::{Fixture, GATEWAY, HOOK_OUTPUT, assert_gone, check, holding_check, readiness};
use crate::task_side::{Served, TaskSide};

impl TaskSide {
    /// Waits for the readiness of the pinned tools.
    async fn probed(&mut self) {
        let message = self.expect("probed").await;
        let told: RuntimeProbeReadiness = jsjson::from_value(message.member("readiness").clone()).unwrap();
        assert_eq!(told, readiness());
    }

    /// Hands the ready work its gateway and waits for its start, which is answered.
    async fn run(&mut self) -> f64 {
        self.expect("ready").await;
        self.send(obj! { "type" => "run", "baseUrl" => GATEWAY }).await;
        self.expect("started").await.number("at").unwrap()
    }

    /// The outcome the work completes with, after the steps it reports before.
    async fn outcome(&mut self) -> Object {
        loop {
            let message = self.next().await.expect("the work completes");
            if message.text("type") == "completed" {
                return message.object("outcome").cloned().unwrap();
            }
            assert_eq!(message.text("type"), "phase", "{message:?}");
        }
    }

    /// Waits for the outcome of work that was stopped and answers how long it ran.
    async fn stopped_with(&mut self, error: &str) -> f64 {
        let outcome = self.outcome().await;
        assert_eq!((outcome.text("error").as_str(), outcome.bool("terminated")), (error, Some(true)));
        outcome.number("activeMs").unwrap()
    }
}

#[tokio::test]
async fn a_probe_is_answered_with_the_readiness_of_the_actual_isolation() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.probe()).await;
    served.task.probed().await;
    served.ended().await;
    // Both paths of the isolation ran: the hooks' and Codex's.
    assert!(fixture.launcher.launches().len() >= 5);
    assert!(fixture.launcher.launched_with("app-server") && fixture.launcher.launched_with("--version"));
}

#[tokio::test]
async fn without_the_namespace_tools_the_probe_fails_before_any_readiness() {
    let fixture = Fixture::without_bubblewrap();
    for launch in [fixture.probe(), fixture.work(check(&["/bin/true"], 60_000))] {
        let mut served = Served::launched(launch).await;
        assert_eq!(served.task.fails("tool_unavailable").await, 0.0);
        served.ended().await;
    }
    assert!(fixture.launcher.launches().is_empty());
}

#[tokio::test]
async fn an_input_outside_the_contract_is_refused_before_the_probe() {
    let fixture = Fixture::new();
    for (case, launch) in [
        ("incomplete", fixture.work(obj! { "kind" => "check", "remainingMs" => 60_000 })),
        ("an unknown member", fixture.work(check(&["/bin/true"], 60_000).with("credentialId", "secret-ref"))),
        ("absent", {
            let mut launch = fixture.probe();
            launch.delete("input");
            launch
        }),
    ] {
        let mut served = Served::launched(launch).await;
        served.task.fails("invalid_input").await;
        served.ended().await;
        assert!(fixture.launcher.launches().is_empty(), "{case}: the probe ran");
    }
}

#[tokio::test]
async fn messages_outside_the_protocol_and_a_second_launch_change_nothing() {
    let fixture = Fixture::new();
    let mut served = Served::start(Ctx::background());
    served.task.expect("boot").await;
    for line in ["not json", "null", r#"{"cmd":"NODE_HANDLE","type":"cancel"}"#, r#"{"type":"run"}"#] {
        served.task.send_line(line).await;
    }
    let launch = fixture.probe().with("type", "launch");
    served.task.send(launch.clone()).await;
    served.task.send(launch).await;
    served.task.probed().await;
    served.ended().await;
}

#[tokio::test]
async fn a_cached_workspace_is_removed_after_its_hook_in_the_isolation_of_a_round() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let launch = fixture
        .probe()
        .with("workspaceCache", cache.to_str().unwrap())
        .with("discard", obj! { "script" => "echo stopping", "timeoutMs" => 5_000 });
    let mut served = Served::launched(launch).await;
    let message = served.task.expect("discarded").await;
    let hook = message.object("hook").unwrap();
    let ran = [hook.text("hook"), hook.text("status"), hook.text("output")];
    assert_eq!(ran, ["beforeRemove", "passed", HOOK_OUTPUT]);
    assert_eq!((message.bool("discarded"), message.len()), (Some(true), 3));
    served.ended().await;
    assert!(fixture.launcher.launched_with("echo stopping"));
    assert!(!cache.join("workspace").exists() && !cache.join("milo-workspace.json").exists());
    // The hook had a task directory of its own below the work root, which went with it.
    let work = fixture.path("work");
    let own = format!("{}/discard-", work.to_str().unwrap());
    assert!(fixture.launcher.launches().iter().flatten().any(|argument| argument.starts_with(&own)));
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
}

#[tokio::test]
async fn a_removal_without_a_hook_runs_none_and_without_a_cached_workspace_removes_none() {
    for (case, cached, stored, discarded) in [
        ("a cached workspace", true, true, true),
        ("nothing cached", false, true, false),
        ("no session storage", false, false, false),
    ] {
        let fixture = Fixture::new();
        let mut launch = fixture.probe().with("discard", Value::Null);
        if stored {
            let cache = if cached { fixture.cache() } else { fixture.path("cache") };
            launch.set("workspaceCache", cache.to_str().unwrap());
        }
        let mut served = Served::launched(launch).await;
        let message = served.task.expect("discarded").await;
        assert_eq!((message.bool("discarded"), message.member("hook")), (Some(discarded), &Value::Null), "{case}");
        served.ended().await;
        assert!(!fixture.launcher.launched_with(PROXY_SOCKET), "{case}: a hook ran");
    }
}

#[tokio::test]
async fn an_invalid_removal_hook_is_refused_and_keeps_the_workspace() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let launch = fixture
        .probe()
        .with("workspaceCache", cache.to_str().unwrap())
        .with("discard", obj! { "script" => "", "timeoutMs" => 5_000 });
    let mut served = Served::launched(launch).await;
    served.task.fails("invalid_input").await;
    served.ended().await;
    assert!(cache.join("workspace/answer.txt").exists());
}

#[tokio::test]
async fn the_work_waits_for_its_gateway_and_reports_its_start_its_steps_and_its_result() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.work(check(&["/bin/true"], 60_000))).await;
    // The work never starts before its gateway arrives.
    let sent = system_now() as f64;
    let at = served.task.run().await;
    assert!((sent..=system_now() as f64).contains(&at), "{at} after {sent}");
    let outcome = served.task.outcome().await;
    assert_eq!((outcome.member("error"), outcome.bool("terminated")), (&Value::Null, Some(true)));
    let checks = outcome.object("result").unwrap().array("checks").unwrap();
    assert!(matches!(checks, [check] if check.member("status").as_js().unwrap() == "passed"), "{checks:?}");
    served.ended().await;
}

#[tokio::test]
async fn a_gateway_outside_the_loopback_v1_route_stops_the_work() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.work(check(&["/bin/true"], 60_000))).await;
    served.task.expect("ready").await;
    served.task.send(obj! { "type" => "run", "baseUrl" => "http://attacker.example/v1" }).await;
    assert_eq!(served.task.fails("cancelled").await, 0.0);
    served.ended().await;
}

#[tokio::test]
async fn a_gateway_that_comes_before_the_work_waits_for_it_is_dropped() {
    let fixture = Fixture::new();
    let mut served = Served::start(Ctx::background());
    served.task.expect("boot").await;
    served.task.send(obj! { "type" => "run", "baseUrl" => GATEWAY }).await;
    served.task.send(fixture.work(check(&["/bin/true"], 60_000)).with("type", "launch")).await;
    served.task.expect("ready").await;
    served.task.send(obj! { "type" => "cancel" }).await;
    assert_eq!(served.task.fails("cancelled").await, 0.0);
    served.ended().await;
}

#[tokio::test]
async fn a_cancel_order_stops_the_running_work() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.work(holding_check(60_000))).await;
    served.task.run().await;
    let process = fixture.launcher.held().await;
    served.task.send(obj! { "type" => "cancel" }).await;
    assert!(served.task.stopped_with("cancelled").await > 0.0);
    served.ended().await;
    assert_gone(process);
}

#[tokio::test]
async fn a_cancel_order_ends_the_wait_for_the_gateway() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.work(check(&["/bin/true"], 60_000))).await;
    served.task.expect("ready").await;
    served.task.send(obj! { "type" => "cancel" }).await;
    assert_eq!(served.task.fails("cancelled").await, 0.0);
    served.ended().await;
}

#[tokio::test]
async fn the_end_of_the_workers_context_stops_the_running_work() {
    let fixture = Fixture::new();
    let (ctx, stop) = Ctx::background().with_cancel();
    let mut served = Served::start(ctx);
    served.task.launch(fixture.work(holding_check(60_000))).await;
    served.task.run().await;
    let process = fixture.launcher.held().await;
    stop.cancel();
    served.task.stopped_with("cancelled").await;
    served.ended().await;
    assert_gone(process);
}

#[tokio::test]
async fn the_channels_end_stops_the_running_work_and_ends_the_worker() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.work(holding_check(60_000))).await;
    served.task.run().await;
    let process = fixture.launcher.held().await;
    served.disconnected().await;
    assert_gone(process);
}

#[tokio::test]
async fn work_that_used_its_whole_allowance_exhausted_its_budget() {
    let fixture = Fixture::new();
    let mut served = Served::launched(fixture.work(holding_check(1_000))).await;
    served.task.run().await;
    assert!(served.task.stopped_with("budget_exhausted").await >= 1_000.0);
    served.ended().await;
}
