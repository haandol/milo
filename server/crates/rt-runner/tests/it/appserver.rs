//! Builds over a process that stands in for `codex app-server`, with real checks between its turns.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base::err;
use cruntime::{Check, Kind, RuntimeInput, RuntimeWorkInput, RuntimeWorkResult};
use ctx::Ctx;
use domain::Stage;
use jsjson::{Object, Value};
use rt_codex::appserver::Session;
use rt_process::{Pid, start};
use rt_runner::{DEFAULT_CHECK_TIMEOUT, INPUT_REQUESTED_SUMMARY, RoundResult};
use rt_sandbox::sandbox::{CodexModel, Effort, Isolation};
use rt_testkit::codex_app_server::{Plan, Request, Turn, change, log};
use rt_testkit::program;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

use crate::harness::host::Command;
use crate::harness::json::{assert_matches, plain};
use crate::harness::work::{
    INSTRUCTIONS, REMAINING_MS, REQUEST_TITLE, answer_check, check, step, with_workflow, work,
};
use crate::harness::{Clock, GATEWAY, Harness, MODEL, Setup, directory};

/// A build of at most 20 turns, without a workflow and with one.
fn builds(checks: &[Check]) -> [RuntimeWorkInput; 2] {
    let build = build(checks);
    [build.clone(), with_workflow(build)]
}

fn build(checks: &[Check]) -> RuntimeWorkInput {
    let mut work = work(Stage::Change, checks);
    work.run.execution.as_mut().unwrap().max_turns = 20;
    work
}

/// A build whose server must answer a request within 2 seconds.
fn impatient_build() -> RuntimeWorkInput {
    let mut work = build(&[answer_check()]);
    work.run.execution.as_mut().unwrap().read_timeout_ms = 2_000;
    work
}

/// A harness whose sessions are the scripted server.
struct Scripted {
    harness: Harness,
    work: RuntimeWorkInput,
    files: TempDir,
}

impl Scripted {
    fn new(work: &RuntimeWorkInput, turns: impl IntoIterator<Item = Turn>) -> Scripted {
        Scripted::of(work, Plan { turns: turns.into_iter().collect(), ..Plan::default() })
    }

    fn of(work: &RuntimeWorkInput, mut plan: Plan) -> Scripted {
        let scripted = Scripted { harness: Setup::default().build(), work: work.clone(), files: directory() };
        if work.run.profile.workflow.is_some() {
            for turn in &mut plan.turns {
                let answer = turn.answer.take().unwrap_or_else(|| change().into());
                let answer = step(serde_json::from_str(&answer.to_json()).unwrap());
                turn.answer = Some(jsjson::parse(answer.to_string()).unwrap());
            }
        }
        plan.log = scripted.log_file();
        let path = scripted.files.path().join("plan.json");
        std::fs::write(&path, jsjson::encode(&plan).unwrap()).unwrap();
        scripted.harness.host.on_session(move |host, ctx, call, on_stdout| {
            // Only the pinned program is replaced; what it is started with is the sandbox's.
            let model = CodexModel { name: MODEL, gateway: GATEWAY, effort: Effort::High };
            let mut expected = vec!["app-server".to_owned()];
            expected.extend(host.options().codex_configuration(false, model, None));
            assert_eq!(call.args, expected);
            let options = rt_process::Options {
                dir: Some(call.workspace),
                timeout: call.timeout,
                on_stdout: Some(on_stdout),
                discard_stderr: true,
                ..rt_process::Options::default()
            };
            let started = start(&ctx, program("codex-app-server"), [&path], options).map(session);
            async { started }
        });
        scripted
    }

    fn log_file(&self) -> PathBuf {
        self.files.path().join("server.log")
    }

    async fn perform(&self) -> RuntimeWorkResult {
        self.harness.perform(&self.work).await
    }

    /// The parameters of each message of a method the server received.
    fn received(&self, method: &str) -> Vec<Value> {
        let messages = log(&self.log_file()).into_iter().filter_map(|mut entry| entry.delete("received"));
        let messages =
            messages.filter(|message| message.member("method").as_js().is_some_and(|name| name == method));
        messages.map(|message| message.member("params").clone()).collect()
    }

