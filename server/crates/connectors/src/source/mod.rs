//! The port Milo reads and writes repositories through, and the router that sends each connection to its provider's
//! adapter.
//!
//! A write is never sent again after an answer that does not say whether it happened; the caller finds out by reading.

mod port;
mod router;
mod rules;
mod snapshot;
#[cfg(test)]
mod snapshot_tests;

pub use port::*;
pub use router::Providers;
pub use rules::*;
pub use snapshot::*;
