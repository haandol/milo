//! Conversations with a process that stands in for the app-server.

use std::future::ready;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base::{Error, Result};
use cruntime::{
    ProbeFailureStage, RuntimeError, RuntimeWorkResultRateLimits, RuntimeWorkResultRateLimitsWindow,
    RuntimeWorkResultUsage,
};
use ctx::Ctx;
use futures::future::BoxFuture;
use jsjson::{Object, Value, arr, obj};
use rt_codex::appserver::{
    AfterTurn, Conversation, Opener, Options, STARTUP_TIMEOUT, Session, Turn, converse, probe_app_server,
};
use rt_process::watch::Watch;
use rt_process::{OnStdout, Pid, RuntimeFailure, start};
use rt_testkit::codex_app_server::{Plan, Request, Turn as Planned, change, log};
use rt_testkit::program;
use tokio::time::{Instant, sleep};

use crate::After;

const SECOND: Duration = Duration::from_secs(1);

/// A workspace and a scripted server.
struct Fixture {
    root: tempfile::TempDir,
    opened: Arc<AtomicUsize>,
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

/// Starts a program under the same process rules as the real server.
fn launch(ctx: &Ctx, name: &str, args: &[&str], dir: PathBuf, on_stdout: OnStdout) -> Result<Arc<dyn Session>> {
    let options = rt_process::Options {
        dir: Some(dir),
        timeout: 60 * SECOND,
        on_stdout: Some(on_stdout),
        discard_stderr: true,
        ..Default::default()
    };
    start(ctx, program(name), args, options).map(session)
}

impl Fixture {
    fn new(turns: impl IntoIterator<Item = Planned>) -> Fixture {
        Fixture::of(Plan { turns: turns.into_iter().collect(), ..Plan::default() })
    }

    fn of(plan: Plan) -> Fixture {
        let fixture = Fixture { root: tempfile::tempdir().unwrap(), opened: Arc::default() };
        std::fs::create_dir(fixture.workspace()).unwrap();
        let plan = Plan { log: fixture.log(), ..plan };
        std::fs::write(fixture.plan(), jsjson::encode(&plan).unwrap()).unwrap();
        fixture
    }

    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    fn plan(&self) -> PathBuf {
        self.root.path().join("plan.json")
    }

    fn log(&self) -> PathBuf {
        self.root.path().join("server.log")
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.workspace().join(name)).unwrap()
    }

    fn opener<'a>(&self) -> Opener<'a> {
        let (plan, workspace, opened) = (self.plan(), self.workspace(), self.opened.clone());
        Box::new(move |ctx, on_stdout| {
            Box::pin(async move {
                opened.fetch_add(1, Ordering::Relaxed);
                launch(&ctx, "codex-app-server", &[plan.to_str().unwrap()], workspace, on_stdout)
            })
        })
    }

    fn options<'a>(&self, after_turn: &'a mut dyn AfterTurn) -> Options<'a> {
        Options {
            open: self.opener(),
            prompt: "FIRST-PROMPT-MARKER".to_owned(),
            output_schema: Some(schema()),
            max_turns: 20,
            watch: Some(Watch::default()),
            read_timeout: 2 * SECOND,
            deadline: Instant::now() + 60 * SECOND,
            after_turn,
            on_usage: None,
            now: None,
        }
    }

    /// The parameters of each message of a method the server received.
    fn received(&self, method: &str) -> Vec<Value> {
        let messages = log(&self.log()).into_iter().filter_map(|mut entry| entry.delete("received"));
        messages
            .filter(|message| message.member("method").as_js().is_some_and(|name| name == method))
            .map(|message| message.member("params").clone())
            .collect()
    }

    /// The entry of the server's log with this key.
    fn logged(&self, key: &str) -> Value {
        log(&self.log()).into_iter().find_map(|mut entry| entry.delete(key)).expect("the server logged it")
    }

    fn pid(&self, key: &str) -> Pid {
        Pid::from_raw(self.logged(key).as_number().unwrap() as i32).unwrap()
    }

    fn turn_inputs(&self) -> Vec<String> {
        let input = |params: Value| params.member("input").as_array().unwrap()[0].member("text").clone();
        self.received("turn/start").into_iter().map(|params| input(params).as_js().unwrap().to_string()).collect()
    }
}

