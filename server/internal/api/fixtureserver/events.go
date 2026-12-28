package main

import (
	"context"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// fixtureTrackers keep the shipped trackers' capabilities and replace their provider I/O: a poll reads no issue,
// no tracker answers a reread, the write-access check or a ticket review's marks, and every status write succeeds.
type fixtureTrackers struct{ shipped *events.Connector }

var _ platform.EventPort = fixtureTrackers{}

func (e fixtureTrackers) Capabilities(provider string) events.Capabilities {
	return e.shipped.Capabilities(provider)
}

func (fixtureTrackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return &events.PollResult{Events: []events.IncomingEvent{}}, nil
}

func (fixtureTrackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string,
	*float64) ([]events.IncomingEvent, error) {
	return nil, domain.NewError(domain.ProviderUnavailable)
}

func (fixtureTrackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, domain.NewError(domain.ProviderUnavailable)
}

func (fixtureTrackers) TicketWrite(_ context.Context, _ cstore.EventConnection, _ events.Credential, input events.TicketWrite,
	_ events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{CommentID: "comment-" + input.ObjectID}, nil
}

func (fixtureTrackers) TicketReview(context.Context, cstore.EventConnection, events.Credential,
	events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, domain.NewError(domain.ProviderUnavailable)
}
