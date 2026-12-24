package main

import (
	"context"
	"sync"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// ticketBehaviour is how a configured connection answers ticket write-back: its write-access check, and every
// write with success or with the failure category write.
type ticketBehaviour struct {
	access events.TicketAccess
	write  domain.Code
}

// fixtureTrackers keep the shipped trackers' capabilities and replace their provider I/O: a poll reads the issues
// a test put on its connection (none otherwise), every time, no tracker answers a reread, only the connections a
// test configures answer the write-access check and take a ticket review's marks, and every write succeeds unless
// the test makes its connection's writes fail.
type fixtureTrackers struct {
	shipped *events.Connector
	mu      sync.Mutex
	writes  map[string]ticketBehaviour
	issues  map[string][]events.IncomingEvent
}

var _ platform.EventPort = (*fixtureTrackers)(nil)

func (e *fixtureTrackers) Capabilities(provider string) events.Capabilities {
	return e.shipped.Capabilities(provider)
}

func (e *fixtureTrackers) Poll(_ context.Context, connection cstore.EventConnection, _ events.Credential, _ events.PollOptions) (*events.PollResult, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	return &events.PollResult{Events: append([]events.IncomingEvent{}, e.issues[connection.ID]...)}, nil
}

func (e *fixtureTrackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string,
	*float64) ([]events.IncomingEvent, error) {
	return nil, domain.NewError(domain.ProviderUnavailable)
}

func (e *fixtureTrackers) TicketAccess(_ context.Context, connection cstore.EventConnection, _ events.Credential) (events.TicketAccess, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	behaviour, ok := e.writes[connection.ID]
	if !ok {
		return events.TicketAccess{}, domain.NewError(domain.ProviderUnavailable)
	}
	return behaviour.access, nil
}

func (e *fixtureTrackers) TicketWrite(_ context.Context, connection cstore.EventConnection, _ events.Credential, input events.TicketWrite,
	_ events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	e.mu.Lock()
	behaviour := e.writes[connection.ID]
	e.mu.Unlock()
	if behaviour.write != "" {
		return events.TicketWriteOutcome{}, domain.NewError(behaviour.write)
	}
	return events.TicketWriteOutcome{CommentID: "comment-" + input.ObjectID}, nil
}

// TicketReview writes a ticket review's marks on a configured connection's ticket the way its status writes
// go: written, or refused with the failure the test gave its writes. Other connections' trackers do not answer.
func (e *fixtureTrackers) TicketReview(_ context.Context, connection cstore.EventConnection, _ events.Credential,
	_ events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	e.mu.Lock()
	behaviour, ok := e.writes[connection.ID]
	e.mu.Unlock()
	if !ok {
		return events.TicketReviewWriteResult{}, domain.NewError(domain.ProviderUnavailable)
	}
	if behaviour.write != "" {
		return events.TicketReviewWriteResult{}, domain.NewError(behaviour.write)
	}
	return events.TicketReviewWriteResult{Outcome: "written"}, nil
}
