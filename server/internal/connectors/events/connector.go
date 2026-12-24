package events

import (
	"context"
	"errors"
	"math"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// overlapMS is how much before its cursor a poll reads changes again, so a change at the cursor's own time
// is not missed.
const overlapMS = 1000

// PollSettleMS is how long after a change's time, by Milo's clock, the tracker's list surely shows it: the
// difference between the tracker's clock and Milo's, and the lag of a search index that shows a change only
// after a later one, both fall within it. An implementation bound, not a provider guarantee. A poll never
// moves its cursor later than this before the time it read, so every poll reads again the changes of the
// last two minutes and a change listed late is still read; a window of changes is swept only once it has
// ended by this long.
const PollSettleMS = 2 * 60_000

// ErrTime is a cursor or sweep time that is not a readable time. It is not a public failure category.
var ErrTime = errors.New("events: unreadable time")

// Connector is the event port over the registered tracker adapters.
type Connector struct {
	http     *providerhttp.Client
	trackers *Registry
	// Now is Milo's clock in milliseconds; nil uses the system clock.
	Now func() float64
}

// NewConnector builds every adapter over http and registers them in order; a duplicate provider or an
// impossible declaration is refused.
func NewConnector(http *providerhttp.Client, factories []AdapterFactory) (*Connector, error) {
	adapters := make([]Adapter, 0, len(factories))
	for _, create := range factories {
		adapters = append(adapters, create(http))
	}
	registry, err := NewRegistry(adapters...)
	if err != nil {
		return nil, err
	}
	return &Connector{http: http, trackers: registry}, nil
}

// Providers are the trackers this connector serves, in registration order.
func (c *Connector) Providers() []string { return c.trackers.Providers() }

// Capabilities are the declared capabilities of the tracker provider; none at all for a tracker the
// connector does not serve.
func (c *Connector) Capabilities(provider string) Capabilities {
	return c.trackers.Capabilities(provider)
}

// PollOptions bound a poll. TimeoutMS ends every provider request of the call within it (each within its own
// limit otherwise); Now is Milo's clock when the poll began, which says whether a window of changes ended.
type PollOptions struct {
	TimeoutMS *float64
	Now       *float64
}

// PollResult is what a connection records once these events are taken in: the cursor and the sweep
// (absent, null or the sweep under way), and whether the tracker has changes after them.
type PollResult struct {
	Events []IncomingEvent
	Cursor *string
	More   bool
	Sweep  cstore.Nullable[cstore.EventPollSweep]
}

// ending is a context that ends the requests of a call once timeoutMS has passed; none without a finite time.
func ending(ctx context.Context, timeoutMS *float64) (context.Context, context.CancelFunc) {
	if timeoutMS == nil || math.IsInf(*timeoutMS, 0) || math.IsNaN(*timeoutMS) {
		return context.WithCancel(ctx)
	}
	ms := math.Min(1<<31-1, math.Max(0, math.Ceil(*timeoutMS)))
	return context.WithTimeout(ctx, time.Duration(ms)*time.Millisecond)
}

func (c *Connector) now() float64 {
	if c.Now != nil {
		return c.Now()
	}
	return float64(time.Now().UnixMilli())
}

func oldestFirst(events []IncomingEvent) bool {
	for i := 1; i < len(events); i++ {
		if !(events[i].OccurredAt >= events[i-1].OccurredAt) {
			return false
		}
	}
	return true
}

func isoTime(ms float64) (string, error) {
	if math.IsNaN(ms) || math.IsInf(ms, 0) || math.Abs(ms) > 8.64e15 {
		return "", ErrTime
	}
	return js.ISOString(ms), nil
}

// Poll reads one page of the connection's poll from its cursor: the changes from a second before it, oldest
// first, so nothing a poll read ever moves on its later pages. A page with changes after it moves the cursor
// to the newest change it holds (its changes at that time are read again by the next page); the last page
// moves it to the newest change of all. Neither moves it later than PollSettleMS before now, when the poll
// began: what changed since is read again by the next poll. A page that reaches past that time ends the poll.
// A page with changes after it that does not come oldest change first is provider_unavailable.
//
// A full page that holds nothing after the cursor has more changes at the cursor's time, as the tracker's
// filter tells times apart, than a page holds: a window from a second before the cursor's step to a second
// after it holds them, and once that window has ended by PollSettleMS the poll sweeps it, page by page over
// as many calls as it takes, in the order of a key of the tracker's own; the cursor then moves to the
// window's end. Until the window has ended, the poll reads the same page again at its next turn.
func (c *Connector) Poll(ctx context.Context, connection cstore.EventConnection, credential Credential, options PollOptions) (*PollResult, error) {
	if _, err := c.http.ValidateOrigin(connection.Origin); err != nil {
		return nil, err
	}
	adapter := c.trackers.Adapter(string(connection.Provider))
	poller, ok := adapter.(Poller)
	if !ok {
		return nil, domain.NewError(domain.NotReady)
	}
	ctx, cancel := ending(ctx, options.TimeoutMS)
	defer cancel()
	if sweep, ok := connection.PollSweep.Get(); ok {
		return c.sweep(ctx, adapter, connection, credential, sweep)
	}
	var from *float64
	var since *string
	if connection.Cursor != nil {
		parsed := js.DateParse(*connection.Cursor)
		text, err := isoTime(math.Max(0, parsed-overlapMS))
		if err != nil {
			return nil, err
		}
		from, since = &parsed, &text
	}
	now := c.now()
	if options.Now != nil {
		now = *options.Now
	}
	read, err := poller.Poll(ctx, connection, credential, since)
	if err != nil {
		return nil, err
	}
	events := read.Events
	if events == nil {
		events = []IncomingEvent{}
	}
	more := !read.List && read.More
	var through *float64
	if !read.List {
		through = read.Through
		if through == nil && len(events) > 0 {
			through = &events[len(events)-1].OccurredAt
		}
	}
	// The changes up to here the tracker surely listed by the time the poll began; the cursor never passes it.
	settled := now - PollSettleMS
	floor := math.Inf(-1)
	if from != nil {
		floor = *from
	}
	cursorAt := func(at float64) (*string, error) {
		text, err := isoTime(math.Max(floor, math.Min(at, settled)))
		if err != nil {
			return nil, err
		}
		return &text, nil
	}
	if !more {
		newest := floor
		if through != nil {
			newest = math.Max(newest, *through)
		}
		for _, event := range events {
			newest = math.Max(newest, event.OccurredAt)
		}
		var cursor *string
		if !math.IsInf(newest, 0) && !math.IsNaN(newest) {
			if cursor, err = cursorAt(newest); err != nil {
				return nil, err
			}
		}
		return &PollResult{Events: events, Cursor: cursor}, nil
	}
	if !oldestFirst(events) || (len(events) > 0 && !(*through >= events[len(events)-1].OccurredAt)) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if through != nil && (from == nil || *through > *from) {
		cursor, err := cursorAt(*through)
		if err != nil {
			return nil, err
		}
		return &PollResult{Events: events, Cursor: cursor, More: *through <= settled}, nil
	}
	sweeper, sweeps := adapter.(Sweeper)
	if from == nil || !sweeps || !(sweeper.PollStepMS() > 0) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	step := sweeper.PollStepMS()
	window := Window{
		From: math.Floor((*from-overlapMS)/step) * step,
		To:   math.Floor(*from/step)*step + step + overlapMS,
	}
	if now < window.To+PollSettleMS {
		return &PollResult{Events: events, Cursor: connection.Cursor}, nil
	}
	start, err := isoTime(window.From)
	if err != nil {
		return nil, err
	}
	end, err := isoTime(window.To)
	if err != nil {
		return nil, err
	}
	return &PollResult{
		Events: events, Cursor: connection.Cursor, More: true,
		Sweep: cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: cstore.EventPollSweep{From: start, To: end}},
	}, nil
}

