package events

import (
	"context"
	"errors"
	"slices"

	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// Adapter is one tracker behind the event port. The connector validates the origin, keeps the poll cursor,
// bounds a poll's requests, de-duplicates object ids and maps ticket access errors before it calls an adapter.
// Each operation is an optional interface below; an adapter implements exactly the ones its capabilities declare.
//
// Defined here, beside the connector that dispatches to it.
type Adapter interface {
	// Provider is the EventConnection provider value the adapter serves.
	Provider() string
	Capabilities() Capabilities
}

// Poller reads the events changed since `since` (the cursor less a second; nil reads every event). An
// adapter that reads page by page answers its first page, oldest first, and whether more changes follow; a
// plain list (PolledPage.List) is the whole poll. Each request ends with ctx.
type Poller interface {
	Poll(ctx context.Context, connection cstore.EventConnection, credential Credential, since *string) (PolledPage, error)
}

// Sweeper reads one page of the changes in an ended window after the change whose key of the tracker's own
// is `after` (from the first when nil), in the order of that key. PollStepMS is the step of the tracker's
// change-time filter: changes within one step of each other it cannot tell apart.
type Sweeper interface {
	PollStepMS() float64
	Sweep(ctx context.Context, connection cstore.EventConnection, credential Credential, window Window, after *string) (SweepPage, error)
}

// IssueFetcher reads current snapshots of distinct, non-empty object ids.
type IssueFetcher interface {
	FetchIssues(ctx context.Context, connection cstore.EventConnection, credential Credential, ids []string, identifiers map[string]string) ([]IncomingEvent, error)
}

// TicketAccessor tells whether the credential may comment on and transition tickets.
type TicketAccessor interface {
	TicketAccess(ctx context.Context, connection cstore.EventConnection, credential Credential) (TicketAccess, error)
}

// TicketWriter writes Milo's status comment and transition; the body already carries the marker.
type TicketWriter interface {
	TicketWrite(ctx context.Context, connection cstore.EventConnection, credential Credential, input TicketWrite, sending TicketTransitionSending) (TicketWriteOutcome, error)
}

// TicketReviewer writes Milo's review marks on one ticket.
type TicketReviewer interface {
	TicketReview(ctx context.Context, connection cstore.EventConnection, credential Credential, input TicketReviewWrite) (TicketReviewWriteResult, error)
}

// AdapterFactory builds one adapter over the connector's provider HTTP client; any state it keeps is per
// connector.
type AdapterFactory func(http *providerhttp.Client) Adapter

// declarationProblem names the capability a declaration cannot hold, or "" when it can: each operation
// capability is declared exactly when the adapter has the method serving it, and a policy capability only
// where the operations it needs exist.
func declarationProblem(adapter Adapter) string {
	declared := adapter.Capabilities()
	_, poll := adapter.(Poller)
	_, reread := adapter.(IssueFetcher)
	_, write := adapter.(TicketWriter)
	_, access := adapter.(TicketAccessor)
	_, review := adapter.(TicketReviewer)
	switch {
	case declared.Poll != poll:
		return "poll"
	case declared.Reread != reread:
		return "reread"
	case declared.WriteBack != write || declared.WriteBack != access:
		return "writeBack"
	case declared.Intake && !declared.Poll:
		return "intake"
	case declared.Creatable && !declared.Intake:
		return "creatable"
	case (declared.Reread || declared.WriteBack) && !declared.Tickets:
		return "tickets"
	case declared.LabelProgress && !declared.WriteBack:
		return "labelProgress"
	case declared.TicketReviewSection != review:
		return "ticketReviewSection"
	case declared.TicketReviewSection && !declared.WriteBack:
		return "ticketReviewSection"
	case declared.TicketReviewLabel && !declared.TicketReviewSection:
		return "ticketReviewLabel"
	}
	return ""
}

// Registry holds one adapter per provider name.
type Registry struct {
	order    []string
	adapters map[string]Adapter
	declared map[string]Capabilities
}

// NewRegistry registers the adapters in order.
func NewRegistry(adapters ...Adapter) (*Registry, error) {
	r := &Registry{adapters: map[string]Adapter{}, declared: map[string]Capabilities{}}
	for _, adapter := range adapters {
		if err := r.Register(adapter); err != nil {
			return nil, err
		}
	}
	return r, nil
}

// Register adds a tracker; a second adapter for the same provider, an unnamed one or an impossible
// declaration is refused.
func (r *Registry) Register(adapter Adapter) error {
	provider := adapter.Provider()
	if _, ok := r.adapters[provider]; provider == "" || ok {
		return errors.New(`Tracker adapter "` + provider + `" is already registered or unnamed.`)
	}
	if problem := declarationProblem(adapter); problem != "" {
		return errors.New(`Tracker adapter "` + provider + `" declares "` + problem + `" inconsistently.`)
	}
	r.order = append(r.order, provider)
	r.adapters[provider] = adapter
	r.declared[provider] = adapter.Capabilities()
	return nil
}

// Adapter is the adapter serving provider, or nil when none does.
func (r *Registry) Adapter(provider string) Adapter { return r.adapters[provider] }

// Providers are the registered provider names, in registration order.
func (r *Registry) Providers() []string { return slices.Clone(r.order) }

// Capabilities are the provider's capabilities as declared at registration, or NoCapabilities.
func (r *Registry) Capabilities(provider string) Capabilities {
	if declared, ok := r.declared[provider]; ok {
		return declared
	}
	return NoCapabilities
}
