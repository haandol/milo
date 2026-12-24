package ticketshandler

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net/url"
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/requestanswers"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// echoMS is how far apart Milo's completion write and the provider's resulting closed event may be.
const echoMS = 10 * 60_000

// PollReadMS is how long one poll of a connection may read pages, every provider request of it included: an
// administrator's poll, and a connection's periodic poll. However slow or unresponsive a tracker is, its poll
// ends within it; a poll that reads a large tracker goes on at a later one, from the cursor its last page
// recorded.
const PollReadMS = 20_000

// PollLanding is how the pages a periodic poll read are written: under the lease of the pass that started it,
// through Apply (which refuses once that pass let the poll go), told when each page's request goes to the tracker
// (Sending) and how many events each page took in (Took).
type PollLanding interface {
	Apply(ctx context.Context, work func(ctx context.Context) error) error
	Sending()
	Took(count int)
}

// Intake takes tracker events in as work: the connections an administrator makes, their polls, and each event's
// receipt and the request revision it starts. Events come only from Milo's authenticated reads.
type Intake struct {
	ctx *platform.Context
	// OnRemoved holds the work of a ticket its tracker reported removed, as a re-read that no longer returns it
	// would; composed by the services. Without it, or when it fails, the next re-read holds the work instead.
	OnRemoved func(ctx context.Context, connectionID, objectID string) error
}

// NewIntake is the intake of the context's trackers.
func NewIntake(c *platform.Context) *Intake { return &Intake{ctx: c} }

// The kinds a connection takes in, all of them by default.
var eventKinds = []string{"created", "updated", "closed", "alarm", "recovered"}

// connectionInput is a new connection as an administrator sends it.
type connectionInput struct {
	provider, origin, scope, token, username, filter string
	allowedKinds                                     []any
}

// parseConnection reads a new connection: an object of only these members, naming a tracker whose adapter
// declares it creatable, at a URL, with a scope of 1 to 500 characters, a token of 1 to 8,000, optionally a
// username of up to 1,000, a filter of up to 1,000 (none by default) and the kinds it takes in (all by default).
// The origin is the URL trimmed, without tabs and line breaks. A webhook secret is not a member: Milo receives
// no webhook deliveries.
func parseConnection(c *platform.Context, raw any) (connectionInput, bool) {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return connectionInput{}, false
	}
	allowed := []string{"provider", "origin", "scope", "token", "username", "filter", "allowedKinds"}
	for _, key := range object.Keys() {
		if !slices.Contains(allowed, key) {
			return connectionInput{}, false
		}
	}
	text := func(key string, minimum, maximum int, optional bool, fallback string) (string, bool) {
		value, present := object.Get(key)
		if !present {
			return fallback, optional
		}
		s, ok := value.(string)
		return s, ok && jsjson.CodePoints(s) >= minimum && jsjson.CodePoints(s) <= maximum
	}
	var input connectionInput
	provider, _ := object.Get("provider")
	input.provider, ok = provider.(string)
	if !ok || !capabilities(c, input.provider).Creatable {
		return connectionInput{}, false
	}
	origin, ok := text("origin", 0, math.MaxInt, false, "")
	if !ok {
		return connectionInput{}, false
	}
	input.origin = strings.NewReplacer("\t", "", "\n", "", "\r", "").Replace(jsjson.Trim(origin))
	checks := []struct {
		target           *string
		key              string
		minimum, maximum int
		optional         bool
		fallback         string
	}{
		{&input.scope, "scope", 1, 500, false, ""},
		{&input.token, "token", 1, 8000, false, ""},
		{&input.username, "username", 0, 1000, true, ""},
		{&input.filter, "filter", 0, 1000, true, ""},
	}
	for _, check := range checks {
		if *check.target, ok = text(check.key, check.minimum, check.maximum, check.optional, check.fallback); !ok {
			return connectionInput{}, false
		}
	}
	kinds, present := object.Get("allowedKinds")
	if !present {
		for _, kind := range eventKinds {
			input.allowedKinds = append(input.allowedKinds, kind)
		}
		return input, true
	}
	list, ok := kinds.([]any)
	if !ok {
		return connectionInput{}, false
	}
	for _, kind := range list {
		if name, ok := kind.(string); !ok || !slices.Contains(eventKinds, name) {
			return connectionInput{}, false
		}
	}
	input.allowedKinds = slices.Clone(list)
	if input.allowedKinds == nil {
		input.allowedKinds = []any{}
	}
	return input, true
}

