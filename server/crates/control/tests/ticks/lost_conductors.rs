//! Work without a ticket whose conductor ends between ticks: who stops it, and by when its end is known or shown as
//! unconfirmed.

use std::ops::Deref;
use std::sync::Arc;

use control::{SCHEDULE_MS, TERMINATION_GRACE_MS};
use control_testkit::{ConductedWork, Happening, Notice, Schedule, assert_holds, on_paused_clock};
use futures::FutureExt;

/// Running code work of a request without a ticket. The first of the scheduled passes comes at `start`.
struct TicketlessWork {
    work: Arc<ConductedWork>,
    start: i64,
}

impl Deref for TicketlessWork {
    type Target = ConductedWork;

    fn deref(&self) -> &ConductedWork {
        &self.work
    }
}

impl TicketlessWork {
    async fn new(test: &str) -> Option<TicketlessWork> {
        let test = format!("ticketless work whose conductor ends between ticks > {test}");
        let work = ConductedWork::at(&test).await?;
        let start = work.dispatch.clock.now();
        Some(TicketlessWork { work, start })
    }

    /// A person cancels the work.
    fn cancel(&self, at: i64) -> Happening {
        self.work.cancelled(self.start + at)
    }

    /// The conductor's execution ends.
    fn end(&self, at: i64) -> Happening {
        self.work.conductor_ends(self.start + at)
    }

    /// The same, and the running executions cannot be listed from then on.
    fn end_unseen(&self, at: i64) -> Happening {
        let work = self.work.clone();
        Happening::new(self.start + at, async move {
            work.dispatch.conductors.end(&work.conductor);
            work.dispatch.conductors.refuse_lists();
        })
    }

    /// Lets the running executions list the conductor until then, after its execution ended.
    fn list_until(&self, until: i64) {
        let (clock, conductor, until) = (self.dispatch.clock.clone(), self.conductor.clone(), self.start + until);
        self.dispatch.conductors.answer_live(move |mut running| {
            if clock.now() < until {
                running.insert(conductor.clone());
            }
            Ok(Some(running))
        });
    }

    fn announcement(&self, at: i64) -> Notice {
        Notice { at: self.start + at, ended: None }
    }

    /// Runs three scheduled passes at most, until the work runs no more. Every pass must hand over in time.
    async fn passes(&self, happenings: Vec<Happening>, notices: Vec<Notice>) {
        let work = self.work.clone();
        let is_settled = move || {
            let work = work.clone();
            async move { !work.is_running().await }.boxed()
        };
        let schedule = Schedule { is_settled: Some(Box::new(is_settled)), ..Schedule::default() };
        self.schedule(Schedule { happenings, notices, ..schedule }).await;
    }

    async fn schedule(&self, schedule: Schedule) {
        let schedule = Schedule { start: self.start, passes: 3, latency_ms: 200, ..schedule };
        self.work.schedule(schedule).await.assert_handed_over();
    }

    /// The first judgement that saw the stop.
    fn first_judged(&self) -> i64 {
        let judged = self.dispatch.runs.judgements();
        *judged.iter().find(|at| **at >= self.stop()).unwrap_or_else(|| panic!("none after the stop: {judged:?}"))
    }

    /// Fails unless the work was cancelled. Answers when it ended, after the stop.
    async fn assert_stopped(&self) -> i64 {
        self.assert_ended("cancelled").await - self.stop()
    }

    /// Fails unless the end of the work shows as unconfirmed, with its conductor in place. Answers when it was marked, after
    /// the stop.
    async fn assert_unconfirmed(&self) -> i64 {
        let marked_at = self.assert_marked().await;
        self.assert_first_conductor_kept().await;
        assert_holds(&self.record().await, &[("cancelRequested", true.into())]);
        marked_at - self.stop()
    }
}

