use std::cell::RefCell;

use cstore::RemotePullState::{Closed, Merged, Open};
use cstore::{
    Goal, ProfileFactoryMetrics, Pull, PullMergeState, RemotePull, RemotePullState, RequestSourceProvider, Run,
    RunAttempt, RunBenchmark, RunBenchmarkArm, RunKind, RunStatus, TensionMeasure, Usage, WorkRequest,
    WorkRequestSource, WorkRequestState,
};
use factory::DEFAULT_METRICS;
use factory_loop_domain::*;

const DAY: f64 = 86_400_000.0;
const NOW: f64 = 1_796_342_400_000.0; // 2026-12-04T00:00:00Z

/// The product change run `id` of a request, completed a day ago.
fn change(id: &str, request: &str) -> Run {
    Run {
        id: id.to_owned(),
        request_id: Some(request.to_owned()),
        created_at: NOW - DAY,
        updated_at: NOW - DAY,
        ..Run::new(RunKind::Change, RunStatus::Completed)
    }
}

fn usage(input_tokens: f64, output_tokens: f64) -> Option<Usage> {
    Some(Usage { input_tokens, output_tokens, ..Usage::default() })
}

fn total(tokens: f64) -> Option<Usage> {
    Some(Usage { total_tokens: Some(tokens), ..Usage::default() })
}

fn pull(run: &str, state: RemotePullState, updated_at: f64) -> Pull {
    Pull { run_id: run.to_owned(), updated_at, ..Pull::new(PullMergeState::Blocked, RemotePull::new(state)) }
}

fn merged(run: &str) -> Pull {
    pull(run, Merged, NOW - DAY)
}

fn request(id: &str, state: WorkRequestState) -> WorkRequest {
    WorkRequest {
        id: id.to_owned(),
        updated_at: NOW - DAY,
        ..WorkRequest::new(WorkRequestSource::new(RequestSourceProvider::Direct), state)
    }
}

fn ready(ids: &[&str]) -> Vec<WorkRequest> {
    ids.iter().map(|id| request(id, WorkRequestState::Ready)).collect()
}

fn records<'a>(runs: &'a [Run], requests: &'a [WorkRequest], pulls: &'a [Pull]) -> LoopRecords<'a> {
    LoopRecords { runs: runs.iter().collect(), requests: requests.iter().collect(), pulls: pulls.iter().collect() }
}

/// The measure of the last week.
fn weekly(records: &LoopRecords<'_>, options: TensionOptions<'_>) -> TensionMeasure {
    tension_measure(records, &(NOW - 7.0 * DAY..NOW), options)
}

const WITH_FACTORY: TensionOptions<'_> = TensionOptions { metrics: None, factory: true, first_pass: None };

#[test]
fn completion_is_merged_among_ended_and_cost_is_every_ended_requests_spend_per_merged_one() {
    let runs = [
        Run { active_ms: 60_000.0, usage: usage(900.0, 100.0), ..change("a", "r1") },
        Run { status: RunStatus::Failed, active_ms: 120_000.0, usage: usage(1_000.0, 0.0), ..change("b", "r2") },
        // The analysis of a merged request counts into its cost.
        Run { kind: RunKind::Analysis, active_ms: 60_000.0, usage: usage(500.0, 500.0), ..change("c", "r1") },
        // Outside the window: neither ended nor spent in it.
        Run { updated_at: NOW - 30.0 * DAY, active_ms: 999_000.0, ..change("d", "r3") },
    ];
    let measure = weekly(&records(&runs, &ready(&["r1", "r2", "r3"]), &[merged("a")]), TensionOptions::default());
    assert_eq!(
        measure,
        TensionMeasure {
            goal: DEFAULT_METRICS.goal,
            tension: DEFAULT_METRICS.tension,
            ended: 2.0,
            completed: 1.0,
            completion_rate: Some(0.5),
            tokens_per_completed: Some(3_000.0),
            active_ms_per_completed: Some(240_000.0),
            rounds_per_completed: Some(0.0),
            ci_first_pass: None,
        }
    );
}

