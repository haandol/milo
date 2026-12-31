//! What scheduled dispatcher passes make of what goes on across them: a ticket that a person moves while its work runs, work
//! whose end nobody could confirm, an execution nothing follows any more, and what improves the factory on its own. On the
//! clock, the ports and the recorded tests of `control-testkit`.
//!
//! The recorded projects poll as often as every 30 seconds. No interval is shorter than the schedule's minute any more, so
//! such a project ticks once in each scheduled pass.

testmods::dir!("tests/passes");

use control::SCHEDULE_MS;
use control_testkit::{Dispatch, Schedule};

/// The scheduled passes from now on, a minute apart since the one at `first`, which came already.
fn next_passes(dispatch: &Dispatch, first: i64, passes: usize) -> Schedule {
    let minutes = (dispatch.clock.now() - first - 1) / SCHEDULE_MS + 1;
    Schedule { start: first + minutes * SCHEDULE_MS, passes, ..Schedule::default() }
}
