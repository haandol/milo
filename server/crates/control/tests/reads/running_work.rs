//! The reads of the ticket of running work, beside trackers that take long or never answer.

use std::sync::Arc;

use control::SCHEDULE_MS;
use control_testkit::{Happening, assert_holds, number_at, on_paused_clock, text_at};
use jsjson::Value;
use ports::StepOutcome;
use store::Kind;
use tickets::TICKET_READ_MS;

use crate::longest_gap;
use crate::scene::{LATENCY_MS, REPOSITORY, RunningWork, Scene, numbered};
use crate::trackers::{Answers, filed_title};

impl RunningWork {
    /// The work beside other projects, `Other 0` and so on, each with a ticket in the work states whose tracker answers so
    /// from the first pass on.
    pub async fn beside(test: &str, others: usize, answers: Answers) -> Option<RunningWork> {
        let scene = Scene::at(test, 4).await?;
        for other in 0..others {
            let object_id = (800 + other).to_string();
            scene.tracker.set_ticket(&object_id, numbered("In Progress", &object_id));
            scene.trackers.answer(&scope_of(other), answers);
        }
        Some(RunningWork::begin(scene).await)
    }
}

/// The scope of the connection of another project.
fn scope_of(other: usize) -> String {
    format!("team/hung-{other}")
}

#[test]
fn a_slow_tracker_reads_its_ticket_an_interval_and_an_answer_apart_and_a_move_stops_it_as_soon() {
    on_paused_clock(async || {
        for (interval, other, takes) in
            [(30_000, 10_000, 3_000), (30_000, 10_000, 6_000), (10_000, 30_000, 3_000), (10_000, 30_000, 6_000)]
        {
            let test = format!(
                "is read again at most an interval plus that answer apart, and its work stops within as much of a move \
                 (polled every {interval} ms beside a project polled every {other} ms, answers in {takes} ms)"
            );
            let Some(work) = RunningWork::beside(&test, 0, Answers::AtOnce).await else { return };
            let work = Arc::new(work);
            work.trackers.answer(REPOSITORY, Answers::After(takes));
            let moved_at = work.minute(3) + 1_500;
            // The conductor's next step comes in the grace of the stop.
            let step = Happening::new(work.minute(3) + 20_000, {
                let work = work.clone();
                async move {
                    let conductor = work.conductor_of(&work.run_id).await;
                    assert_eq!(work.step(&work.run_id, &conductor, 5_000).await, StepOutcome::End);
                }
            });
            let happenings = vec![work.moves(moved_at, "701", "Backlog"), step];
            work.passes_after(4, happenings).await.assert_handed_over();
            let (read_at, longest) = (work.read_at(), SCHEDULE_MS + takes + LATENCY_MS);
            assert!(read_at.len() >= 3 && longest_gap(&read_at) <= longest, "{read_at:?}");
            work.assert_stopped_within(longest, moved_at).await;
            assert_holds(&work.run().await, &[("status", "cancelled".into()), ("stage", "held".into())]);
        }
    });
}

#[test]
fn a_slow_tracker_delivers_a_filed_issue_and_keeps_the_reads_of_running_work() {
    on_paused_clock(async || {
        let test = "takes in an issue filed with it within a few ticks and keeps its running ticket read at most 16 \
                    seconds apart";
        let Some(work) = RunningWork::beside(test, 0, Answers::AtOnce).await else { return };
        work.trackers.answer(REPOSITORY, Answers::After(6_000));
        work.trackers.file(REPOSITORY, "950", numbered("Todo", "950"));
        work.passes_after(2, Vec::new()).await.assert_handed_over();
        let request = work.request_titled(&filed_title(REPOSITORY)).await;
        assert_eq!(text_at(&request, "projectId"), work.project);
        let read_at = work.read_at();
        assert!(read_at.len() >= 2 && longest_gap(&read_at) <= SCHEDULE_MS + 6_000 + LATENCY_MS, "{read_at:?}");
    });
}

/// Projects beside the running work whose trackers never answer.
struct HungOthers {
    /// How the recorded test names them.
    name: &'static str,
    projects: usize,
    /// The polling interval, written as the recorded test had it, that they change to after the first pass.
    later_interval: Option<i64>,
}

