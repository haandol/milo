//! The polls of other projects that have much to read, take long or never end, beside the reads of running work's ticket.

use control::SCHEDULE_MS;
use control_testkit::{Scheduled, assert_holds, on_paused_clock, text_at};
use jsjson::Value;
use store::Kind;

use crate::longest_gap;
use crate::scene::{LATENCY_MS, RunningWork, numbered};
use crate::trackers::{Answers, filed_title};

/// What the tracker of each of the other projects does from the first pass on.
#[derive(Clone, Copy)]
enum Others {
    /// It has 400 pages of changes to read.
    LongPolls,
    /// It never answers.
    Silent,
    /// It never answers, and has a ticket with work.
    SilentWithWork,
    /// It answers in 6 seconds, and an issue was filed with it.
    Slow,
}

/// The running work beside projects that came after its first round began.
struct Beside {
    work: RunningWork,
    /// Each other project with the scope of its one connection.
    others: Vec<(String, String)>,
}

impl Beside {
    async fn of(test: &str, count: usize, trackers: Others) -> Option<Beside> {
        let work = RunningWork::beside(test, 0, Answers::AtOnce).await?;
        // The other projects as the recorded test made them.
        let (stepped, next) = (work.case.call("runs.advance", 0), work.case.call("dispatchPass", 1));
        work.replay_where(stepped, next, |_, is_new| is_new).await;
        let connections = work
            .matching(Kind::EventConnections, |connection| text_at(connection, "projectId") != work.project)
            .await;
        assert_eq!(connections.len(), count);
        let mut others = Vec::new();
        for connection in connections {
            let scope = connection.text("scope");
            let number: usize = scope.trim_start_matches("team/long-").parse().expect("the number of a project");
            work.trackers.answer(
                &scope,
                match trackers {
                    Others::LongPolls => Answers::AtOnce,
                    Others::Slow => Answers::After(6_000),
                    Others::Silent | Others::SilentWithWork => Answers::Never,
                },
            );
            match trackers {
                Others::LongPolls => work.trackers.leave_pages(&scope, 400),
                Others::Silent => {}
                Others::SilentWithWork => {
                    let object_id = (800 + number).to_string();
                    work.tracker.set_ticket(&object_id, numbered("In Progress", &object_id));
                }
                Others::Slow => {
                    let object_id = (900 + number).to_string();
                    work.trackers.file(&scope, &object_id, numbered("Todo", &object_id));
                }
            }
            others.push((connection.text("projectId"), scope));
        }
        Some(Beside { work, others })
    }

    /// Runs four passes, in which a person moves the running work's ticket out of the work states right after a read.
    async fn assert_reads_and_stop(&self) {
        let moved_at = self.work.minute(3) + 1_500;
        let moves = vec![self.work.moves(moved_at, "701", "Backlog")];
        let scheduled = self.work.passes_after(4, moves).await;
        self.assert_reads(&scheduled);
        self.work.assert_stopped_within(SCHEDULE_MS, moved_at).await;
    }

    /// Fails unless each pass ended before the next came and read the ticket, never further apart than an interval.
    #[track_caller]
    fn assert_reads(&self, scheduled: &Scheduled) {
        scheduled.assert_handed_over();
        let read_at = self.work.read_at();
        assert!(read_at.len() >= scheduled.ran.len(), "{read_at:?}");
        assert!(longest_gap(&read_at) <= SCHEDULE_MS + LATENCY_MS, "{read_at:?}");
    }

    /// Fails unless every other connection shows that its tracker does not answer.
    async fn assert_failures_show(&self) {
        for (project, _) in &self.others {
            for connection in self.work.of_project(Kind::EventConnections, project).await {
                assert_holds(&connection, &[("lastError", "provider_unavailable".into())]);
            }
        }
    }
}

#[test]
fn polls_with_many_pages_go_on_in_each_pass_and_hold_back_no_read_and_no_stop() {
    on_paused_clock(async || {
        for count in 1..=3 {
            let test = format!("beside {count} long polls of projects at the same interval");
            let Some(beside) = Beside::of(&test, count, Others::LongPolls).await else { return };
            beside.assert_reads_and_stop().await;
            for (_, scope) in &beside.others {
                let pages = beside.work.trackers.pages_read(scope);
                assert!(pages >= 8, "{scope} read {pages} pages");
            }
        }
    });
}

#[test]
fn connections_that_never_answer_are_asked_and_hold_back_no_read_and_no_stop() {
    on_paused_clock(async || {
        for count in 1..=3 {
            let test =
                format!("beside {count} connections of projects at the same interval whose trackers never answer");
            let Some(beside) = Beside::of(&test, count, Others::Silent).await else { return };
            beside.assert_reads_and_stop().await;
            beside.assert_failures_show().await;
        }
    });
}

#[test]
fn unanswered_reads_of_other_tickets_hold_back_no_read_and_no_stop_and_change_nothing_of_their_work() {
    on_paused_clock(async || {
        for count in 1..=3 {
            let test = format!("beside {count} such connections of projects at the same interval");
            let Some(beside) = Beside::of(&test, count, Others::SilentWithWork).await else { return };
            beside.assert_reads_and_stop().await;
            for (project, _) in &beside.others {
                let requests = beside.work.of_project(Kind::Requests, project).await;
                assert_eq!(requests.len(), 1);
                assert_holds(&requests[0], &[("state", "received".into()), ("hold", Value::Null)]);
            }
        }
    });
}

#[test]
fn the_long_polls_of_a_pass_read_about_as_many_pages_each() {
    on_paused_clock(async || {
        let test = "share their reading among the long polls so that each reads as many pages";
        let Some(beside) = Beside::of(test, 3, Others::LongPolls).await else { return };
        beside.work.passes_after(2, Vec::new()).await;
        let pages: Vec<usize> =
            beside.others.iter().map(|(_, scope)| beside.work.trackers.pages_read(scope)).collect();
        let (fewest, most) = (pages.iter().min(), pages.iter().max());
        assert!(fewest > Some(&0) && most <= fewest.map(|fewest| fewest + 4).as_ref(), "{pages:?}");
    });
}

#[test]
fn an_issue_of_a_slow_tracker_is_taken_in_beside_reads_an_interval_apart() {
    on_paused_clock(async || {
        let test = "take in an issue of the 30-second project whose tracker answers each request in 6 seconds";
        let Some(beside) = Beside::of(test, 1, Others::Slow).await else { return };
        let scheduled = beside.work.passes_after(2, Vec::new()).await;
        beside.assert_reads(&scheduled);
        let (project, scope) = &beside.others[0];
        let requests = beside.work.of_project(Kind::Requests, project).await;
        let filed = requests.iter().filter(|request| request.text("title") == filed_title(scope));
        assert_eq!(filed.count(), 1, "{requests:?}");
    });
}

#[test]
fn a_project_whose_tracker_never_answers_leaves_the_reads_an_interval_apart() {
    on_paused_clock(async || {
        for (has_work, others) in [(false, Others::Silent), (true, Others::SilentWithWork)] {
            let test = format!("beside a 30-second project whose tracker never answers (with work: {has_work})");
            let Some(beside) = Beside::of(&test, 1, others).await else { return };
            let scheduled = beside.work.passes_after(2, Vec::new()).await;
            beside.assert_reads(&scheduled);
            beside.assert_failures_show().await;
        }
    });
}
