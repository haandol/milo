use cstore::{Limits, Profile, Run, RunKind, RunStatus, Usage};
use domain::{Code, DEFAULT_LIMITS, code_of};
use jsjson::{Object, Value, obj};
use rules::budget::*;

use crate::support::{cases, recorded};

/// A recorded run as the store's type; the recording leaves out the status, which no rule compared here reads.
fn run_of(value: &Value) -> Run {
    let run = value.as_object().expect("a run").clone().with("status", "running");
    jsjson::from_value(run.into()).expect("a run record")
}

fn now_of(recording: &Value) -> f64 {
    recording.member("now").as_number().expect("the recorded time")
}

#[test]
fn a_run_draws_on_its_own_allowance_or_its_requests_or_its_source_versions() {
    for case in cases(&recorded("budgets.json"), "budgets") {
        let budget = jsjson::encode(&run_budget(&run_of(case.member("run")))).expect("a budget is JSON");
        assert_eq!(budget, case.member("budget").to_json(), "{}", case.text("name"));
    }
}

/// Compares an answer with the recorded `{ value }` or `{ error }`.
#[track_caller]
fn assert_recorded(got: base::Result<Value>, recorded: &Value, case: &str) {
    match got {
        Ok(value) => assert_eq!(value.to_json(), recorded.member("value").to_json(), "{case}"),
        Err(error) => {
            assert_eq!(recorded.member("error").as_js(), Some(code_of(&error).as_str().as_ref()), "{case}")
        }
    }
}

#[test]
fn an_allowance_is_used_by_its_members_and_missing_usage_is_never_a_fresh_one() {
    let recording = recorded("budgets.json");
    let now = now_of(&recording);
    for case in cases(&recording, "usages") {
        let runs: Vec<Run> = case.array("runs").expect("runs").iter().map(run_of).collect();
        let (run, name) = (run_of(case.member("run")), case.text("name"));
        let used = used(&runs, &run, now)
            .map(|used| obj! { "activeMs" => used.active_ms, "rounds" => used.rounds }.into());
        assert_recorded(used, case.member("usage"), &name);
        assert_recorded(allowance_used_up(&runs, &run, now).map(Value::from), case.member("usedUp"), &name);
    }
}

#[test]
fn an_ending_execution_records_its_active_time_and_is_no_longer_active() {
    let recording = recorded("budgets.json");
    let now = now_of(&recording);
    for case in cases(&recording, "ended") {
        let (run, name) = (run_of(case.member("run")), case.text("name"));
        let ended = case.object("ended").expect("what ended");
        assert_eq!(ended_active_time(Object::new(), &run, now).to_json(), ended.to_json(), "{name}");
        assert_eq!(Some(ended_active_ms(&run, now)), ended.number("activeMs"), "{name}");
        let record = case.object("run").expect("a run").clone();
        assert_eq!(ended_active_time(record, &run, now).to_json(), case.member("record").to_json(), "{name}");
    }
}

#[test]
fn a_cancellation_keeps_the_first_requests_time_and_the_hold_only_while_every_stop_came_from_it() {
    let recording = recorded("budgets.json");
    let now = now_of(&recording);
    for case in cases(&recording, "cancellations") {
        let (run, name) = (run_of(case.member("run")), case.text("name"));
        for (hold, expected) in [(false, "plain"), (true, "hold")] {
            let written = cancellation_requested(Object::new(), &run, now, hold);
            assert_eq!(written.to_json(), case.member(expected).to_json(), "{name}: hold {hold}");
        }
        let record = case.object("run").expect("a run").clone();
        let written = cancellation_requested(record, &run, now, true);
        assert_eq!(written.to_json(), case.member("record").to_json(), "{name}");
    }
}

/// A completed change run of a request with the product's limits, whose model produced a result.
fn token_run(request: &str, usage: Option<Usage>) -> Run {
    Run {
        project_id: "p".to_owned(),
        request_id: Some(request.to_owned()),
        usage,
        model: Some("a-model".to_owned()),
        profile: Profile { limits: DEFAULT_LIMITS, ..Default::default() },
        ..Run::new(RunKind::Change, RunStatus::Completed)
    }
}

fn counted(input: f64, output: f64) -> Option<Usage> {
    Some(Usage { input_tokens: input, output_tokens: output, ..Default::default() })
}

fn reported(total: f64) -> Option<Usage> {
    Some(Usage { total_tokens: Some(total), ..Default::default() })
}

#[test]
fn the_runs_of_an_allowance_share_its_token_limit() {
    let analysis = token_run("r", Some(Usage { total_tokens: Some(30_000_000.0), ..counted(10.0, 5.0).unwrap() }));
    let change = token_run("r", counted(6_000_000.0, 4_000_000.0));
    let other = token_run("other", reported(39_000_000.0));
    let runs = [&analysis, &change, &other];
    assert_eq!(tokens(runs, &change), Some(40_000_000.0));
    assert!(tokens_reached(runs, &change) && !tokens_left(runs, &change), "the default limit has tokens left");
    assert!(tokens_left(runs, &other) && !tokens_reached(runs, &other), "another request shares the tokens");
    assert!(allowance_used_up(runs, &change, 0.0).expect("a countable allowance"));

    let limits = Limits { tokens: Some(40_000_001.0), ..DEFAULT_LIMITS };
    let raised = Run { profile: Profile { limits, ..Default::default() }, ..change.clone() };
    assert!(tokens_left([&analysis, &raised], &raised), "the allowance's own token limit is not the one judged");
}

#[test]
fn lost_usage_never_counts_as_none() {
    let lost = token_run("r", None);
    let fresh = Run { model: None, ..token_run("r", None) };
    assert_eq!(tokens([&fresh], &fresh), Some(0.0), "a run without a model result spent unknown tokens");
    let runs = [&lost, &fresh];
    assert_eq!(tokens(runs, &fresh), None);
    assert!(!tokens_left(runs, &fresh), "an allowance with lost usage has tokens left");
    assert!(!tokens_reached(runs, &fresh), "lost usage reached the limit");
    assert!(!allowance_used_up(runs, &fresh, 0.0).expect("a countable allowance"), "lost usage ended the work");
}

#[test]
fn an_unreadable_allowance_is_refused_as_exhausted() {
    let run = Run { rounds: 0.5, ..token_run("r", None) };
    let refused = allowance_used_up([&run], &run, 0.0).expect_err("fractional rounds were counted");
    assert_eq!(code_of(&refused), Code::BudgetExhausted);
}

#[test]
fn the_daily_window_counts_runs_in_flight_and_recently_changed() {
    const WINDOW: f64 = 86_400_000.0;
    const NOW: f64 = 10.0 * WINDOW;
    let at = |status, updated_at, usage| Run { status, updated_at, ..token_run("r", usage) };
    let runs = [
        at(RunStatus::Running, NOW - 5.0 * WINDOW, reported(100.0)),
        at(RunStatus::Completed, NOW - WINDOW, counted(10.0, 0.0)),
        at(RunStatus::Completed, NOW - WINDOW - 1.0, reported(1_000.0)),
        at(RunStatus::AwaitingUser, NOW - WINDOW - 1.0, reported(1_000.0)),
        at(RunStatus::Running, NOW, None),
    ];
    assert_eq!(window_tokens(&runs, NOW, WINDOW), 110.0);
}
