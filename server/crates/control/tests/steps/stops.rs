//! Work that has to stop while no live conductor follows it, judged in one pass.

use std::collections::HashSet;

use control::{HANDOFF_MS, TERMINATION_GRACE_MS};
use control_testkit::{Schedule, assert_holds, on_paused_clock, text_at};
use cstore::TaskKind;
use ports::StepOutcome;
use work_domain::runs::ReviewWork;

use crate::lost_work::{allowance_end, assert_marked_after_the_grace, conducted_work, lost_work, pass};

#[test]
fn a_cancelled_run_whose_conductor_ended_gets_a_new_one_at_once_which_stops_it_in_its_grace() {
    on_paused_clock(async || {
        let Some(work) = lost_work().await else { return };
        work.dispatch.clock.pass(5_000).await;
        let stop = work.cancel().await;
        // Long before a run that need not stop would get another conductor, whose step follows the same execution.
        let schedule = Schedule { start: stop + 1_000, passes: 1, ..Schedule::default() };
        work.schedule(schedule).await;
        let ended_at = work.assert_ended("cancelled").await;
        assert!(ended_at - stop <= TERMINATION_GRACE_MS, "ended {} ms after the stop", ended_at - stop);
        assert_eq!(work.conductors_started().len(), 2);
    });
}

#[test]
fn a_cancelled_run_that_no_conductor_can_follow_is_marked_unconfirmed_by_the_end_of_its_grace() {
    on_paused_clock(async || {
        let Some(work) = lost_work().await else { return };
        let (dispatch, clock) = (&work.dispatch, &work.dispatch.clock);
        dispatch.conductors.lose_starts(true);
        clock.pass(5_000).await;
        let stop = work.cancel().await;
        clock.until(stop + 1_000).await;
        // The pass waits for the end of the grace.
        pass(&work).await;
        let marked_at = work.assert_marked().await;
        let marked_after = marked_at - stop;
        assert!((0..=TERMINATION_GRACE_MS).contains(&marked_after), "marked {marked_after} ms after the stop");
        // It keeps its place and the reservation of its change: the same work is that run.
        let marked = work.record().await;
        assert_holds(&marked, &[("cancelRequested", true.into())]);
        let (project, request) = (text_at(&marked, "projectId"), text_at(&marked, "requestId"));
        let runs = &dispatch.services.runs;
        let again =
            runs.enqueue(&dispatch.ctx, "admin", &project, TaskKind::Change, Some(&request), ReviewWork::default());
        assert_eq!(again.await.expect("the work of the change").value.id, work.run);
        assert_eq!(work.record().await, marked);
    });
}

#[test]
fn a_run_whose_allowance_ended_between_passes_is_marked_unconfirmed_in_its_grace_when_no_conductor_runs() {
    on_paused_clock(async || {
        // How long after a pass the allowance ends. They come a minute apart.
        for offset in [0, 10_000, 25_000, 40_000, 55_000] {
            let Some(work) = lost_work().await else { return };
            work.dispatch.conductors.lose_starts(true);
            let end = allowance_end(&work).await;
            for minute in 0..4 {
                work.dispatch.clock.until(end - offset + minute * 60_000).await;
                pass(&work).await;
                if !work.is_running().await {
                    break;
                }
            }
            let marked_after = work.assert_marked().await - end;
            assert!(
                (0..=TERMINATION_GRACE_MS).contains(&marked_after),
                "{offset}: marked {marked_after} ms after it"
            );
        }
    });
}

#[test]
fn a_cancelled_run_is_marked_unconfirmed_as_its_grace_ends_when_the_running_executions_cannot_be_read() {
    on_paused_clock(async || {
        let Some(work) = lost_work().await else { return };
        let conductors = &work.dispatch.conductors;
        conductors.refuse_lists();
        work.dispatch.clock.pass(5_000).await;
        let stop = work.cancel().await;
        work.dispatch.clock.until(stop + 1_000).await;
        pass(&work).await;
        assert_marked_after_the_grace(&work).await;
        assert_eq!(work.assert_marked().await - stop, TERMINATION_GRACE_MS);
    });
}

