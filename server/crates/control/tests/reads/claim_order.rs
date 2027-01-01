//! The one free place of an installation, which goes to the queued work that comes first in the claim order, although the
//! tracker of its ticket has to answer first.

use std::ops::Deref;

use control::SCHEDULE_MS;
use control_testkit::{assert_holds, number_at, on_paused_clock, text_at, ticket};
use cstore::RunKind;
use events::TicketMetadata;
use jsjson::Object;
use ports::StepOutcome;
use store::Kind;

use crate::scene::{REPOSITORY, Scene};
use crate::trackers::{Answers, Read};

/// A waiting ticket of the priority.
fn waiting(priority: i64, number: usize) -> TicketMetadata {
    TicketMetadata { priority: Some(priority), ..ticket("Todo", number) }
}

/// An installation of one place, which an analysis without a ticket holds. Behind it wait, in this order, the analysis
/// `next` of a request without a ticket or of one with a ticket of priority 3, and the analysis `first` of ticket 901,
/// whose priority is 1.
struct OnePlace {
    scene: Scene,
    holder: String,
    conductor: String,
    next: Object,
    first: Object,
}

impl Deref for OnePlace {
    type Target = Scene;

    fn deref(&self) -> &Scene {
        &self.scene
    }
}

impl OnePlace {
    /// The place once the work that waits is queued. The tracker of ticket 901 answers so from the start.
    async fn of(test: &str, answers: Answers) -> Option<OnePlace> {
        let scene = Scene::at(test, 1).await?;
        scene.trackers.answer(REPOSITORY, answers);
        scene.runner.hold();
        let request = scene.request_titled("Direct X").await;
        let holder = scene.run_of(RunKind::Analysis, &request).await.text("id");
        scene.announce().await;
        let conductor = scene.first_step(&holder).await;
        scene.clock.pass(2_000).await;
        scene.tracker.set_ticket("901", waiting(1, 9));
        scene.tracker.set_ticket("903", waiting(3, 3));
        // The work that waits, and what the recorded test changed of the project's members. The test itself cancels the
        // analysis that holds the place.
        let [_, stepped, next, ..] = &*scene.case.calls else { panic!("too few calls") };
        assert_eq!(stepped.call, "runs.advance");
        scene.replay_where(stepped, next, |kind, is_new| is_new || kind != Kind::Runs).await;
        let next = scene.matching(Kind::Requests, |request| {
            text_at(request, "title") == "Direct Y" || text_at(request, "source.objectId") == "903"
        });
        let next = scene.run_of(RunKind::Analysis, &next.await[0]).await;
        let first = scene.run_of(RunKind::Analysis, &scene.request_of("901").await).await;
        for run in [&next, &first] {
            assert_holds(run, &[("status", "queued".into())]);
        }
        Some(OnePlace { scene, holder, conductor, next, first })
    }

    /// Lets the work that holds the place end, with its conductor's execution, and answers when the place was free.
    async fn frees(&self) -> i64 {
        self.runner.release();
        for _ in 0..5 {
            self.clock.pass(1_000).await;
            if self.step(&self.holder, &self.conductor, 5_000).await == StepOutcome::End {
                break;
            }
        }
        let status = text_at(&self.record(Kind::Runs, &self.holder).await, "status");
        assert!(matches!(&*status, "completed" | "cancelled"), "the work is {status}");
        self.conductors.end(&self.conductor);
        self.clock.now()
    }

    /// Runs the scheduled pass a minute later: the notice of the end was lost.
    async fn next_pass(&self) {
        let scheduled = self.passes(self.clock.now() + SCHEDULE_MS, 1, Vec::new()).await;
        scheduled.assert_handed_over();
    }

    /// The reads of ticket 901 that were sent from the instant on.
    fn reads_from(&self, from: i64) -> Vec<Read> {
        let mut reads = self.trackers.reads();
        reads.retain(|read| read.asks_for("901") && read.sent >= from);
        reads
    }

    /// Fails unless the run started once a read of ticket 901 was answered that was sent after the place freed.
    async fn assert_started_after_read(&self, run: &Object, freed_at: i64) {
        self.assert_started(&run.text("id")).await;
        let active_since = number_at(&self.record(Kind::Runs, &run.text("id")).await, "activeSince");
        let reads = self.reads_from(freed_at);
        let read = reads.iter().find(|read| read.is_answered).unwrap_or_else(|| panic!("{reads:?}"));
        assert!(active_since >= read.ended(), "active since {active_since}: {read:?}");
    }