// urlOrigin is a URL's origin, scheme and host in lowercase without the scheme's default port; false when the
// text is not an absolute HTTP(S) URL with a host.
func urlOrigin(text string) (string, bool) {
	parsed, err := url.Parse(text)
	if err != nil || parsed.Host == "" || parsed.Opaque != "" {
		return "", false
	}
	scheme := strings.ToLower(parsed.Scheme)
	if scheme != "https" && scheme != "http" {
		return "", false
	}
	host, port := strings.ToLower(parsed.Hostname()), parsed.Port()
	if strings.Contains(host, ":") {
		host = "[" + host + "]"
	}
	if port != "" && !(scheme == "https" && port == "443") && !(scheme == "http" && port == "80") {
		host += ":" + port
	}
	return scheme + "://" + host, true
}

// Create has an administrator connect a tracker at an origin the installation allows. Its credential is sealed
// apart from project data. A connection whose record (its scope or filter) holds one of the project's secrets,
// the credential it brings included, is refused with invalid_input, and so is a CloudWatch connection whose alarm
// name prefix can match the installation's own alarms (see ticketsdomain.OwnAlarmPrefix); neither the
// connection nor its credential is then stored. Answers the connection as stored.
func (i *Intake) Create(ctx context.Context, actor *cstore.User, projectID string, raw any) (json.RawMessage, error) {
	c := i.ctx
	input, ok := parseConnection(c, raw)
	if !ok {
		return nil, fail(domain.InvalidInput)
	}
	origin, ok := urlOrigin(input.origin)
	if !ok || !slices.Contains(c.Origins, origin) {
		return nil, fail(domain.InvalidInput)
	}
	// The installation's own alarms would come back as work of their own failures.
	if input.provider == string(cstore.EventProviderCloudwatch) && ticketsdomain.OwnAlarmPrefix(c.Namespace, input.scope) {
		return nil, fail(domain.InvalidInput)
	}
	var created json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "event_connection.created", projectID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		credentialID, err := platform.RandomUUID()
		if err != nil {
			return err
		}
		credential := store.Credential{Token: input.token}
		if input.username != "" {
			credential.Username = &input.username
		}
		if err := c.Store.SaveSecret(ctx, projectID, credentialID, credential); err != nil {
			return err
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		connection := entity.Object().Set("ownerId", actor.ID).Set("provider", input.provider).Set("origin", origin).
			Set("scope", input.scope).Set("credentialId", credentialID).Set("enabled", true).
			Set("allowedKinds", input.allowedKinds).Set("filter", input.filter).Set("cursor", nil).
			Set("lastPolledAt", nil).Set("lastError", nil)
		// A scope or a filter is used as written, so one holding a secret is refused rather than redacted.
		if err := platform.AssertNoProjectSecret(ctx, c.Store, projectID, connection); err != nil {
			return err
		}
		created, err = c.Store.Put(ctx, "eventConnections", jsjson.MustStringify(connection), 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return created, nil
}

// WriteBack has an administrator turn ticket write-back off or on for one connection of the project, at the
// revision read (conflict otherwise). Answers the connection as stored.
func (i *Intake) WriteBack(ctx context.Context, actor *cstore.User, projectID, id string, enabled bool, revision float64) (json.RawMessage, error) {
	c := i.ctx
	var written json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "event_connection.write_back", id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		connection, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", id)
		if err != nil {
			return err
		}
		if err := check(connection.value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		if err := check(connection.value.Revision == revision, domain.Conflict); err != nil {
			return err
		}
		written, err = c.Store.Put(ctx, "eventConnections", jsjson.MustStringify(connection.object.Clone().
			Set("writeBack", enabled).Set("updatedAt", c.Now())), int64(connection.value.Revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return written, nil
}

// samePoll reports whether no other poll moved the connection on since read was read: the same cursor and sweep.
func samePoll(latest, read *cstore.EventConnection) bool {
	a, hasA := latest.PollSweep.Get()
	b, hasB := read.PollSweep.Get()
	same := func(x, y *string) bool { return (x == nil && y == nil) || (x != nil && y != nil && *x == *y) }
	return same(latest.Cursor, read.Cursor) &&
		((!hasA && !hasB) || (hasA && hasB && a.From == b.From && a.To == b.To && same(a.After, b.After)))
}

// sweepObject is a poll's sweep as a connection records it: from, to, after; null for none.
func sweepObject(sweep cstore.Nullable[cstore.EventPollSweep]) any {
	value, ok := sweep.Get()
	if !ok {
		return nil
	}
	return jsjson.Obj("from", value.From, "to", value.To, "after", orNull(value.After))
}

// Poll polls connection id under the actor's authority (a project administrator) and answers how many events it
// took in: page after page, each read from the cursor (or the sweep) the page before recorded, until the tracker
// has no changes after them or until (in milliseconds since the epoch; 0 for PollReadMS from now). Every provider
// request ends by until, and a further page begins only while at least the time the page before took is left, so
// a page is rarely cut short. Each page's events are taken in before its cursor and sweep are recorded with the
// connection, so a poll cut short loses nothing it accepted; given a landing, a page's writes, and a failure's, go
// through it, and a poll it refuses ends there. A poll that finds them moved by another poll leaves the rest to
// that one. A failed read — a request the time ran out for included — records only its bounded category and time,
// keeping the cursor.
func (i *Intake) Poll(ctx context.Context, actor *cstore.User, id string, until int64, landing PollLanding) (int, error) {
	c := i.ctx
	if until == 0 {
		until = c.Now() + PollReadMS
	}
	connection, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", id)
	if err != nil {
		return 0, err
	}
	projectID := connection.value.ProjectID
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return 0, err
	}
	if err := check(connection.value.Enabled && c.Events != nil && ticketsdomain.PolledTracker(c.Events, string(connection.value.Provider)), domain.NotReady); err != nil {
		return 0, err
	}
	land := func(ctx context.Context, work func(ctx context.Context) error) error {
		if landing != nil {
			return landing.Apply(ctx, work)
		}
		return work(ctx)
	}
	count := 0
	err = func() error {
		credential, err := c.Store.Secret(ctx, projectID, connection.value.CredentialID)
		if err != nil {
			return err
		}
		current := connection.value
		took := int64(0)
		for current != nil && until-c.Now() > took {
			read := current
			began := c.Now()
			if landing != nil {
				landing.Sending()
			}
			timeout, now := float64(until-began), float64(began)
			result, err := c.Events.Poll(ctx, *read, platform.SourceCredential(credential), events.PollOptions{TimeoutMS: &timeout, Now: &now})
			if err != nil {
				return err
			}
			taken := 0
			var recorded *cstore.EventConnection
			if err := land(ctx, func(ctx context.Context) error {
				taken, recorded = 0, nil
				for _, event := range result.Events {
					request, err := i.Receive(ctx, id, event)
					if err != nil {
						return err
					}
					if request != nil {
						taken++
					}
				}
				return c.Write(ctx, actor.ID, projectID, "events.polled", id, func(ctx context.Context) error {
					if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
						return err
					}
					latest, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", id)
					if err != nil || !samePoll(latest.value, read) {
						return err
					}
					written, err := putStored[cstore.EventConnection](ctx, c, "eventConnections", latest.object.Clone().
						Set("cursor", orNull(result.Cursor)).Set("pollSweep", sweepObject(result.Sweep)).
						Set("lastPolledAt", c.Now()).Set("lastError", nil).Set("updatedAt", c.Now()), latest.value.Revision)
					recorded = written.value
					return err
				})
			}); err != nil {
				return err
			}
			count += taken
			if landing != nil {
				landing.Took(taken)
			}
			current = recorded
			if !result.More {
				break
			}
			took = c.Now() - began
		}
		return nil
	}()
	if err != nil {
		i.recordPollFailure(ctx, id, err, landing)
		return 0, err
	}
	return count, nil
}

// PollScheduled is the periodic poll of connection id, under its owner's current authority, a human
// administrator's for a connection the installation agent made (see platform.Context.OnBehalfOf). An owner who
// can no longer be used or administer the project fails the poll like the provider would: the failure category
// and time are stored with the connection, so its next periodic poll waits a full interval. It reads as Poll
// does, until until (0 for PollReadMS from now), its writes going through landing when given.
func (i *Intake) PollScheduled(ctx context.Context, id string, until int64, landing PollLanding) (int, error) {
	c := i.ctx
	connection, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", id)
	if err != nil {
		return 0, err
	}
	actor, err := c.OnBehalfOf(ctx, connection.value.OwnerID, connection.value.ProjectID)
	if err == nil {
		_, err = c.Project(ctx, actor.ID, connection.value.ProjectID, cstore.Admin)
	}
	if err != nil {
		i.recordPollFailure(ctx, id, err, landing)
		return 0, err
	}
	return i.Poll(ctx, actor, id, until, landing)
}

// eventSchemaError is an event outside the ticket event contract: invalid_input to the caller, and a
// provider_unavailable poll failure for the connection, as any failure that is not a public category is.
type eventSchemaError struct{}

func (eventSchemaError) Error() string { return "the event does not match the ticket event contract" }
func (eventSchemaError) Unwrap() error { return domain.NewError(domain.InvalidInput) }

// pollFailureCode is the bounded category a failed poll records: a public failure's own, provider_unavailable for
// any other.
func pollFailureCode(err error) string {
	var public *domain.Error
	if errors.As(err, &eventSchemaError{}) || !errors.As(err, &public) {
		return string(domain.ProviderUnavailable)
	}
	return string(public.Code)
}

// recordPollFailure stores a failed poll's bounded category and time with the connection; the raw error is not
// kept. Given a landing, the write goes through it, and one it refuses — its pass let the poll go — records
// nothing.
func (i *Intake) recordPollFailure(ctx context.Context, id string, failure error, landing PollLanding) {
	write := func(ctx context.Context) error {
		c := i.ctx
		return c.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", id)
			if err != nil {
				return err
			}
			_, err = c.Store.Put(ctx, "eventConnections", jsjson.MustStringify(current.object.Clone().
				Set("lastPolledAt", c.Now()).Set("lastError", pollFailureCode(failure))), int64(current.value.Revision))
			return err
		})
	}
	if landing != nil {
		// A pass that let the poll go records nothing more of it.
		_ = landing.Apply(ctx, write)
		return
	}
	_ = write(ctx)
}

// receiveScope is the connection, the actor and the project a polled ticket event is taken in under, or ok false
// when the event is skipped. The connection must be enabled and of a supported provider, and the project must not
// be disconnected (not_ready otherwise). Its owner must still be an administrator of the project: a ticket becomes
// work only on the word of someone who may connect event sources, so an owner who lost that role or the project
// rejects the event with forbidden instead of having it recorded. The owner becomes the requester of the
// resulting request. For a connection the installation agent made, the project's human administrator takes the
// owner's place, and the event waits for one (see platform.Context.OnBehalfOf). Events of a kind the connection
// does not take, or whose text lacks its filter, are skipped.
func (i *Intake) receiveScope(ctx context.Context, connectionID string, event events.IncomingEvent) (*receiveScope, error) {
	c := i.ctx
	connection, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", connectionID)
	if err != nil {
		return nil, err
	}
	if err := check(connection.value.Enabled && capabilities(c, string(connection.value.Provider)).Intake, domain.NotReady); err != nil {
		return nil, err
	}
	actor, err := c.OnBehalfOf(ctx, connection.value.OwnerID, connection.value.ProjectID)
	if err != nil {
		return nil, err
	}
	project, err := c.Project(ctx, actor.ID, connection.value.ProjectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := check(project.Status != cstore.Disconnected, domain.NotReady); err != nil {
		return nil, err
	}
	scope := &receiveScope{connection: connection.value, actor: actor, project: project}
	// A removal starts no work; like a re-read, it holds work the connection took in, whatever its kinds.
	if event.Kind == runtime.EventKind("removed") {
		return scope, nil
	}
	if !slices.Contains(connection.value.AllowedKinds, string(event.Kind)) {
		return nil, nil
	}
	if filter := connection.value.Filter; filter != "" && !strings.Contains(event.Title+"\n"+event.Body, filter) {
		return nil, nil
	}
	return scope, nil
}

type receiveScope struct {
	connection *cstore.EventConnection
	actor      *cstore.User
	project    *cstore.Project
}

// eventObject is an event as the ticket event contract reads it.
func eventObject(event events.IncomingEvent) *jsjson.Object {
	object := jsjson.Obj("objectId", event.ObjectID, "revision", event.Revision, "occurredAt", event.OccurredAt,
		"kind", string(event.Kind), "title", event.Title, "body", event.Body, "url", orNull(event.URL))
	if event.Ticket != nil {
		labels := make([]any, len(event.Ticket.Labels))
		for index, label := range event.Ticket.Labels {
			labels[index] = label
		}
		object.Set("ticket", jsjson.Obj("identifier", orNull(event.Ticket.Identifier), "state", orNull(event.Ticket.State),
			"labels", labels, "priority", orNull(event.Ticket.Priority), "createdAt", orNull(event.Ticket.CreatedAt)))
	}
	return object
}

// snapshotObject is a ticket snapshot as a request records it: identifier, state, labels, priority, createdAt,
// observedAt.
func snapshotObject(snapshot *cstore.TicketSnapshot) *jsjson.Object {
	labels := make([]any, len(snapshot.Labels))
	for index, label := range snapshot.Labels {
		labels[index] = label
	}
	return jsjson.Obj("identifier", orNull(snapshot.Identifier), "state", orNull(snapshot.State), "labels", labels,
		"priority", orNull(snapshot.Priority), "createdAt", orNull(snapshot.CreatedAt), "observedAt", snapshot.ObservedAt)
}

// Receive takes in a polled ticket event of connection connectionID and answers the request revision it
// recorded, as stored, or nil when it recorded none. The event must match the ticket event contract
// (invalid_input otherwise). A receipt and its logical request commit together, making a concurrent repeated read
// harmless. The ticket's state, labels, priority, identifier and creation time are kept on its requests. When the
// adopted profile names active states, only a ticket in an active, non-terminal state with every required label
// starts work: an ineligible ticket creates no request, or no new revision, until an event shows it eligible.
// Moving into the active states then creates the request, and a request cancelled while its ticket was outside
// them starts again. Without active states, creation and content changes are taken as before. Milo's own closing
// of a ticket it completed comes back as an echo that cancels nothing; any other newer closing cancels the
// ticket's requests, the subtasks split from them and their unfinished work.
//
// A content change of a ticket whose reviewed revision passed, carries Milo's confirmed ticket review label on the
// event and comes through a connection where that label is a signal (see LabelSignal) is recorded as an input
// revision but not used (WorkRequest.Unapplied): the reviewed revision stays the work input until a person takes
// the label off. Any other content change first applies the edits recorded that way, so the newest content is
// what the next review reads.
//
// A transaction conflict another delivery of the same receipt caused is confirmed under current authority
// without replaying the write. A removal that is the newest word on the ticket is passed to OnRemoved once the
// receipt is committed.
func (i *Intake) Receive(ctx context.Context, connectionID string, event events.IncomingEvent) (json.RawMessage, error) {
	c := i.ctx
	if runtime.Validate("ticketEvent", jsjson.MustStringify(eventObject(event))) != nil {
		return nil, eventSchemaError{}
	}
	receiptID := platform.Hash(connectionID + ":" + event.ObjectID + ":" + event.Revision + ":" + string(event.Kind))
	// Whether this delivery recorded the newest word on the ticket and that word is its removal.
	removed := false
	var received json.RawMessage
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		removed, received = false, nil
		var err error
		received, removed, err = i.receive(ctx, connectionID, receiptID, event)
		return err
	})
	if err != nil {
		removed = false
		var public *domain.Error
		if !errors.As(err, &public) || public.Code != domain.Conflict {
			return nil, err
		}
		// Another delivery can commit the same receipt while this transaction exhausts its retries. Confirm that
		// exact committed result under current authority without replaying the write.
		scope, scopeErr := i.receiveScope(ctx, connectionID, event)
		if scopeErr != nil {
			return nil, scopeErr
		}
		if scope == nil {
			return nil, nil
		}
		receipt, getErr := c.Store.Get(ctx, "eventReceipts", receiptID)
		if getErr != nil {
			return nil, getErr
		}
		if receipt != nil {
			return nil, nil
		}
		return nil, err
	}
	// The receipt is committed first; a hold that fails here is left to the next re-read, which sees the same.
	if removed && i.OnRemoved != nil {
		_ = i.OnRemoved(ctx, connectionID, event.ObjectID)
	}
	return received, nil
}