#[test]
fn the_loops_own_work_counts_into_the_loops_cost_only() {
    let runs = [
        Run { usage: usage(1_000.0, 0.0), ..change("a", "r1") },
        Run { kind: RunKind::Review, request_id: None, usage: usage(4_000.0, 0.0), ..change("p", "") },
        // Started before the window.
        Run {
            kind: RunKind::Review,
            request_id: None,
            created_at: NOW - 8.0 * DAY,
            usage: usage(9_000.0, 0.0),
            ..change("q", "")
        },
    ];
    let (requests, pulls) = (ready(&["r1"]), [merged("a")]);
    let records = records(&runs, &requests, &pulls);
    assert_eq!(weekly(&records, TensionOptions::default()).tokens_per_completed, Some(1_000.0));
    assert_eq!(weekly(&records, WITH_FACTORY).tokens_per_completed, Some(5_000.0));
}

#[test]
fn a_run_counts_the_tokens_it_reports_in_total() {
    let reported =
        Usage { input_tokens: 100.0, output_tokens: 50.0, total_tokens: Some(400.0), ..Usage::default() };
    let runs = [Run { usage: Some(reported), ..change("a", "r1") }];
    let measure = weekly(&records(&runs, &ready(&["r1"]), &[merged("a")]), TensionOptions::default());
    assert_eq!(measure.tokens_per_completed, Some(400.0));
}

#[test]
fn a_request_ends_once_its_pull_request_is_decided_never_an_open_one_nor_a_split_parent() {
    let runs =
        [change("open", "r-open"), change("closed", "r-closed"), change("s1", "r-sub-1"), change("s2", "r-sub-2")];
    let requests = [
        request("r-open", WorkRequestState::Ready),
        request("r-closed", WorkRequestState::Ready),
        request("r-sub-1", WorkRequestState::Done),
        request("r-sub-2", WorkRequestState::Done),
        // The split parent, before and after its subtasks are done: they are the requests that merge.
        request("r-parent", WorkRequestState::Done),
        request("r-parent-open", WorkRequestState::Split),
    ];
    let pulls = [pull("open", Open, NOW - DAY), pull("closed", Closed, NOW - DAY), merged("s1"), merged("s2")];
    let measure = weekly(&records(&runs, &requests, &pulls), TensionOptions::default());
    assert_eq!((measure.ended, measure.completed, measure.completion_rate), (3.0, 2.0, Some(2.0 / 3.0)));
}

#[test]
fn a_request_ends_in_the_window_it_merged_in_only() {
    let runs = [Run { updated_at: NOW - 10.0 * DAY, ..change("a", "r1") }];
    let (requests, pulls) = (ready(&["r1"]), [merged("a")]);
    let records = records(&runs, &requests, &pulls);
    let before = tension_measure(&records, &(NOW - 14.0 * DAY..NOW - 7.0 * DAY), TensionOptions::default());
    assert_eq!(before.ended, 0.0);
    let after = weekly(&records, TensionOptions::default());
    assert_eq!((after.ended, after.completed), (1.0, 1.0));
}

#[test]
fn every_value_is_unknown_when_nothing_ended() {
    let measure = weekly(&LoopRecords::default(), WITH_FACTORY);
    let values = [
        measure.completion_rate,
        measure.tokens_per_completed,
        measure.active_ms_per_completed,
        measure.rounds_per_completed,
        measure.ci_first_pass,
    ];
    assert_eq!((measure.ended, values), (0.0, [None; 5]));
}