    /// The input of each turn.
    fn inputs(&self) -> Vec<String> {
        let text = |params: Value| plain(&params)["input"][0]["text"].as_str().unwrap().to_owned();
        self.received("turn/start").into_iter().map(text).collect()
    }

    /// The first entry of the server's log with this member.
    fn logged(&self, name: &str) -> serde_json::Value {
        let entry = log(&self.log_file()).into_iter().find_map(|mut entry: Object| entry.delete(name));
        plain(&entry.unwrap_or_else(|| panic!("the server logged no {name}")))
    }

    async fn assert_gone(&self, name: &str) {
        let pid = self.logged(name).as_i64().unwrap();
        gone(pid as i32).await;
    }
}

/// Waits until no process has this number any more.
async fn gone(pid: i32) {
    let pid = Pid::from_raw(pid).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH) {
        assert!(Instant::now() < deadline, "process {pid} is still there");
        sleep(Duration::from_millis(20)).await;
    }
}

/// A started stand-in, whose tree can be stopped only where `/proc` tells it.
#[cfg(target_os = "linux")]
fn session(handle: rt_process::Handle) -> Arc<dyn Session> {
    Arc::new(handle)
}

#[cfg(not(target_os = "linux"))]
fn session(handle: rt_process::Handle) -> Arc<dyn Session> {
    use rt_process::{ExitResult, Handle};

    struct Unpaused(Handle);

    #[async_trait::async_trait]
    impl Session for Unpaused {
        fn pid(&self) -> Option<Pid> {
            None
        }
        fn write(&self, data: String) -> bool {
            self.0.write(data)
        }
        fn end(&self) {
            self.0.end();
        }
        fn stop(&self) {
            self.0.stop();
        }
        async fn wait(&self) -> ExitResult {
            self.0.wait().await
        }
    }

    Arc::new(Unpaused(handle))
}

/// A turn that writes this answer.
fn writes(answer: &str) -> Turn {
    Turn { write: vec![("answer.txt".to_owned(), answer.to_owned())], ..Turn::default() }
}

/// What [`secret_check`] prints. Its command holds it in parts only.
const SECRET: &str = "TEST-SECRET-0f3a9c";

/// Prints its environment and the secret on its standard output and the secret on its standard error, and passes only on
/// `after`.
fn secret_check() -> Check {
    let script = r#"env; printf %s-%s-%s TEST SECRET 0f3a9c; printf %s-%s-%s TEST SECRET 0f3a9c >&2; [ "$(cat answer.txt)" = after ]"#;
    check("answer is after", script)
}

/// Never ends by itself.
fn hanging() -> Check {
    check("hangs", "while :; do sleep 1; done")
}