    /// Fails unless the place went to the ticket of priority 1, and the other work goes on waiting.
    async fn assert_goes_to_first(&self, freed_at: i64) {
        self.assert_started_after_read(&self.first, freed_at).await;
        self.assert_still_queued(&self.next).await;
        assert_eq!(self.conductors.first_started(&self.next.text("id")), None);
    }

    /// Fails unless nothing of the first work and its request changed since `request`.
    async fn assert_first_untouched(&self, request: &Object) {
        self.assert_still_queued(&self.first).await;
        self.assert_unchanged(request).await;
        assert_eq!(self.conductors.first_started(&self.first.text("id")), None);
    }
}

#[test]
fn it_goes_to_the_ticket_of_priority_1_in_the_pass_of_the_notice_that_it_freed() {
    on_paused_clock(async || {
        let test = "goes to the priority-1 ticket in the pass the end of a conductor starts";
        let Some(place) = OnePlace::of(test, Answers::AtOnce).await else { return };
        let freed_at = place.frees().await;
        place.announce().await;
        place.assert_goes_to_first(freed_at).await;
    });
}

#[test]
fn it_goes_to_the_ticket_of_priority_1_in_the_next_scheduled_pass_once_the_notice_was_lost() {
    on_paused_clock(async || {
        for takes in [0, 1_000] {
            let test = format!(
                "goes to the priority-1 ticket in the next scheduled pass once that notice was lost (its tracker answers \
                 in {takes} ms)"
            );
            let Some(place) = OnePlace::of(&test, Answers::After(takes)).await else { return };
            let freed_at = place.frees().await;
            place.next_pass().await;
            place.assert_goes_to_first(freed_at).await;
        }
    });
}

#[test]
fn a_scheduled_pass_reads_the_ticket_of_priority_1_once_by_the_re_read_its_claim_starts() {
    on_paused_clock(async || {
        for takes in [1_000, 3_000] {
            let test = format!(
                "reads the priority-1 ticket once in that scheduled pass, by the re-read its claim tick starts (its \
                 tracker answers in {takes} ms)"
            );
            let Some(place) = OnePlace::of(&test, Answers::After(takes)).await else { return };
            let freed_at = place.frees().await;
            place.next_pass().await;
            place.assert_goes_to_first(freed_at).await;
            let first = place.record(Kind::Runs, &place.first.text("id")).await;
            let active_since = number_at(&first, "activeSince");
            let mut reads = place.trackers.reads();
            reads.retain(|read| read.scope == REPOSITORY && (freed_at..=active_since).contains(&read.sent));
            let [read] = &*reads else { panic!("{reads:?}") };
            assert!(read.object_ids == ["901"] && read.is_answered && read.took_ms() == takes, "{read:?}");
        }
    });
}

#[test]
fn it_goes_to_the_ticket_of_priority_1_before_one_of_priority_3_whose_tracker_answers_sooner() {
    on_paused_clock(async || {
        let test = "goes to the priority-1 ticket before a priority-3 ticket of another connection whose tracker answers \
                    sooner";
        let Some(place) = OnePlace::of(test, Answers::After(3_000)).await else { return };
        assert_eq!(text_at(&place.request_of("903").await, "id"), text_at(&place.next, "requestId"));
        place.cancel(&place.holder).await;
        let freed_at = place.frees().await;
        place.announce().await;
        place.assert_goes_to_first(freed_at).await;
        // A claim reads only the ticket of the work that would take the place.
        let reads = place.trackers.reads();
        assert!(!reads.iter().any(|read| read.asks_for("903")), "{reads:?}");
    });
}

#[test]
fn it_goes_to_the_ticket_of_priority_1_after_this_process_read_that_ticket_within_the_interval_before() {
    on_paused_clock(async || {
        let test = "goes to the priority-1 ticket after this process read that ticket within the interval before";
        let Some(place) = OnePlace::of(test, Answers::AtOnce).await else { return };
        // A scheduled pass reads the ticket while the place is still held.
        place.next_pass().await;
        let reads = place.trackers.reads();
        assert!(reads.iter().any(|read| read.answered("901")), "{reads:?}");
        place.assert_still_queued(&place.next).await;
        let freed_at = place.frees().await;
        place.announce().await;
        place.assert_goes_to_first(freed_at).await;
    });
}