#[test]
fn a_cancelled_run_that_lost_its_conductor_stops_within_30_seconds_of_the_next_tick_that_judges_it() {
    on_paused_clock(async || {
        let times = [(2_000, 5_000), (5_000, 20_000), (30_000, 40_000), (2_000, 55_000), (50_000, 57_000)];
        for (ends_at, cancelled_at) in times {
            let test = format!(
                "stops a run whose conductor ended {ends_at} ms into a minute and that was cancelled at {cancelled_at} ms \
                 within 30 seconds of the next tick that judged it"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            work.passes(vec![work.end(ends_at), work.cancel(cancelled_at)], vec![]).await;
            let judged_after = work.first_judged() - work.stop();
            assert!(judged_after <= SCHEDULE_MS, "first judged {judged_after} ms after the stop");
            // A stop judged only after its grace gives the new conductor those 30 seconds from the judgement.
            let first_deadline = if judged_after < TERMINATION_GRACE_MS { 0 } else { judged_after };
            let ended_after = work.assert_stopped().await;
            assert!(
                ended_after <= first_deadline + TERMINATION_GRACE_MS,
                "{ends_at}/{cancelled_at}: judged {judged_after} ms and ended {ended_after} ms after the stop"
            );
        }
    });
}

#[test]
fn a_cancelled_run_stops_within_its_grace_when_the_end_of_its_conductor_is_delivered() {
    on_paused_clock(async || {
        let test = "stops a run within 30 seconds of its cancellation when the end of its conductor is delivered";
        let Some(work) = TicketlessWork::new(test).await else { return };
        // The announcement of the cancellation is lost.
        let delivered = Notice { at: work.start + 5_000, ended: Some(work.conductor.clone()) };
        work.passes(vec![work.end(5_000), work.cancel(3_000)], vec![delivered]).await;
        let ended_after = work.assert_stopped().await;
        assert!(ended_after <= TERMINATION_GRACE_MS, "ended {ended_after} ms after the stop");
    });
}

#[test]
fn a_run_is_marked_unconfirmed_after_its_grace_when_the_running_executions_cannot_be_read() {
    on_paused_clock(async || {
        for cancelled_at in [40_000, 27_000] {
            let test = format!(
                "marks a run cancelled {cancelled_at} ms into a minute unconfirmed when its conductor ended and the running \
                 executions cannot be read, never before its grace"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            work.passes(vec![work.end_unseen(5_000), work.cancel(cancelled_at)], vec![]).await;
            // Its conductor may still run as far as anyone can read.
            let marked_after = work.assert_unconfirmed().await;
            assert!(marked_after >= TERMINATION_GRACE_MS, "marked {marked_after} ms after the stop");
            let judged_after = work.first_judged() - work.stop();
            assert!(marked_after - judged_after <= TERMINATION_GRACE_MS, "marked {marked_after} ms after the stop");
        }
    });
}

#[test]
fn a_cancelled_run_is_left_to_its_live_conductor_across_ticks() {
    on_paused_clock(async || {
        let test = "leaves a cancelled run its live conductor follows to that conductor across ticks";
        let Some(work) = TicketlessWork::new(test).await else { return };
        work.schedule(Schedule { happenings: vec![work.cancel(5_000)], ..Schedule::default() }).await;
        work.assert_left_to_its_conductor().await;
    });
}

#[test]
fn an_announced_cancellation_stops_the_run_in_its_grace_while_the_list_still_names_the_ended_conductor() {
    on_paused_clock(async || {
        for interval in [30_000, 600_000] {
            let test = format!(
                "stops a run within 30 seconds of its announced cancellation while the running executions still list its \
                 ended conductor (interval {interval} ms)"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            // The notice of the end is lost, and the list names the conductor until 2.5 seconds after the stop.
            work.list_until(3_500);
            work.passes(vec![work.end(500), work.cancel(1_000)], vec![work.announcement(1_000)]).await;
            let ended_after = work.assert_stopped().await;
            assert!(ended_after <= TERMINATION_GRACE_MS, "ended {ended_after} ms after the stop");
        }
    });
}

#[test]
fn a_run_whose_notices_are_all_lost_stops_within_30_seconds_of_its_first_judgement() {
    on_paused_clock(async || {
        for interval in [30_000, 600_000] {
            let test = format!(
                "stops a run within 30 seconds of the first judgement when every notice is lost and the running executions \
                 still list its ended conductor (interval {interval} ms)"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            // The conductor ends right before the next scheduled pass, whose first tick still finds it listed.
            let caught_up = 59_500 + 3_000;
            work.list_until(caught_up);
            work.passes(vec![work.cancel(20_000), work.end(59_500)], vec![]).await;
            let first_judged = work.first_judged();
            assert!(first_judged < work.start + caught_up, "first judged {} ms in", first_judged - work.start);
            let ended_after = work.assert_stopped().await;
            let judged_after = first_judged - work.stop();
            assert!(
                ended_after - judged_after <= TERMINATION_GRACE_MS,
                "judged {judged_after} ms and ended {ended_after} ms after the stop"
            );
        }
    });
}

#[test]
fn a_run_is_marked_unconfirmed_at_its_grace_end_when_the_list_lags_past_a_new_conductors_chance() {
    on_paused_clock(async || {
        for lag in [21_000, 25_000, 29_000] {
            let test = format!(
                "marks a run unconfirmed at its grace end, with no new conductor, when the running executions list its \
                 ended conductor for {lag} ms after its announced cancellation"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            // The notice of the end is lost, and the list catches up once a new conductor could stop the work only late.
            work.list_until(1_000 + lag);
            work.passes(vec![work.end(500), work.cancel(1_000)], vec![work.announcement(1_000)]).await;
            let marked_after = work.assert_unconfirmed().await;
            assert!(marked_after >= TERMINATION_GRACE_MS, "marked {marked_after} ms after the stop");
            let judged_after = work.first_judged() - work.stop();
            assert!(marked_after - judged_after <= TERMINATION_GRACE_MS, "marked {marked_after} ms after the stop");
        }
    });
}

#[test]
fn a_notification_too_late_for_a_new_conductor_marks_the_run_unconfirmed_by_its_grace_end() {
    on_paused_clock(async || {
        // The first step of a conductor comes two seconds after it was recorded: one recorded this close to the deadline
        // could stop the work only after it.
        for (lag, other) in [(25_000, 29_000), (22_000, 28_500)] {
            let test = format!(
                "marks a run unconfirmed by its grace end, with no new conductor, when the list names its ended conductor \
                 for {lag} ms after its announced cancellation and another notification is judged {other} ms after it"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            work.list_until(1_000 + lag);
            let notices = vec![work.announcement(1_000), work.announcement(1_000 + other)];
            work.passes(vec![work.end(500), work.cancel(1_000)], notices).await;
            let marked_after = work.assert_unconfirmed().await;
            assert!(marked_after <= TERMINATION_GRACE_MS, "marked {marked_after} ms after the stop");
        }
    });
}

#[test]
fn a_stop_first_judged_after_its_grace_is_marked_unconfirmed_within_30_seconds_of_that_judgement() {
    on_paused_clock(async || {
        for other in [29_500, 28_500] {
            let test = format!(
                "marks a run unconfirmed within 30 seconds of its first judgement, with no new conductor, when every notice is \
                 lost, the list names its ended conductor for 25 seconds after that judgement and a notification is judged \
                 {other} ms after it"
            );
            let Some(work) = TicketlessWork::new(&test).await else { return };
            // Both notices are lost, so the next scheduled pass judges the stop first, once it has the lease.
            let first = SCHEDULE_MS + 200;
            work.list_until(first + 25_000);
            let notices = vec![work.announcement(SCHEDULE_MS + other)];
            work.passes(vec![work.end(500), work.cancel(1_000)], notices).await;
            assert_eq!(work.first_judged(), work.start + first);
            let marked_after = work.assert_unconfirmed().await;
            let after_judgement = work.stop() + marked_after - work.first_judged();
            assert!(
                after_judgement <= TERMINATION_GRACE_MS,
                "marked {after_judgement} ms after the first judgement"
            );
        }
    });
}

#[test]
fn a_new_conductor_stops_the_run_in_its_grace_when_the_list_catches_up_in_time() {
    on_paused_clock(async || {
        let test = "still hands work whose ended conductor left the list in time to a new conductor that stops it within the \
                    grace";
        let Some(work) = TicketlessWork::new(test).await else { return };
        // The list catches up 15 seconds after the stop, and a notification is judged at 18 seconds.
        work.list_until(16_000);
        let notices = vec![work.announcement(1_000), work.announcement(19_000)];
        work.passes(vec![work.end(500), work.cancel(1_000)], notices).await;
        let ended_after = work.assert_stopped().await;
        assert!(ended_after <= TERMINATION_GRACE_MS, "ended {ended_after} ms after the stop");
        assert_eq!(work.conductors_started().len(), 2);
    });
}
