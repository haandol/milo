use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base::{Error, Result, err};
use cruntime::{
    CODEX_VERSION, DiscardHook, HookResult, HookResultHook, HookResultStatus, Kind, RuntimeError, RuntimeInput,
    RuntimeNStatus, RuntimeObservationPhase, RuntimeProbeReadiness, RuntimeReviewEvidenceSessionProfileStage,
    RuntimeWorkInput, RuntimeWorkInputProject, RuntimeWorkInputProjectStatus, RuntimeWorkInputRun, TOOL_VERSION,
};
use ctx::Ctx;
use jsjson::Object;
use rt_process::watch::Watch;
use rt_process::{Pid, RuntimeFailure, command_environment, group_exists};
use rt_task::{DiscardResult, Options, Outcome, ProcessTask, RoundHooks, Task, Timing};
use rt_testkit::launch_recorder::Recorder as LaunchRecorder;
use rt_testkit::worker_stand_in::{Plan, StandIn, Step};
use rustix::process::{Signal, kill_process};
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

use crate::{ready, work_result};

const SECOND: Duration = Duration::from_secs(1);
const MILLI: Duration = Duration::from_millis(1);
const GATEWAY: &str = "http://127.0.0.1:41234/v1";
const STARTED_AT: i64 = 1_700_000_000_123;
const CACHE: &str = "/sessions/workspace";

// What the stand-in for the worker says.

fn say(line: &str) -> Step {
    Step::Send(line.to_owned())
}