#[test]
fn stopping_work_is_left_to_its_live_conductor_even_after_its_grace() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        work.dispatch.clock.pass(5_000).await;
        let stop = work.cancel().await;
        work.dispatch.clock.until(stop + TERMINATION_GRACE_MS + 1_000).await;
        pass(&work).await;
        assert_holds(&work.record().await, &[("status", "running".into()), ("stage", "stopping".into())]);
        work.assert_first_conductor_kept().await;
    });
}

/// The runtime does not confirm the end of the work, and the step's process may be frozen once it answers.
#[test]
fn a_step_whose_work_does_not_end_in_its_grace_waits_a_few_seconds_more_for_its_stop() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let (runner, clock) = (&work.dispatch.runner, &work.dispatch.clock);
        runner.ignore_cancellations();
        let following = work.clone();
        let step =
            tokio::spawn(
                async move { following.dispatch.step(&following.run, &following.conductor, 120_000).await },
            );
        clock.pass(5_000).await;
        let stop = work.cancel().await;
        assert_eq!(step.await.expect("the step"), StepOutcome::End);
        let answered_at = clock.now();
        assert_eq!(runner.cancelled(), [&*work.execution]);
        // The wait changes neither the record nor its time.
        assert_eq!(work.assert_marked().await, stop + TERMINATION_GRACE_MS);
        assert_eq!(answered_at - stop, TERMINATION_GRACE_MS + 5_000);
    });
}

#[test]
fn work_its_live_conductor_follows_is_judged_once_in_a_pass_which_ends_at_once() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let started = work.dispatch.clock.now();
        pass(&work).await;
        let mut judged_at = work.dispatch.runs.judgements();
        judged_at.dedup();
        assert_eq!((judged_at, work.dispatch.clock.now()), (vec![started], started));
        assert!(work.is_running().await);
        work.assert_first_conductor_kept().await;
    });
}

#[test]
fn a_notified_pass_marks_work_in_its_grace_when_every_conductor_it_gives_it_ends_before_the_first_step() {
    on_paused_clock(async || {
        let Some(work) = lost_work().await else { return };
        // Nothing tells of those ends either.
        work.dispatch.conductors.answer_live(|_| Ok(Some(HashSet::new())));
        work.dispatch.clock.pass(5_000).await;
        let stop = work.cancel().await;
        work.dispatch.clock.until(stop + 1_000).await;
        work.dispatch.notified_pass().await.expect("a pass that ends");
        assert!(work.conductors_started().len() > 1, "the pass gave the work no conductor");
        let marked_after = work.assert_marked().await - stop;
        assert!((0..=TERMINATION_GRACE_MS).contains(&marked_after), "marked {marked_after} ms after the stop");
    });
}

#[test]
fn a_notified_pass_watches_a_stop_it_knows_of_past_its_own_grace() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let clock = &work.dispatch.clock;
        clock.pass(5_000).await;
        let stop = work.cancel().await;
        // The conductor, which the pass leaves the work to, ends only then without having stopped it, and nothing tells.
        let ends_at = stop + TERMINATION_GRACE_MS + HANDOFF_MS + 1_000;
        let ending = work.clone();
        let end = tokio::spawn(async move {
            ending.dispatch.clock.until(ends_at).await;
            ending.dispatch.conductors.end(&ending.conductor);
        });
        clock.until(stop + 1_000).await;
        work.dispatch.notified_pass().await.expect("a pass that ends");
        end.await.expect("the end of the conductor");
        let marked_after = work.assert_marked().await - ends_at;
        assert!((0..=10_000).contains(&marked_after), "marked {marked_after} ms after its conductor ended");
    });
}
