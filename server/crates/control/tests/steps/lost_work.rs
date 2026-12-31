use std::sync::Arc;

use control::{PassOptions, TERMINATION_GRACE_MS};
use control_testkit::{ConductedWork, World, assert_holds, number_at, recorded};
use cstore::Run;
use store::Kind;

use crate::loop_work::LoopWork;

/// The recorded test whose work these begin with. No connection of its project is polled.
const TEST: &str = "gives a cancelled run whose conductor ended a new conductor at once";

/// Code work whose first conductor's execution ended after its first step, which nothing told Milo.
pub async fn lost_work() -> Option<Arc<ConductedWork>> {
    let work = conducted_work().await?;
    work.dispatch.conductors.end(&work.conductor);
    Some(work)
}

/// The work while its first conductor still runs.
pub async fn conducted_work() -> Option<Arc<ConductedWork>> {
    ConductedWork::at(TEST).await
}

/// The same with what the control loop does within its passes and beside them.
pub async fn conducted_work_with_loop() -> Option<(Arc<ConductedWork>, Arc<LoopWork>)> {
    let case = recorded().case(TEST);
    let mut world = World::at(case.call("runs.advance", 0), |all| all).await?;
    let loop_work = LoopWork::of(&mut world);
    Some((ConductedWork::over(world, case).await, loop_work))
}

/// Runs a pass that does not wait for what goes on beside its tick.
pub async fn pass(work: &ConductedWork) {
    work.dispatch.pass(PassOptions { budget_ms: 0, ..PassOptions::default() }).await;
}

/// When the work's allowance of active time ends, if it goes on.
pub async fn allowance_end(work: &ConductedWork) -> i64 {
    let run = work.dispatch.run(&work.run).await;
    let runs: Vec<Run> = work
        .dispatch
        .list(Kind::Runs)
        .await
        .into_iter()
        .map(|run| jsjson::from_value(run.into()).unwrap())
        .collect();
    let now = work.dispatch.clock.now();
    let used = rules::budget::used(&runs, &run, now as f64).expect("what the work used");
    now + (rules::budget::run_budget(&run).limits.active_ms - used.active_ms) as i64
}

/// Fails unless the work that had to stop at `stop` ended at `ended_at` in time: by the end of its grace, or, when the stop
/// was first judged only after its grace, as when every notice of it was lost, within as long of that judgement, which the
/// run keeps.
pub async fn assert_in_time(work: &ConductedWork, stop: i64, ended_at: i64) {
    let run = work.record().await;
    assert_holds(&run, &[("stopJudged.stop", stop.into())]);
    let judged = number_at(&run, "stopJudged.at");
    let grace_end = stop + TERMINATION_GRACE_MS;
    let deadline = if judged < grace_end { grace_end } else { judged + TERMINATION_GRACE_MS };
    assert!(
        (judged..=deadline).contains(&ended_at),
        "judged {} ms and ended {} ms after the stop",
        judged - stop,
        ended_at - stop
    );
}

/// Fails unless the work was marked unconfirmed in time and only once its grace was over, as its first conductor may still
/// run, and is left to that conductor.
pub async fn assert_marked_after_the_grace(work: &ConductedWork) {
    let (stop, marked_at) = (work.stop(), work.assert_marked().await);
    assert!(marked_at - stop >= TERMINATION_GRACE_MS, "marked {} ms after the stop", marked_at - stop);
    assert_in_time(work, stop, marked_at).await;
    work.assert_first_conductor_kept().await;
}
