//! The verification of a factory definition before a baseline's import.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use cruntime::{Check, RuntimeError, RuntimeWorkInput, RuntimeWorkResult};
use ctx::Ctx;
use domain::Stage;
use rt_process::{ExitResult, RuntimeFailure};
use rt_runner::DEFAULT_CHECK_TIMEOUT;
use rt_sandbox::hooks::PROXY_SOCKET;
use rt_sandbox::languagetools::mise_environment;
use rt_sandbox::sandbox::LANGUAGE_TOOLS_ROOT;
use serde_json::{Value, json};

use crate::harness::json::{assert_matches, data, plain, typed};
use crate::harness::network::{Names, PUBLIC, fetch, fetch_refused};
use crate::harness::work::{candidate, check, digest, step, with_workflow, work};
use crate::harness::{Clock, Harness, Setup, action, perform};

/// A baseline whose factory definition is verified first.
fn baseline(definition: Value) -> RuntimeWorkInput {
    let mut work = with_workflow(work(Stage::Baseline, &[]));
    let mut verified = json!({"source": "draft", "digest": digest("draft")});
    verified.as_object_mut().unwrap().extend(definition.as_object().unwrap().clone());
    work.factory_verification = typed(verified);
    work
}

/// A harness whose model answers the baseline's import.
fn importing(work: &RuntimeWorkInput, setup: Setup) -> Harness {
    setup.build().follow(work, [action(|_| step(candidate(Stage::Baseline)))])
}

async fn verify(work: &RuntimeWorkInput, setup: Setup) -> (RuntimeWorkResult, Harness) {
    let harness = importing(work, setup);
    (harness.perform(work).await, harness)
}

/// The checks the import was told were confirmed.
fn told(harness: &Harness) -> Option<Value> {
    let [import] = &harness.host.asked()[..] else { panic!("the import is one invocation") };
    data(&import.text, "Fixed context").get("verifiedChecks").cloned()
}

fn passes() -> Check {
    check("passes", "exit 0")
}

/// Passes only with the declared tool and what `afterCreate` fetched.
fn unit() -> Check {
    let reads = r#"process.exit(require("node:fs").readFileSync("fetched.txt","utf8")==="200 registry-ok"?0:1)"#;
    let command = ["fakenode", "-e", reads].map(Into::into).into();
    Check { name: "unit".to_owned(), command, ..Check::default() }
}

/// Fails as a check does that needs a database server.
fn database() -> Check {
    check("database", "echo 'Error: connect ECONNREFUSED 127.0.0.1:5999' >&2; exit 1")
}

#[tokio::test]
async fn a_definition_is_prepared_through_the_proxy_and_checked_without_a_network_before_the_import() {
    let after_create = [fetch("http://registry.example.test/package", "fetched.txt"), fetch_refused()].join(" && ");
    let work = baseline(json!({
        "tools": {"fakenode": "24"}, "afterCreate": after_create, "hookTimeoutMs": 30_000,
        "checks": [plain(&unit()), plain(&database())],
    }));
    let names = Names::new().await;
    let imports = action(|turn| {
        assert!(!turn.workspace.join("fetched.txt").exists(), "the import's workspace was prepared");
        step(candidate(Stage::Baseline))
    });
    let harness = Setup { network: Some(names.clone()), ..Setup::default() }.build().follow(&work, [imports]);
    // The task's active time starts before the verification.
    let (started, commands) = (harness.started.clone(), harness.host.command_handler());
    harness.host.on_command(move |host, ctx, command, files| {
        assert_eq!(started.load(Ordering::Relaxed), 1);
        commands(host, ctx, (command, files))
    });
    let result = harness.perform(&work).await;
    let expected = ["install", "bin-paths", "hook:afterCreate", "check:unit", "check:database", "model"];
    assert_eq!(harness.host.events(), expected);
    // Metadata, credentials and private addresses were refused by the proxy.
    assert_eq!(names.dialled(), [PUBLIC]);
    assert_matches(
        &result.factory_verification,
        json!({
            "digest": digest("draft"),
            "preparation": [
                {"hook": "installTools", "status": "passed"},
                {"hook": "afterCreate", "status": "passed", "output": "200\n403\n403\n403\n"},
            ],
            "checks": [
                {"name": "unit", "status": "passed", "reason": null, "step": "check", "exitCode": 0},
                {"name": "database", "status": "excluded", "reason": "network", "step": "check", "exitCode": 1},
            ],
        }),
    );

    let commands = harness.host.commands();
    let [install, _, hook, checks @ ..] = &commands[..] else { panic!("two steps prepare the checks") };
    for (step, environment) in [(install, mise_environment()), (hook, Vec::new())] {
        assert!(step.loopback && step.mounted(PROXY_SOCKET).is_some());
        assert_eq!(step.env, environment);
    }
    for check in checks {
        assert!(check.loopback && check.mounts.is_empty() && check.env.is_empty());
        let path = [format!("{LANGUAGE_TOOLS_ROOT}/installs/fakenode/24/bin")];
        assert_eq!(check.tools.as_ref().unwrap().path, path);
        assert_eq!(check.workspace, hook.workspace);
    }

    // The import has another workspace and none of the tools, and learns the confirmed checks alone.
    let import = &harness.host.codex_calls()[0];
    assert_eq!(import.tools, None);
    assert_ne!(import.workspace, hook.workspace);
    assert_eq!(told(&harness), Some(json!([plain(&unit())])));
    assert!(!import.input.contains("5999"));
    assert_matches(&result.candidate, json!({"kind": "baseline", "coverage": [{"path": "answer.txt"}]}));
}