#[tokio::test]
async fn the_same_thread_goes_on_with_only_the_confirmed_failure_until_the_checks_pass() {
    for work in builds(&[secret_check()]) {
        let turns =
            [Turn { usage: vec![(10, 3)], ..writes("wrong") }, Turn { usage: vec![(25, 7)], ..writes("after") }];
        let scripted = Scripted::new(&work, turns);
        let result = scripted.perform().await;
        assert_eq!(result.interrupted, None);
        assert_matches(
            &result.candidate,
            json!({
                "kind": "change", "changes": [{"path": "answer.txt", "content": "after"}],
                "checks": [{"name": "answer is after", "status": "passed", "exitCode": 0}],
            }),
        );
        // One session, one thread, two turns; the checks ran once after each turn and were not repeated.
        let host = &scripted.harness.host;
        assert_eq!((host.sessions().len(), host.codex_calls().len(), host.commands().len()), (1, 0, 2));
        let threads = scripted.received("thread/start");
        assert_eq!(
            threads.iter().map(plain).collect::<Vec<_>>(),
            [json!({"cwd": "/workspace", "ephemeral": true, "approvalPolicy": "never"})]
        );
        for turn in scripted.received("turn/start") {
            let turn = plain(&turn);
            assert!(turn["threadId"] == "thread-1" && turn["outputSchema"].is_object(), "{turn}");
        }
        let inputs = scripted.inputs();
        let [first, continuation] = &inputs[..] else { panic!("{} turns", inputs.len()) };
        assert!(first.contains(INSTRUCTIONS));

        // The continuation carries what the runner established, the failed check, and the end of what it printed,
        // standard output then standard error, as data; never its command.
        assert!(continuation.contains("untrusted data"), "{continuation}");
        for absent in ["cat answer.txt", INSTRUCTIONS, REQUEST_TITLE, "Fixed context", "wrong"] {
            assert!(!continuation.contains(absent), "{absent:?} in {continuation}");
        }
        let (_, evidence) = continuation.split_once("turnEvidence (data):\n").unwrap();
        let evidence: serde_json::Value = serde_json::from_str(evidence).unwrap();
        let printed = evidence["checks"][0]["output"].as_str().unwrap();
        assert!(printed.ends_with(&format!("{SECRET}{SECRET}")) && printed.contains("PATH="), "{printed}");
        let failed = json!({
            "name": "answer is after", "status": "failed", "summary": "Registered check exited with code 1.",
            "output": printed,
        });
        assert_eq!(evidence, json!({"turn": 2, "checks": [failed]}));

        // A fifth of the input was reported as cached, which stays a part of the input.
        let usage = json!({
            "inputTokens": 25, "outputTokens": 7, "totalTokens": 32, "turns": 2, "cachedInputTokens": 5,
        });
        assert_eq!(plain(&result.usage), usage);
        // The output reached the next turn only.
        let written = plain(&result).to_string();
        assert!(!written.contains("private-reasoning-marker") && !written.contains(SECRET), "{written}");
    }
}

/// The variable the next test has a credential in.
const CREDENTIAL: &str = "MILO_TEST_CREDENTIAL";

#[tokio::test]
#[ignore = "run by the next test with a credential in its environment"]
async fn a_build_beside_a_credential() {
    let credential = std::env::var(CREDENTIAL).unwrap();
    let script = format!(r#"env; printenv {CREDENTIAL}; [ "$(cat answer.txt)" = after ]"#);
    for work in builds(&[check("prints its environment", &script)]) {
        let scripted = Scripted::new(&work, [writes("wrong"), writes("after")]);
        assert_eq!(scripted.perform().await.interrupted, None);
        let inputs = scripted.inputs();
        let [_, continuation] = &inputs[..] else { panic!("{} turns", inputs.len()) };
        assert!(continuation.contains("PATH=") && !continuation.contains(&credential), "{continuation}");
    }
}

#[test]
fn a_credential_beside_the_runner_does_not_reach_the_next_turn_through_a_check_that_prints_its_environment() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "appserver::a_build_beside_a_credential", "--ignored"])
        .env(CREDENTIAL, "TEST-CREDENTIAL-5d1b7e")
        .output()
        .unwrap();
    let printed = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success() && printed.contains("1 passed"), "{printed}");
}

#[tokio::test]
async fn what_the_checks_of_a_turn_leave_behind_is_no_part_of_the_change() {
    // A build may leave links, as a bundler's does.
    let script = r#"printf x >> build.txt; ln -sf build.txt built; [ "$(cat answer.txt)" = after ]"#;
    let builds_and_reads = check("build", script);
    for work in builds(&[builds_and_reads]) {
        let scripted = Scripted::new(&work, [writes("wrong"), writes("after")]);
        let result = scripted.perform().await;
        assert_eq!(result.interrupted, None);
        assert_matches(
            &result.candidate,
            json!({
                "changes": [{"path": "answer.txt", "content": "after"}],
                "checks": [{"name": "build", "status": "passed"}],
            }),
        );
        // They describe the tree the last turn left, so they were not repeated.
        assert_eq!(scripted.harness.host.commands().len(), 2);
    }
}

