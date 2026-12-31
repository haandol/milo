//! Work that has to stop between the passes of a schedule: the notice of the stop is lost, and the next pass judges it.

use std::sync::Arc;

use control::TERMINATION_GRACE_MS;
use control_testkit::{ConductedWork, Happening, Notice, Schedule, at, on_paused_clock, text_at};
use futures::FutureExt;

use crate::lost_work::{allowance_end, assert_in_time, assert_marked_after_the_grace, conducted_work, lost_work};

/// Four scheduled passes from `start`.
fn four_passes(start: i64, happenings: Vec<Happening>, notices: Vec<Notice>) -> Schedule {
    Schedule { start, passes: 4, happenings, notices, ..Schedule::default() }
}

/// The same, until the work runs no more.
fn until_it_ended(work: &Arc<ConductedWork>, schedule: Schedule) -> Schedule {
    let work = work.clone();
    let is_settled = move || {
        let work = work.clone();
        async move { !work.is_running().await }.boxed()
    };
    Schedule { is_settled: Some(Box::new(is_settled)), ..schedule }
}

/// The running executions cannot be listed from then on.
fn unreadable(work: &Arc<ConductedWork>, at: i64) -> Happening {
    let work = work.clone();
    Happening::new(at, async move {
        let conductors = &work.dispatch.conductors;
        conductors.refuse_lists();
    })
}

/// A notification that starts a pass, and tells of no end.
fn announced(at: i64) -> Notice {
    Notice { at, ended: None }
}

/// The delivered end of the first conductor.
fn end_delivered(work: &ConductedWork, at: i64) -> Notice {
    Notice { at, ended: Some(work.conductor.clone()) }
}

/// Fails unless a second conductor stopped the cancelled work in time.
async fn assert_stopped_by_the_next_conductor(work: &ConductedWork) {
    let ended_at = work.assert_ended("cancelled").await;
    assert_in_time(work, work.stop(), ended_at).await;
    assert_eq!(work.conductors_started().len(), 2);
}

/// Fails unless a second conductor stopped the work within the grace of the end of its allowance.
async fn assert_ended_with_its_allowance(work: &ConductedWork, end: i64) {
    let ended_after = work.assert_ended("failed").await - end;
    assert!((0..=TERMINATION_GRACE_MS).contains(&ended_after), "ended {ended_after} ms after its allowance");
    assert_eq!(work.conductors_started().len(), 2);
}

#[test]
fn a_run_cancelled_between_passes_is_marked_unconfirmed_when_the_executions_cannot_be_read() {
    on_paused_clock(async || {
        for cancelled_at in [5_000, 20_000, 25_000, 29_000, 45_000] {
            let Some(work) = lost_work().await else { return };
            let start = work.dispatch.clock.now();
            let happenings = vec![unreadable(&work, start), work.cancelled(start + cancelled_at)];
            work.schedule(until_it_ended(&work, four_passes(start, happenings, vec![]))).await;
            assert_marked_after_the_grace(&work).await;
        }
    });
}

#[test]
fn a_run_cancelled_between_passes_is_stopped_in_time_though_its_young_conductor_ended() {
    on_paused_clock(async || {
        for cancelled_at in [10_000, 20_000, 40_000] {
            let Some(work) = lost_work().await else { return };
            let start = work.dispatch.clock.now();
            let happenings = vec![work.cancelled(start + cancelled_at)];
            work.schedule(until_it_ended(&work, four_passes(start, happenings, vec![]))).await;
            assert_stopped_by_the_next_conductor(&work).await;
        }
    });
}

#[test]
fn a_run_whose_conductor_ends_after_a_pass_is_stopped_in_time_once_it_is_cancelled() {
    on_paused_clock(async || {
        for (ends_at, cancelled_at) in [(2_000, 5_000), (5_000, 20_000), (30_000, 40_000), (2_000, 55_000)] {
            let Some(work) = conducted_work().await else { return };
            let start = work.dispatch.clock.now();
            let happenings = vec![work.conductor_ends(start + ends_at), work.cancelled(start + cancelled_at)];
            let passes = four_passes(start, happenings, vec![announced(start + ends_at)]);
            work.schedule(until_it_ended(&work, passes)).await;
            assert_stopped_by_the_next_conductor(&work).await;
        }
    });
}

