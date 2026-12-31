//! Work that has to stop while a pass is busy: a pass judges stops beside whatever takes it long.

use std::sync::Arc;

use control::{PassOptions, TERMINATION_GRACE_MS};
use control_testkit::{ConductedWork, assert_holds, number_at, on_paused_clock};
use tokio::task::JoinHandle;

use crate::loop_work::LoopWork;
use crate::lost_work::{allowance_end, assert_marked_after_the_grace, conducted_work_with_loop};

/// Work whose conductor ended, in a world whose loop is busy for this long within each of its passes and beside it.
async fn lost_work_of_a_busy_loop(within_ms: i64, beside_ms: i64) -> Option<Arc<ConductedWork>> {
    let (work, loop_work) = conducted_work_with_loop().await?;
    work.dispatch.conductors.end(&work.conductor);
    keep_busy(&work, &loop_work, within_ms, beside_ms);
    Some(work)
}

fn keep_busy(work: &ConductedWork, loop_work: &LoopWork, within_ms: i64, beside_ms: i64) {
    for (hook, ms) in [(&loop_work.within, within_ms), (&loop_work.beside, beside_ms)] {
        let clock = work.dispatch.clock.clone();
        hook.wait(move |()| {
            let clock = clock.clone();
            async move {
                clock.pass(ms).await;
                Ok(())
            }
        });
    }
}

/// A person cancels the work this long from now, whatever a pass does then.
fn cancelled_in(work: &Arc<ConductedWork>, ms: i64) -> JoinHandle<()> {
    let work = work.clone();
    tokio::spawn(async move {
        work.dispatch.clock.pass(ms).await;
        work.cancel().await;
    })
}

/// Fails unless the pass gave the work to a new conductor in the grace of the stop, and did nothing else for it.
async fn assert_handed_on(work: &ConductedWork, stop: i64) {
    let run = work.record().await;
    assert_holds(&run, &[("status", "running".into()), ("conductor.confirmed", true.into())]);
    let started = work.conductors_started();
    assert_eq!(started.len(), 2);
    assert_holds(&run, &[("conductor.id", (&*started[1]).into())]);
    let handed_after = number_at(&run, "conductor.since") - stop;
    assert!((0..=TERMINATION_GRACE_MS).contains(&handed_after), "handed on {handed_after} ms after the stop");
    work.assert_nothing_else();
}

#[test]
fn work_whose_allowance_ends_while_a_pass_waits_gets_a_new_conductor_in_its_grace() {
    on_paused_clock(async || {
        let Some((work, loop_work)) = conducted_work_with_loop().await else { return };
        keep_busy(&work, &loop_work, 0, 90_000);
        let end = allowance_end(&work).await;
        // Its conductor still runs as the pass begins, and ends a second before the allowance does.
        work.dispatch.clock.until(end - 52_000).await;
        let ending = work.clone();
        let ended = tokio::spawn(async move {
            ending.dispatch.clock.until(end - 1_000).await;
            ending.dispatch.conductors.end(&ending.conductor);
        });
        work.dispatch.pass(PassOptions::default()).await;
        ended.await.unwrap();
        assert_handed_on(&work, end).await;
    });
}

#[test]
fn work_cancelled_while_a_pass_is_busy_gets_a_new_conductor_in_its_grace() {
    on_paused_clock(async || {
        // The pass waits for what goes on beside its tick, or its tick reads before it claims any work.
        for (within_ms, beside_ms) in [(0, 65_000), (45_000, 0)] {
            let Some(work) = lost_work_of_a_busy_loop(within_ms, beside_ms).await else { return };
            let cancelled = cancelled_in(&work, 5_000);
            work.dispatch.pass(PassOptions::default()).await;
            cancelled.await.unwrap();
            assert_handed_on(&work, work.stop()).await;
        }
    });
}

#[test]
fn work_no_conductor_can_follow_is_marked_unconfirmed_in_its_grace_while_a_pass_is_busy() {
    on_paused_clock(async || {
        let Some(work) = lost_work_of_a_busy_loop(0, 45_000).await else { return };
        work.dispatch.conductors.lose_starts(true);
        let cancelled = cancelled_in(&work, 5_000);
        work.dispatch.pass(PassOptions::default()).await;
        cancelled.await.unwrap();
        let marked_after = work.assert_marked().await - work.stop();
        assert!((0..=TERMINATION_GRACE_MS).contains(&marked_after), "marked {marked_after} ms after the stop");
        assert_holds(&work.record().await, &[("cancelRequested", true.into())]);
    });
}

#[test]
fn work_cancelled_while_a_pass_waits_is_marked_as_its_grace_ends_when_the_executions_cannot_be_read() {
    on_paused_clock(async || {
        let Some(work) = lost_work_of_a_busy_loop(0, 115_000).await else { return };
        let conductors = &work.dispatch.conductors;
        conductors.refuse_lists();
        // Between two judgements beside the wait.
        let cancelled = cancelled_in(&work, 73_000);
        work.dispatch.pass(PassOptions::default()).await;
        cancelled.await.unwrap();
        assert_marked_after_the_grace(&work).await;
        assert_eq!(work.assert_marked().await - work.stop(), TERMINATION_GRACE_MS);
    });
}