// sweep reads the next page of a sweep: the cursor moves to the window's end once the window is read. A page
// that names the key it began after as its last is provider_unavailable, as the sweep would not move on.
func (c *Connector) sweep(ctx context.Context, adapter Adapter, connection cstore.EventConnection, credential Credential, sweep cstore.EventPollSweep) (*PollResult, error) {
	sweeper, ok := adapter.(Sweeper)
	if !ok {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	window := Window{From: js.DateParse(sweep.From), To: js.DateParse(sweep.To)}
	read, err := sweeper.Sweep(ctx, connection, credential, window, sweep.After)
	if err != nil {
		return nil, err
	}
	events := read.Events
	if events == nil {
		events = []IncomingEvent{}
	}
	if read.Next == nil {
		cursor := &sweep.To
		if connection.Cursor != nil && js.DateParse(*connection.Cursor) > window.To {
			cursor = connection.Cursor
		}
		return &PollResult{Events: events, Cursor: cursor, More: true, Sweep: cstore.Nullable[cstore.EventPollSweep]{Present: true, Null: true}}, nil
	}
	if sweep.After != nil && *read.Next == *sweep.After {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	next := sweep
	next.After = read.Next
	return &PollResult{Events: events, Cursor: connection.Cursor, More: true, Sweep: cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: next}}, nil
}

// FetchIssues reads current snapshots of tickets by object id. A ticket the connection's scope no longer
// shows is omitted; a record that cannot be normalized fails the whole read, and so does a request still
// under way once timeoutMS has passed. Empty and overlong ids are dropped and repeated ones read once.
func (c *Connector) FetchIssues(ctx context.Context, connection cstore.EventConnection, credential Credential, objectIDs []string, identifiers map[string]string, timeoutMS *float64) ([]IncomingEvent, error) {
	if _, err := c.http.ValidateOrigin(connection.Origin); err != nil {
		return nil, err
	}
	seen := map[string]bool{}
	ids := []string{}
	for _, id := range objectIDs {
		if seen[id] {
			continue
		}
		seen[id] = true
		if n := jsjson.Length(id); n > 0 && n <= 1000 {
			ids = append(ids, id)
		}
	}
	if len(ids) == 0 {
		return []IncomingEvent{}, nil
	}
	fetcher, ok := c.trackers.Adapter(string(connection.Provider)).(IssueFetcher)
	if !ok {
		return nil, domain.NewError(domain.NotReady)
	}
	if identifiers == nil {
		identifiers = map[string]string{}
	}
	ctx, cancel := ending(ctx, timeoutMS)
	defer cancel()
	return fetcher.FetchIssues(ctx, connection, credential, ids, identifiers)
}

func reason(text string) *string { return &text }

// TicketAccess tells whether the credential may comment on and transition tickets of the connection's
// scope: a tracker without write-back is denied, a provider refusal is denied, and any other failure is
// unknown, each with a fixed reason.
func (c *Connector) TicketAccess(ctx context.Context, connection cstore.EventConnection, credential Credential) (TicketAccess, error) {
	if _, err := c.http.ValidateOrigin(connection.Origin); err != nil {
		return TicketAccess{}, err
	}
	accessor, ok := c.trackers.Adapter(string(connection.Provider)).(TicketAccessor)
	if !ok {
		return TicketAccess{State: "denied", Reason: reason("이 공급자는 티켓 반영을 지원하지 않습니다.")}, nil
	}
	access, err := accessor.TicketAccess(ctx, connection, credential)
	if err != nil {
		var public *domain.Error
		if errors.As(err, &public) && public.Code == domain.ProviderDenied {
			return TicketAccess{State: "denied", Reason: reason("공급자가 접근을 거절했습니다.")}, nil
		}
		return TicketAccess{State: "unknown", Reason: reason("쓰기 권한을 확인하지 못했습니다.")}, nil
	}
	return access, nil
}

// TicketWrite creates or updates the one Milo status comment and, when a stage is set, transitions the
// ticket; a body without its marker is invalid_input and a tracker without write-back is not_ready.
func (c *Connector) TicketWrite(ctx context.Context, connection cstore.EventConnection, credential Credential, input TicketWrite, sending TicketTransitionSending) (TicketWriteOutcome, error) {
	if _, err := c.http.ValidateOrigin(connection.Origin); err != nil {
		return TicketWriteOutcome{}, err
	}
	if !strings.Contains(input.Body, input.Marker) {
		return TicketWriteOutcome{}, domain.NewError(domain.InvalidInput)
	}
	writer, ok := c.trackers.Adapter(string(connection.Provider)).(TicketWriter)
	if !ok {
		return TicketWriteOutcome{}, domain.NewError(domain.NotReady)
	}
	return writer.TicketWrite(ctx, connection, credential, input, sending)
}

// TicketReview writes Milo's review marks on a ticket through its tracker's adapter; a section that is not
// Milo's ticket review section is invalid_input before anything is read.
func (c *Connector) TicketReview(ctx context.Context, connection cstore.EventConnection, credential Credential, input TicketReviewWrite) (TicketReviewWriteResult, error) {
	if _, err := c.http.ValidateOrigin(connection.Origin); err != nil {
		return TicketReviewWriteResult{}, err
	}
	if input.Section != nil && !strings.Contains(*input.Section, ticket.SectionStart) {
		return TicketReviewWriteResult{}, domain.NewError(domain.InvalidInput)
	}
	reviewer, ok := c.trackers.Adapter(string(connection.Provider)).(TicketReviewer)
	if !ok {
		return TicketReviewWriteResult{}, domain.NewError(domain.NotReady)
	}
	return reviewer.TicketReview(ctx, connection, credential, input)
}
