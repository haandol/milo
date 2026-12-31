//! The ticks of dispatcher passes, which a schedule runs as a deployment does, on the clock, the ports and the recorded
//! tests of `control-testkit`.
//!
//! The recorded projects poll as often as every 10 seconds. No interval is shorter than the schedule's minute any more, so
//! such a project ticks once in each scheduled pass, and what a recorded test's name says of 30 seconds is a minute here.

testmods::dir!("tests/ticks");

use control_testkit::{TicketRead, text_at};
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::Object;

/// The longest time between two instants that follow each other; 0 for fewer than two.
fn longest_gap(instants: &[i64]) -> i64 {
    instants.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or_default()
}

/// The ids of the tickets that each of the reads asked for.
fn tickets_read(reads: &[TicketRead]) -> Vec<&[String]> {
    reads.iter().map(|read| &*read.object_ids).collect()
}

fn is_code_work(run: &Object) -> bool {
    text_at(run, "kind") == "change"
}

/// Ends a schedule after its next pass.
fn settled_at_once() -> Option<Box<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>> {
    Some(Box::new(|| std::future::ready(true).boxed()))
}
