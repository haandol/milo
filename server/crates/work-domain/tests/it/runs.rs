use std::cell::RefCell;

use cstore::{
    FileChange, Nullable, RateLimitSnapshot, Record, Run, RunBenchmark, RunBenchmarkArm, RunCheckpoint,
    RunImprovement, RunKind, RunStatus, TicketSnapshot, Usage,
};
use jsjson::{Value, obj};
use rules::budget::total_tokens;
use work_domain::runs::*;
use workscope::baseline::reviewed_document;

use crate::support::{cases, content, content_of, decode, recorded, text};

fn recording() -> Value {
    recorded("typescript-runs.json")
}

fn change_run() -> Run {
    Run::new(RunKind::Change, RunStatus::Queued)
}

/// A recorded run as the store's type; the recording leaves out what the rule does not read.
fn run_of(value: &Value) -> Run {
    decode(&value.as_object().expect("a run").clone().with("kind", "change").with("status", "queued").into())
}

#[test]
fn a_round_adds_the_usage_it_reported() {
    for case in cases(&recording(), "usage") {
        let reported: Option<Usage> = decode(case.member("reported"));
        let added = added_usage(&run_of(case.member("run")), reported.as_ref());
        assert_eq!(content_of(&added), content(case.member("added")), "{}", case.to_json());
    }
    for case in cases(&recording(), "totals") {
        let usage: Usage = decode(case.member("usage"));
        assert_eq!(Some(total_tokens(&usage)), case.number("total"), "{}", case.to_json());
    }
}

/// Cached input is a part of the input: rounds add it once any reported it, a round's report of more cached than input
/// counts none, and the run's cached input never exceeds its input.
#[test]
fn a_runs_cached_input_stays_within_its_input() {
    let used = |input, output, cached| Usage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
        ..Default::default()
    };
    let after = |usage: &Usage| Run { model: Some("model".to_owned()), usage: Some(usage.clone()), ..change_run() };

    let first = added_usage(&change_run(), Some(&used(100.0, 5.0, Some(40.0)))).expect("a first usage");
    assert_eq!(first.cached_input_tokens, Some(40.0));
    // A round without a cached report adds none of it.
    let second = added_usage(&after(&first), Some(&used(50.0, 5.0, None))).expect("an added usage");
    assert_eq!((second.input_tokens, second.cached_input_tokens), (150.0, Some(40.0)));
    // More cached than input, or a cached count that is no count, is not counted as cached.
    for cached in [51.0, -1.0, 1.5] {
        let added = added_usage(&after(&second), Some(&used(50.0, 1.0, Some(cached)))).expect("an added usage");
        assert_eq!((added.input_tokens, added.cached_input_tokens), (200.0, Some(40.0)), "cached {cached}");
    }
    // Without any cached report the run records none.
    let unreported = added_usage(&change_run(), Some(&used(1.0, 1.0, None))).expect("a first usage");
    assert_eq!(unreported.cached_input_tokens, None);
}

#[test]
fn the_newer_readable_rate_limits_are_the_runs() {
    for case in cases(&recording(), "rates") {
        let current: Option<RateLimitSnapshot> = decode(case.member("run"));
        let run = Run { rate_limits: Nullable::or_null(current.clone()), ..change_run() };
        let reported: Option<RateLimitSnapshot> = decode(case.member("value"));
        let latest = reported.filter(|reported| replaces_rate_limits(&run, reported)).or(current);
        assert_eq!(content_of(&latest), content(case.member("latest")), "{}", case.to_json());
    }
}

#[test]
fn a_round_states_where_it_started_what_it_changed_and_where_the_next_starts() {
    for case in cases(&recording(), "progress") {
        let checkpoint: Option<RunCheckpoint> = decode(case.member("checkpoint"));
        let changes: Vec<FileChange> = decode(case.member("changes"));
        let (round, advances) = (case.number("round").unwrap(), case.bool("advances").unwrap());
        let progress = round_progress(checkpoint.as_ref(), &changes, round, advances);
        let answer = obj! {
            "start" => jsjson::to_value(&progress.start).unwrap(),
            "roundPaths" => progress.round_paths,
            "checkpoint" => jsjson::to_value(&progress.checkpoint).unwrap(),
        };
        assert_eq!(content(&answer.into()), content(case.member("progress")), "{}", case.to_json());
    }
}

