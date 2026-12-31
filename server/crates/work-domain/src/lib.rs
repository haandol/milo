//! The pure rules of the work an installation carries out:
//!
//! - [`runs`]: which waiting run starts next, what a run's rounds record, and the reasons and questions a candidate's
//!   judgment gives;
//! - [`tickets`]: the snapshot kept of a ticket, which tickets a profile selects, the keys of the requests a ticket
//!   starts and which trackers are polled;
//! - [`requests`]: a request's text as evidence.
//!
//! Nothing here does I/O.

pub mod requests;
pub mod runs;
pub mod tickets;
