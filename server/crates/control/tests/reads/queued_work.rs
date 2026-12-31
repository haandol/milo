//! Work that waits for a place or for a read of its ticket: a claim takes it only on a read sent after it was picked.

use std::ops::Deref;
use std::sync::Arc;

use control::SCHEDULE_MS;
use control_testkit::{Happening, assert_holds, number_at, on_paused_clock, text_at};
use cstore::RunKind;
use jsjson::{Object, Value};
use ports::StepOutcome;
use store::Kind;
use tickets::TICKET_READ_MS;

use crate::scene::{LATENCY_MS, REPOSITORY, RunningWork, numbered};
use crate::trackers::{Answers, Read};

/// A second ticket of the project whose work runs, 702, with queued work of its own.
struct Second {
    work: RunningWork,
    request_id: String,
    run_id: String,
}

impl Deref for Second {
    type Target = RunningWork;

    fn deref(&self) -> &RunningWork {
        &self.work
    }
}

impl Second {
    /// The work of the kind that the recorded test queued for the ticket once the other's round ran. The tracker of both
    /// answers so from then on.
    async fn queued(work: RunningWork, kind: RunKind, answers: Answers) -> Second {
        work.trackers.answer(REPOSITORY, answers);
        work.tracker.set_ticket("702", numbered("In Progress", "702"));
        let (stepped, next) = (work.case.call("runs.advance", 0), work.case.call("dispatchPass", 1));
        work.replay_where(stepped, next, |_, is_new| is_new).await;
        let request = work.request_of("702").await;
        let run = work.run_of(kind, &request).await;
        assert_holds(&run, &[("status", "queued".into())]);
        Second { request_id: request.text("id"), run_id: run.text("id"), work }
    }

    /// The code work of the ticket, which a free place waits for.
    async fn code_work(test: &str, answers: Answers) -> Option<Second> {
        let work = RunningWork::beside(test, 0, Answers::AtOnce).await?;
        Some(Second::queued(work, RunKind::Change, answers).await)
    }

    async fn second_run(&self) -> Object {
        self.work.scene.record(Kind::Runs, &self.run_id).await
    }

    async fn request(&self) -> Object {
        self.work.scene.record(Kind::Requests, &self.request_id).await
    }

    /// The first answered read of the ticket that was sent from the instant on.
    fn read_from(&self, from: i64) -> Read {
        let reads = self.reads(REPOSITORY);
        let read = reads.iter().find(|read| read.answered("702") && read.sent >= from);
        read.unwrap_or_else(|| panic!("no answered read from {from} on: {reads:?}")).clone()
    }
}

#[test]
fn it_starts_within_two_scheduled_passes_beside_a_slow_tracker() {
    on_paused_clock(async || {
        for (interval, other, takes) in
            [(30_000, 10_000, 3_000), (30_000, 10_000, 6_000), (10_000, 30_000, 3_000), (10_000, 30_000, 6_000)]
        {
            let test = format!(
                "starts within two scheduled passes without an announcement (polled every {interval} ms beside a project \
                 polled every {other} ms, answers in {takes} ms)"
            );
            let Some(second) = Second::code_work(&test, Answers::After(takes)).await else { return };
            second.passes_after(2, Vec::new()).await.assert_handed_over();
            second.assert_started(&second.run_id).await;
            let read = second.read_from(0);
            let active_since = number_at(&second.second_run().await, "activeSince");
            assert!(active_since >= read.ended(), "active since {active_since}: {read:?}");
        }
    });
}

#[test]
fn it_starts_in_an_announced_pass_as_soon_as_its_ticket_was_read_again() {
    on_paused_clock(async || {
        for takes in [3_000, 6_000] {
            let test = format!(
                "starts in a pass an announcement starts once its ticket was read again, its tracker answering in \
                 {takes} ms"
            );
            let Some(second) = Second::code_work(&test, Answers::After(takes)).await else { return };
            // No scheduled pass ran for minutes: what was last read of its ticket is too old to claim on.
            second.clock.until(second.minute(3)).await;
            let announced_at = second.clock.now();
            second.announce().await;
            second.assert_started(&second.run_id).await;
            let read = second.read_from(announced_at);
            assert_eq!(read.took_ms(), takes);
            let active_since = number_at(&second.second_run().await, "activeSince");
            let in_time = read.ended()..=announced_at + takes + 3 * LATENCY_MS;
            assert!(in_time.contains(&active_since), "active since {active_since}, not in {in_time:?}");
        }
    });
}

#[test]
fn an_announced_pass_claims_nothing_once_its_ticket_moved_out_of_the_work_states_and_holds_its_request() {
    on_paused_clock(async || {
        let test = "claims nothing in a pass an announcement starts while its ticket moved to Backlog, holding its request";
        let Some(second) = Second::code_work(test, Answers::After(6_000)).await else { return };
        second.clock.until(second.minute(3)).await;
        second.tracker.set_ticket("702", numbered("Backlog", "702"));
        second.announce().await;
        let waiting = [("status", "queued".into()), ("conductor", Value::Null)];
        assert_holds(&second.second_run().await, &waiting);
        assert_holds(&second.request().await, &[("hold.reason", "inactive".into())]);
    });
}