#[test]
fn a_candidates_judgment_gives_the_recorded_reasons_and_questions() {
    let recording = recording();
    assert_eq!(recording.member("repeatedFailureReason").as_js().unwrap(), &repeated_failure_reason());
    for case in cases(&recording, "questions") {
        let question = other_repository_question(case.string("repository").unwrap());
        assert_eq!(case.string("question"), Some(&*question), "{}", case.to_json());
    }
}

#[test]
fn only_harness_files_may_be_proposed() {
    for case in cases(&recording(), "harnessPaths") {
        let path = text(case.member("path"));
        assert_eq!(Some(is_harness_path(&path)), case.bool("harness"), "{path:?}");
    }
    for path in ["docs/adr/a\u{2028}b", "docs/adr/a\u{2029}b"] {
        assert!(!is_harness_path(path), "{path:?} matches across a line break");
    }
}

/// Every file a baseline candidate may propose is one the administrator reviews in the baseline, so no proposed harness
/// change goes unreviewed.
#[test]
fn every_harness_path_is_a_reviewed_document() {
    let proposed = [
        "docs/development.md",
        ".codex/config.toml",
        "docs/adr/0001-store.md",
        "docs/adr/.mapping.json",
        "docs/adr/billing/0002-invoices.md",
        "docs/adr/",
    ];
    for path in proposed.into_iter().chain(HARNESS_FILES) {
        assert!(is_harness_path(path), "{path:?} is no harness path");
        assert!(reviewed_document(path), "harness path {path:?} is no reviewed document");
    }
    for path in ["src/main.go", "README.md", ".github/workflows/ci.yml", "docs/adr/a\nb"] {
        assert!(!is_harness_path(path), "{path:?} is a harness path");
    }
}

#[test]
fn a_run_keeps_its_latest_accepted_executions() {
    for case in cases(&recording(), "consumed") {
        let ids: Option<Vec<String>> = decode(case.member("ids"));
        let work_id = case.string("workId").map(|id| id.to_string()).unwrap_or_default();
        let kept = consumed(ids.as_deref().unwrap_or_default(), &work_id);
        let answer = obj! { "phaseWorkIds" => Value::or_undefined(kept) };
        assert_eq!(answer.to_json(), case.member("consumed").to_json(), "{}", case.to_json());
    }
}

fn queued_run(id: &str) -> Run {
    Run { id: id.to_owned(), request_id: Some(format!("request-{id}")), ..change_run() }
}

fn queued_ticket(priority: f64, created_at: f64, identifier: &str) -> TicketSnapshot {
    TicketSnapshot {
        priority: Some(priority),
        created_at: Some(created_at),
        identifier: Some(identifier.to_owned()),
        ..Default::default()
    }
}

/// The ids of the runs in the order the claim starts them.
fn claimed(work: &[(Run, Option<TicketSnapshot>)]) -> Vec<&str> {
    let mut queue: Vec<QueuedWork> =
        work.iter().map(|(run, ticket)| QueuedWork { run, ticket: ticket.as_ref() }).collect();
    queue.sort_by(|a, b| claim_order(*a, *b));
    queue.into_iter().map(|work| work.run.id.as_str()).collect()
}

#[test]
fn request_work_starts_by_ticket_priority_then_the_older_ticket_then_the_identifier() {
    let work = [
        (queued_run("none"), None),
        (queued_run("p3"), Some(queued_ticket(3.0, 10.0, "T-3"))),
        (queued_run("p1-new"), Some(queued_ticket(1.0, 20.0, "T-2"))),
        (queued_run("p1-old"), Some(queued_ticket(1.0, 5.0, "T-9"))),
        (queued_run("p1-same-b"), Some(queued_ticket(1.0, 5.0, "T-b"))),
    ];
    assert_eq!(claimed(&work), ["p1-old", "p1-same-b", "p1-new", "p3", "none"]);
}