fn schema() -> Value {
    json(r#"{"type":"object","properties":{"kind":{"type":"string"}}}"#)
}

fn json(text: &str) -> Value {
    jsjson::parse(text).unwrap()
}

/// A turn that leaves this content in `answer.txt`.
fn writes(content: &str) -> Planned {
    Planned { write: vec![("answer.txt".to_owned(), content.to_owned())], ..Planned::default() }
}

fn answers(turn: Planned, summary: &str) -> Planned {
    Planned { answer: Some(obj! { "kind" => "change", "summary" => summary }.into()), ..turn }
}

/// The text of an answer with this summary.
fn answer(summary: &str) -> String {
    obj! { "kind" => "change", "summary" => summary }.to_json()
}

/// A session's usage after the stand-in's reports, which name a fifth of the input as cached input.
fn usage(input_tokens: i64, output_tokens: i64, turns: i64) -> Option<RuntimeWorkResultUsage> {
    Some(RuntimeWorkResultUsage {
        input_tokens,
        output_tokens,
        total_tokens: Some(input_tokens + output_tokens),
        turns: Some(turns),
        cached_input_tokens: Some(input_tokens / 5),
    })
}

async fn ended(pid: Pid) {
    let deadline = Instant::now() + 5 * SECOND;
    while rustix::process::test_kill_process(pid).is_ok() {
        assert!(Instant::now() < deadline, "process {pid:?} outlived the conversation");
        sleep(Duration::from_millis(10)).await;
    }
}

async fn conversation(options: Options<'_>) -> Conversation {
    let ctx = Ctx::background();
    // Boxed so, it is work a task may own.
    let work: BoxFuture<Result<Conversation>> = Box::pin(converse(&ctx, options));
    work.await.unwrap()
}

#[tokio::test]
async fn a_conversation_continues_the_same_thread_with_the_input_the_caller_answers() {
    let fixture = Fixture::new([
        Planned { usage: vec![(10, 3)], ..answers(writes("wrong"), "first") },
        Planned { usage: vec![(25, 7)], ..answers(writes("after"), "second") },
    ]);
    let (mut seen, mut left) = (Vec::new(), Vec::new());
    let mut after = After(|turn: Turn| {
        let next = (turn.number == 1).then(|| "CONTINUATION-MARKER".to_owned());
        seen.push(turn);
        // The checks see the tree the turn left.
        left.push(fixture.file("answer.txt"));
        ready(Ok(next))
    });
    let result = conversation(fixture.options(&mut after)).await;
    // One session, one thread, two turns; the callback ran once after each turn.
    assert_eq!(fixture.opened.load(Ordering::Relaxed), 1);
    let client = obj! { "name" => "milo-runner", "title" => Value::Null, "version" => "1" };
    let initialize = obj! { "capabilities" => obj! { "experimentalApi" => false }, "clientInfo" => client };
    assert_eq!(fixture.received("initialize"), [initialize.into()]);
    assert_eq!(fixture.received("initialized"), [Value::Undefined]);
    let thread = obj! { "cwd" => "/workspace", "ephemeral" => true, "approvalPolicy" => "never" };
    assert_eq!(fixture.received("thread/start"), [thread.into()]);
    let start = |text: &str| {
        let input = obj! { "type" => "text", "text" => text, "text_elements" => arr![] };
        Value::from(obj! { "threadId" => "thread-1", "input" => arr![input], "outputSchema" => schema() })
    };
    assert_eq!(fixture.received("turn/start"), [start("FIRST-PROMPT-MARKER"), start("CONTINUATION-MARKER")]);
    let turn = |number, text| Turn { number, text, last: false };
    assert_eq!(seen, [turn(1, answer("first")), turn(2, answer("second"))]);
    assert_eq!(left, ["wrong", "after"]);
    assert_eq!(result.usage, usage(25, 7, 2));
    assert_eq!((&result.text, result.turns), (&answer("second"), 2));
    assert!(result.reviewed && !result.input_requested);
    assert!(result.exit.code == Some(0) && result.exit.terminated, "{result:?}");
    assert!(!format!("{result:?}").contains("private-reasoning-marker"));
}

#[tokio::test]
async fn a_conversation_stops_at_the_turn_limit_and_keeps_the_last_turn_s_result() {
    let fixture = Fixture::new([
        answers(writes("first"), "first"),
        answers(writes("second"), "second"),
        answers(writes("after"), "after"),
    ]);
    let mut seen = Vec::new();
    let mut after = After(|turn| {
        seen.push(turn);
        ready(Ok(Some("again".to_owned())))
    });
    let result = conversation(Options { max_turns: 2, ..fixture.options(&mut after) }).await;
    assert_eq!(fixture.turn_inputs(), ["FIRST-PROMPT-MARKER", "again"]);
    let turn = |number, text, last| Turn { number, text, last };
    assert_eq!(seen, [turn(1, answer("first"), false), turn(2, answer("second"), true)]);
    assert_eq!((result.text, fixture.file("answer.txt")), (answer("second"), "second".to_owned()));
    assert_eq!(result.usage, None);
    assert!(result.exit.code == Some(0) && result.reviewed && result.turns == 2);
}

#[tokio::test]
async fn a_conversation_counts_absolute_totals_once_however_often_or_late_they_are_reported() {
    let fixture = Fixture::new([
        Planned { usage: vec![(10, 3), (10, 3)], ..writes("wrong") },
        Planned { usage: vec![(40, 9), (40, 9), (25, 7)], ..writes("after") },
    ]);
    let mut after = After(|turn: Turn| ready(Ok((turn.number == 1).then(|| "continue".to_owned()))));
    assert_eq!(conversation(fixture.options(&mut after)).await.usage, usage(40, 9, 2));
}

/// Answers nothing, and counts how often it was asked.
fn counting(calls: &AtomicUsize) -> impl AfterTurn {
    After(|_| {
        calls.fetch_add(1, Ordering::Relaxed);
        ready(Ok(None))
    })
}

#[tokio::test]
async fn an_input_request_is_refused_without_granting_it_and_ends_the_session() {
    let refused = |result: Object| Value::from(obj! { "id" => "server-1", "result" => result });
    for (request, response) in [
        (Request::UserInput, refused(obj! { "answers" => Object::new() })),
        (Request::Approval, refused(obj! { "decision" => "cancel" })),
    ] {
        let fixture = Fixture::new([Planned { request: Some(request), ..writes("after") }]);
        let calls = AtomicUsize::new(0);
        let result = conversation(fixture.options(&mut counting(&calls))).await;
        assert_eq!(fixture.logged("response"), response);
        let interrupt = obj! { "threadId" => "thread-1", "turnId" => "turn-1" };
        assert_eq!(fixture.received("turn/interrupt"), [interrupt.into()]);
        assert_eq!(fixture.turn_inputs().len(), 1);
        // The caller checks the workspace the turn left after the session ended; no check ran beside it.
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(result.input_requested && !result.reviewed, "{result:?}");
        assert!(result.exit.code == Some(0) && result.exit.terminated, "{result:?}");
        assert_eq!(fixture.file("answer.txt"), "after");
    }
}

#[tokio::test]
async fn an_unsupported_tool_call_is_answered_with_a_failure_and_the_session_continues() {
    let fixture = Fixture::new([Planned { request: Some(Request::Tool), ..writes("after") }]);
    let calls = AtomicUsize::new(0);
    let result = conversation(fixture.options(&mut counting(&calls))).await;
    let text = obj! { "text" => "This tool is not available in this session.", "type" => "inputText" };
    let failure = obj! { "contentItems" => arr![text], "success" => false };
    assert_eq!(fixture.logged("response"), obj! { "id" => "server-1", "result" => failure }.into());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(!result.input_requested && result.exit.code == Some(0), "{result:?}");
    assert_eq!(result.text, change().to_json());
}

#[tokio::test]
async fn a_turn_the_conductor_step_judged_stalled_is_stopped() {
    let fixture = Fixture::new([Planned { stall: true, ..writes("partial") }]);
    let calls = AtomicUsize::new(0);
    let watch = Watch::default();
    let mut after = counting(&calls);
    let options = Options { watch: Some(watch.clone()), ..fixture.options(&mut after) };
    let order = async {
        // The turn is never timed for a stall in the session: well past the stall time it still runs.
        let deadline = Instant::now() + 10 * SECOND;
        while watch.quiet() < Some(Duration::from_millis(600)) {
            assert!(Instant::now() < deadline, "the turn never went quiet");
            sleep(Duration::from_millis(20)).await;
        }
        assert!(watch.stall(Duration::from_millis(300)), "the stall order was refused");
    };
    let (result, ()) = tokio::join!(conversation(options), order);
    assert_eq!(watch.quiet(), None, "the stalled turn is still watched");
    assert!(result.exit.stalled && result.exit.terminated && result.exit.code != Some(0), "{result:?}");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.file("answer.txt"), "partial");
}

