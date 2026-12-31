//! The declared language tools: when they are installed, which processes run with them, and what a failed installation
//! ends.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use cruntime::{
    Check, Record, RuntimeCheckResult, RuntimeError, RuntimeInput, RuntimeWorkInput,
    RuntimeWorkInputPhase as Phase, RuntimeWorkResult,
};
use ctx::Ctx;
use domain::Stage;
use rt_runner::{PREVIEW_OUTPUT, RoundResult};
use rt_sandbox::hooks::PROXY_SOCKET;
use rt_sandbox::languagetools::mise_environment;
use rt_sandbox::sandbox::{LANGUAGE_TOOLS_ROOT, Mount, Tools, command_path};
use serde_json::{Value, json};

use crate::harness::app_server::Turn;
use crate::harness::host::Command;
use crate::harness::json::{assert_matches, data, plain, typed};
use crate::harness::phases::{phase_work, probes};
use crate::harness::work::{REMAINING_MS, change, check, completed, digest, file, with_workflow, work};
use crate::harness::{Action, Harness, MISE, Setup, action, perform, setting};

/// Passes only when the declared tool `fakepy` is found on the PATH and runs.
fn tool_check() -> Check {
    let command = ["fakepy", "-e", "process.exit(0)"].map(Into::into).into();
    Check { name: "runs with the tool".to_owned(), command, ..Check::default() }
}

const CHECKED: &str = "check:runs with the tool";

/// A build whose profile declares these tools, in this order, and hooks.
fn build(tools: &[(&str, &str)], hooks: Value) -> RuntimeWorkInput {
    let mut work = with_workflow(work(Stage::Change, &[tool_check()]));
    work.run.profile.factory = typed(json!({"hooks": hooks}));
    work.run.profile.factory.as_mut().unwrap().tools = Some(declared(tools));
    work
}

fn declared(tools: &[(&str, &str)]) -> Record<String> {
    tools.iter().map(|(name, version)| (*name, (*version).to_owned())).collect()
}

/// Finishes the request as the one step of a build.
fn finishes() -> Action {
    action(|turn| {
        turn.write("answer.txt", "after");
        json!({"candidate": change("Changed."), "artifacts": []})
    })
}

/// Carries the work with models that follow the actions.
async fn carry(work: &RuntimeWorkInput, actions: impl IntoIterator<Item = Action>) -> (RuntimeWorkResult, Harness) {
    let harness = Setup::default().build().follow(work, actions);
    (harness.perform(work).await, harness)
}

fn tools_root(harness: &Harness) -> PathBuf {
    harness.root.path().join("language-tools")
}

/// The bin directory of an installed version as the isolation sees it.
fn bin(name: &str, version: &str) -> String {
    format!("{LANGUAGE_TOOLS_ROOT}/installs/{name}/{version}/bin")
}

/// The installed tools a process of the harness runs with.
fn installed(harness: &Harness, tools: &[(&str, &str)]) -> Option<Tools> {
    let path = tools.iter().map(|(name, version)| bin(name, version)).collect();
    Some(Tools { source: tools_root(harness), path })
}

