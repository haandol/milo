// Package events is the event port: Milo's poll, re-read and write-back of tickets and alarms. Each connection
// is served by the adapter of its tracker; this package keeps what all of them share (origin validation, the poll
// cursor and sweep, request time bounds and id handling) and refuses an operation the tracker's adapter does not
// offer.
package events

import (
	"context"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
)

// Credential is an event connection's sealed secret.
type Credential = source.Credential

// Ticket is the ticket metadata of an event when the provider exposes it; alarms have none.
//
// Defined here because the event contract has no Go type with ticket metadata yet; it is the store's
// TicketSnapshot without the time Milo observed it.
type Ticket struct {
	// Identifier is the human-readable key such as `ABC-123`.
	Identifier *string
	// State is the provider's state name, spelled as the provider spells it.
	State *string
	// Labels are normalized: trimmed, lowercase, without blanks or duplicates.
	Labels []string
	// Priority: lower is more urgent; 1 to 4 sort first.
	Priority  *float64
	CreatedAt *float64
}

// IncomingEvent is one normalized tracker event. Kind `removed` reports the ticket deleted.
//
// Defined here because the event contract's IncomingEvent has no ticket metadata.
type IncomingEvent struct {
	runtime.IncomingEvent
	Ticket *Ticket
}

// Capabilities are what Milo does with the event connections of one tracker, as its adapter declares it.
type Capabilities = ticket.TrackerCapabilities

// NoCapabilities is what a tracker no adapter serves can do: nothing.
var NoCapabilities = Capabilities{}

// PolledPage is the first page of a poll, oldest change first, and whether more changes follow it. Through
// is the change time of the page's last item when the tracker listed items that are not events (a pull
// request in GitHub's issues list); nil means the last event's. List marks an answer that is the whole poll
// as a plain list: it has no more changes and no through time.
type PolledPage struct {
	Events  []IncomingEvent
	More    bool
	Through *float64
	List    bool
}

// Window is a window of change times [From, To), in milliseconds.
type Window struct {
	From float64
	To   float64
}

// SweepPage is one page of a sweep; Next is the key of the page's last change while more of the window
// follows, nil once it is read.
type SweepPage struct {
	Events []IncomingEvent
	Next   *string
}

// TicketAccess is whether the credential may comment on and transition tickets: state `confirmed`,
// `denied` or `unknown`, with a fixed reason.
type TicketAccess struct {
	State  string
	Reason *string
}

// TicketWrite is Milo's status comment on a ticket and, when Stage is set, its transition.
type TicketWrite struct {
	ObjectID  string
	URL       *string
	CommentID *string
	Body      string
	Marker    string
	Stage     *cstore.TicketStatusRecordStage
	// States are provider state names from the factory definition; absent stages fall back to the
	// provider's categories.
	States cstore.ProfileFactoryTrackerStates
}

// TicketTransitionSending is called right before a ticket's state transition is sent, with the provider
// state it moves the ticket to; its failure keeps the transition from being sent.
type TicketTransitionSending func(ctx context.Context, state string) error

// TicketWriteOutcome is a ticket write's comment id, whether the ticket moved, and the provider state it
// moved to when the adapter says.
type TicketWriteOutcome struct {
	CommentID    string
	Transitioned bool
	State        cstore.Nullable[string]
}

// TicketReviewWrite is Milo's review marks on a ticket: its ticket review section (nil leaves the body as it
// is) and its label (`add`, `remove`, or nil to leave it).
type TicketReviewWrite struct {
	ObjectID string
	URL      *string
	Section  *string
	Label    *string
	// Unchanged reports whether the ticket, read right before the write with its title and plain body,
	// still holds the reviewed content. A refusal writes nothing.
	Unchanged func(ctx context.Context, title, body string) (bool, error)
}

// TicketReviewWriteResult is `written`, or `skipped` when the ticket no longer holds the reviewed content.
type TicketReviewWriteResult struct {
	Outcome string
}