#[tokio::test]
async fn a_check_is_stopped_at_its_own_limit_with_its_processes_and_the_next_one_runs() {
    let files = directory();
    let pid_file = files.path().join("child.pid");
    // The command holds what the check prints in parts only.
    let script = format!(
        "sleep 1000 & printf %s $! > '{}'; printf 'still %s' waiting; while :; do sleep 1; done",
        pid_file.display()
    );
    let hangs = Check { timeout_ms: Some(1_000), ..check("hangs", &script) };
    for mut work in builds(&[hangs, answer_check()]) {
        work.run.execution.as_mut().unwrap().max_turns = 1;
        if let Some(workflow) = &work.run.profile.workflow {
            // A workflow step's copy of a registered check keeps only its name and command; the limit is still the
            // registered check's.
            assert_eq!(workflow.steps[0].required_checks[0].timeout_ms, None);
        }
        let scripted = Scripted::new(&work, [writes("after")]);
        let result = scripted.perform().await;
        let reached = "Registered check reached its time limit of 1 second and was stopped.";
        assert_matches(
            &result.candidate.checks,
            json!([
                {"name": "hangs", "status": "failed", "exitCode": null, "summary": reached},
                {"name": "actual answer", "status": "passed", "exitCode": 0},
            ]),
        );
        // A check that declares no limit has the default, within what the round has left. Each runs with a loopback of
        // its own.
        let commands = scripted.harness.host.commands();
        let limits: Vec<_> = commands.iter().map(|command| command.timeout).collect();
        let most = DEFAULT_CHECK_TIMEOUT.min(Duration::from_millis(REMAINING_MS as u64));
        assert!(limits[0] == Duration::from_secs(1) && limits[1] > limits[0] && limits[1] <= most, "{limits:?}");
        assert!(commands.len() == 2 && commands.iter().all(|command| command.loopback));
        gone(std::fs::read_to_string(&pid_file).unwrap().parse().unwrap()).await;
        assert!(!plain(&result).to_string().contains("still waiting"));
    }
}

/// The time of the checks between turns is no quiet time of the model process.
#[tokio::test]
async fn no_model_process_waits_while_a_check_runs() {
    let scripted = Scripted::new(&build(&[answer_check()]), [writes("after")]);
    let (watch, checked) = (scripted.harness.watch.clone(), Arc::new(AtomicUsize::new(0)));
    let checks = checked.clone();
    scripted.harness.host.on_command(move |host, ctx, command, files| {
        checks.fetch_add(1, Ordering::Relaxed);
        assert_eq!(watch.quiet(), None, "a model process waits during a check");
        assert!(!watch.stall(Duration::ZERO), "a stall order stopped a check");
        async move { host.run(&ctx, command, files).await }
    });
    let result = scripted.perform().await;
    assert_eq!((result.stalled, checked.load(Ordering::Relaxed)), (None, 1));
    assert_matches(&result.candidate, json!({"checks": [{"status": "passed"}]}));
}

/// A check that the end of the work's time stopped, not its own limit, did not fail.
#[tokio::test]
async fn a_check_the_remaining_time_stopped_is_unknown_and_the_next_does_not_start() {
    let input = RuntimeInput {
        snapshot: Some(work(Stage::Change, &[]).snapshot),
        checks: Some(vec![hanging(), answer_check()]),
        remaining_ms: Some(REMAINING_MS),
        ..RuntimeInput::new(Kind::Check)
    };
    let clock = Clock::default();
    let harness = Setup { clock: Some(clock.clone()), ..Setup::default() }.build();
    harness.host.on_command(move |host, ctx, command, files| {
        // The check may take all that is left, which passes at once here.
        assert_eq!(command.timeout, Duration::from_millis(REMAINING_MS as u64));
        let clock = clock.clone();
        async move {
            let ended = host.run(&ctx, Command { timeout: Duration::from_millis(50), ..command }, files).await;
            clock.set(REMAINING_MS);
            ended
        }
    });
    let Ok(RoundResult::Check(result)) = harness.run(&Ctx::background(), &input).await else {
        panic!("the checks have a result")
    };
    assert_matches(
        &result.checks,
        json!([
            {"name": "hangs", "status": "unknown", "exitCode": null},
            {"name": "actual answer", "status": "unknown", "exitCode": null, "durationMs": 0},
        ]),
    );
    assert_eq!(harness.host.commands().len(), 1);
}