#[tokio::test]
async fn a_check_that_does_not_pass_is_excluded_with_its_reason() {
    const MISSING: &str = "not-installed-anywhere";
    let missing = Check { name: "format".to_owned(), command: vec![MISSING.to_owned()], ..Check::default() };
    let checks = [missing, check("lint", "exit 2"), database()];
    let work = baseline(json!({"checks": plain(&checks[..])}));
    let harness = importing(&work, Setup::default());
    let others = harness.host.command_handler();
    harness.host.on_command(move |host, ctx, command, files| {
        let others = others.clone();
        async move {
            if command.argv[0] != MISSING {
                return others(host, ctx, (command, files)).await;
            }
            host.event("check:format");
            // The isolation tells a program it does not find this way.
            let stderr = format!("bwrap: execvp {MISSING}: No such file or directory\n");
            Ok(ExitResult { code: Some(1), stderr, terminated: true, ..ExitResult::default() })
        }
    });
    let result = harness.perform(&work).await;
    assert_eq!(harness.host.events(), ["check:format", "check:lint", "check:database", "model"]);
    assert_matches(
        &result.factory_verification,
        json!({
            "preparation": [],
            "checks": [
                {"name": "format", "status": "excluded", "reason": "tool_missing"},
                {"name": "lint", "status": "excluded", "reason": "failed"},
                {"name": "database", "status": "excluded", "reason": "network"},
            ],
        }),
    );
    assert_eq!(told(&harness), Some(json!([])));
}

#[tokio::test]
async fn a_preparation_step_that_does_not_pass_excludes_every_check_with_its_reason_and_runs_none() {
    let install = json!({"tools": {"fakenode": "24-unreachable"}, "afterCreate": "touch never-ran"});
    for (mut definition, events, step, status, reason) in [
        (install, "install", "installTools", "failed", "tool_missing"),
        (json!({"afterCreate": "exit 3"}), "hook:afterCreate", "afterCreate", "failed", "failed"),
        (
            json!({"afterCreate": "sleep 20", "hookTimeoutMs": 300}),
            "hook:afterCreate",
            "afterCreate",
            "timed_out",
            "timed_out",
        ),
    ] {
        definition["checks"] = plain(&[unit(), passes()][..]);
        let (result, harness) = verify(&baseline(definition), Setup::default()).await;
        assert_eq!(harness.host.events(), [events, "model"]);
        let excluded = |name: &str| json!({"name": name, "status": "excluded", "reason": reason, "step": step});
        assert_matches(
            &result.factory_verification,
            json!({
                "preparation": [{"hook": step, "status": status}],
                "checks": [excluded("unit"), excluded("passes")],
            }),
        );
        assert_eq!(told(&harness), Some(json!([])));
    }
}

#[tokio::test]
async fn a_check_past_its_own_limit_is_excluded_and_the_next_one_and_the_import_still_run() {
    let hangs = check("hangs", "sleep 20");
    let declared = Check { timeout_ms: Some(1_000), ..hangs.clone() };
    let next = Check { timeout_ms: Some(60_000), ..passes() };
    // The limit is the check's own, or else the verification's default.
    for (hangs, default, limit) in [(hangs, Some(300), 300), (declared, None, 1_000)] {
        let work = baseline(json!({"checks": [plain(&hangs), plain(&next)]}));
        let verification_check_timeout = default.map(Duration::from_millis);
        let (result, harness) = verify(&work, Setup { verification_check_timeout, ..Setup::default() }).await;
        assert_eq!(harness.host.events(), ["check:hangs", "check:passes", "model"]);
        let timeouts: Vec<_> = harness.host.commands().iter().map(|command| command.timeout).collect();
        // What the first check used is not taken from the next one.
        assert_eq!(timeouts, [limit, 60_000].map(Duration::from_millis));
        assert_matches(
            &result.factory_verification.as_ref().unwrap().checks,
            json!([
                {"name": "hangs", "status": "excluded", "reason": "timed_out", "step": "check", "exitCode": null},
                {"name": "passes", "status": "passed", "reason": null},
            ]),
        );
        assert_eq!(told(&harness), Some(json!([plain(&passes())])));
        assert_eq!((result.interrupted, result.candidate.kind), (None, Stage::Baseline));
    }
}

