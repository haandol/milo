//! What tracker reads that take time beside the ticks leave to the rest of a deployment: the intervals of other reads, the
//! judgements, the claims in their order, and another process over the same records. The passes run as a schedule runs them,
//! on the clock, the ports and the recorded tests of `control-testkit`.
//!
//! The recorded projects poll as often as every 10 seconds. No interval is shorter than the schedule's minute any more, so
//! such a project ticks once in each scheduled pass, and what a recorded test's name says of 10 or 30 seconds is a minute
//! here.

testmods::dir!("tests/reads");

/// The longest time between two instants that follow each other; 0 for fewer than two.
fn longest_gap(instants: &[i64]) -> i64 {
    instants.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or_default()
}