const HUNG_OTHERS: [HungOthers; 9] = [
    HungOthers { name: "one at the same interval with work", projects: 1, later_interval: None },
    HungOthers { name: "two at the same interval with work", projects: 2, later_interval: None },
    HungOthers { name: "three at the same interval with work", projects: 3, later_interval: None },
    HungOthers {
        name: "one with work ticking 20 seconds apart from it",
        projects: 1,
        later_interval: Some(30_000),
    },
    HungOthers { name: "one of a project polled every 50 seconds", projects: 1, later_interval: None },
    HungOthers {
        name: "one with work and one whose queued work a claim reads first",
        projects: 2,
        later_interval: None,
    },
    HungOthers {
        name: "one with work and one whose queued work a claim reads first, beside a 10-second project",
        projects: 2,
        later_interval: None,
    },
    HungOthers {
        name: "one with work of a project polled every 55 seconds, as it is",
        projects: 1,
        later_interval: None,
    },
    HungOthers {
        name: "eight with work and eight whose queued work a claim reads first, beside a 60-second project",
        projects: 16,
        later_interval: None,
    },
];

/// Fails unless the other project's tracker was asked, each read ended in time and shows as a failure of the connection,
/// and nothing of the project's work changed: its request is received, and queued work whose ticket no read answered
/// was not claimed.
async fn assert_only_asked(work: &RunningWork, other: usize) {
    let (scope, project) = (scope_of(other), work.project_named(&format!("Other {other}")).await);
    let reads = work.reads(&scope);
    assert!(!reads.is_empty(), "{scope} was never asked");
    for read in reads {
        assert!(!read.is_answered && read.took_ms() <= TICKET_READ_MS, "{read:?}");
    }
    let connections = work.of_project(Kind::EventConnections, &project).await;
    assert_holds(&connections[0], &[("lastError", "provider_unavailable".into())]);
    for request in work.of_project(Kind::Requests, &project).await {
        assert_holds(&request, &[("state", "received".into()), ("hold", Value::Null)]);
    }
    for run in work.of_project(Kind::Runs, &project).await {
        if !text_at(&run, "requestId").is_empty() {
            assert_holds(&run, &[("status", "queued".into()), ("conductor", Value::Null)]);
        }
    }
}

#[test]
fn trackers_that_never_answer_hold_back_no_read_no_stop_and_no_handoff_of_other_work() {
    on_paused_clock(async || {
        for HungOthers { name, projects, later_interval } in HUNG_OTHERS {
            let test =
                format!("stops its work within the interval of a move, and hands every pass over in time ({name})");
            let Some(work) = RunningWork::beside(&test, projects, Answers::Never).await else { return };
            if let Some(interval) = later_interval {
                let other = work.project_named("Other 0").await;
                work.set_operation(&other, "pollIntervalMs", interval).await;
            }
            // A person moves the ticket between two of its reads.
            let moved_at = work.minute(3) + 31_000;
            let moves = vec![work.moves(moved_at, "701", "Backlog")];
            work.passes_after(4, moves).await.assert_handed_over();
            let read_at = work.read_at();
            assert!(read_at.len() >= 3 && longest_gap(&read_at) <= SCHEDULE_MS + LATENCY_MS, "{name}: {read_at:?}");
            work.assert_stopped_within(SCHEDULE_MS + LATENCY_MS, moved_at).await;
            for other in 0..projects {
                assert_only_asked(&work, other).await;
            }
        }
    });
}

#[test]
fn work_no_conductor_can_follow_is_marked_unconfirmed_a_grace_after_the_move_beside_trackers_that_never_answer() {
    on_paused_clock(async || {
        for others in 1..=3 {
            let test = format!(
                "marks work no conductor can follow unconfirmed within 30 seconds of the stop a move of its ticket asks \
                 for, beside {others} such trackers"
            );
            let Some(work) = RunningWork::beside(&test, others, Answers::Never).await else { return };
            work.lose_conductor().await;
            let moved_at = work.minute(1) + 31_000;
            let moves = vec![work.moves(moved_at, "701", "Backlog")];
            work.passes_after(2, moves).await.assert_handed_over();
            let run = work.run().await;
            work.assert_unconfirmed().await;
            let asked_at = number_at(&run, "cancelRequestedAt");
            for (what, took_ms) in
                [("asked to stop", asked_at - moved_at), ("marked", number_at(&run, "updatedAt") - asked_at)]
            {
                assert!((0..=30_000 + LATENCY_MS).contains(&took_ms), "{what} after {took_ms} ms");
            }
        }
    });
}