// receive is Receive inside its transaction: the request it recorded (nil for none) and whether the event is the
// newest word on the ticket and that word its removal.
func (i *Intake) receive(ctx context.Context, connectionID, receiptID string, event events.IncomingEvent) (json.RawMessage, bool, error) {
	c := i.ctx
	scope, err := i.receiveScope(ctx, connectionID, event)
	if err != nil || scope == nil {
		return nil, false, err
	}
	connection, actor, project := scope.connection, scope.actor, scope.project
	if err := check(!math.IsNaN(event.OccurredAt) && !math.IsInf(event.OccurredAt, 0) && event.Revision != "" && event.ObjectID != "",
		domain.InvalidInput); err != nil {
		return nil, false, err
	}
	if existing, err := c.Store.Get(ctx, "eventReceipts", receiptID); err != nil || existing != nil {
		return nil, false, err
	}
	receipts, err := listValues[cstore.EventReceipt](ctx, c, "eventReceipts", project.ID)
	if err != nil {
		return nil, false, err
	}
	var prior *cstore.EventReceipt
	for _, receipt := range receipts {
		if receipt.ConnectionID == connectionID && receipt.ObjectID == event.ObjectID && (prior == nil || receipt.OccurredAt > prior.OccurredAt) {
			prior = receipt
		}
	}
	logicalKey := ticketsdomain.TicketKey(connectionID, event.ObjectID)
	group, err := ticketRequests(ctx, c, project.ID, logicalKey)
	if err != nil {
		return nil, false, err
	}
	var previous *stored[cstore.WorkRequest]
	for index := range group {
		if previous == nil || group[index].value.CreatedAt > previous.value.CreatedAt {
			previous = &group[index]
		}
	}
	var snapshot *cstore.TicketSnapshot
	if event.Ticket != nil {
		var priority *int64
		if event.Ticket.Priority != nil {
			priority = new(int64(*event.Ticket.Priority))
		}
		snapshot = ticketsdomain.TicketSnapshot(&runtime.TicketMetadata{CreatedAt: event.Ticket.CreatedAt, Identifier: event.Ticket.Identifier,
			Labels: event.Ticket.Labels, Priority: priority, State: event.Ticket.State}, float64(c.Now()))
		// The snapshot keeps the event's own numbers.
		snapshot.Priority = event.Ticket.Priority
	}
	profile, err := requireValue[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
	if err != nil {
		return nil, false, err
	}
	settings := tracker(profile)
	declared := capabilities(c, string(connection.Provider))
	// Alarms are not tickets: ticket selection never holds them back.
	selecting := declared.Tickets && ticketsdomain.SelectsTickets(settings)
	eligible := !selecting || ticketsdomain.EligibleTicket(snapshot, settings)
	// observe keeps a newer ticket snapshot on a request that this event does not replace: the record to write,
	// or nil when it shows that ticket already.
	observe := func(existing stored[cstore.WorkRequest]) *jsjson.Object {
		current, ok := existing.value.Ticket.Get()
		var shown *cstore.TicketSnapshot
		if ok {
			shown = &current
		}
		if snapshot != nil && !ticketsdomain.SameTicket(shown, snapshot) {
			return existing.object.Clone().Set("ticket", snapshotObject(snapshot))
		}
		return nil
	}
	observed := func(existing stored[cstore.WorkRequest]) *jsjson.Object {
		if object := observe(existing); object != nil {
			return object
		}
		return existing.object.Clone()
	}
	// observeLatest keeps the snapshot on the latest revision and on the one work goes by, which differ while an
	// edit recorded under Milo's ticket review label is the latest.
	observeLatest := func() error {
		var targets []stored[cstore.WorkRequest]
		if previous != nil {
			targets = append(targets, *previous)
		}
		if work := WorkRevision(values(group)); work != nil && (previous == nil || work != previous.value) {
			for _, item := range group {
				if item.value == work {
					targets = append(targets, item)
				}
			}
		}
		for _, existing := range targets {
			if object := observe(existing); object != nil {
				if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(object.Set("updatedAt", c.Now())), int64(existing.value.Revision)); err != nil {
					return err
				}
			}
		}
		return nil
	}
	// Milo's own completion closes the ticket; that echo is not the source closing the request.
	status, err := getValue[cstore.TicketStatusRecord](ctx, c.Store, "ticketStatuses", TicketStatusID(logicalKey))
	if err != nil {
		return nil, false, err
	}
	var done *float64
	if status != nil {
		done = status.Transitions.Done
	}
	// Only the closing that follows Milo's own completion is its echo; a later closing is a person's.
	closedByMilo := event.Kind == "closed" && done != nil && event.OccurredAt >= *done-echoMS && event.OccurredAt <= *done+echoMS &&
		!(previous != nil && previous.value.CreatedAt > *done)
	newer := prior == nil || event.OccurredAt > prior.OccurredAt
	removed := newer && event.Kind == "removed"
	var request json.RawMessage
	switch {
	case newer && closedByMilo:
		if err := observeLatest(); err != nil {
			return nil, false, err
		}
	case newer && event.Kind == "closed":
		closing, err := ticketRequests(ctx, c, project.ID, logicalKey)
		if err != nil {
			return nil, false, err
		}
		// The subtasks split from the closed ticket's request end with it, their work included.
		if _, _, err := requestshandler.EndSplitFrom(ctx, c, project.ID, values(closing)); err != nil {
			return nil, false, err
		}
		for _, existing := range closing {
			if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(observed(existing).
				Set("state", string(cstore.WorkRequestStateCancelled)).Set("updatedAt", c.Now())), int64(existing.value.Revision)); err != nil {
				return nil, false, err
			}
			runs, err := listStored[cstore.RunsClass](ctx, c, "runs", inProject(project.ID))
			if err != nil {
				return nil, false, err
			}
			for _, run := range runs {
				if run.value.RequestID == nil || *run.value.RequestID != existing.value.ID || run.value.Status == cstore.RunStatusCompleted ||
					run.value.Status == cstore.RunStatusFailed || run.value.Status == cstore.RunStatusCancelled {
					continue
				}
				stopped := requestshandler.CancellationRequested(requestshandler.Run{Value: run.value, Object: run.object}, c.Now())
				if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(stopped), int64(run.value.Revision)); err != nil {
					return nil, false, err
				}
			}
		}
	case newer && event.Kind != "recovered" && event.Kind != "removed":
		if request, err = i.revision(ctx, receiveRevision{scope: scope, event: event, group: group, previous: previous,
			prior: prior, logicalKey: logicalKey, snapshot: snapshot, settings: settings, selecting: selecting,
			eligible: eligible}); err != nil {
			return nil, false, err
		}
		if request == nil {
			if err := observeLatest(); err != nil {
				return nil, false, err
			}
		}
	}
	redact := func(text string) (string, error) { return c.Store.Redact(ctx, project.ID, text) }
	title, err := redact(event.Title)
	if err != nil {
		return nil, false, err
	}
	body, err := redact(event.Body)
	if err != nil {
		return nil, false, err
	}
	var link any
	if event.URL != nil && *event.URL != "" {
		if link, err = redact(*event.URL); err != nil {
			return nil, false, err
		}
	}
	var requestID any
	switch {
	case request != nil:
		id, _ := jsjson.ParseBytes(request)
		requestID, _ = id.(*jsjson.Object).Get("id")
	case previous != nil:
		requestID = previous.value.ID
	}
	entity, err := c.Entity(project.ID, receiptID)
	if err != nil {
		return nil, false, err
	}
	receipt := entity.Object().Set("connectionId", connectionID).Set("objectId", event.ObjectID).
		Set("sourceRevision", event.Revision).Set("occurredAt", event.OccurredAt).Set("kind", string(event.Kind)).
		Set("title", title).Set("body", body).Set("url", link).Set("requestId", requestID)
	if _, err := c.Store.Put(ctx, "eventReceipts", jsjson.MustStringify(receipt), 0); err != nil {
		return nil, false, err
	}
	if err := c.Store.Audit(ctx, project.ID, actor.ID, "event.received", receiptID, c.Now()); err != nil {
		return nil, false, err
	}
	return request, removed, nil
}

