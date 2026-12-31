use cruntime::TicketMetadata;
use cstore::TicketSnapshot;
use workscope::ticket::{Activity, Tracker, normalize_labels, routable, ticket_activity};

/// The stored snapshot of an event's or a refresh's ticket metadata, observed at `observed_at`; its labels are
/// normalized once more (trimmed, lowercase, without blanks or duplicates, in their first order).
pub fn ticket_snapshot(metadata: &TicketMetadata, observed_at: f64) -> TicketSnapshot {
    TicketSnapshot {
        identifier: metadata.identifier.clone(),
        state: metadata.state.clone(),
        labels: normalize_labels(&metadata.labels),
        priority: metadata.priority.map(|priority| priority as f64),
        created_at: metadata.created_at,
        observed_at,
    }
}

/// Whether two snapshots describe the same ticket state, whenever each was observed: the same identifier, state,
/// priority, creation time and labels in the same order. Two missing snapshots are the same; a missing one and a present
/// one are not.
pub fn same_ticket(a: Option<&TicketSnapshot>, b: Option<&TicketSnapshot>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => TicketSnapshot { observed_at: b.observed_at, ..a.clone() } == *b,
        _ => a.is_none() && b.is_none(),
    }
}

/// Whether ticket selection applies: once the adopted profile names its active states or its required labels. The two
/// apply independently: required labels gate work whether or not the profile names active states.
pub fn selects_tickets(tracker: Option<&Tracker>) -> bool {
    names_active_states(tracker) || tracker.is_some_and(|tracker| is_named(&tracker.required_labels))
}

/// Whether a ticket's state keeps its work from starting or continuing: only under named active states, when the state is
/// not one of them. Without active states a ticket's state never does (a terminal state ends the work instead).
pub fn state_excludes(activity: Activity, tracker: Option<&Tracker>) -> bool {
    names_active_states(tracker) && activity != Activity::Active
}

/// Whether a ticket may start work under ticket selection: it carries every required label and, with named active
/// states, its state is an active one that is not terminal. Without active states the state does not matter. No ticket is
/// never eligible.
pub fn eligible_ticket(snapshot: Option<&TicketSnapshot>, tracker: Option<&Tracker>) -> bool {
    snapshot.is_some_and(|snapshot| {
        !state_excludes(ticket_activity(snapshot.state.as_deref(), tracker), tracker)
            && routable(&snapshot.labels, tracker)
    })
}

fn names_active_states(tracker: Option<&Tracker>) -> bool {
    tracker.is_some_and(|tracker| is_named(&tracker.active_states))
}

fn is_named(names: &Option<Vec<String>>) -> bool {
    names.as_ref().is_some_and(|names| !names.is_empty())
}
