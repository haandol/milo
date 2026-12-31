//! The rules of tickets: the snapshot kept of a ticket, ticket selection under a profile's tracker settings, the keys of
//! the requests a ticket starts and which trackers are polled.

mod ticket_keys;
mod ticket_selection;
mod tracker_capabilities;

pub use ticket_keys::{TicketGroup, ticket_groups, ticket_key};
pub use ticket_selection::{eligible_ticket, same_ticket, selects_tickets, state_excludes, ticket_snapshot};
pub use tracker_capabilities::{own_alarm_prefix, polled_tracker};