#[test]
fn equal_work_starts_oldest_first() {
    let work = [
        (Run { created_at: 2.0, ..queued_run("later") }, None),
        (Run { created_at: 1.0, ..queued_run("earlier") }, None),
    ];
    assert_eq!(claimed(&work), ["earlier", "later"]);
}

#[test]
fn work_that_improves_the_factory_starts_only_after_waiting_request_work() {
    let replay = Run {
        kind: RunKind::Analysis,
        benchmark: Some(RunBenchmark::new(RunBenchmarkArm::Candidate)),
        ..queued_run("replay")
    };
    let review = Run { kind: RunKind::Review, request_id: None, created_at: 1.0, ..queued_run("review") };
    let request = Run { created_at: 9.0, ..queued_run("request") };
    let work = [(replay, None), (review, None), (request, Some(queued_ticket(4.0, 9.0, "T-1")))];
    assert_eq!(claimed(&work), ["request", "replay", "review"]);

    // An improvement request is the factory loop's work too, and a review of a request is not.
    let improvement = Run { improvement: Some(RunImprovement::default()), ..queued_run("improvement") };
    let request_review = Run { kind: RunKind::Review, created_at: 5.0, ..queued_run("request-review") };
    assert!(is_factory_loop_run(&improvement) && !is_factory_loop_run(&request_review));
    assert_eq!(claimed(&[(improvement, None), (request_review, None)]), ["request-review", "improvement"]);
}

/// Live work of a project; its ticket's state stands in its stage, where [`state_of`] reads it.
fn work(id: &str, project_id: &str, state: &str) -> Run {
    Run { id: id.to_owned(), project_id: project_id.to_owned(), stage: state.to_owned(), ..change_run() }
}

fn state_of(run: &Run) -> Option<&str> {
    Some(run.stage.as_str()).filter(|state| !state.is_empty())
}

#[test]
fn a_projects_concurrency_counts_only_its_own_other_live_work() {
    let candidate = work("c", "p", "");
    let live = [candidate.clone(), work("a", "p", ""), work("x", "other", ""), work("y", "other", "")];
    let capped = |max| concurrency_capped(&candidate, &live, max, &Record::new(), state_of);
    assert!(!capped(2.0), "capped under a concurrency of 2");
    assert!(capped(1.0), "not capped under a concurrency of 1");
}

#[test]
fn a_ticket_states_limit_counts_the_projects_work_in_that_state() {
    let live = [work("a", "p", "review"), work("b", "p", "todo"), work("x", "other", "review")];
    let capped = |state, limit| {
        concurrency_capped(&work("c", "p", state), &live, 10.0, &Record::from([("review", limit)]), state_of)
    };
    assert!(capped("review", 1.0), "not capped by its state's limit");
    assert!(!capped("review", 2.0), "capped below its state's limit");
    // A state without a limit, and work without a ticket, only meet the project's concurrency.
    assert!(!capped("todo", 1.0), "a state without a limit is capped");
    assert!(!capped("", 0.0), "work without a ticket is capped by a state limit");
}

#[test]
fn no_state_is_asked_for_when_the_projects_concurrency_already_decides() {
    let asked = RefCell::new(Vec::new());
    let (candidate, live) = (work("c", "p", "review"), [work("a", "p", "review")]);
    let capped = concurrency_capped(&candidate, &live, 1.0, &Record::from([("review", 5.0)]), |run| {
        asked.borrow_mut().push(run.id.clone());
        state_of(run)
    });
    assert!(capped, "not capped by the project's concurrency");
    assert!(asked.borrow().is_empty(), "asked the states of {asked:?}");
}
