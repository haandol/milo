use cstore::{
    Nullable, ProfileFactoryTracker, TicketSnapshot, TicketStatusRecord, TicketStatusRecordStage,
    TicketStatusRecordWriting,
};
use workscope::ticket::*;

use super::texts;

fn tracker(active: &[&str], terminal: &[&str]) -> Tracker {
    ProfileFactoryTracker {
        active_states: Some(texts(active)),
        terminal_states: Some(texts(terminal)),
        ..Default::default()
    }
}

fn requiring(labels: &[&str]) -> Tracker {
    ProfileFactoryTracker { required_labels: Some(texts(labels)), ..Default::default() }
}

#[test]
fn a_ticket_state_is_active_terminal_or_inactive() {
    let selection = tracker(&["Todo", " In Progress "], &["Done", "Cancelled"]);
    for (state, activity) in [
        (Some("in progress"), Activity::Active),
        (Some("DONE"), Activity::Terminal),
        (Some("Backlog"), Activity::Inactive),
        (None, Activity::Inactive),
    ] {
        assert_eq!(ticket_activity(state, Some(&selection)), activity, "{state:?}");
    }
    // A state listed as both ends work.
    assert_eq!(ticket_activity(Some("Done"), Some(&tracker(&["Done"], &["Done"]))), Activity::Terminal);
}

#[test]
fn every_state_but_a_terminal_one_is_eligible_without_active_states() {
    assert_eq!(ticket_activity(Some("Backlog"), None), Activity::Unrestricted);
    assert_eq!(ticket_activity(None, Some(&Tracker::default())), Activity::Unrestricted);
    assert_eq!(ticket_activity(Some("Done"), Some(&tracker(&[], &["done"]))), Activity::Terminal);
}

#[test]
fn a_ticket_routes_only_with_every_required_label() {
    assert!(routable(&texts(&["agent", "backend"]), Some(&requiring(&["Agent"]))));
    assert!(!routable(&texts(&["backend"]), Some(&requiring(&["agent"]))));
    // A blank required label matches nothing.
    assert!(!routable(&texts(&["agent"]), Some(&requiring(&[" "]))));
    assert!(routable(&[], None));
    assert_eq!(normalize_labels(&texts(&[" Agent", "agent", "", "Backend "])), ["agent", "backend"]);
}

#[test]
fn work_is_dispatched_by_priority_then_age_then_identifier() {
    let ticket = |priority: f64, created_at: Option<f64>, identifier: &str| {
        Some(TicketSnapshot {
            priority: Some(priority),
            created_at,
            identifier: Some(identifier.into()),
            ..Default::default()
        })
    };
    let mut work = [
        ("none", None),
        ("p3-old", ticket(3.0, Some(1.0), "A-9")),
        ("p1-new", ticket(1.0, Some(50.0), "A-2")),
        ("p0", ticket(0.0, Some(0.0), "A-1")),
        ("p3-new", ticket(3.0, Some(10.0), "A-3")),
        ("p3-undated", ticket(3.0, None, "A-0")),
        ("p1-tie", ticket(1.0, Some(50.0), "A-1")),
    ];
    work.sort_by(|(_, a), (_, b)| compare_work_priority(a.as_ref(), b.as_ref()));
    assert_eq!(work.map(|(id, _)| id), ["p1-tie", "p1-new", "p3-old", "p3-new", "p3-undated", "p0", "none"]);
}

#[test]
fn the_retry_delay_doubles_up_to_the_cap() {
    let delays: Vec<f64> = (1..=7).map(|failures| retry_delay_ms(failures, None)).collect();
    assert_eq!(delays, [10_000.0, 20_000.0, 40_000.0, 80_000.0, 160_000.0, 300_000.0, 300_000.0]);
    assert_eq!(retry_delay_ms(3, Some(30_000.0)), 30_000.0);
    assert_eq!(retry_delay_ms(0, None), 10_000.0);
    assert_eq!(retry_delay_ms(1000, None), 300_000.0);
}

#[test]
fn milos_own_write_is_its_confirmed_state_or_the_target_of_one_still_settling() {
    let states = TrackerStates { started: Some("In Progress".into()), ..Default::default() };
    let written =
        |state: &str| TicketStatusRecord { written_state: Nullable::Value(state.into()), ..Default::default() };
    let (confirmed, blank) = (written("Review "), written(" "));
    let settling = TicketStatusRecord {
        written_state: Nullable::Null,
        writing: Nullable::Value(TicketStatusRecordWriting {
            targets: Some(texts(&["Doing"])),
            ..TicketStatusRecordWriting::new(TicketStatusRecordStage::Started)
        }),
        ..Default::default()
    };
    for (state, status, own) in [
        (Some("review"), Some(&confirmed), true),
        (Some("Todo"), Some(&confirmed), false),
        (None, Some(&confirmed), false),
        (Some("in progress"), Some(&settling), true),
        (Some("DOING"), Some(&settling), true),
        (Some("Todo"), Some(&settling), false),
        (Some("review"), None, false),
        (Some(" "), Some(&blank), false),
    ] {
        assert_eq!(written_by_milo(state, status, Some(&states)), own, "{state:?}");
    }
}