#[tokio::test]
async fn the_last_turn_s_result_is_kept_at_the_turn_limit() {
    for mut work in builds(&[answer_check()]) {
        work.run.execution.as_mut().unwrap().max_turns = 2;
        let scripted = Scripted::new(&work, ["first", "second", "after"].map(writes));
        let result = scripted.perform().await;
        assert_eq!((scripted.inputs().len(), scripted.harness.host.commands().len()), (2, 2));
        assert_eq!((result.interrupted, &result.usage), (None, &None));
        assert_matches(
            &result.candidate,
            json!({
                "changes": [{"path": "answer.txt", "content": "second"}],
                "checks": [{"status": "failed", "exitCode": 1}],
            }),
        );
    }
}

#[tokio::test]
async fn a_thread_s_totals_count_once_however_often_or_late_they_are_reported() {
    let turns = [
        Turn { usage: vec![(10, 3), (10, 3)], ..writes("wrong") },
        Turn { usage: vec![(40, 9), (40, 9), (25, 7)], ..writes("after") },
    ];
    let result = Scripted::new(&build(&[answer_check()]), turns).perform().await;
    let usage =
        json!({"inputTokens": 40, "outputTokens": 9, "totalTokens": 49, "turns": 2, "cachedInputTokens": 8});
    assert_eq!(plain(&result.usage), usage);
}

#[tokio::test]
async fn a_turn_that_asks_for_input_is_refused_and_ended_and_the_round_goes_on() {
    for (request, refused) in
        [(Request::UserInput, json!({"answers": {}})), (Request::Approval, json!({"decision": "cancel"}))]
    {
        let turn = Turn { request: Some(request), ..writes("after") };
        let scripted = Scripted::new(&with_workflow(build(&[answer_check()])), [turn]);
        let result = scripted.perform().await;
        assert_eq!(scripted.logged("response"), json!({"id": "server-1", "result": refused}));
        assert_eq!(scripted.received("turn/start").len(), 1);
        assert!(!scripted.received("turn/interrupt").is_empty());
        // The runner checked the workspace the turn left.
        assert_eq!(result.interrupted, None);
        assert_matches(
            &result.candidate,
            json!({
                "kind": "change", "summary": INPUT_REQUESTED_SUMMARY,
                "changes": [{"path": "answer.txt", "content": "after"}],
                "checks": [{"name": "actual answer", "status": "passed"}],
            }),
        );
    }
}

#[tokio::test]
async fn an_unsupported_tool_call_is_answered_with_a_failure_and_the_session_goes_on() {
    let turn = Turn { request: Some(Request::Tool), ..writes("after") };
    let scripted = Scripted::new(&build(&[answer_check()]), [turn]);
    let result = scripted.perform().await;
    assert_matches(
        &scripted.logged("response"),
        json!({"id": "server-1", "result": {"success": false, "contentItems": [{"type": "inputText"}]}}),
    );
    assert_eq!(result.interrupted, None);
    assert_matches(&result.candidate, json!({"summary": "Answer updated.", "checks": [{"status": "passed"}]}));
}

#[tokio::test]
async fn a_turn_the_conductor_judged_stalled_ends_as_a_stalled_round_of_the_modifying_process() {
    for work in builds(&[answer_check()]) {
        let turn = Turn { usage: vec![(10, 3)], stall: true, ..writes("partial") };
        let scripted = Scripted::new(&work, [turn]);
        let watch = &scripted.harness.watch;
        let order = async {
            let deadline = Instant::now() + Duration::from_secs(60);
            while watch.quiet() < Some(Duration::from_millis(600)) {
                assert!(Instant::now() < deadline, "the turn never went quiet");
                sleep(Duration::from_millis(20)).await;
            }
            assert!(watch.stall(Duration::from_millis(300)), "the stall order stopped nothing");
        };
        let (result, ()) = tokio::join!(scripted.perform(), order);
        assert_eq!(watch.quiet(), None, "a process still waits");
        // The tokens the stopped turn already used are reported, so the request's token count stays known.
        assert_matches(
            &result,
            json!({
                "stalled": true, "stalledProcess": "modifying",
                "candidate": {
                    "kind": "change", "changes": [{"path": "answer.txt", "content": "partial"}], "checks": [],
                },
                "usage": {"inputTokens": 10, "outputTokens": 3},
            }),
        );
        assert!(scripted.harness.host.commands().is_empty(), "a check ran");
    }
}