#[test]
fn a_request_ends_by_its_latest_change_or_its_state_and_first_passes_and_rounds_count() {
    let runs = [
        // A cancelled request ends when it was cancelled, whatever its runs.
        change("x", "r-cancelled"),
        // Without a pull request, a request whose latest change failed ended then; an earlier failure does not count.
        Run { status: RunStatus::Failed, updated_at: NOW - 3.0 * DAY, ..change("f1", "r-failed") },
        Run { status: RunStatus::Failed, updated_at: NOW - 3.0 * DAY, ..change("f2", "r-running") },
        Run { status: RunStatus::Running, updated_at: NOW - 2.0 * DAY, ..change("f3", "r-running") },
        // A merged request's change rounds count; a benchmark replay is no product work.
        Run { attempts: vec![RunAttempt::default(); 3], ..change("m", "r-merged") },
        Run {
            benchmark: Some(RunBenchmark::new(RunBenchmarkArm::Candidate)),
            usage: usage(7_000.0, 0.0),
            ..change("replay", "r-merged")
        },
    ];
    let requests = [
        request("r-cancelled", WorkRequestState::Cancelled),
        request("r-failed", WorkRequestState::Ready),
        request("r-running", WorkRequestState::Ready),
        request("r-merged", WorkRequestState::Ready),
    ];
    // The latest merged pull request is the request's merge.
    let pulls = [pull("m", Merged, NOW - 4.0 * DAY), merged("m")];
    let records = records(&runs, &requests, &pulls);
    let judged = RefCell::new(Vec::new());
    let first_pass = |pull: &Pull, run: &Run| {
        judged.borrow_mut().push((pull.updated_at, run.id.clone()));
        Some(false)
    };
    let metrics = ProfileFactoryMetrics { goal: Goal::CiFirstPass, ..DEFAULT_METRICS };
    let options = TensionOptions { metrics: Some(&metrics), factory: false, first_pass: Some(&first_pass) };
    let measure = weekly(&records, options);
    assert_eq!(measure.goal, Goal::CiFirstPass);
    assert_eq!((measure.ended, measure.completed), (3.0, 1.0));
    assert_eq!((measure.ci_first_pass, measure.rounds_per_completed), (Some(0.0), Some(3.0)));
    assert_eq!(judged.into_inner(), [(NOW - DAY, "m".to_owned())]);
    // The replay counts into the factory loop's cost only.
    assert_eq!(measure.tokens_per_completed, Some(0.0));
    assert_eq!(weekly(&records, WITH_FACTORY).tokens_per_completed, Some(7_000.0));
}

#[test]
fn the_token_limit_share_counts_the_ended_requests_whose_allowance_reached_it() {
    let runs = [
        // r1 merged within its limit; r2 failed at it; r3 failed below it; r4 is still open at the limit.
        Run { usage: total(1_000.0), ..change("a", "r1") },
        Run { kind: RunKind::Analysis, usage: total(30_000_000.0), ..change("b", "r2") },
        Run { status: RunStatus::Failed, usage: total(10_000_000.0), ..change("c", "r2") },
        Run { status: RunStatus::Failed, usage: total(39_999_999.0), ..change("d", "r3") },
        Run { status: RunStatus::Running, usage: total(40_000_000.0), ..change("e", "r4") },
    ];
    let (requests, pulls) = (ready(&["r1", "r2", "r3", "r4"]), [merged("a")]);
    let records = records(&runs, &requests, &pulls);
    assert_eq!(token_limit_ended(&records, &(NOW - 7.0 * DAY..NOW)), Some(1.0 / 3.0));
    assert_eq!(token_limit_ended(&records, &(NOW - 30.0 * DAY..NOW - 20.0 * DAY)), None);
}

#[test]
fn the_window_is_the_one_the_metrics_name() {
    assert_eq!(metric_window(None, 10.0 * DAY), 3.0 * DAY..10.0 * DAY);
    let metrics = ProfileFactoryMetrics { window_days: 14.0, ..DEFAULT_METRICS };
    assert_eq!(metric_window(Some(&metrics), 20.0 * DAY), 6.0 * DAY..20.0 * DAY);
}
