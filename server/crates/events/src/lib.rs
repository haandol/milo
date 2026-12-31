//! The tickets and alarms of trackers: polling them, reading tickets again and writing Milo's marks back.
//!
//! [`Port`] is what the server works through. [`Connector`] is it over the adapters of the trackers it is given
//! ([`Adapter`]) and keeps what they share: the check of the origin, the poll's cursor and sweep, the time a call may
//! take and the ids that are read. It refuses an operation that a connection's tracker does not offer.

mod adapter;
mod connector;
mod port;

pub use adapter::*;
pub use connector::{Connector, POLL_SETTLE_MS};
pub use port::*;