#[test]
fn it_goes_to_the_work_after_the_ticket_of_priority_1_while_the_read_of_that_ticket_fails() {
    on_paused_clock(async || {
        let test = "goes to the work after it while the read of the priority-1 ticket fails, which changes nothing of that \
                    work";
        let Some(place) = OnePlace::of(test, Answers::AtOnce).await else { return };
        place.trackers.answer(REPOSITORY, Answers::Never);
        place.frees().await;
        let request = place.request_of("901").await;
        place.announce().await;
        assert_holds(&place.record(Kind::Runs, &place.next.text("id")).await, &[("status", "running".into())]);
        place.assert_first_untouched(&request).await;
    });
}

/// At the cap neither the work nor the free place is taken; what waited the longest does not come first afterwards.
#[test]
fn it_goes_to_nothing_at_the_daily_token_cap_and_to_the_ticket_of_priority_1_once_that_use_is_a_day_old() {
    on_paused_clock(async || {
        let test = "goes to the priority-1 ticket in the pass the end of a conductor starts";
        let Some(place) = OnePlace::of(test, Answers::AtOnce).await else { return };
        let freed_at = place.frees().await;
        place.spend(&place.holder, 400_000_000).await;
        place.announce().await;
        for run in [&place.next, &place.first] {
            place.assert_still_queued(run).await;
            assert_eq!(place.conductors.first_started(&run.text("id")), None);
        }
        place.clock.pass(24 * 60 * 60_000 + 1).await;
        place.announce().await;
        place.assert_goes_to_first(freed_at).await;
    });
}

/// What the recorded tests did to the administrator who had connected the tracker of ticket 901.
const OWNER_LOSSES: [&str; 2] = ["contributor", "removed"];

#[test]
fn it_goes_to_the_work_after_a_ticket_whose_connection_lost_its_owner_in_the_pass_of_the_notice() {
    on_paused_clock(async || {
        for loss in OWNER_LOSSES {
            let test = format!(
                "goes to the work after it in the pass the end of a conductor starts, which reads that ticket once (owner \
                 {loss})"
            );
            let Some(place) = OnePlace::of(&test, Answers::AtOnce).await else { return };
            let freed_at = place.frees().await;
            let request = place.request_of("901").await;
            place.announce().await;
            place.assert_started(&place.next.text("id")).await;
            place.assert_first_untouched(&request).await;
            // The tracker answered, but nobody the connection stands for may apply the answer.
            let reads = place.reads_from(freed_at);
            assert!(matches!(&*reads, [read] if read.is_answered), "{reads:?}");
        }
    });
}

#[test]
fn it_goes_to_the_work_after_a_ticket_whose_connection_lost_its_owner_in_the_next_scheduled_pass() {
    on_paused_clock(async || {
        for loss in OWNER_LOSSES {
            let test = format!(
                "goes to the work after it in the next scheduled pass once that notice was lost (owner {loss})"
            );
            let Some(place) = OnePlace::of(&test, Answers::AtOnce).await else { return };
            let freed_at = place.frees().await;
            let request = place.request_of("901").await;
            place.next_pass().await;
            place.assert_started_after_read(&place.next, freed_at).await;
            place.assert_first_untouched(&request).await;
        }
    });
}

#[test]
fn every_free_place_is_left_to_the_work_after_three_tickets_whose_connection_lost_its_owner() {
    on_paused_clock(async || {
        let test = "leaves every free place to the work after three such tickets in the next scheduled pass";
        let Some(scene) = Scene::at(test, 3).await else { return };
        let mut waiting_first = Vec::new();
        for object_id in ["911", "912", "913"] {
            scene.tracker.set_ticket(object_id, waiting(1, object_id.parse().expect("a number")));
            let request = scene.request_of(object_id).await;
            waiting_first.push((scene.run_of(RunKind::Analysis, &request).await, request));
        }
        let next = scene.run_of(RunKind::Analysis, &scene.request_titled("Direct Y").await).await.text("id");
        scene.passes(scene.clock.now(), 1, Vec::new()).await.assert_handed_over();
        scene.assert_started(&next).await;
        assert_eq!(scene.conductors.started_runs(), [next]);
        for (run, request) in waiting_first {
            scene.assert_still_queued(&run).await;
            scene.assert_unchanged(&request).await;
        }
    });
}