// requestEnded reports whether a request's work ended: it is done, or it ended as the factory loop's measures
// see it (see factoryloopdomain.RequestEnd) by its own runs and the pull requests they delivered.
func requestEnded(ctx context.Context, c *platform.Context, projectID string, request *cstore.WorkRequest) (bool, error) {
	// A done, cancelled or no-change request ended whatever its runs and pull requests are.
	switch request.State {
	case cstore.WorkRequestStateDone, cstore.WorkRequestStateCancelled, cstore.WorkRequestStateNoChange:
		return true, nil
	}
	runs, err := listValues[cstore.RunsClass](ctx, c, "runs", projectID)
	if err != nil {
		return false, err
	}
	var own []*cstore.RunsClass
	delivered := map[string]bool{}
	for _, run := range runs {
		if run.RequestID != nil && *run.RequestID == request.ID {
			own = append(own, run)
			delivered[run.ID] = true
		}
	}
	// Without runs of its own it delivered no pull request.
	if len(own) == 0 {
		_, _, ended := factoryloopdomain.RequestEnd(request, nil, nil)
		return ended, nil
	}
	pulls, err := listValues[cstore.PullsClass](ctx, c, "pulls", projectID)
	if err != nil {
		return false, err
	}
	var theirs []*cstore.PullsClass
	for _, pull := range pulls {
		if delivered[pull.RunID] {
			theirs = append(theirs, pull)
		}
	}
	_, _, ended := factoryloopdomain.RequestEnd(request, own, theirs)
	return ended, nil
}