#[tokio::test]
async fn the_latest_rate_limits_codex_reported_are_recorded() {
    let limits = r#"{"limitId":"codex","primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1800000000},
        "secondary":null}"#;
    let fixture = Fixture::new([Planned { rate_limits: Some(json(limits)), ..writes("after") }]);
    let calls = AtomicUsize::new(0);
    let mut after = counting(&calls);
    let options = Options { now: Some(Box::new(|| 1_790_000_000_123)), ..fixture.options(&mut after) };
    let window = RuntimeWorkResultRateLimitsWindow {
        name: "codex.primary".to_owned(),
        used_percent: Some(42.0),
        window_minutes: Some(300),
        resets_at: Some(1_800_000_000_000),
    };
    let expected = RuntimeWorkResultRateLimits { observed_at: 1_790_000_000_123, windows: vec![window] };
    assert_eq!(conversation(options).await.rate_limits, Some(expected));
}

/// A tree is read from `/proc`, which only Linux has.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_process_of_the_session_is_stopped_while_checks_run_and_the_session_ended_after() {
    let mut turn = writes("after");
    turn.write.push(("activity.log".to_owned(), String::new()));
    let fixture = Fixture::new([Planned { background: Some("activity.log".to_owned()), ..turn }]);
    let steady = std::sync::atomic::AtomicBool::new(false);
    let mut after = After(|_| async {
        // The check fails if anything writes to the workspace while it runs.
        let before = fixture.file("activity.log");
        sleep(Duration::from_millis(200)).await;
        let same = fixture.file("activity.log") == before && fixture.file("answer.txt") == "after";
        steady.store(same, Ordering::Relaxed);
        Ok(None)
    });
    let result = conversation(fixture.options(&mut after)).await;
    assert!(steady.load(Ordering::Relaxed) && result.reviewed && result.exit.terminated, "{steady:?} {result:?}");
    ended(fixture.pid("pid")).await;
    ended(fixture.pid("background")).await;
}

