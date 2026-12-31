//! Whether the ticket an event last showed keeps its request's work from starting.

use cstore::{Nullable, ProfileFactoryTrackerStates, TicketSnapshot, TicketStatusRecord};
use tickets::ticket_keeps_waiting;
use workscope::ticket::Tracker;

fn names(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|name| (*name).to_owned()).collect())
}

fn ticket(state: &str, labels: &[&str]) -> TicketSnapshot {
    TicketSnapshot {
        identifier: Some("ABC-7".to_owned()),
        state: Some(state.to_owned()),
        labels: names(labels).unwrap_or_default(),
        observed_at: 1.0,
        ..TicketSnapshot::default()
    }
}

/// Required labels keep work waiting without active states, and with neither nothing does.
#[test]
fn a_ticket_waits_without_a_required_label() {
    let labels_only =
        Tracker { required_labels: names(&["agent"]), terminal_states: names(&["Done"]), ..Tracker::default() };
    assert!(!ticket_keeps_waiting(Some(&ticket("Backlog", &["agent"])), Some(&labels_only), None));
    assert!(ticket_keeps_waiting(Some(&ticket("Backlog", &["bug"])), Some(&labels_only), None));
    let no_selection = Tracker { terminal_states: names(&["Done"]), ..Tracker::default() };
    assert!(!ticket_keeps_waiting(Some(&ticket("Backlog", &[])), Some(&no_selection), None));
}

/// Under named active states, a state Milo wrote counts as an active one.
#[test]
fn a_ticket_waits_outside_the_active_states_unless_milo_moved_it_there() {
    let states = ProfileFactoryTrackerStates { started: Some("Doing".to_owned()), ..Default::default() };
    let active = Tracker { active_states: names(&["Todo"]), states: Some(states), ..Tracker::default() };
    let doing = ticket("Doing", &[]);
    assert!(ticket_keeps_waiting(Some(&doing), Some(&active), None));
    let written =
        TicketStatusRecord { written_state: Nullable::Value("Doing".to_owned()), ..TicketStatusRecord::default() };
    assert!(!ticket_keeps_waiting(Some(&doing), Some(&active), Some(&written)));
    assert!(!ticket_keeps_waiting(None, Some(&active), None), "a request without a ticket waits");
}