fn booted() -> Vec<Step> {
    vec![say(r#"{"type":"boot"}"#)]
}

fn says_ready() -> Step {
    Step::Send(format!(r#"{{"type":"ready","readiness":{}}}"#, ready()))
}

fn says_started() -> Step {
    Step::Send(format!(r#"{{"type":"started","at":{STARTED_AT}}}"#))
}

fn says_phase(phase: &str) -> Step {
    Step::Send(format!(r#"{{"type":"phase","phase":"{phase}"}}"#))
}

fn says_model(event: &str) -> Step {
    Step::Send(format!(r#"{{"type":"model","event":"{event}"}}"#))
}

fn completes(result: &str, error: &str, active_ms: i64) -> Step {
    Step::Send(format!(
        r#"{{"type":"completed","outcome":{{"result":{result},"error":{error},"terminated":true,"activeMs":{active_ms}}}}}"#
    ))
}

/// What a worker does that was asked to stop before it had a result.
fn gives_up() -> Vec<Step> {
    vec![completes("null", r#""cancelled""#, 0), Step::Exit(0)]
}

/// A worker that becomes ready, then does `run` and gives up when it is asked to stop.
fn working(run: Vec<Step>) -> Plan {
    Plan { start: booted(), launch: vec![says_ready()], run, cancel: gives_up(), ..Plan::default() }
}

/// A task whose worker is the stand-in with this plan, in a directory of its own.
struct Fixture {
    task: ProcessTask,
    worker: StandIn,
    directory: TempDir,
}

fn fixture(plan: Plan) -> Fixture {
    timed(plan, Timing::default())
}

fn timed(plan: Plan, timing: Timing) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let worker = StandIn::new(directory.path(), &plan);
    let options = Options {
        model: "fixture-model".to_owned(),
        worker: worker.command(),
        workspace_cache: Some(CACHE.into()),
        ..Options::default()
    };
    Fixture { task: ProcessTask::timed(options, timing), worker, directory }
}

impl Fixture {
    async fn run(&self, remaining_ms: f64) -> (Outcome, Arc<Recorder>) {
        let hooks = Arc::new(Recorder::default());
        (self.task.run(&Ctx::background(), input(remaining_ms), hooks.clone()).await, hooks)
    }

    fn kinds(&self) -> Vec<String> {
        self.worker.received().iter().map(|message| message.text("type")).collect()
    }

    fn launch(&self) -> Object {
        self.worker.received().swap_remove(0)
    }

    fn pid(&self) -> Pid {
        Pid::from_raw(self.worker.number("pid").expect("the worker ran")).unwrap()
    }
}

/// An input with this much time left.
fn input(remaining_ms: f64) -> RuntimeInput {
    RuntimeInput { remaining_ms: Some(remaining_ms), ..RuntimeInput::new(Kind::Check) }
}

/// An input of work with this much time left, which it states in its own input.
fn work(remaining_ms: f64) -> RuntimeInput {
    let project = RuntimeWorkInputProject::new(RuntimeWorkInputProjectStatus::ALL[0]);
    let run = RuntimeWorkInputRun::new(RuntimeReviewEvidenceSessionProfileStage::ALL[0], RuntimeNStatus::ALL[0]);
    let work = RuntimeWorkInput { remaining_ms, ..RuntimeWorkInput::new(project, run) };
    RuntimeInput { work: Some(work), ..RuntimeInput::new(Kind::Perform) }
}

/// What the hooks of a round were told.
#[derive(Default)]
struct Recorder {
    /// Fails the readiness hook instead of answering the gateway.
    refusal: Option<Error>,
    watch: Option<Watch>,
    ready: Mutex<Vec<RuntimeProbeReadiness>>,
    started: Mutex<Vec<i64>>,
    phases: Mutex<Vec<RuntimeObservationPhase>>,
}

#[async_trait]
impl RoundHooks for Recorder {
    async fn ready(&self, _ctx: &Ctx, readiness: RuntimeProbeReadiness) -> Result<String> {
        self.ready.lock().unwrap().push(readiness);
        self.refusal.clone().map_or(Ok(GATEWAY.to_owned()), Err)
    }

    fn started(&self, at: i64) {
        self.started.lock().unwrap().push(at);
    }

    fn phase(&self, phase: RuntimeObservationPhase) {
        self.phases.lock().unwrap().push(phase);
    }

    fn watch(&self) -> Option<&Watch> {
        self.watch.as_ref()
    }
}

async fn eventually(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + 10 * SECOND;
    while !condition() {
        assert!(Instant::now() < deadline, "the condition was not reached in time");
        sleep(Duration::from_millis(5)).await;
    }
}

#[track_caller]
fn assert_unproven(outcome: &Outcome) {
    let known = (&outcome.result, outcome.error, outcome.terminated);
    assert_eq!(known, (&None, Some(RuntimeError::OutcomeUnknown), false));
}

/// The round ended for certain, with this code.
#[track_caller]
fn assert_failed(outcome: &Outcome, code: RuntimeError) {
    assert_eq!((outcome.error, outcome.terminated), (Some(code), true), "{outcome:?}");
}

#[tokio::test]
async fn an_absent_isolation_fails_the_probe_and_the_round_before_a_model_gateway_is_asked_for() {
    let absent = || Plan {
        start: booted(),
        launch: vec![completes("null", r#""tool_unavailable""#, 0), Step::Exit(0)],
        ..Plan::default()
    };
    let probe = fixture(absent());
    let error = probe.task.probe(&Ctx::background()).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::ToolUnavailable));
    let launch = probe.launch();
    assert_eq!(launch.text("type"), "launch");
    assert!(launch.has("input") && launch.member("input").is_null(), "a probe's launch carries a null input");
    assert_eq!(launch.text("model"), "fixture-model");

    let (outcome, hooks) = fixture(absent()).run(5_000.0).await;
    assert_failed(&outcome, RuntimeError::ToolUnavailable);
    assert_eq!((outcome.result, outcome.active_ms), (None, 0));
    assert!(hooks.ready.lock().unwrap().is_empty() && hooks.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn work_runs_in_a_worker_and_answers_its_result_once_that_ended() {
    let done = completes(&work_result(""), "null", 20);
    let round = fixture(working(vec![says_started(), Step::Wait(20), done, Step::Exit(0)]));
    let hooks = Arc::new(Recorder::default());
    let outcome = round.task.run(&Ctx::background(), work(5_000.0), hooks.clone()).await;
    assert!(outcome.terminated && outcome.error.is_none() && outcome.active_ms >= 20, "{outcome:?}");
    let summary = outcome.result.unwrap().candidate.unwrap().summary;
    assert_eq!(summary.as_deref(), Some("Verified candidate."));
    assert_eq!(*hooks.started.lock().unwrap(), [STARTED_AT]);
    let readiness = hooks.ready.lock().unwrap();
    assert_eq!(readiness.len(), 1);
    assert_eq!(readiness[0].codex.as_deref(), Some(CODEX_VERSION));

    assert_eq!(round.kinds(), ["launch", "run"]);
    let launch = round.launch();
    assert_eq!(launch.object("input").unwrap().text("kind"), "perform");
    assert_eq!((launch.text("model").as_str(), launch.text("workspaceCache").as_str()), ("fixture-model", CACHE));
    assert!(!launch.has("discard"), "a round's launch names no removal");
    assert_eq!(round.worker.received()[1].text("baseUrl"), GATEWAY);
}

#[tokio::test]
async fn the_time_the_work_ran_is_at_least_what_the_worker_reported() {
    let done = completes(&work_result(""), "null", 40_000);
    let (outcome, _) = fixture(working(vec![says_started(), done, Step::Exit(0)])).run(5_000.0).await;
    assert_eq!(outcome.active_ms, 40_000);
}

/// The worker inherits no user, cloud, model, loader, proxy or credential variable and no open descriptor.
#[tokio::test]
async fn a_worker_starts_with_the_command_environment_and_its_channel_alone() {
    let directory = tempfile::tempdir().unwrap();
    let recorder = LaunchRecorder::new(directory.path());
    let worker = vec![recorder.launcher(), "an argument".to_owned()];
    let error =
        ProcessTask::new(Options { worker, ..Options::default() }).probe(&Ctx::background()).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::OutcomeUnknown));

    let [launch] = recorder.launches().try_into().expect("one worker is started");
    assert_eq!(launch.args, ["an argument"]);
    let mut environment = command_environment();
    environment.insert("NODE_CHANNEL_FD".to_owned(), "3".to_owned());
    environment.insert("NODE_CHANNEL_SERIALIZATION_MODE".to_owned(), "json".to_owned());
    assert_eq!(launch.env, environment);
    #[cfg(target_os = "linux")]
    {
        let [(number, target)] = launch.descriptors.try_into().expect("the channel is its only other descriptor");
        assert!(number == 3 && target.starts_with("socket:"), "{number} is {target}");
    }
}

#[tokio::test]
async fn a_step_is_reported_after_the_start_and_refused_before_it() {
    let done = || completes(&work_result(""), "null", 20);
    let run = vec![says_started(), says_phase("evaluating"), Step::Wait(50), done(), Step::Exit(0)];
    let (outcome, hooks) = fixture(working(run)).run(5_000.0).await;
    assert!(outcome.result.is_some() && outcome.error.is_none() && outcome.terminated, "{outcome:?}");
    assert_eq!(*hooks.phases.lock().unwrap(), [RuntimeObservationPhase::Evaluating]);

    // A violation of the protocol makes the worker's later result untrusted: it is never a success.
    let run = vec![
        says_phase("checking"),
        says_started(),
        says_phase("evaluating"),
        Step::Wait(50),
        done(),
        Step::Exit(0),
    ];
    let (outcome, hooks) = fixture(working(run)).run(5_000.0).await;
    assert_unproven(&outcome);
    assert!(hooks.phases.lock().unwrap().is_empty() && hooks.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_message_out_of_its_order_stops_the_round() {
    let incomplete = |from: &str, to: &str| {
        let readiness = ready().replacen(from, to, 1);
        Plan { launch: vec![say(&format!(r#"{{"type":"ready","readiness":{readiness}}}"#))], ..working(vec![]) }
    };
    let runs = |steps: Vec<Step>| working([vec![says_started()], steps].concat());
    let result = || completes(&work_result(""), "null", 0);
    // The result that was reported in order stands beside the code; the worker only has to end then.
    let reported = |step: Step| Plan { cancel: vec![Step::Exit(0)], ..runs(vec![result(), step]) };
    for (case, plan, has_result) in [
        ("no JSON", Plan { launch: vec![say("boom")], ..working(vec![]) }, false),
        ("a second boot", Plan { start: [booted(), booted()].concat(), launch: vec![], ..working(vec![]) }, false),
        ("a readiness before the boot", Plan { start: vec![says_ready()], ..working(vec![]) }, false),
        ("a second readiness", working(vec![says_ready()]), false),
        ("no runtime", incomplete("true", "false"), false),
        ("no codex", incomplete(&format!("{CODEX_VERSION:?}"), "null"), false),
        ("no adr-writer", incomplete(&format!(r#""adrWriter":"{TOOL_VERSION}""#), r#""adrWriter":"""#), false),
        ("a start before the run", Plan { launch: vec![says_started()], ..working(vec![]) }, false),
        ("a second start", runs(vec![says_started()]), false),
        ("a model process before the start", working(vec![says_model("waiting")]), false),
        ("a result before the start", working(vec![result()]), false),
        ("a second result", reported(result()), true),
        ("a step after the result", reported(says_phase("checking")), true),
        ("a model process after the result", reported(says_model("output")), true),
        ("a probe's answer", runs(vec![say(&format!(r#"{{"type":"probed","readiness":{}}}"#, ready()))]), false),
        ("a removal's answer", runs(vec![say(r#"{"type":"discarded","discarded":true,"hook":null}"#)]), false),
    ] {
        let round = fixture(plan);
        let (outcome, _) = round.run(60_000.0).await;
        assert_eq!((outcome.error, outcome.terminated), (Some(RuntimeError::InvalidInput), true), "{case}");
        assert_eq!(outcome.result.is_some(), has_result, "{case}");
        assert_eq!(round.kinds().last().map(String::as_str), Some("cancel"), "{case}");
    }
}

#[tokio::test]
async fn a_message_of_nodes_own_channel_changes_nothing() {
    let node = say(r#"{"cmd":"NODE_HANDLE_ACK"}"#);
    let run = vec![says_started(), node.clone(), completes(&work_result(""), "null", 0), node, Step::Exit(0)];
    let (outcome, _) = fixture(working(run)).run(5_000.0).await;
    assert!(outcome.result.is_some() && outcome.error.is_none() && outcome.terminated, "{outcome:?}");
}

#[tokio::test]
async fn the_workers_quiet_model_process_is_mirrored_and_stopped_only_once_it_is_that_quiet() {
    let clock = Arc::new(AtomicU64::new(0));
    let now = clock.clone();
    let watch = Watch::with_clock(move || Duration::from_secs(now.load(Ordering::Relaxed)));
    let stalled = work_result(r#","stalled":true,"stalledProcess":"modifying""#);
    let round = fixture(Plan {
        stall: vec![says_model("idle"), completes(&stalled, "null", 20), Step::Exit(0)],
        ..working(vec![says_started(), says_model("waiting")])
    });
    let hooks = Arc::new(Recorder { watch: Some(watch.clone()), ..Recorder::default() });
    let ctx = Ctx::background();
    let order = async {
        eventually(|| watch.quiet().is_some()).await;
        // Too soon: nothing reaches the worker, which keeps running.
        assert!(!watch.stall(60 * SECOND), "a stall order below the quiet time stopped the process");
        clock.store(60, Ordering::Relaxed);
        assert!(watch.stall(60 * SECOND), "a stall order at the quiet time did not reach the worker");
    };
    let (outcome, ()) = tokio::join!(round.task.run(&ctx, input(60_000.0), hooks), order);
    assert!(outcome.error.is_none() && outcome.terminated, "{outcome:?}");
    assert_eq!(outcome.result.unwrap().stalled, Some(true));
    assert_eq!(watch.quiet(), None, "the mirrored wait outlived the worker's");
    assert_eq!(round.kinds(), ["launch", "run", "stall"]);
    assert_eq!(round.worker.received()[2].number("quietMs"), Some(60_000.0));
}

#[tokio::test]
async fn a_mirrored_wait_ends_with_its_round() {
    let watch = Watch::default();
    let round = fixture(working(vec![says_started(), says_model("waiting"), says_model("output"), Step::Exit(1)]));
    let hooks = Arc::new(Recorder { watch: Some(watch.clone()), ..Recorder::default() });
    assert_unproven(&round.task.run(&Ctx::background(), input(5_000.0), hooks).await);
    assert_eq!(watch.quiet(), None);
}

#[tokio::test]
async fn a_result_without_a_normal_exit_is_unknown_rather_than_a_confirmed_end() {
    let result = |active_ms| completes(&work_result(""), "null", active_ms);
    let unstarted = Plan { launch: vec![result(0), Step::Exit(2)], ..working(vec![]) };
    assert_unproven(&fixture(unstarted).run(5_000.0).await.0);
    let (outcome, _) = fixture(working(vec![says_started(), result(7_000), Step::Exit(2)])).run(5_000.0).await;
    assert_unproven(&outcome);
    assert_eq!(outcome.active_ms, 7_000, "the time the work ran counts whatever its outcome");
    // The end of the channel without a result is no better.
    assert_unproven(&fixture(working(vec![says_started(), Step::Exit(0)])).run(5_000.0).await.0);
}

#[tokio::test]
async fn an_outcome_the_worker_does_not_call_terminated_is_unknown() {
    let run = say(r#"{"type":"completed","outcome":{"result":null,"error":null,"terminated":false,"activeMs":0}}"#);
    let (outcome, _) = fixture(working(vec![says_started(), run, Step::Exit(0)])).run(5_000.0).await;
    assert_unproven(&outcome);
}

#[tokio::test]
async fn the_deadline_runs_from_the_actual_start_and_keeps_the_interrupted_output() {
    let interrupted = completes(&work_result(r#","interrupted":true"#), r#""cancelled""#, 50);
    let round = fixture(Plan { cancel: vec![interrupted, Step::Exit(0)], ..working(vec![says_started()]) });
    let (outcome, _) = round.run(50.0).await;
    assert_failed(&outcome, RuntimeError::BudgetExhausted);
    assert!(outcome.active_ms >= 50, "{outcome:?}");
    assert_eq!(outcome.result.unwrap().interrupted, Some(true));
    assert_eq!(round.kinds(), ["launch", "run", "cancel"]);
}

/// The contract allows far less, and a longer time is none that is over.
#[tokio::test]
async fn an_input_with_more_time_than_a_timer_holds_runs() {
    for remaining_ms in [2_147_483_648.0, f64::INFINITY] {
        let run = vec![says_started(), Step::Wait(20), completes(&work_result(""), "null", 20), Step::Exit(0)];
        let (outcome, _) = fixture(working(run)).run(remaining_ms).await;
        assert_eq!((outcome.error, outcome.terminated), (None, true), "{remaining_ms}");
    }
}

#[tokio::test]
async fn an_input_without_time_left_stops_at_its_start() {
    for remaining_ms in [0.0, -5.0, f64::NAN] {
        let (outcome, _) = fixture(working(vec![says_started()])).run(remaining_ms).await;
        assert_failed(&outcome, RuntimeError::BudgetExhausted);
    }
    // Only its own input tells how much time work has.
    let without = RuntimeInput { remaining_ms: Some(60_000.0), ..RuntimeInput::new(Kind::Perform) };
    let less = RuntimeInput { remaining_ms: Some(60_000.0), ..work(0.0) };
    for input in [without, less] {
        let round = fixture(working(vec![says_started()]));
        let outcome = round.task.run(&Ctx::background(), input, Arc::<Recorder>::default()).await;
        assert_failed(&outcome, RuntimeError::BudgetExhausted);
    }
}

#[tokio::test]
async fn a_worker_that_never_starts_its_work_is_unavailable() {
    let timing = Timing { startup: 50 * MILLI, ..Timing::default() };
    let silent = timed(Plan { launch: vec![], ..working(vec![]) }, timing);
    let (outcome, _) = silent.run(60_000.0).await;
    assert_failed(&outcome, RuntimeError::ToolUnavailable);
}

/// A worker that closed its channel is not waited for until it should have started.
#[tokio::test]
async fn an_order_that_cannot_reach_its_worker_stops_the_round() {
    let end = vec![Step::Wait(3_600_000)];
    let boot = Plan { start: [booted(), vec![Step::Disconnect]].concat(), end: end.clone(), ..Plan::default() };
    let run = Plan { launch: vec![says_ready(), Step::Disconnect], end, ..working(vec![]) };
    for plan in [boot, run] {
        let round = timed(plan, Timing { force_after: 100 * MILLI, ..Timing::default() });
        let begun = Instant::now();
        let (outcome, hooks) = round.run(60_000.0).await;
        assert_unproven(&outcome);
        assert!(begun.elapsed() < Timing::default().termination, "it took {:?}", begun.elapsed());
        assert!(hooks.started.lock().unwrap().is_empty());
        assert!(!group_exists(round.pid()));
    }
}

#[tokio::test]
async fn a_failed_readiness_hook_stops_the_round_with_its_code() {
    let coded = Error::from(RuntimeFailure(RuntimeError::NotReady)).context("the gateway");
    for (refusal, code) in [(coded, RuntimeError::NotReady), (err!("no key"), RuntimeError::ToolUnavailable)] {
        let round = fixture(working(vec![]));
        let hooks = Arc::new(Recorder { refusal: Some(refusal), ..Recorder::default() });
        let outcome = round.task.run(&Ctx::background(), input(60_000.0), hooks).await;
        assert_failed(&outcome, code);
        assert_eq!(round.kinds(), ["launch", "cancel"]);
    }
}

#[tokio::test]
async fn a_cancelled_round_asks_its_worker_to_stop_and_keeps_what_it_had() {
    let interrupted = completes(&work_result(r#","interrupted":true"#), "null", 0);
    let round = fixture(Plan { cancel: vec![interrupted, Step::Exit(0)], ..working(vec![says_started()]) });
    let (ctx, cancel) = Ctx::background().with_cancel();
    let hooks = Arc::new(Recorder::default());
    let stop = async {
        eventually(|| !hooks.started.lock().unwrap().is_empty()).await;
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(round.task.run(&ctx, input(60_000.0), hooks.clone()), stop);
    assert_failed(&outcome, RuntimeError::Cancelled);
    assert_eq!(outcome.result.unwrap().interrupted, Some(true));
    assert_eq!(round.kinds(), ["launch", "run", "cancel"]);
}

#[tokio::test]
async fn a_worker_that_ignores_its_cancellation_is_killed_and_its_round_unknown() {
    let hour = Step::Wait(3_600_000);
    let ignoring = Plan { cancel: vec![], end: vec![hour], ..working(vec![says_started()]) };
    let round = timed(ignoring, Timing { force_after: 100 * MILLI, ..Timing::default() });
    let (ctx, cancel) = Ctx::background().with_cancel();
    let hooks = Arc::new(Recorder::default());
    let stop = async {
        eventually(|| !hooks.started.lock().unwrap().is_empty()).await;
        cancel.cancel();
        Instant::now()
    };
    let (outcome, stopped) = tokio::join!(round.task.run(&ctx, input(60_000.0), hooks.clone()), stop);
    assert_unproven(&outcome);
    // It settled with the end of the killed worker, not with the end of its grace.
    assert!(stopped.elapsed() < Timing::default().termination);
    assert_eq!(round.kinds(), ["launch", "run", "cancel"]);
    assert!(!group_exists(round.pid()));
}

/// The worker's own exit is no proof: its channel is still open, so something it started may still run.
#[tokio::test]
async fn a_channel_that_outlives_its_worker_leaves_the_round_unknown_at_the_end_of_its_grace() {
    let run = vec![says_started(), Step::Apart, completes(&work_result(""), "null", 0), Step::Exit(0)];
    let timing = Timing { force_after: 200 * MILLI, termination: 400 * MILLI, ..Timing::default() };
    let round = timed(working(run), timing);
    let (outcome, _) = round.run(100.0).await;
    let apart = Pid::from_raw(round.worker.number("apart").unwrap()).unwrap();
    kill_process(apart, Signal::KILL).unwrap();
    assert_unproven(&outcome);
}

#[tokio::test]
async fn what_a_worker_left_in_its_group_is_gone_before_its_round_settles() {
    let plan = |file: &TempDir| {
        let left = Step::Background(file.path().join("left"));
        working(vec![says_started(), left, completes(&work_result(""), "null", 0), Step::Exit(0)])
    };
    let file = tempfile::tempdir().unwrap();
    let round = fixture(plan(&file));
    let (outcome, _) = round.run(60_000.0).await;
    assert!(outcome.terminated && outcome.error.is_none() && outcome.result.is_some(), "{outcome:?}");
    assert!(round.worker.number("background").is_some());
    assert!(!group_exists(round.pid()));
}

#[tokio::test]
async fn a_round_goes_on_to_its_end_when_nobody_waits_for_it_any_more() {
    let done = completes(&work_result(""), "null", 0);
    let run = vec![says_started(), Step::Wait(100), says_phase("checking"), done, Step::Exit(0)];
    let round = fixture(working(run));
    let hooks = Arc::new(Recorder::default());
    let ctx = Ctx::background();
    tokio::select! {
        _ = round.task.run(&ctx, input(60_000.0), hooks.clone()) => panic!("the round ended first"),
        () = eventually(|| !hooks.started.lock().unwrap().is_empty()) => {}
    }
    eventually(|| !hooks.phases.lock().unwrap().is_empty() && !group_exists(round.pid())).await;
    assert_eq!(round.kinds(), ["launch", "run"]);
}

/// Hooks that panic once the work started.
struct Panicking;

#[async_trait]
impl RoundHooks for Panicking {
    async fn ready(&self, _ctx: &Ctx, _readiness: RuntimeProbeReadiness) -> Result<String> {
        Ok(GATEWAY.to_owned())
    }

    fn started(&self, _at: i64) {
        panic!("the hook failed");
    }
}

#[tokio::test]
async fn no_worker_goes_on_without_its_round() {
    let round = fixture(Plan { cancel: vec![], ..working(vec![says_started()]) });
    let (task, worker) = (round.task, round.worker);
    let run = async move { task.run(&Ctx::background(), input(60_000.0), Arc::new(Panicking)).await };
    assert!(tokio::spawn(run).await.unwrap_err().is_panic());
    let pid = Pid::from_raw(worker.number("pid").unwrap()).unwrap();
    eventually(|| !group_exists(pid)).await;
}

#[tokio::test]
async fn a_probe_answers_the_workers_readiness_without_starting_work() {
    let probed = say(&format!(r#"{{"type":"probed","readiness":{}}}"#, ready()));
    let probe = fixture(Plan { start: booted(), launch: vec![probed.clone(), Step::Exit(0)], ..Plan::default() });
    let readiness = probe.task.probe(&Ctx::background()).await.unwrap();
    assert!(readiness.runtime && !readiness.model_configured);
    assert_eq!(readiness.codex.as_deref(), Some(CODEX_VERSION));
    assert_eq!(readiness.adr_writer.as_deref(), Some(TOOL_VERSION));
    assert_eq!(probe.kinds(), ["launch"]);

    let failed = fixture(Plan { start: booted(), launch: vec![probed, Step::Exit(1)], ..Plan::default() });
    let error = failed.task.probe(&Ctx::background()).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::OutcomeUnknown));

    // A probe has no work, so a readiness for it is no answer.
    let ready = Plan { launch: vec![says_ready()], ..working(vec![]) };
    let error = fixture(ready).task.probe(&Ctx::background()).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::InvalidInput));
}

#[tokio::test]
async fn a_probes_answer_out_of_its_order_is_no_readiness() {
    let probed = || say(&format!(r#"{{"type":"probed","readiness":{}}}"#, ready()));
    let failed = completes("null", r#""tool_unavailable""#, 0);
    let answers = |launch: Vec<Step>| Plan { launch, cancel: vec![Step::Exit(0)], ..working(vec![]) };
    for (case, plan) in [
        ("before the boot", Plan { start: [vec![probed()], booted()].concat(), ..working(vec![]) }),
        ("after an outcome", answers(vec![failed, probed()])),
        ("a second one", answers(vec![probed(), probed()])),
    ] {
        let error = fixture(plan).task.probe(&Ctx::background()).await.unwrap_err();
        assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::InvalidInput), "{case}");
    }
}

#[tokio::test]
async fn an_already_cancelled_round_is_refused_without_a_worker() {
    let round = fixture(working(vec![]));
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let outcome = round.task.run(&ctx, input(5_000.0), Arc::<Recorder>::default()).await;
    assert_failed(&outcome, RuntimeError::Cancelled);
    assert_eq!(outcome.result, None);
    assert!(round.worker.log().is_empty(), "a worker ran");
}

#[tokio::test]
async fn a_worker_that_cannot_start_is_unavailable_and_a_removal_by_it_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing-worker").to_str().unwrap().to_owned();
    for worker in [vec![missing], vec![]] {
        let task = ProcessTask::new(Options { worker, workspace_cache: Some(CACHE.into()), ..Options::default() });
        let ctx = Ctx::background();
        let outcome = task.run(&ctx, input(5_000.0), Arc::<Recorder>::default()).await;
        assert_failed(&outcome, RuntimeError::ToolUnavailable);
        assert_eq!(outcome.result, None);
        let error = task.discard(&ctx, None).await.unwrap_err();
        assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::OutcomeUnknown));
    }
}

fn removal(exit: i32) -> Plan {
    let discarded = r#"{"type":"discarded","discarded":true,"hook":{"hook":"beforeRemove","status":"passed","durationMs":3,"output":"stopped"}}"#;
    Plan { start: booted(), launch: vec![say(discarded), Step::Exit(exit)], ..Plan::default() }
}

fn hook() -> DiscardHook {
    DiscardHook { script: "docker compose down".to_owned(), timeout_ms: 30_000, tools: None }
}

#[tokio::test]
async fn a_cached_workspace_is_removed_in_a_worker_with_its_hook() {
    let ctx = Ctx::background();
    let removed = fixture(removal(0));
    let expected = HookResult {
        duration_ms: 3,
        output: "stopped".to_owned(),
        ..HookResult::new(HookResultHook::BeforeRemove, HookResultStatus::Passed)
    };
    let result = removed.task.discard(&ctx, Some(hook())).await.unwrap();
    assert_eq!(result, DiscardResult { discarded: true, hook: Some(expected) });
    let launch = removed.launch();
    assert!(launch.has("input") && launch.member("input").is_null());
    assert_eq!(launch.text("workspaceCache"), CACHE);
    let sent = launch.object("discard").unwrap();
    assert_eq!((sent.text("script").as_str(), sent.number("timeoutMs")), ("docker compose down", Some(30_000.0)));

    // Without a hook the removal still names one, as null.
    let removed = fixture(removal(0));
    removed.task.discard(&ctx, None).await.unwrap();
    let launch = removed.launch();
    assert!(launch.has("discard") && launch.member("discard").is_null());
}

#[tokio::test]
async fn without_session_storage_there_is_nothing_to_remove_and_no_worker() {
    let Fixture { worker, directory: _directory, .. } = fixture(removal(0));
    let task = ProcessTask::new(Options { worker: worker.command(), ..Options::default() });
    let result = task.discard(&Ctx::background(), Some(hook())).await.unwrap();
    assert_eq!(result, DiscardResult::default());
    assert!(worker.log().is_empty(), "a worker ran");
}

#[tokio::test]
async fn a_removal_holds_only_once_its_worker_ended_normally() {
    let said = |line: &str| Plan { launch: vec![say(line), Step::Exit(0)], ..removal(0) };
    let answer = || removal(0).launch.swap_remove(0);
    let twice = Plan { launch: vec![answer(), answer(), Step::Exit(0)], ..removal(0) };
    let early = Plan { start: [vec![answer()], booted()].concat(), launch: vec![Step::Exit(0)], ..removal(0) };
    for (case, plan) in [
        ("another exit code", removal(3)),
        ("no answer", Plan { launch: vec![Step::Exit(0)], ..removal(0) }),
        ("no message", said("boom")),
        ("a round's readiness", Plan { launch: vec![says_ready()], ..removal(0) }),
        ("a second answer", twice),
        ("a second boot", Plan { start: [booted(), booted()].concat(), ..removal(0) }),
        ("an answer before the boot", early),
    ] {
        let removed = fixture(plan);
        let error = removed.task.discard(&Ctx::background(), Some(hook())).await.unwrap_err();
        assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::OutcomeUnknown), "{case}");
        eventually(|| !group_exists(removed.pid())).await;
    }
}

#[tokio::test]
async fn a_removal_ends_with_its_time_or_its_caller_and_leaves_no_worker() {
    let idle = || Plan { launch: vec![], end: vec![Step::Wait(3_600_000)], ..removal(0) };
    let timing = Timing { discard_probe: 200 * MILLI, termination: Duration::ZERO, ..Timing::default() };
    let late = timed(idle(), timing);
    let error = late.task.discard(&Ctx::background(), None).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::OutcomeUnknown));
    // It may be killed before it even logged its number.
    let running = || late.worker.number("pid").and_then(Pid::from_raw).is_some_and(group_exists);
    eventually(|| !running()).await;

    let removed = fixture(idle());
    let (ctx, cancel) = Ctx::background().with_cancel();
    let stop = async {
        eventually(|| removed.kinds() == ["launch"]).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(removed.task.discard(&ctx, None), stop);
    assert_eq!(RuntimeFailure::code_of(&result.unwrap_err()), Some(RuntimeError::OutcomeUnknown));
    eventually(|| !group_exists(removed.pid())).await;

    // A caller that ended before starts no worker.
    let removed = fixture(removal(0));
    let error = removed.task.discard(&ctx, Some(hook())).await.unwrap_err();
    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::Cancelled));
    assert!(removed.worker.log().is_empty(), "a worker ran");
}

#[test]
fn a_removals_time_covers_its_probe_tools_hook_and_termination() {
    let limit = |hook: Option<&DiscardHook>| Timing::default().discard(hook).as_secs();
    assert_eq!(limit(None), 90);
    assert_eq!(limit(Some(&hook())), 120);
    assert_eq!(limit(Some(&DiscardHook { tools: Some(Default::default()), ..hook() })), 150);
}

/// The times of the contract: a stopped worker has 20 seconds before it is killed and 30 before its round settles.
#[test]
fn a_worker_has_the_contracts_times() {
    let timing = Timing::default();
    let times = [timing.startup, timing.force_after, timing.termination, timing.discard_probe];
    assert_eq!(times.map(|time| time.as_secs()), [60, 20, 30, 60]);
}