#[tokio::test]
async fn the_whole_session_ends_with_the_conversation() {
    let fixture = Fixture::new([Planned { background: Some("activity.log".to_owned()), ..writes("after") }]);
    let calls = AtomicUsize::new(0);
    assert!(conversation(fixture.options(&mut counting(&calls))).await.exit.terminated);
    ended(fixture.pid("pid")).await;
    ended(fixture.pid("background")).await;
}

#[tokio::test]
async fn the_reported_usage_is_kept_when_the_check_after_a_turn_fails() {
    let fixture = Fixture::new([Planned { usage: vec![(10, 3)], ..writes("after") }]);
    let invalid = Error::from(RuntimeFailure(RuntimeError::InvalidInput));
    let mut after = After(|_| ready(Err(invalid.clone())));
    let reported = Arc::new(Mutex::new(Vec::new()));
    let reports = reported.clone();
    let on_usage = move |usage: Option<&RuntimeWorkResultUsage>| reports.lock().unwrap().push(usage.cloned());
    let options = Options { on_usage: Some(Box::new(on_usage)), ..fixture.options(&mut after) };
    let error = converse(&Ctx::background(), options).await.unwrap_err();
    assert!(error.same(&invalid), "{error:?}");
    assert_eq!(*reported.lock().unwrap(), [None, usage(10, 3, 1)]);
    assert_eq!(fixture.turn_inputs().len(), 1);
    assert_eq!(fixture.file("answer.txt"), "after");
}