/// Each invocation of mise with what it was asked for and what its directory held.
fn mise_calls(harness: &Harness) -> Vec<Value> {
    let log = std::fs::read_to_string(tools_root(harness).join("calls.jsonl")).unwrap();
    log.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

/// What the harness's commands were but for the installation itself.
fn later_commands(harness: &Harness) -> Vec<Command> {
    let commands = harness.host.commands().into_iter();
    commands.filter(|command| command.mounted(LANGUAGE_TOOLS_ROOT).is_none() && command.argv[0] != MISE).collect()
}

const FAILED: &str = "mise ERROR failed to fetch fakepy@3-unreachable\n";

#[tokio::test]
async fn the_declared_tools_are_installed_before_the_hooks_and_every_later_process_runs_with_them() {
    // The order of the declaration is the order on the PATH.
    let tools = [("fakepy", "3.13"), ("fakejava", "21")];
    let hooks = json!({"afterCreate": "fakepy > tool-version.txt", "beforeRun": "fakejava >> tool-version.txt"});
    let mut work = build(&tools, hooks);
    work.run.profile.factory.as_mut().unwrap().preview =
        typed(json!({"command": ["serve"], "port": 4173, "routes": ["/"]}));
    let harness = Setup::default().build().follow(&work, [finishes()]);
    // A preview is only observed: its browser is not what this test is about.
    let others = harness.host.command_handler();
    harness.host.on_command(move |host, ctx, command, files| {
        let others = others.clone();
        async move {
            if command.mounted(PREVIEW_OUTPUT).is_none() {
                return others(host, ctx, (command, files)).await;
            }
            host.event("preview");
            Ok(completed(""))
        }
    });
    let result = harness.perform(&work).await;
    let expected =
        ["install", "bin-paths", "hook:afterCreate", "hook:beforeRun", "model", CHECKED, "preview", "preview"];
    assert_eq!(harness.host.events(), expected);
    assert_matches(
        &result.hooks,
        json!([
            {"hook": "installTools", "status": "passed"}, {"hook": "afterCreate", "status": "passed"},
            {"hook": "beforeRun", "status": "passed"},
        ]),
    );
    // The record of the installation names the installed versions by their bin directories.
    let path = [bin("fakepy", "3.13"), bin("fakejava", "21")];
    let output = &result.hooks.as_ref().unwrap()[0].output;
    assert!(output.ends_with(&format!("{}\n{}\n", path[0], path[1])), "{output}");

    let installed = installed(&harness, &tools);
    let later = later_commands(&harness);
    assert_eq!(later.len(), 5);
    assert!(later.iter().all(|command| command.tools == installed));
    // Codex's own commands find the tools first on their PATH and may read them.
    let session = &harness.host.sessions()[0];
    assert_eq!(session.tools, installed);
    let environment = setting(&session.args, "shell_environment_policy.set").unwrap();
    assert!(environment.contains(&format!("PATH={}", json!(command_path(installed.as_ref())))), "{environment}");
    let files = setting(&session.args, "permissions.milo-task.filesystem").unwrap();
    assert!(files.contains(&format!("{}=\"read\"", json!(LANGUAGE_TOOLS_ROOT))), "{files}");

    // Neither what the hooks wrote with the tools nor an installed file is a change.
    assert_matches(
        &result.candidate,
        json!({
            "kind": "change", "changes": [{"path": "answer.txt"}], "checks": [{"status": "passed", "exitCode": 0}],
        }),
    );
    let calls: Vec<_> =
        mise_calls(&harness).iter().map(|call| json!([call["command"], call["requests"]])).collect();
    let requests = json!(["fakepy@3.13", "fakejava@21"]);
    assert_eq!(calls, [json!(["install", requests]), json!(["bin-paths", requests])]);
}

#[tokio::test]
async fn an_installation_reaches_only_its_proxy_and_reads_no_configuration_that_could_name_another_tool() {
    let mut work = build(&[("fakepy", "3.13")], json!({}));
    work.snapshot
        .files
        .extend([file(".mise.toml", "[tools]\nfakeruby = \"3.3\"\n"), file(".tool-versions", "fakeruby 3.3\n")]);
    let (_, harness) = carry(&work, [finishes()]).await;
    let commands = harness.host.commands();
    let [installation, bin_paths, check] = &commands[..] else { panic!("only the check follows") };
    assert!(installation.loopback && installation.mounted(PROXY_SOCKET).is_some());
    assert!(installation.mounts.contains(&Mount::writable(tools_root(&harness), LANGUAGE_TOOLS_ROOT)));
    // mise keeps its data in the tools' place, and its files name none that exists: it neither reads the user's
    // configuration nor searches above its own empty directory.
    assert_eq!(installation.env, mise_environment());
    assert!(installation.env.iter().all(|variable| variable.name.starts_with("MISE_")));
    assert!(![installation, bin_paths].map(|command| &command.workspace).contains(&&check.workspace));
    let requests = json!(["fakepy@3.13"]);
    assert_eq!(
        mise_calls(&harness),
        [
            json!({"command": "install", "requests": requests, "entries": []}),
            json!({"command": "bin-paths", "requests": requests, "entries": []}),
        ]
    );
}

#[tokio::test]
async fn without_declared_tools_nothing_is_installed_whatever_the_repository_declares() {
    let mut work = with_workflow(work(Stage::Change, &[check("plain", "exit 0")]));
    work.run.profile.factory = typed(json!({}));
    work.snapshot.files.push(file(".mise.toml", "[tools]\nfakepy = \"3.13\"\n"));
    let (result, harness) = carry(&work, [finishes()]).await;
    assert_eq!(harness.host.events(), ["model", "check:plain"]);
    assert_eq!(result.hooks, None);
    let command = &harness.host.commands()[0];
    assert!(command.tools.is_none() && command.env.is_empty());
    let session = &harness.host.sessions()[0];
    assert_eq!(session.tools, None);
    let environment = setting(&session.args, "shell_environment_policy.set").unwrap();
    assert!(environment.contains(&format!("PATH={}", json!(command_path(None)))), "{environment}");
    let files = setting(&session.args, "permissions.milo-task.filesystem").unwrap();
    assert!(!files.contains(LANGUAGE_TOOLS_ROOT), "{files}");
    assert!(!tools_root(&harness).exists());
}

#[tokio::test]
async fn a_failed_installation_ends_the_round_without_codex_and_keeps_earlier_changes() {
    let hooks = json!({"afterCreate": "true # after create", "beforeRemove": "true # before remove"});
    let mut work = build(&[("fakepy", "3-unreachable")], hooks);
    work.run.changes = typed(json!([{"path": "answer.txt", "content": "previous round", "encoding": "utf8"}]));
    let (result, harness) = carry(&work, []).await;
    assert_eq!(harness.host.events(), ["install", "hook:beforeRemove"]);
    assert_eq!(result.interrupted, None);
    assert_matches(
        &result,
        json!({
            "candidate": {
                "kind": "change", "changes": [{"path": "answer.txt", "content": "previous round"}], "checks": [],
            },
            "hooks": [
                {"hook": "installTools", "status": "failed", "output": FAILED},
                {"hook": "beforeRemove", "status": "passed"},
            ],
            "usage": {"inputTokens": 0, "outputTokens": 0, "totalTokens": 0, "turns": 0},
        }),
    );
}

#[tokio::test]
async fn an_installation_past_the_hooks_time_limit_ends_the_round_without_codex() {
    let (result, harness) = carry(&build(&[("fakepy", "3-slow")], json!({"timeoutMs": 300})), []).await;
    assert_eq!(harness.host.events(), ["install"]);
    assert_matches(
        &result,
        json!({
            "hooks": [{"hook": "installTools", "status": "timed_out"}],
            "candidate": {"kind": "change", "changes": [], "checks": []},
        }),
    );
}

#[tokio::test]
async fn a_tool_that_brings_the_sandbox_s_helper_or_a_place_outside_the_tools_is_refused() {
    let (result, _) = carry(&build(&[("fakepy", "3-helper")], json!({})), []).await;
    assert_matches(&result.hooks, json!([{"hook": "installTools", "status": "failed"}]));
    assert!(result.hooks.unwrap()[0].output.contains("codex-linux-sandbox"));

    let work = build(&[("fakepy", "3.13")], json!({}));
    let harness = Setup::default().build().follow(&work, []);
    let others = harness.host.command_handler();
    harness.host.on_command(move |host, ctx, command, files| {
        let others = others.clone();
        async move {
            if command.argv[0] == MISE {
                return Ok(completed("/workspace/.venv/bin\n"));
            }
            others(host, ctx, (command, files)).await
        }
    });
    let result = harness.perform(&work).await;
    assert_matches(&result.hooks, json!([{"hook": "installTools", "status": "failed"}]));
    assert_eq!(harness.host.events(), ["install"]);
}

/// A re-check of a published head with these tools.
fn recheck(tools: &[(&str, &str)]) -> RuntimeInput {
    RuntimeInput {
        snapshot: Some(work(Stage::Change, &[]).snapshot),
        checks: Some(vec![tool_check()]),
        tools: Some(declared(tools)),
        remaining_ms: Some(REMAINING_MS),
        ..RuntimeInput::new(cruntime::Kind::Check)
    }
}

/// Carries a re-check and answers its result with its events.
async fn rechecked(input: &RuntimeInput) -> (RuntimeCheckResult, Harness) {
    let mut names = work(Stage::Change, &[]);
    names.run.profile.checks = input.checks.clone().unwrap();
    let harness = Setup::default().build().follow(&names, []);
    let Ok(RoundResult::Check(result)) = harness.run(&Ctx::background(), input).await else {
        panic!("the round has no check result")
    };
    let written = jsjson::encode(&result).unwrap();
    cruntime::validate("runtimeCheckResult", written.as_bytes()).unwrap();
    assert!(harness.left().is_empty() && harness.started.load(Ordering::Relaxed) == 1);
    (result, harness)
}

/// What a build leaves is no part of the head it checked, links included; a head that a check changed proves nothing.
#[tokio::test]
async fn a_re_checked_build_may_leave_links_and_may_not_change_the_head() {
    let builds = check("build", "mkdir .output && ln -s ../answer.txt .output/answer");
    let input = RuntimeInput { checks: Some(vec![builds]), tools: None, ..recheck(&[]) };
    let (result, _) = rechecked(&input).await;
    assert_matches(&result.checks, json!([{"name": "build", "status": "passed"}]));

    let changes = check("build", "printf built > answer.txt");
    let input = RuntimeInput { checks: Some(vec![changes]), ..input };
    let harness = Setup::default().build();
    let Err(refused) = harness.run(&Ctx::background(), &input).await else { panic!("a changed head was accepted") };
    assert_eq!(refused.0, RuntimeError::InvalidInput);
}

#[tokio::test]
async fn a_re_check_installs_its_tools_before_the_checks_which_run_with_them() {
    let input = recheck(&[("fakepy", "3.13")]);
    let written = jsjson::encode(&input).unwrap();
    cruntime::validate("runtimeInput", written.as_bytes()).unwrap();
    assert_eq!(jsjson::decode::<RuntimeInput>(written.as_bytes()).unwrap(), input);
    let (result, harness) = rechecked(&input).await;
    assert_eq!(harness.host.events(), ["install", "bin-paths", CHECKED]);
    assert_matches(
        &result,
        json!({
            "checks": [{"name": "runs with the tool", "status": "passed", "exitCode": 0}],
            "hooks": [{"hook": "installTools", "status": "passed"}],
        }),
    );
    let [check] = &later_commands(&harness)[..] else { panic!("one check runs") };
    assert_eq!(check.tools, installed(&harness, &[("fakepy", "3.13")]));
}

#[tokio::test]
async fn a_re_check_whose_installation_fails_or_takes_too_long_fails_every_check_without_running_it() {
    for (version, limit, status) in [("3-unreachable", None, "failed"), ("3-slow", Some(300), "timed_out")] {
        let mut input = recheck(&[("fakepy", version)]);
        input.tools_timeout_ms = limit;
        let (result, harness) = rechecked(&input).await;
        assert_eq!(harness.host.events(), ["install"]);
        assert_matches(
            &result,
            json!({
                "checks": [{"name": "runs with the tool", "status": "failed", "exitCode": null}],
                "hooks": [{"hook": "installTools", "status": status}],
            }),
        );
    }
}

#[tokio::test]
async fn a_re_check_without_tools_reports_no_installation() {
    let input = RuntimeInput { checks: Some(vec![check("plain", "exit 0")]), tools: None, ..recheck(&[]) };
    let (result, harness) = rechecked(&input).await;
    assert_eq!(harness.host.events(), ["check:plain"]);
    assert_eq!(result.hooks, None);
    assert_matches(&result.checks, json!([{"name": "plain", "status": "passed"}]));
}

#[test]
fn only_registered_tools_of_a_fixed_version_are_accepted_wherever_an_input_declares_them() {
    let verification = |tools: &[(&str, &str)]| {
        let mut work = with_workflow(work(Stage::Baseline, &[]));
        let definition = json!({"source": "draft", "digest": digest("draft"), "checks": []});
        work.factory_verification = typed(definition);
        work.factory_verification.as_mut().unwrap().tools = Some(declared(tools));
        perform(&work)
    };
    let profile = |tools: &[(&str, &str)]| perform(&build(tools, json!({})));
    let inputs: [&dyn Fn(&[(&str, &str)]) -> RuntimeInput; 3] = [&profile, &recheck, &verification];
    for input in inputs {
        let is_accepted = |tools: &[(&str, &str)]| {
            cruntime::validate("runtimeInput", jsjson::encode(&input(tools)).unwrap().as_bytes()).is_ok()
        };
        assert!(is_accepted(&[("python", "3.13"), ("java", "temurin-21")]));
        assert!(!is_accepted(&[("asdf:python", "3.13")]));
        assert!(!is_accepted(&[("python", "latest")]));
    }
}

const TOOL_PROBE: &str = ".milo-evaluation/balance-after.js";

/// The evaluation of the finished ledger whose probe of the balance runs the declared tool.
fn evaluation(version: &str) -> RuntimeWorkInput {
    let mut work = phase_work(Phase::Evaluate, "after");
    let factory = work.run.profile.factory.as_mut().unwrap();
    factory.hooks.as_mut().unwrap().after_create = Some("exit 1".to_owned());
    factory.tools = Some(declared(&[("fakepy", version)]));
    let mut probes = probes();
    let reads = r#"process.exit(require("node:fs").readFileSync("ledger/balance.txt","utf8")==="after"?0:1)"#;
    probes[0]["files"] = json!([{"path": TOOL_PROBE, "content": reads}]);
    probes[0]["command"] = json!(["fakepy", TOOL_PROBE]);
    work.evaluation_probes = Some(typed(probes));
    work
}

fn assert_proven(result: &RuntimeWorkResult) {
    assert_matches(
        &result.business_assessment.as_ref().unwrap().receipts[0],
        json!({
            "scenarioId": "balance-after", "base": {"status": "failed", "exitCode": 1},
            "candidate": {"status": "passed"},
        }),
    );
}

#[tokio::test]
async fn an_evaluation_installs_the_tools_without_any_hook_and_runs_its_probes_with_them() {
    let (result, harness) = carry(&evaluation("3.13"), []).await;
    let mut expected = vec!["install", "bin-paths"];
    expected.extend(["command"; 4]);
    assert_eq!(harness.host.events(), expected);
    let installed = installed(&harness, &[("fakepy", "3.13")]);
    assert!(later_commands(&harness).iter().all(|command| command.tools == installed));
    assert_proven(&result);
    assert_matches(&result.hooks, json!([{"hook": "installTools", "status": "passed"}]));
}

#[tokio::test]
async fn the_probes_writer_is_told_the_declared_tools_and_runs_with_them() {
    let mut work = evaluation("3.13");
    let fixed = plain(&work.evaluation_probes.take());
    let writes = action(move |turn: &Turn| {
        let probes = fixed.as_array().unwrap().iter().map(|probe| {
            let file = |field: &str| probe["files"][0][field].as_str().unwrap();
            turn.write(file("path"), file("content"));
            json!({"scenarioId": probe["scenarioId"], "paths": [file("path")], "command": probe["command"]})
        });
        json!({"probes": probes.collect::<Value>()})
    });
    let (result, harness) = carry(&work, [writes]).await;
    assert_eq!(harness.host.events()[..3], ["install", "bin-paths", "model"]);
    let writer = &harness.host.codex_calls()[0];
    let installed = installed(&harness, &[("fakepy", "3.13")]);
    assert_eq!(writer.tools, installed);
    assert_eq!(data(&writer.input, "Environment"), json!({"languageTools": {"fakepy": "3.13"}}));
    let environment = setting(&writer.args, "shell_environment_policy.set").unwrap();
    assert!(environment.contains(&format!("PATH={}", json!(command_path(installed.as_ref())))), "{environment}");
    assert_proven(&result);
}

#[tokio::test]
async fn an_evaluation_whose_installation_fails_starts_no_evaluator_and_assesses_nothing() {
    let mut work = evaluation("3-unreachable");
    work.evaluation_probes = None;
    let (result, harness) = carry(&work, []).await;
    assert_eq!(harness.host.events(), ["install"]);
    assert_eq!((&result.business_assessment, result.interrupted), (&None, None));
    assert_matches(&result.hooks, json!([{"hook": "installTools", "status": "failed", "output": FAILED}]));
}