#[test]
fn a_run_whose_conductor_ends_after_a_pass_is_stopped_in_time_once_its_allowance_ends() {
    on_paused_clock(async || {
        for ends_at in [2_000, 5_000] {
            let Some(work) = conducted_work().await else { return };
            let end = allowance_end(&work).await;
            let start = end - 20_000;
            let happenings = vec![work.conductor_ends(start + ends_at)];
            let passes = four_passes(start, happenings, vec![announced(start + ends_at)]);
            work.schedule(until_it_ended(&work, passes)).await;
            assert_ended_with_its_allowance(&work, end).await;
        }
    });
}

#[test]
fn a_run_cancelled_after_its_conductor_ended_unseen_is_marked_unconfirmed() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let start = work.dispatch.clock.now();
        let happenings = vec![
            work.conductor_ends(start + 5_000),
            unreadable(&work, start + 5_000),
            work.cancelled(start + 10_000),
        ];
        let passes = four_passes(start, happenings, vec![announced(start + 5_000)]);
        work.schedule(until_it_ended(&work, passes)).await;
        assert_marked_after_the_grace(&work).await;
    });
}

#[test]
fn cancelled_work_is_left_to_its_live_conductor_when_another_ones_end_starts_a_pass() {
    on_paused_clock(async || {
        // The end is that of another machine's execution or of a conductor no run names.
        for ended in [None, Some("another-conductor".to_owned())] {
            let Some(work) = conducted_work().await else { return };
            let start = work.dispatch.clock.now();
            let before = at(&work.record().await, "conductor").clone();
            let notices = [2_000, 6_000]
                .map(|after| Notice { at: start + after, ended: ended.clone() })
                .into_iter()
                .collect();
            work.schedule(four_passes(start, vec![work.cancelled(start + 5_000)], notices)).await;
            assert_eq!(*at(&work.record().await, "conductor"), before);
            work.assert_left_to_its_conductor().await;
        }
    });
}

#[test]
fn a_run_whose_ended_conductor_is_still_listed_is_stopped_in_time_once_it_is_cancelled() {
    on_paused_clock(async || {
        for (ends_at, cancelled_at) in [(2_000, 5_000), (5_000, 20_000), (2_000, 55_000), (2_000, 110_000)] {
            let Some(work) = conducted_work().await else { return };
            let start = work.dispatch.clock.now();
            let happenings = vec![work.cancelled(start + cancelled_at)];
            let passes = four_passes(start, happenings, vec![end_delivered(&work, start + ends_at)]);
            work.schedule(until_it_ended(&work, passes)).await;
            assert_stopped_by_the_next_conductor(&work).await;
        }
    });
}

#[test]
fn a_run_whose_ended_conductor_is_still_listed_is_stopped_in_time_once_its_allowance_ends() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let end = allowance_end(&work).await;
        let start = end - 20_000;
        let passes = four_passes(start, vec![], vec![end_delivered(&work, start + 2_000)]);
        work.schedule(until_it_ended(&work, passes)).await;
        assert_ended_with_its_allowance(&work, end).await;
    });
}

#[test]
fn a_run_cancelled_after_its_conductors_delivered_end_stops_in_time_though_the_executions_cannot_be_read() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let start = work.dispatch.clock.now();
        let happenings = vec![unreadable(&work, start + 5_000), work.cancelled(start + 10_000)];
        let passes = four_passes(start, happenings, vec![end_delivered(&work, start + 5_000)]);
        work.schedule(until_it_ended(&work, passes)).await;
        // While the executions cannot be read, nobody can tell that the new conductor follows the work, so a pass may mark
        // the end unconfirmed instead once the grace is over.
        let is_marked = text_at(&work.record().await, "status") == "unknown";
        let ended_at = if is_marked { work.assert_marked().await } else { work.assert_ended("cancelled").await };
        assert_in_time(&work, work.stop(), ended_at).await;
        assert_eq!(work.conductors_started().len(), 2);
    });
}

#[test]
fn running_work_gets_a_new_conductor_once_the_end_of_its_own_is_delivered_though_it_is_still_listed() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let start = work.dispatch.clock.now();
        let passes = four_passes(start, vec![], vec![end_delivered(&work, start + 2_000)]);
        work.dispatch.schedule(passes).await;
        assert!(work.is_running().await);
        let next = text_at(&work.record().await, "conductor.id");
        assert_eq!(work.conductors_started(), [work.conductor.clone(), next]);
        work.assert_nothing_else();
    });
}