#[tokio::test]
async fn a_slow_first_start_is_waited_for_beyond_the_response_wait() {
    // The handshake answers after 3 s while the response wait is 2 s, as on a fresh session; it may take 30.
    assert_eq!(STARTUP_TIMEOUT, 30 * SECOND);
    let fixture = Fixture::of(Plan { initialize_delay_ms: 3_000, turns: vec![writes("after")], ..Plan::default() });
    let calls = AtomicUsize::new(0);
    let result = conversation(fixture.options(&mut counting(&calls))).await;
    assert_eq!((result.exit.code, result.text), (Some(0), change().to_json()));
    assert_eq!(fixture.file("answer.txt"), "after");
}

#[tokio::test]
async fn a_conversation_fails_when_the_server_does_not_answer_within_the_response_wait() {
    let fixture = Fixture::of(Plan { silent: true, turns: vec![Planned::default()], ..Plan::default() });
    let calls = AtomicUsize::new(0);
    let mut after = counting(&calls);
    let error = converse(&Ctx::background(), fixture.options(&mut after)).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::ToolUnavailable));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    ended(fixture.pid("pid")).await;
}

#[tokio::test]
async fn the_opener_s_error_is_returned_when_the_server_cannot_start() {
    const REFUSED: RuntimeFailure = RuntimeFailure(RuntimeError::BudgetExhausted);
    fn refuse<'a>() -> Opener<'a> {
        Box::new(|_, _| Box::pin(ready(Err(REFUSED.into()))))
    }
    let fixture = Fixture::new([]);
    let calls = AtomicUsize::new(0);
    let mut after = counting(&calls);
    let options = Options { open: refuse(), ..fixture.options(&mut after) };
    assert!(converse(&Ctx::background(), options).await.unwrap_err().is(&REFUSED));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(probe_app_server(&Ctx::background(), refuse(), SECOND).await.unwrap_err().is(&REFUSED));
}

#[tokio::test]
async fn the_probe_proves_a_server_that_initializes_and_starts_a_thread() {
    let fixture = Fixture::new([Planned::default()]);
    let probe = probe_app_server(&Ctx::background(), fixture.opener(), 45 * SECOND).await.unwrap();
    assert!(probe.ready() && probe.failed.is_none() && probe.exit.terminated, "{probe:?}");
    assert_eq!(fixture.opened.load(Ordering::Relaxed), 1);
    let received = log(&fixture.log()).into_iter().filter_map(|mut entry| entry.delete("received"));
    let methods: Vec<_> = received.map(|message| message.member("method").as_js().unwrap().to_string()).collect();
    assert_eq!(methods, ["initialize", "initialized", "thread/start"]);
    let thread = obj! { "cwd" => "/workspace", "ephemeral" => true, "approvalPolicy" => "never" };
    assert_eq!(fixture.received("thread/start"), [thread.into()]);
}

