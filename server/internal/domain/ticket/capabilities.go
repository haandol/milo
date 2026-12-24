package ticket

// TrackerCapabilities is what Milo does with the event connections of one tracker, as the tracker's adapter
// declares it. Callers decide by these flags, never by the provider's name.
//
// The event connectors declare it for each tracker; the tickets rules read it.
type TrackerCapabilities struct {
	// Creatable: a new event connection may name this tracker.
	Creatable bool
	// Intake: its events are taken in as work.
	Intake bool
	// Poll: its events can be read by polling.
	Poll bool
	// Tickets: its events are tickets rather than alarms, so the tracker's state-based selection applies.
	Tickets bool
	// Reread: tickets with work are read again by object id, so the work follows their current state.
	Reread bool
	// WriteBack: Milo writes its status comment and stage transitions to the ticket, after checking write
	// access.
	WriteBack bool
	// LabelProgress: progress shows as labels; only completion changes the ticket's own state, to closed.
	LabelProgress bool
	// TicketReviewSection: Milo keeps its ticket review section at the end of a ticket's body.
	TicketReviewSection bool
	// TicketReviewLabel: Milo puts its ticket review label on a ticket and takes it off. A tracker that cannot
	// shows a passed review by the state the factory definition maps to the reviewed stage instead.
	TicketReviewLabel bool
}
