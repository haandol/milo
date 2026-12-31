/// What Milo does with the event connections of one tracker, as the tracker's connector declares it. Callers decide by
/// these flags, never by the provider's name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackerCapabilities {
    /// A new event connection may name this tracker.
    pub creatable: bool,
    /// Its events are taken in as work.
    pub intake: bool,
    /// Its events can be read by polling.
    pub poll: bool,
    /// Its events are tickets rather than alarms, so the tracker's state-based selection applies.
    pub tickets: bool,
    /// Tickets with work are read again by object id, so the work follows their current state.
    pub reread: bool,
    /// Milo writes its status comment and stage transitions to the ticket, after checking write access.
    pub write_back: bool,
    /// Progress shows as labels; only completion changes the ticket's own state, to closed.
    pub label_progress: bool,
    /// Milo keeps its ticket review section at the end of a ticket's body.
    pub ticket_review_section: bool,
    /// Milo puts its ticket review label on a ticket and takes it off. A tracker that cannot shows a passed review by
    /// the state the factory definition maps to the reviewed stage instead.
    pub ticket_review_label: bool,
}
