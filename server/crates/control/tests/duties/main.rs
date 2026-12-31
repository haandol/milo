//! The duties of scheduled dispatcher passes over a pull request Milo delivered: its tier and the rubric that judges it, its
//! approval rule, its merge and what became of the writes whose answer was lost, on the recorded tests of `control-testkit`.
//!
//! A test begins where a recorded test's pass did, over a provider that keeps what Milo writes ([`provider`]), and re-enacts
//! what the recorded test did from there on ([`scenario`]). No polling interval is shorter than the schedule's minute any
//! more, so what a recorded test's name says of 30 seconds is a minute here.

testmods::dir!("tests/duties");
