use cruntime::TicketMetadata;
use cstore::{EventConnection, TicketSnapshot, WorkRequest};
use jsjson::{Object, Value, obj};
use work_domain::tickets::*;
use workscope::ticket::{Activity, Tracker, TrackerCapabilities};

use crate::support::{cases, decode, recorded, text};

fn recording() -> Value {
    recorded("typescript-tickets.json")
}

#[test]
fn a_tickets_requests_have_the_recorded_key() {
    for case in cases(&recording(), "keys") {
        let key = ticket_key(&text(case.member("connectionId")), &text(case.member("objectId")));
        assert_eq!(key, case.text("key"), "{}", case.to_json());
    }
}

#[test]
fn a_snapshot_normalizes_the_tickets_labels() {
    for case in cases(&recording(), "tickets") {
        let metadata: TicketMetadata = decode(case.member("ticket"));
        let snapshot = ticket_snapshot(&metadata, case.number("observedAt").unwrap());
        assert_eq!(snapshot, decode::<TicketSnapshot>(case.member("snapshot")), "{}", case.to_json());
    }
}

#[test]
fn the_same_ticket_is_judged_by_its_state_not_its_observation() {
    for case in cases(&recording(), "same") {
        let (a, b): (Option<TicketSnapshot>, Option<TicketSnapshot>) =
            (decode(case.member("a")), decode(case.member("b")));
        assert_eq!(Some(same_ticket(a.as_ref(), b.as_ref())), case.bool("same"), "{}", case.to_json());
    }
}

#[test]
fn selection_applies_under_active_states_or_required_labels() {
    for case in cases(&recording(), "selects") {
        let tracker: Option<Tracker> = decode(case.member("tracker"));
        assert_eq!(Some(selects_tickets(tracker.as_ref())), case.bool("selects"), "{}", case.to_json());
    }
}

fn names(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|name| (*name).to_owned()).collect())
}

fn ticket(state: &str, label: &str) -> TicketSnapshot {
    TicketSnapshot {
        identifier: Some("ABC-7".to_owned()),
        state: Some(state.to_owned()),
        labels: vec![label.to_owned()],
        observed_at: 1.0,
        ..Default::default()
    }
}

#[test]
fn required_labels_gate_work_without_active_states_and_the_state_only_under_them() {
    let labels_only =
        Tracker { required_labels: names(&["agent"]), terminal_states: names(&["Done"]), ..Default::default() };
    let blank_label = Tracker { required_labels: names(&["agent", ""]), ..Default::default() };
    let both = Tracker {
        active_states: names(&["Todo", " In Progress "]),
        terminal_states: names(&["Done", "Cancelled"]),
        required_labels: names(&["agent"]),
        ..Default::default()
    };
    for (case, ticket, tracker, eligible) in [
        ("labels only, carried", ticket("Backlog", "agent"), &labels_only, true),
        ("labels only, missing", ticket("Backlog", "bug"), &labels_only, false),
        ("blank required label", ticket("Todo", "agent"), &blank_label, false),
        ("active state and label", ticket("Todo", "agent"), &both, true),
        ("inactive state", ticket("Backlog", "agent"), &both, false),
    ] {
        assert_eq!(eligible_ticket(Some(&ticket), Some(tracker)), eligible, "{case}");
    }
    assert!(!eligible_ticket(None, Some(&both)), "no ticket is eligible");
}

#[test]
fn every_recorded_combination_of_settings_state_and_labels_is_as_eligible_as_recorded() {
    for case in cases(&recording(), "eligible") {
        let tracker: Option<Tracker> = decode(case.member("tracker"));
        let ticket: Option<TicketSnapshot> = decode(case.member("ticket"));
        let eligible = eligible_ticket(ticket.as_ref(), tracker.as_ref());
        assert_eq!(Some(eligible), case.bool("eligible"), "{}", case.to_json());
    }
}

#[test]
fn a_state_keeps_work_from_starting_only_under_active_states() {
    let active = Tracker { active_states: names(&["Todo"]), ..Default::default() };
    let terminal_only = Tracker { terminal_states: names(&["Done"]), ..Default::default() };
    for activity in [Activity::Unrestricted, Activity::Active, Activity::Terminal, Activity::Inactive] {
        assert!(!state_excludes(activity, None), "{activity:?} excludes without settings");
        assert!(!state_excludes(activity, Some(&terminal_only)), "{activity:?} excludes without active states");
        assert_eq!(state_excludes(activity, Some(&active)), activity != Activity::Active, "{activity:?}");
    }
}

/// A recorded record with the members the contract requires and the recording leaves out.
fn completed(value: &Value, required: Object) -> Value {
    let mut record = required;
    record.extend(value.as_object().expect("a record").iter());
    record.into()
}

#[test]
fn a_connections_requests_group_by_ticket_in_their_first_order() {
    let recording = recording();
    let recorded = recording.member("groups");
    let connection: EventConnection = decode(recorded.member("connection"));
    let requests: Vec<WorkRequest> = recorded
        .member("requests")
        .as_array()
        .expect("the recorded requests")
        .iter()
        .map(|request| decode(&completed(request, obj! { "state" => "received" })))
        .collect();
    let groups: Value = ticket_groups(&connection, &requests)
        .into_iter()
        .map(|group| {
            let ids: Value = group.requests.iter().map(|request| request.id.as_str()).collect();
            obj! { "objectId" => group.object_id, "requests" => ids }
        })
        .collect();
    assert_eq!(groups.to_json(), recorded.member("groups").to_json());
}

#[test]
fn a_tracker_is_polled_by_its_declared_capabilities() {
    let declared = |intake, poll| TrackerCapabilities { intake, poll, ..Default::default() };
    assert!(polled_tracker(declared(true, true)));
    assert!(!polled_tracker(declared(true, false)));
    assert!(!polled_tracker(declared(false, true)));
    assert!(!polled_tracker(TrackerCapabilities::default()), "a tracker nothing serves is polled");
}

#[test]
fn an_alarm_prefix_that_can_match_the_installations_own_alarms_is_told() {
    for own in ["", "mil", "milo", "milo-", "milo-dispatcher"] {
        assert!(own_alarm_prefix("milo", own), "{own:?}");
    }
    for other in ["milo2-", "orders-", "Milo-"] {
        assert!(!own_alarm_prefix("milo", other), "{other:?}");
    }
}
