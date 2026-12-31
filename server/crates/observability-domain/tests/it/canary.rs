use cstore::{
    CiCheck, CiCheckStatus, Pull, PullMergeState, RemotePull, RemotePullState, RequestSourceProvider, WorkRequest,
    WorkRequestCanary, WorkRequestCanaryOutcome, WorkRequestSource, WorkRequestState,
};
use observability_domain::*;

use WorkRequestCanaryOutcome::{Failed, Passed, Running};

fn at(instant: &str) -> i64 {
    let millis = js::date_parse(instant);
    assert!(millis.is_finite(), "{instant}");
    millis as i64
}

#[test]
fn the_canary_day_is_the_utc_date() {
    for (instant, day) in [
        ("2026-12-08T00:00:00Z", "2026-12-08"),
        ("2026-12-08T23:59:59Z", "2026-12-08"),
        ("2026-12-09T08:30:00+09:00", "2026-12-08"),
        ("2027-01-01T00:00:00Z", "2027-01-01"),
    ] {
        assert_eq!(canary_day(at(instant)), day, "{instant}");
    }
}

#[test]
fn the_canary_request_is_fixed_but_for_its_day() {
    let request = canary_request("2026-12-08");
    assert_eq!(request, canary_request("2026-12-08"));
    assert_eq!(request.title, format!("{CANARY_TITLE_PREFIX}2026-12-08"));
    assert!(request.body.contains("milo-canary/2026-12-08.txt"), "{}", request.body);
    let next = canary_request("2026-12-09");
    assert_eq!(next.title.replace("12-09", "12-08"), request.title);
    assert_eq!(next.body.replace("12-09", "12-08"), request.body);
}

#[test]
fn the_bound_leaves_the_active_allowance_and_its_waits_within_a_day() {
    let hour = 60 * 60 * 1000;
    assert_eq!(CANARY_BOUND_MS, 6 * hour);
    assert!((240 * 60 * 1000 + 1..24 * hour).contains(&CANARY_BOUND_MS));
}

/// An open pull request of head `h1` on base `b1` whose registered checks and one external check passed.
fn canary_pull() -> Pull {
    let check = CiCheck {
        name: "test".to_owned(),
        head_sha: "h1".to_owned(),
        base_sha: Some("b1".to_owned()),
        trusted: true,
        enforced: true,
        ..CiCheck::new(CiCheckStatus::Passed)
    };
    let remote = RemotePull {
        head_sha: "h1".to_owned(),
        base_sha: "b1".to_owned(),
        checks: vec![check],
        ..RemotePull::new(RemotePullState::Open)
    };
    Pull {
        development_passed: true,
        tested_head_sha: Some("h1".to_owned()),
        ..Pull::new(PullMergeState::NotRequested, remote)
    }
}

fn edited(edit: impl FnOnce(&mut Pull)) -> Pull {
    let mut pull = canary_pull();
    edit(&mut pull);
    pull
}

#[test]
fn a_canary_passes_with_an_open_pull_request_whose_checks_passed() {
    let required = ["test".to_owned()];
    assert!(canary_passed(&canary_pull(), &required));
    let unchecked = edited(|pull| pull.remote.checks.clear());
    assert!(canary_passed(&unchecked, &[]), "without required CI the registered checks alone do not pass");
    // Approvals and a merge are no part of it.
    let waiting = edited(|pull| pull.merge_state = PullMergeState::ReviewWaiting);
    assert!(canary_passed(&waiting, &required), "a pull request waiting for review does not pass");

    for (case, pull) in [
        ("a draft", edited(|pull| pull.remote.draft = true)),
        ("closed", edited(|pull| pull.remote.state = RemotePullState::Closed)),
        ("merged", edited(|pull| pull.remote.state = RemotePullState::Merged)),
        ("checks failed", edited(|pull| pull.development_passed = false)),
        ("another head tested", edited(|pull| pull.tested_head_sha = Some("h0".to_owned()))),
        ("no head tested", edited(|pull| pull.tested_head_sha = None)),
        ("required CI pending", edited(|pull| pull.remote.checks[0].status = CiCheckStatus::Pending)),
        ("required CI failed", edited(|pull| pull.remote.checks[0].status = CiCheckStatus::Failed)),
        ("required CI on an old head", edited(|pull| pull.remote.checks[0].head_sha = "h0".to_owned())),
    ] {
        assert!(!canary_passed(&pull, &required), "{case} passes");
    }
}

fn request() -> WorkRequest {
    WorkRequest::new(WorkRequestSource::new(RequestSourceProvider::Direct), WorkRequestState::Received)
}

fn canary(day: &str, outcome: WorkRequestCanaryOutcome, deadline: i64) -> WorkRequest {
    let canary =
        WorkRequestCanary { day: day.to_owned(), deadline: deadline as f64, ..WorkRequestCanary::new(outcome) };
    WorkRequest { canary: Some(canary), ..request() }
}

#[test]
fn the_canary_fails_by_its_latest_outcome_or_when_the_days_does_not_start() {
    let morning = at("2026-12-08T03:00:00Z");
    let later = morning + 60 * 60 * 1000;
    let (yesterday, today) = ("2026-12-07", "2026-12-08");
    for (case, requests, now, failing) in [
        ("today's is still missing within the grace", vec![], at("2026-12-08T00:14:00Z"), false),
        ("today's is missing past the grace", vec![], at("2026-12-08T00:15:00Z"), true),
        (
            "today's runs after yesterday's passed",
            vec![canary(yesterday, Passed, 0), canary(today, Running, later)],
            morning,
            false,
        ),
        (
            "today's runs after yesterday's failed",
            vec![canary(yesterday, Failed, 0), canary(today, Running, later)],
            morning,
            true,
        ),
        (
            "today's passed after yesterday's failed",
            vec![canary(yesterday, Failed, 0), canary(today, Passed, later)],
            morning,
            false,
        ),
        (
            "today's reached its deadline unjudged",
            vec![canary(yesterday, Passed, 0), canary(today, Running, morning)],
            morning,
            true,
        ),
        (
            "requests that are no canaries are left out",
            vec![request(), canary(today, Running, later)],
            morning,
            false,
        ),
    ] {
        assert_eq!(canary_failing(&requests, now), failing, "{case}");
        // The requests are judged in whichever order they are read.
        assert_eq!(canary_failing(requests.iter().rev(), now), failing, "{case}, read in the other order");
    }
}
