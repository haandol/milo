use std::cmp::Ordering;
use std::collections::HashSet;

pub use cstore::ProfileFactoryTracker as Tracker;
use cstore::TicketSnapshot;
use domain::{FACTORY_RETRY_BACKOFF_MS, RETRY_BASE_MS, normalize_name};

use crate::repeats::distinct;

/// Where a ticket's current state places its work under the profile's selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// The profile names no active states, so every received ticket is eligible.
    Unrestricted,
    Active,
    Terminal,
    Inactive,
}

/// Places a ticket's state under the profile's selection. Without active states every state is unrestricted except a
/// terminal one, a missing state too. With active states a missing state is inactive. A state in both lists is
/// terminal.
pub fn ticket_activity(state: Option<&str>, tracker: Option<&Tracker>) -> Activity {
    let active = tracker.and_then(|tracker| tracker.active_states.as_deref()).unwrap_or_default();
    let terminal = tracker.and_then(|tracker| tracker.terminal_states.as_deref()).unwrap_or_default();
    let listed = |names: &[String]| {
        state.is_some_and(|state| names.iter().any(|name| normalize_name(name) == normalize_name(state)))
    };
    if listed(terminal) {
        Activity::Terminal
    } else if active.is_empty() {
        Activity::Unrestricted
    } else if listed(active) {
        Activity::Active
    } else {
        Activity::Inactive
    }
}

/// Whether a ticket carries every label the profile requires. A blank required label matches no ticket; without
/// required labels every ticket routes.
pub fn routable(labels: &[String], tracker: Option<&Tracker>) -> bool {
    let required = tracker.and_then(|tracker| tracker.required_labels.as_deref()).unwrap_or_default();
    let carried: HashSet<String> = labels.iter().map(|label| normalize_name(label)).collect();
    required.iter().map(|label| normalize_name(label)).all(|name| !name.is_empty() && carried.contains(&name))
}

/// The labels as they compare, without blanks or repeats, in their first order.
pub fn normalize_labels(labels: &[String]) -> Vec<String> {
    distinct(labels.iter().map(|label| normalize_name(label)).filter(|name| !name.is_empty()))
}

/// Orders waiting work for dispatch: priority 1 to 4 first and lower first, then every other or missing priority; then
/// the older ticket, one without a creation time last; then the identifier by UTF-16 code units. Work without a ticket
/// has no priority, creation time or identifier.
pub fn compare_work_priority(a: Option<&TicketSnapshot>, b: Option<&TicketSnapshot>) -> Ordering {
    rank(a)
        .cmp(&rank(b))
        .then_with(|| created(a).partial_cmp(&created(b)).unwrap_or(Ordering::Equal))
        .then_with(|| js::compare_utf16(identifier(a), identifier(b)))
}

fn rank(ticket: Option<&TicketSnapshot>) -> u8 {
    match ticket.and_then(|ticket| ticket.priority) {
        Some(priority) if [1.0, 2.0, 3.0, 4.0].contains(&priority) => priority as u8,
        _ => 5,
    }
}

fn created(ticket: Option<&TicketSnapshot>) -> f64 {
    ticket.and_then(|ticket| ticket.created_at).unwrap_or(f64::INFINITY)
}

fn identifier(ticket: Option<&TicketSnapshot>) -> &str {
    ticket.and_then(|ticket| ticket.identifier.as_deref()).unwrap_or_default()
}

/// The wait before the next attempt after consecutive infrastructure failures: 10 s, doubled for each failure after the
/// first, and never more than the profile's cap, or the default cap when it sets none.
pub fn retry_delay_ms(failures: u32, cap_ms: Option<f64>) -> f64 {
    let cap = cap_ms.unwrap_or(FACTORY_RETRY_BACKOFF_MS.default as f64);
    let doublings = failures.saturating_sub(1).min(30);
    (RETRY_BASE_MS as f64 * f64::from(1_u32 << doublings)).min(cap)
}