#[tokio::test]
async fn a_check_has_the_default_limit_and_never_more_than_the_run_has_left() {
    let mut work = baseline(json!({"checks": [plain(&passes())]}));
    let default = DEFAULT_CHECK_TIMEOUT.as_millis() as f64;
    for (remaining, limit) in [(default * 2.0, DEFAULT_CHECK_TIMEOUT), (default / 2.0, DEFAULT_CHECK_TIMEOUT / 2)] {
        work.remaining_ms = remaining;
        let clock = Some(Clock::default());
        let (_, harness) = verify(&work, Setup { clock, ..Setup::default() }).await;
        assert_eq!(harness.host.commands()[0].timeout, limit);
    }
}

#[tokio::test]
async fn a_run_whose_time_ends_during_a_check_ends_before_the_import() {
    let mut work = baseline(json!({"checks": [plain(&passes())]}));
    // The check has what is left of the run, not all of its own limit.
    let left = DEFAULT_CHECK_TIMEOUT / 2;
    work.remaining_ms = left.as_millis() as f64;
    let clock = Clock::default();
    let harness = importing(&work, Setup { clock: Some(clock.clone()), ..Setup::default() });
    harness.host.on_command(move |_, _, command, _| {
        assert_eq!(command.timeout, left);
        // Its time is in whole milliseconds, so it can end right before the run's.
        clock.set(left.as_millis() as f64 - 0.5);
        async { Ok(ExitResult { timed_out: true, terminated: true, ..ExitResult::default() }) }
    });
    assert_eq!(harness.fail(&work).await, RuntimeError::BudgetExhausted);
    assert!(harness.host.asked().is_empty());

    // The end of the time stops the processes as a cancellation does, but nobody cancelled the run.
    let harness = importing(&work, Setup::default());
    harness.host.on_command(|_, ctx, _, _| async move {
        // Everything waits for the check, so the time goes on to the end of the run's.
        tokio::time::pause();
        ctx.done().await;
        Ok(ExitResult { aborted: true, terminated: true, ..ExitResult::default() })
    });
    assert_eq!(harness.fail(&work).await, RuntimeError::BudgetExhausted);
    assert!(harness.host.asked().is_empty());
}

#[tokio::test]
async fn a_run_cancelled_during_a_check_ends_before_the_import() {
    let work = baseline(json!({"checks": [plain(&check("hangs", "sleep 20"))]}));
    let harness = importing(&work, Setup::default());
    let (ctx, cancel) = Ctx::background().with_cancel();
    let cancel = Arc::new(cancel);
    harness.host.on_command(move |host, ctx, command, _| {
        let cancel = cancel.clone();
        async move {
            let (ended, ()) = tokio::join!(host.run(&ctx, command, Vec::new()), async { cancel.cancel() });
            ended
        }
    });
    let ended = harness.run(&ctx, &perform(&work)).await;
    assert_eq!(ended, Err(RuntimeFailure(RuntimeError::Cancelled)));
    assert_eq!((harness.host.commands().len(), harness.host.asked().len()), (1, 0));
}

#[tokio::test]
async fn a_baseline_without_a_definition_is_only_imported() {
    let work = with_workflow(work(Stage::Baseline, &[]));
    let (result, harness) = verify(&work, Setup::default()).await;
    assert_eq!(harness.host.events(), ["model"]);
    assert_eq!(result.factory_verification, None);
    assert_eq!(told(&harness), None);
}

#[test]
fn the_contract_carries_a_definition_and_refuses_one_of_another_shape() {
    let work = baseline(json!({
        "tools": {"python": "3.13"}, "afterCreate": "pip install -r requirements.txt", "checks": [plain(&unit())],
    }));
    let input = plain(&perform(&work));
    let validate = |input: &Value| cruntime::validate("runtimeInput", input.to_string().as_bytes());
    validate(&input).unwrap();
    assert_eq!(typed::<cruntime::RuntimeInput>(input.clone()), perform(&work));
    for (field, value) in [("digest", "not-a-digest"), ("approvals", "skip")] {
        let mut input = input.clone();
        input["work"]["factoryVerification"][field] = value.into();
        assert!(validate(&input).is_err(), "{field}");
    }
}