#[tokio::test]
async fn the_probe_names_the_failed_step_and_how_the_server_ended_never_its_output() {
    // This server ends at once, printing a secret-looking line, before it answers the handshake.
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().to_owned();
    let open: Opener = Box::new(|ctx, on_stdout| {
        Box::pin(async move { launch(&ctx, "process-helper", &["secret-exit"], dir, on_stdout) })
    });
    let probe = probe_app_server(&Ctx::background(), open, 45 * SECOND).await.unwrap();
    assert_eq!(probe.failed, Some(ProbeFailureStage::AppServerInitialize));
    assert!(!probe.ready() && probe.exit.code == Some(3) && !probe.exit.timed_out, "{probe:?}");
    assert_eq!(probe.exit.stdout.clone() + &probe.exit.stderr, "");
}

#[tokio::test]
async fn no_turn_starts_past_the_deadline() {
    let fixture = Fixture::new([writes("after")]);
    // Long enough for the program to start and end its first turn also on a busy machine.
    let deadline = Instant::now() + 8 * SECOND;
    let mut after = After(|_| async {
        tokio::time::sleep_until(deadline + Duration::from_millis(50)).await;
        Ok(Some("again".to_owned()))
    });
    let result = conversation(Options { deadline, ..fixture.options(&mut after) }).await;
    // The session did not end on purpose: the next turn was due when the deadline passed.
    assert!(result.exit.timed_out && result.exit.code == Some(1) && !result.reviewed, "{result:?}");
    assert_eq!((result.turns, fixture.turn_inputs().len()), (1, 1));
}

#[tokio::test]
async fn cancellation_ends_a_turn_in_progress() {
    let fixture = Fixture::new([Planned { stall: true, ..Planned::default() }]);
    let (ctx, cancel) = Ctx::background().with_cancel();
    let calls = AtomicUsize::new(0);
    let watch = Watch::default();
    let mut after = counting(&calls);
    let options = Options { watch: Some(watch.clone()), ..fixture.options(&mut after) };
    let order = async {
        while watch.quiet() < Some(Duration::from_millis(200)) {
            sleep(Duration::from_millis(20)).await;
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(converse(&ctx, options), order);
    let exit = result.unwrap().exit;
    assert!(exit.aborted && !exit.stalled && exit.code != Some(0) && exit.terminated, "{exit:?}");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

/// A plan whose server leaves this request unanswered.
fn unanswered(method: &str) -> Fixture {
    let initialize_delay_ms = if method == "initialize" { 60_000 } else { 0 };
    let silent = method == "turn/start";
    Fixture::of(Plan { initialize_delay_ms, silent, turns: vec![Planned::default()], ..Plan::default() })
}

#[tokio::test]
async fn a_request_left_unanswered_by_a_cancellation_is_no_failure_of_the_server() {
    for method in ["initialize", "turn/start"] {
        let fixture = unanswered(method);
        let (ctx, cancel) = Ctx::background().with_cancel();
        let calls = AtomicUsize::new(0);
        let mut after = counting(&calls);
        let options = Options { read_timeout: 60 * SECOND, ..fixture.options(&mut after) };
        let order = async {
            while !fixture.log().exists() || fixture.received(method).is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
            cancel.cancel();
        };
        let (result, ()) = tokio::join!(converse(&ctx, options), order);
        let exit = result.expect(method).exit;
        assert!(exit.aborted && exit.terminated && exit.code != Some(0), "{method}: {exit:?}");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn a_request_left_unanswered_at_the_deadline_is_no_failure_of_the_server() {
    for method in ["initialize", "turn/start"] {
        let fixture = unanswered(method);
        let calls = AtomicUsize::new(0);
        let deadline = Instant::now() + SECOND;
        let result = conversation(Options { deadline, ..fixture.options(&mut counting(&calls)) }).await;
        assert!(result.exit.timed_out && result.exit.code != Some(0), "{method}: {result:?}");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn a_message_beyond_the_bound_ends_the_session() {
    let fixture = Fixture::new([Planned { flood: true, ..Planned::default() }]);
    let calls = AtomicUsize::new(0);
    let result = conversation(fixture.options(&mut counting(&calls))).await;
    assert!(result.exit.overflow && result.exit.code != Some(0) && result.turns == 1, "{result:?}");
}
