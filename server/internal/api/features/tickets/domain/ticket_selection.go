// Package ticketsdomain holds the ticket feature's pure rules: the snapshot Milo keeps of a ticket, ticket
// selection under a profile's tracker settings, the keys of the requests a ticket starts and which trackers
// Milo polls.
package ticketsdomain

import (
	"slices"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
)

// TicketSnapshot is the stored snapshot of an event's or a refresh's ticket metadata, observed at
// observedAt; its labels are normalized once more (trimmed, lowercase, without blanks or duplicates, in their
// first order). No metadata has no snapshot.
func TicketSnapshot(metadata *runtime.TicketMetadata, observedAt float64) *cstore.TicketSnapshot {
	if metadata == nil {
		return nil
	}
	var priority *float64
	if metadata.Priority != nil {
		value := float64(*metadata.Priority)
		priority = &value
	}
	return &cstore.TicketSnapshot{
		Identifier: metadata.Identifier,
		State:      metadata.State,
		Labels:     ticket.NormalizeLabels(metadata.Labels),
		Priority:   priority,
		CreatedAt:  metadata.CreatedAt,
		ObservedAt: observedAt,
	}
}

// SameTicket reports whether two snapshots describe the same ticket state, whenever each was observed: the
// same identifier, state, priority, creation time and labels in the same order. Two missing snapshots are the
// same; a missing one and a present one are not.
func SameTicket(a, b *cstore.TicketSnapshot) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return sameValue(a.Identifier, b.Identifier) && sameValue(a.State, b.State) &&
		sameValue(a.Priority, b.Priority) && sameValue(a.CreatedAt, b.CreatedAt) && slices.Equal(a.Labels, b.Labels)
}

func sameValue[T comparable](a, b *T) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// SelectsTickets reports whether ticket selection applies: once the adopted profile names its active states
// or its required labels. The two apply independently: required labels gate work whether or not the profile
// names active states.
func SelectsTickets(tracker *ticket.Tracker) bool {
	return tracker != nil && (len(tracker.ActiveStates) > 0 || len(tracker.RequiredLabels) > 0)
}

// StateExcludes reports whether a ticket's state keeps its work from starting or continuing: only under named
// active states, when the state is not one of them. Without active states a ticket's state never does (a
// terminal state ends the work instead).
func StateExcludes(activity ticket.Activity, tracker *ticket.Tracker) bool {
	return tracker != nil && len(tracker.ActiveStates) > 0 && activity != ticket.Active
}

// EligibleTicket reports whether a ticket may start work under ticket selection: it carries every required
// label and, with named active states, its state is an active one that is not terminal. Without active states
// the state does not matter. No ticket is never eligible.
func EligibleTicket(snapshot *cstore.TicketSnapshot, tracker *ticket.Tracker) bool {
	return snapshot != nil &&
		!StateExcludes(ticket.TicketActivity(snapshot.State, tracker), tracker) &&
		ticket.Routable(snapshot.Labels, tracker)
}