#[test]
fn a_failing_read_of_its_ticket_claims_and_changes_nothing_and_it_starts_once_one_answers() {
    on_paused_clock(async || {
        let test = "claims nothing while the read of its ticket fails, changing nothing, and starts once a later read \
                    answers";
        let Some(second) = Second::code_work(test, Answers::Never).await else { return };
        let (run, request) = (second.second_run().await, second.request().await);
        second.passes_after(2, Vec::new()).await.assert_handed_over();
        second.assert_still_queued(&run).await;
        second.assert_unchanged(&request).await;
        let reads = second.reads(REPOSITORY);
        assert!(!reads.is_empty(), "the tracker was never asked");
        for read in reads {
            assert!(!read.is_answered && read.took_ms() <= TICKET_READ_MS, "{read:?}");
        }

        second.trackers.answer(REPOSITORY, Answers::AtOnce);
        second.passes(second.minute(3), 1, Vec::new()).await;
        assert_holds(&second.second_run().await, &[("status", "running".into())]);
    });
}

/// The analysis of ticket 702, which waits for the one place of its project that the running work holds. The pass at the
/// first minute reads both tickets, in the work states, and ends. A person then cancels the running work, whose conductor
/// ends it, so the place frees before the next pass.
struct FreedPlace {
    second: Arc<Second>,
    /// When a person may move the ticket, after the last read of it.
    moved_at: i64,
    freed_at: i64,
}

impl FreedPlace {
    async fn of(test: &str) -> Option<FreedPlace> {
        let work = RunningWork::beside(test, 0, Answers::AtOnce).await?;
        work.set_operation(&work.project, "maxConcurrent", 1).await;
        let (moved_at, freed_at) = (work.minute(1) + 2_000, work.minute(1) + 5_000);
        let second = Arc::new(Second::queued(work, RunKind::Analysis, Answers::AtOnce).await);
        Some(FreedPlace { second, moved_at, freed_at })
    }

    fn frees(&self) -> Happening {
        let second = self.second.clone();
        Happening::new(self.freed_at, async move {
            second.cancel(&second.work.run_id).await;
            let conductor = second.conductor_of(&second.work.run_id).await;
            assert_eq!(second.step(&second.work.run_id, &conductor, 5_000).await, StepOutcome::End);
        })
    }

    /// Runs the passes, in which the ticket moves to the state, or stays.
    async fn passes(&self, passes: usize, state: Option<&str>) {
        let mut happenings = vec![self.frees()];
        happenings.extend(state.map(|state| self.second.moves(self.moved_at, "702", state)));
        self.second.passes_after(passes, happenings).await.assert_handed_over();
    }

    /// Fails unless no pass claimed the analysis.
    async fn assert_never_claimed(&self) {
        let run = self.second.second_run().await;
        assert_holds(&run, &[("conductor", Value::Null), ("activeSince", Value::Null)]);
        assert_eq!(self.second.conductors.first_started(&self.second.run_id), None);
    }

    /// Fails unless the instant comes with the next pass after the place freed.
    #[track_caller]
    fn assert_next_pass(&self, at: i64) {
        let after = at - self.freed_at;
        assert!((0..=SCHEDULE_MS + 3 * LATENCY_MS).contains(&after), "{after} ms after the place freed");
    }
}

#[test]
fn a_place_that_frees_starts_nothing_for_a_ticket_moved_after_its_last_read() {
    on_paused_clock(async || {
        for (interval, state, passes) in [(30_000, "Backlog", 2), (600_000, "Backlog", 11), (30_000, "Done", 2)] {
            let test = format!(
                "starts nothing once a place frees, a read sent after the claim picked it showing the move (polled every \
                 {interval} ms beside a 10-second project, moved to {state})"
            );
            let Some(place) = FreedPlace::of(&test).await else { return };
            place.passes(passes, Some(state)).await;
            place.assert_never_claimed().await;
            let (run, request) = (place.second.second_run().await, place.second.request().await);
            if state == "Done" {
                assert_holds(&run, &[("status", "cancelled".into())]);
                assert_holds(&request, &[("state", "cancelled".into())]);
            } else {
                assert_holds(&run, &[("status", "queued".into())]);
                assert_holds(&request, &[("hold.reason", "inactive".into())]);
            }
            place.assert_next_pass(place.second.read_from(place.moved_at + 1).sent);
        }
    });
}

#[test]
fn a_place_that_frees_goes_to_it_in_the_next_pass_on_one_read_of_its_ticket() {
    on_paused_clock(async || {
        let test =
            "starts it on the next tick once a place frees, on a read of its ticket sent after the claim picked it";
        let Some(place) = FreedPlace::of(test).await else { return };
        place.passes(2, None).await;
        let second = &place.second;
        second.assert_started(&second.run_id).await;
        let claimed_at = second.conductors.first_started(&second.run_id).expect("a conductor");
        let read = second.read_from(place.freed_at);
        assert!(claimed_at >= read.ended(), "claimed at {claimed_at}: {read:?}");
        place.assert_next_pass(claimed_at);
        // The re-read due in that pass reads the picked work's ticket with the others.
        let mut reads = second.reads(REPOSITORY);
        reads.retain(|read| (place.freed_at..=claimed_at).contains(&read.sent));
        assert_eq!(reads.len(), 1, "{reads:?}");
    });
}

#[test]
fn a_place_that_frees_in_an_installation_of_one_project_starts_nothing_for_a_moved_ticket_either() {
    on_paused_clock(async || {
        let test = "starts nothing for it without another project ticking between the re-reads";
        let Some(place) = FreedPlace::of(test).await else { return };
        assert_eq!(place.second.list(Kind::Projects).await.len(), 1);
        place.passes(2, Some("Backlog")).await;
        place.assert_never_claimed().await;
        assert_eq!(text_at(&place.second.second_run().await, "status"), "queued");
        assert_holds(&place.second.request().await, &[("hold.reason", "inactive".into())]);
    });
}