// ticketRequests are the project's requests of the logical key, in the store's order.
func ticketRequests(ctx context.Context, c *platform.Context, projectID, logicalKey string) ([]stored[cstore.WorkRequest], error) {
	all, err := listStored[cstore.WorkRequest](ctx, c, "requests", inProject(projectID))
	if err != nil {
		return nil, err
	}
	var group []stored[cstore.WorkRequest]
	for _, item := range all {
		if item.value.LogicalKey == logicalKey {
			group = append(group, item)
		}
	}
	return group, nil
}

// receiveRevision is what an event that may start a request revision is judged by.
type receiveRevision struct {
	scope      *receiveScope
	event      events.IncomingEvent
	group      []stored[cstore.WorkRequest]
	previous   *stored[cstore.WorkRequest]
	prior      *cstore.EventReceipt
	logicalKey string
	snapshot   *cstore.TicketSnapshot
	settings   *ticket.Tracker
	selecting  bool
	eligible   bool
}

// revision records the request revision a created, updated or alarm event starts, as stored, or nil when it
// starts none: the ticket is not eligible, or its content, its alarm or its return to the selection is no news.
// An alarm that fires again while its latest request has not ended starts none: its receipt names that request.
func (i *Intake) revision(ctx context.Context, r receiveRevision) (json.RawMessage, error) {
	c := i.ctx
	connection, project := r.scope.connection, r.scope.project
	// Milo's own ticket review section is not the ticket's content: it neither makes a revision nor is reviewed.
	tickets := capabilities(c, string(connection.Provider)).Tickets
	content := r.event.Body
	if tickets {
		content = ticket.WithoutSection(content)
	}
	sourceBody, err := c.Store.Redact(ctx, project.ID, content)
	if err != nil {
		return nil, err
	}
	title, err := c.Store.Redact(ctx, project.ID, r.event.Title)
	if err != nil {
		return nil, err
	}
	// Recorded clarification answers remain part of the request across later source revisions.
	answers := []any{}
	if r.previous != nil {
		if recorded, ok := r.previous.object.Get("answers"); ok {
			if list, ok := recorded.([]any); ok {
				answers = list
			}
		}
	}
	body, err := requestanswers.BodyWithAnswers(sourceBody, answers)
	if err != nil {
		return nil, err
	}
	previous := r.previous
	// A request cancelled while its ticket was outside the selection starts again once it is back.
	returned := false
	if r.selecting && previous != nil && previous.value.State == cstore.WorkRequestStateCancelled {
		if shown, ok := previous.value.Ticket.Get(); ok && !ticketsdomain.EligibleTicket(&shown, r.settings) {
			returned = true
		}
	}
	changed := previous != nil && (previous.value.Body != body || previous.value.Title != title)
	if !r.eligible {
		return nil, nil
	}
	// An alarm's ALARM is news only once its latest request ended: while one is open, the alarm firing again is
	// that request's, and its receipt names it.
	if r.event.Kind == "alarm" && previous != nil {
		ended, err := requestEnded(ctx, c, project.ID, previous.value)
		if err != nil || !ended {
			return nil, err
		}
	}
	if !(previous == nil || changed || r.event.Kind == "alarm" ||
		(previous.value.State == cstore.WorkRequestStateCancelled && r.prior != nil && r.prior.Kind == "closed") || returned) {
		return nil, nil
	}
	// The section the body carries is kept with the revision, so a verdict Milo lost is recovered from it without
	// reading the ticket's receipts again.
	var section *cstore.TicketReviewSection
	if tickets {
		redacted, err := c.Store.Redact(ctx, project.ID, r.event.Body)
		if err != nil {
			return nil, err
		}
		section = ticket.ReadSection(redacted)
	}
	// An edit of a passed ticket while Milo's confirmed label is on it is recorded, not used: work keeps the
	// reviewed content, and the person decides by taking the label off when it is reviewed again.
	group := values(r.group)
	work := WorkRevision(group)
	unapplied := tickets && work != nil && work.State != cstore.WorkRequestStateCancelled && changed &&
		r.snapshot != nil && slices.Contains(r.snapshot.Labels, ticket.ReviewLabel) && LabelSignal(c, connection, r.settings)
	if unapplied {
		review, err := TicketReviewOf(ctx, c, work)
		if err != nil {
			return nil, err
		}
		unapplied = LabelledPass(review)
	}
	if !unapplied {
		if _, err := ApplyEdits(ctx, c, group); err != nil {
			return nil, err
		}
	}
	entity, err := c.Entity(project.ID, "")
	if err != nil {
		return nil, err
	}
	object := entity.Object().Set("title", title).Set("body", body)
	if len(answers) > 0 {
		object.Set("sourceBody", sourceBody).Set("answers", answers)
	}
	var predecessor any
	if previous != nil {
		predecessor = previous.value.ID
	}
	var link any
	if r.event.URL != nil && *r.event.URL != "" {
		if link, err = c.Store.Redact(ctx, project.ID, *r.event.URL); err != nil {
			return nil, err
		}
	}
	object.Set("initiatorId", r.scope.actor.ID).Set("assigneeId", nil).Set("logicalKey", r.logicalKey).
		Set("predecessorId", predecessor).
		Set("source", jsjson.Obj("provider", string(connection.Provider), "objectId", r.event.ObjectID, "revision", r.event.Revision, "url", link)).
		Set("state", string(cstore.Received)).Set("analysis", nil).Set("decisionIds", []any{})
	if r.snapshot != nil {
		object.Set("ticket", snapshotObject(r.snapshot))
	}
	if section != nil {
		object.Set("ticketReviewSection", jsjson.Obj("status", string(section.Status), "seal", section.Seal, "payload", orNull(section.Payload)))
	}
	if unapplied {
		object.Set("unapplied", true)
	}
	return c.Store.Put(ctx, "requests", jsjson.MustStringify(object), 0)
}