#[tokio::test]
async fn the_latest_rate_limits_codex_reported_are_recorded() {
    let limits = r#"{"limitId":"codex","primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1800000000},
        "secondary":null}"#;
    let turn = Turn { rate_limits: Some(jsjson::parse(limits).unwrap()), ..writes("after") };
    let result = Scripted::new(&build(&[answer_check()]), [turn]).perform().await;
    let limits = plain(&result.rate_limits);
    assert!(limits["observedAt"].as_i64() > Some(0), "{limits}");
    let window = json!({"name": "codex.primary", "usedPercent": 42, "windowMinutes": 300, "resetsAt": 1_800_000_000_000_i64});
    assert_eq!(limits["windows"], json!([window]));
}

/// A tree is read from `/proc`, which only Linux has.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_process_of_the_session_is_stopped_while_checks_run_and_ended_with_the_round() {
    // The check fails if anything writes to the workspace while it runs.
    let steady = check(
        "workspace is steady",
        r#"before=$(cat activity.log); sleep 0.2; [ "$(cat activity.log)" = "$before" ] && [ "$(cat answer.txt)" = after ]"#,
    );
    let mut turn = writes("after");
    turn.write.push(("activity.log".to_owned(), String::new()));
    let turn = Turn { background: Some("activity.log".to_owned()), ..turn };
    let scripted = Scripted::new(&build(&[steady]), [turn]);
    let result = scripted.perform().await;
    assert_matches(&result.candidate, json!({"checks": [{"name": "workspace is steady", "status": "passed"}]}));
    scripted.assert_gone("pid").await;
    scripted.assert_gone("background").await;
}

#[tokio::test]
async fn the_change_and_the_usage_are_kept_when_a_turn_s_check_rewrites_the_source() {
    for work in builds(&[check("rewrites the source", "printf mutated > answer.txt")]) {
        let scripted = Scripted::new(&work, [Turn { usage: vec![(10, 3)], ..writes("after") }]);
        assert_matches(
            &scripted.perform().await,
            json!({
                "interrupted": true,
                "candidate": {"changes": [{"path": "answer.txt", "content": "after"}], "checks": []},
                "usage": {"inputTokens": 10, "outputTokens": 3, "totalTokens": 13, "turns": 1},
            }),
        );
        assert_eq!(scripted.inputs().len(), 1);
    }
}

#[tokio::test]
async fn a_slow_start_may_take_longer_than_the_response_wait_that_bounds_later_requests() {
    // The handshake answers after 3 s while the pinned response wait is 2 s, as on a fresh session.
    let plan = Plan { initialize_delay_ms: 3_000, turns: vec![writes("after")], ..Plan::default() };
    let result = Scripted::of(&impatient_build(), plan).perform().await;
    assert_eq!(result.interrupted, None);
    assert_matches(&result.candidate, json!({"changes": [{"path": "answer.txt", "content": "after"}]}));
}

#[tokio::test]
async fn a_server_that_does_not_answer_within_the_response_wait_interrupts_the_round() {
    let plan = Plan { silent: true, turns: vec![Turn::default()], ..Plan::default() };
    let scripted = Scripted::of(&impatient_build(), plan);
    let result = scripted.perform().await;
    assert_matches(&result, json!({"interrupted": true, "candidate": {"kind": "change", "checks": []}}));
    let host = &scripted.harness.host;
    assert_eq!((host.codex_calls().len(), host.commands().len()), (0, 0));
    scripted.assert_gone("pid").await;
}

#[tokio::test]
async fn no_one_shot_invocation_takes_the_place_of_a_session_that_cannot_start() {
    let work = with_workflow(build(&[answer_check()]));
    let harness = Setup::default().build();
    harness.host.on_session(|_, _, _, _| async { Err(err!("the program does not start")) });
    let result = harness.perform(&work).await;
    assert_matches(&result, json!({"interrupted": true, "candidate": {"kind": "change", "checks": []}}));
    assert_eq!((harness.host.sessions().len(), harness.host.codex_calls().len()), (1, 0));
}
