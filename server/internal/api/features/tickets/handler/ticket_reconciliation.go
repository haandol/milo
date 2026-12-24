package ticketshandler

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"slices"
	"sync"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// writingMS is how long a transition Milo is still sending keeps the ticket's state from being judged after its
// first attempt; retries of the same stage do not extend it.
const writingMS = 10 * 60_000

// RunControl is what the reconciliation asks of the runs feature (runshandler.Runs): to stop this process's
// execution of a run whose cancellation it recorded, and to resume a run its request's hold stopped once the hold
// is released. The runs feature imports this package, so it is named here as an interface.
type RunControl interface {
	Interrupt(ctx context.Context, id string) error
	ResumeHeld(ctx context.Context, id string) (json.RawMessage, error)
}

// Pending is a connection's tickets with work, as one read sees them.
type Pending struct {
	// IDs are the tickets whose requests are held or still have work to do, in the order their first request is
	// stored.
	IDs []string
	// Identifiers are the persisted key of each ticket that has one.
	Identifiers map[string]string
}

// TicketRead is what one read of a connection's tickets returned, applied once it lands (see ApplyRead).
type TicketRead struct {
	Connection *cstore.EventConnection
	// IDs are the tickets it read.
	IDs    []string
	Events []events.IncomingEvent
	// StartedAt is when the read was sent: a label missing from what it returned counts as taken off only when
	// Milo confirmed it before then, so a read already on its way while Milo put its label on is not taken for a
	// person's removal.
	StartedAt int64
}

// AppliedRead is what applying a read did.
type AppliedRead struct {
	// Count is how many of the tickets it read came back.
	Count int
	// Settled are the tickets whose state was judged: a ticket whose write failed is not among them.
	Settled []string
	// Changed reports whether a ticket's state held, released or ended work.
	Changed bool
}

// TicketRef is the ticket a run works for and the connection that reads it again.
type TicketRef struct {
	ConnectionID string
	ObjectID     string
}

// outcome is the work a ticket's state stopped, to interrupt here, and the held work its release resumes; nil
// when the state changed nothing.
type outcome struct {
	stopped []string
	resume  []string
}

// What judging one ticket's state did.
const (
	applyFailed    = "failed"
	applyUnchanged = "unchanged"
	applyChanged   = "changed"
)

// TicketReconciliation reads the tickets of requests that still have work again, by id, at each project's poll
// interval — once per connection and tick, whatever the number of runs — and applies their current state under
// the adopted profile's selection, as Symphony's tick refreshes the tracker state of its running issues (SPEC
// 8.5). A ticket with work whose change a provider delivers is read again at once (see Changed): the delivery is
// only a hint, and what is judged is always the state read back. A terminal ticket stops its work like a closed
// one. A ticket outside the active states, or without a required label, holds its request: no new run starts,
// running work receives stop intent, and branch, pull request and usage stay. When the ticket is back the hold is
// released and the stopped work resumes within its remaining allowance. A ticket the read no longer returns,
// because it was deleted or the connection can no longer see it, holds its request the same way until it is seen
// again. A ticket's hold and end apply to the subtasks split from its request and their runs as well: a hold
// stops their running work, and the subtasks wait with their parent (see WaitsForTicket) until the release
// resumes it; an end cancels the subtasks that have not ended and stops their work. A state Milo itself wrote is
// never read as a person's change, though it never undoes a person's move out of the work states either, and a
// read that fails changes nothing until the next interval. A dispatcher pass reads beside its ticks (see
// TrackerReads), applying each read here as it lands.
type TicketReconciliation struct {
	ctx  *platform.Context
	runs RunControl

	mu sync.Mutex
	// refreshed is when each connection's tickets with work were last read together, in this process.
	refreshed map[string]int64
}

// NewTicketReconciliation is the reconciliation of the context's tickets, interrupting and resuming work through
// runs.
func NewTicketReconciliation(c *platform.Context, runs RunControl) *TicketReconciliation {
	return &TicketReconciliation{ctx: c, runs: runs, refreshed: map[string]int64{}}
}

// The intake's hooks are the reconciliation's own reads.
var _ = Intake{OnRemoved: (*TicketReconciliation)(nil).Removed}

// selection picks, from a connection's tickets with work, those one read reads.
type selection struct {
	connectionID string
	pick         func(Pending) []string
}

func allPending(pending Pending) []string { return pending.IDs }

// ReconcileAll reads each connection's tickets with work again, all of them in one read, once its project's
// polling interval passed since its tickets were last read. The connections are read side by side, each read
// applied as it lands. A connection whose read failed changes nothing, as Symphony keeps its workers running when
// their refresh fails (SPEC 8.5): work of its tickets is judged on what was last read.
func (t *TicketReconciliation) ReconcileAll(ctx context.Context) error {
	c := t.ctx
	if c.Events == nil {
		return nil
	}
	connections, err := connectionsOf(ctx, c, nil)
	if err != nil {
		return err
	}
	var reading []selection
	for _, connection := range connections {
		if !connection.Enabled || !capabilities(c, string(connection.Provider)).Reread {
			continue
		}
		now := c.Now()
		operations, err := projectshandler.ProjectOperations(ctx, c, connection.ProjectID)
		if err != nil {
			// Each connection is read again at its next interval.
			continue
		}
		t.mu.Lock()
		last, ok := t.refreshed[connection.ID]
		due := !ok || float64(now-last) >= operations.PollIntervalMS
		if due {
			t.refreshed[connection.ID] = now
		}
		t.mu.Unlock()
		if due {
			reading = append(reading, selection{connection.ID, allPending})
		}
	}
	t.refreshTogether(ctx, reading)
	return nil
}

// connectionsOf are the event connections of every project (projectID nil) or of one, in the store's order.
func connectionsOf(ctx context.Context, c *platform.Context, projectID *string) ([]*cstore.EventConnection, error) {
	items, err := listStored[cstore.EventConnection](ctx, c, "eventConnections", projectID)
	if err != nil {
		return nil, err
	}
	return values(items), nil
}

// BeforeStart reads again, right before starting may start — a conductor's claim of its due retry — the ticket
// each of them works for: a request's own ticket, or for a subtask the ticket of the request it was split from;
// once per connection however many they are, applying their state as a re-read does. So work whose ticket closed
// or left the work states since its last read never starts, as Symphony reads an issue again before it dispatches
// its retry (SPEC 8.4). Answers the connections whose read failed, which changed nothing: no work of their tickets
// should start then, as Symphony schedules a retry whose refresh failed again (SPEC 16.6). Work without a ticket
// the connection can read again needs no read. The connections are read side by side.
func (t *TicketReconciliation) BeforeStart(ctx context.Context, starting []*cstore.RunsClass) (map[string]bool, error) {
	if t.ctx.Events == nil || len(starting) == 0 {
		return map[string]bool{}, nil
	}
	var order []string
	tickets := map[string]map[string]bool{}
	for _, run := range starting {
		ref, err := t.TicketOf(ctx, run)
		if err != nil {
			return nil, err
		}
		if ref == nil {
			continue
		}
		if tickets[ref.ConnectionID] == nil {
			order = append(order, ref.ConnectionID)
			tickets[ref.ConnectionID] = map[string]bool{}
		}
		tickets[ref.ConnectionID][ref.ObjectID] = true
	}
	reading := make([]selection, 0, len(order))
	for _, connectionID := range order {
		objectIDs := tickets[connectionID]
		reading = append(reading, selection{connectionID, func(pending Pending) []string {
			return slices.DeleteFunc(slices.Clone(pending.IDs), func(id string) bool { return !objectIDs[id] })
		}})
	}
	return t.refreshTogether(ctx, reading), nil
}

// refreshTogether reads again the tickets with work that each selection picks, the connections side by side, and
// applies each read as it lands — one connection's at a time — so a slow connection delays no other's judgement.
// Answers the connections whose read failed or could not be applied, for which nothing a failed read would change
// changed.
func (t *TicketReconciliation) refreshTogether(ctx context.Context, reading []selection) map[string]bool {
	failed := map[string]bool{}
	var mu, applying sync.Mutex
	var group sync.WaitGroup
	for _, item := range reading {
		group.Go(func() {
			read, err := t.Read(ctx, item.connectionID, item.pick, 0, nil)
			if err == nil && read != nil {
				applying.Lock()
				_, err = t.ApplyRead(ctx, read)
				applying.Unlock()
			}
			if err != nil || read == nil {
				// Nothing more changes; a later tick reads it again.
				mu.Lock()
				failed[item.connectionID] = true
				mu.Unlock()
			}
		})
	}
	group.Wait()
	return failed
}

// TicketOf is the ticket run works for and the connection that reads it again: its request's own ticket, or for
// a subtask the ticket of the request it was split from, through the enabled connection it came from when that
// connection can read tickets again; nil otherwise.
func (t *TicketReconciliation) TicketOf(ctx context.Context, run *cstore.RunsClass) (*TicketRef, error) {
	c := t.ctx
	if run.RequestID == nil || *run.RequestID == "" {
		return nil, nil
	}
	request, err := getValue[cstore.WorkRequest](ctx, c.Store, "requests", *run.RequestID)
	if err != nil {
		return nil, err
	}
	owner := request
	if request != nil {
		origin, _ := request.Origin.Get()
		if parentID, _ := request.ParentID.Get(); origin == cstore.Subtask && parentID != "" {
			parent, err := getValue[cstore.WorkRequest](ctx, c.Store, "requests", parentID)
			if err != nil {
				return nil, err
			}
			if parent != nil {
				owner = parent
			}
		}
	}
	if owner == nil {
		return nil, nil
	}
	if _, ok := owner.Ticket.Get(); !ok {
		return nil, nil
	}
	connections, err := connectionsOf(ctx, c, &owner.ProjectID)
	if err != nil {
		return nil, err
	}
	for _, connection := range connections {
		if connection.Enabled && string(connection.Provider) == string(owner.Source.Provider) &&
			capabilities(c, string(connection.Provider)).Reread &&
			owner.LogicalKey == ticketsdomain.TicketKey(connection.ID, owner.Source.ObjectID) {
			return &TicketRef{ConnectionID: connection.ID, ObjectID: owner.Source.ObjectID}, nil
		}
	}
	return nil, nil
}

// Removed holds the work of a ticket its tracker reported removed, exactly as a re-read that no longer returns it
// would, and only where that re-read could later see it again and release the hold.
func (t *TicketReconciliation) Removed(ctx context.Context, connectionID, objectID string) error {
	c := t.ctx
	if c.Events == nil {
		return nil
	}
	connection, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", connectionID)
	if err != nil {
		return err
	}
	if !connection.value.Enabled || !capabilities(c, string(connection.value.Provider)).Reread {
		return nil
	}
	project, err := requireValue[cstore.Project](ctx, c.Store, "projects", connection.value.ProjectID)
	if err != nil {
		return err
	}
	if project.Status != cstore.ProjectStatusActive {
		return nil
	}
	pending, err := t.pending(ctx, connection.value)
	if err != nil {
		return err
	}
	if slices.Contains(pending.IDs, objectID) {
		_, err = t.apply(ctx, connection.value, objectID, nil, c.Now())
	}
	return err
}

// Reconcile refreshes one connection's tickets now; answers how many were read back, 0 when the read failed.
func (t *TicketReconciliation) Reconcile(ctx context.Context, connectionID string) (int, error) {
	count, _, err := t.refresh(ctx, connectionID, allPending)
	return count, err
}

// refresh reads again the connection's tickets with work that pick picks, by one read of the tracker port however
// many they are (the adapter batches and pages it), and applies each; answers how many came back, and false when
// the read failed, which changes nothing.
func (t *TicketReconciliation) refresh(ctx context.Context, connectionID string, pick func(Pending) []string) (int, bool, error) {
	if t.ctx.Events == nil {
		return 0, true, nil
	}
	read, err := t.Read(ctx, connectionID, pick, 0, nil)
	if err != nil || read == nil {
		return 0, false, err
	}
	applied, err := t.ApplyRead(ctx, read)
	return applied.Count, true, err
}

// Read is the current state of the connection's tickets with work that pick picks, by one read of the tracker
// port however many they are (the adapter batches and pages it), every provider request ending by until (in
// milliseconds since the epoch; 0 for no bound) — no request is sent once it has passed. With nothing to read it
// answers a read of no tickets; a read the tracker failed answers nil, logged with its bounded category, and
// changes nothing. sending, when given, learns when the read goes to the tracker. It writes nothing: ApplyRead
// applies it.
func (t *TicketReconciliation) Read(ctx context.Context, connectionID string, pick func(Pending) []string, until int64, sending func()) (*TicketRead, error) {
	c := t.ctx
	connection, err := requireValue[cstore.EventConnection](ctx, c.Store, "eventConnections", connectionID)
	if err != nil {
		return nil, err
	}
	nothing := &TicketRead{Connection: connection, IDs: []string{}, Events: []events.IncomingEvent{}, StartedAt: c.Now()}
	if c.Events == nil || !connection.Enabled || !capabilities(c, string(connection.Provider)).Reread {
		return nothing, nil
	}
	project, err := requireValue[cstore.Project](ctx, c.Store, "projects", connection.ProjectID)
	if err != nil {
		return nil, err
	}
	if project.Status != cstore.ProjectStatusActive {
		return nothing, nil
	}
	pending, err := t.pending(ctx, connection)
	if err != nil {
		return nil, err
	}
	// Every ticket with work is read again, whatever the selection: a deleted ticket holds its work either way.
	ids := pick(pending)
	if len(ids) == 0 {
		return nothing, nil
	}
	credential, err := c.Store.Secret(ctx, connection.ProjectID, connection.CredentialID)
	if err != nil {
		return nil, err
	}
	failed := func(err error) (*TicketRead, error) {
		// Work keeps running on what was last known; the next interval reads again.
		code := string(domain.ProviderUnavailable)
		var public *domain.Error
		if errors.As(err, &public) {
			code = string(public.Code)
		}
		c.Log("ticket.refresh_failed", platform.LogKeys{ProjectID: connection.ProjectID, ConnectionID: connection.ID, Code: code})
		return nil, nil
	}
	var left *float64
	if until != 0 {
		remaining := float64(until - c.Now())
		if remaining <= 0 {
			return failed(domain.NewError(domain.ProviderUnavailable))
		}
		left = &remaining
	}
	if sending != nil {
		sending()
	}
	startedAt := c.Now()
	identifiers := map[string]string{}
	for _, id := range ids {
		if identifier := pending.Identifiers[id]; identifier != "" {
			identifiers[id] = identifier
		}
	}
	read, err := c.Events.FetchIssues(ctx, *connection, platform.SourceCredential(credential), ids, identifiers, left)
	if err != nil {
		return failed(err)
	}
	if read == nil {
		read = []events.IncomingEvent{}
	}
	return &TicketRead{Connection: connection, IDs: ids, Events: read, StartedAt: startedAt}, nil
}

// eventSnapshot is the ticket snapshot an event carries, observed at now; nil without one. The snapshot keeps the
// event's own numbers.
func eventSnapshot(event events.IncomingEvent, now int64) *cstore.TicketSnapshot {
	if event.Ticket == nil {
		return nil
	}
	var priority *int64
	if event.Ticket.Priority != nil {
		priority = new(int64(*event.Ticket.Priority))
	}
	snapshot := ticketsdomain.TicketSnapshot(&runtime.TicketMetadata{CreatedAt: event.Ticket.CreatedAt, Identifier: event.Ticket.Identifier,
		Labels: event.Ticket.Labels, Priority: priority, State: event.Ticket.State}, float64(now))
	snapshot.Priority = event.Ticket.Priority
	return snapshot
}

// ApplyRead applies the state a read returned to each ticket it asked for, one ticket's transaction at a time;
// answers how many came back, the tickets whose state was judged — one whose write failed (lost authority, a
// concurrent change, a lease no longer held) is not — and whether any of them held, released or ended work. It
// fails only when interrupting work a state stopped failed.
func (t *TicketReconciliation) ApplyRead(ctx context.Context, read *TicketRead) (AppliedRead, error) {
	applied := AppliedRead{Settled: []string{}}
	settle := func(objectID, result string) {
		if result == applyFailed {
			return
		}
		applied.Settled = append(applied.Settled, objectID)
		if result == applyChanged {
			applied.Changed = true
		}
	}
	returned := map[string]bool{}
	for _, event := range read.Events {
		returned[event.ObjectID] = true
		snapshot := eventSnapshot(event, t.ctx.Now())
		if snapshot == nil {
			continue
		}
		applied.Count++
		result, err := t.apply(ctx, read.Connection, event.ObjectID, snapshot, read.StartedAt)
		if err != nil {
			return applied, err
		}
		settle(event.ObjectID, result)
	}
	// A ticket the read did not return is gone from the connection's view.
	for _, objectID := range read.IDs {
		if returned[objectID] {
			continue
		}
		result, err := t.apply(ctx, read.Connection, objectID, nil, read.StartedAt)
		if err != nil {
			return applied, err
		}
		settle(objectID, result)
	}
	return applied, nil
}

// pending are the connection's tickets whose requests are held or still have work to do.
func (t *TicketReconciliation) pending(ctx context.Context, connection *cstore.EventConnection) (Pending, error) {
	c := t.ctx
	requests, err := listValues[cstore.WorkRequest](ctx, c, "requests", connection.ProjectID)
	if err != nil {
		return Pending{}, err
	}
	runs, err := listValues[cstore.RunsClass](ctx, c, "runs", connection.ProjectID)
	if err != nil {
		return Pending{}, err
	}
	pulls, err := listValues[cstore.PullsClass](ctx, c, "pulls", connection.ProjectID)
	if err != nil {
		return Pending{}, err
	}
	all := make([]cstore.WorkRequest, len(requests))
	for i, request := range requests {
		all[i] = *request
	}
	pending := Pending{IDs: []string{}, Identifiers: map[string]string{}}
	for _, group := range ticketsdomain.TicketGroups(*connection, all) {
		latest := &group.Requests[0]
		held := false
		for i := range group.Requests {
			if group.Requests[i].CreatedAt > latest.CreatedAt {
				latest = &group.Requests[i]
			}
			if _, ok := group.Requests[i].Hold.Get(); ok {
				held = true
			}
		}
		if !held && requestshandler.RequestFinished(latest, runs, pulls) {
			continue
		}
		pending.IDs = append(pending.IDs, group.ObjectID)
		// The persisted key lets an adapter read the ticket directly after a restart.
		for _, request := range group.Requests {
			if snapshot, ok := request.Ticket.Get(); ok && snapshot.Identifier != nil && *snapshot.Identifier != "" {
				pending.Identifiers[group.ObjectID] = *snapshot.Identifier
				break
			}
		}
	}
	return pending, nil
}

// trackerStates are the tracker settings' named stage states; nil without settings.
func trackerStates(settings *ticket.Tracker) *ticket.TrackerStates {
	if settings == nil {
		return nil
	}
	return settings.States
}

// apply applies a ticket's current state, read at readAt, to its requests; snapshot nil means the read no longer
// returns it. Answers applyFailed when its write failed — lost authority or a concurrent change leaves the
// requests as they were — and otherwise whether the state held, released or ended work. It fails only when
// interrupting the work the state stopped failed.
func (t *TicketReconciliation) apply(ctx context.Context, connection *cstore.EventConnection, objectID string, snapshot *cstore.TicketSnapshot,
	readAt int64) (string, error) {
	c := t.ctx
	logicalKey := ticketsdomain.TicketKey(connection.ID, objectID)
	var result *outcome
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		result = nil
		if err := c.CheckControl(ctx); err != nil {
			return err
		}
		// Like a delivered event, a refresh acts on the word of a current administrator who connected it.
		owner, err := c.OnBehalfOf(ctx, connection.OwnerID, connection.ProjectID)
		if err != nil {
			return err
		}
		project, err := c.Project(ctx, owner.ID, connection.ProjectID, cstore.Admin)
		if err != nil {
			return err
		}
		if project.Status != cstore.ProjectStatusActive {
			return nil
		}
		profile, err := requireValue[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
		if err != nil {
			return err
		}
		settings := tracker(profile)
		group, err := ticketRequests(ctx, c, project.ID, logicalKey)
		if err != nil || len(group) == 0 {
			return err
		}
		if snapshot == nil {
			result, err = t.vanished(ctx, owner.ID, project.ID, logicalKey)
			return err
		}
		for _, request := range group {
			var shown *cstore.TicketSnapshot
			if value, ok := request.value.Ticket.Get(); ok {
				shown = &value
			}
			if !ticketsdomain.SameTicket(shown, snapshot) {
				if _, err := putStored[cstore.WorkRequest](ctx, c, "requests", request.object.Clone().Set("ticket", snapshotObject(snapshot)).
					Set("updatedAt", c.Now()), request.value.Revision); err != nil {
					return err
				}
			}
		}
		status, err := getValue[cstore.TicketStatusRecord](ctx, c.Store, "ticketStatuses", TicketStatusID(logicalKey))
		if err != nil {
			return err
		}
		// Milo's own transition may be on its way: the state is judged once it is recorded, or once it reads back
		// as that transition's named target.
		if status != nil {
			if writing, ok := status.Writing.Get(); ok && float64(c.Now())-writing.At < writingMS &&
				!ticket.WrittenByMilo(snapshot.State, status, trackerStates(settings)) {
				return nil
			}
		}
		// Whether Milo's label is a signal is judged on the connection as it stands now, not as it was read.
		current, err := requireValue[cstore.EventConnection](ctx, c.Store, "eventConnections", connection.ID)
		if err != nil {
			return err
		}
		result, err = t.decide(ctx, judged{connection: current, actorID: owner.ID, projectID: project.ID, logicalKey: logicalKey,
			snapshot: snapshot, settings: settings, status: status, readAt: readAt})
		return err
	})
	if err != nil {
		// Lost authority or a concurrent change leaves the requests as they were; the next interval reads again.
		return applyFailed, nil
	}
	if result == nil {
		return applyUnchanged, nil
	}
	for _, id := range result.resume {
		// A run that cannot resume now stays visible as held work for its owner.
		_, _ = t.runs.ResumeHeld(ctx, id)
	}
	for _, id := range result.stopped {
		if err := t.runs.Interrupt(ctx, id); err != nil {
			return "", err
		}
	}
	return applyChanged, nil
}

// affectedWork is what a ticket's state applies to, read in the caller's transaction: the revisions of its
// logical request, the runs of those revisions, and the runs of the subtasks split from them that have not been
// cancelled.
type affectedWork struct {
	requests    []stored[cstore.WorkRequest]
	runs        []stored[cstore.RunsClass]
	subtaskRuns []stored[cstore.RunsClass]
}

// live are the revisions that have not been cancelled.
func (a affectedWork) live() []stored[cstore.WorkRequest] {
	var live []stored[cstore.WorkRequest]
	for _, request := range a.requests {
		if request.value.State != cstore.WorkRequestStateCancelled {
			live = append(live, request)
		}
	}
	return live
}

// allRuns are the runs of the revisions, then those of their subtasks.
func (a affectedWork) allRuns() []stored[cstore.RunsClass] {
	return append(slices.Clone(a.runs), a.subtaskRuns...)
}

func (t *TicketReconciliation) affected(ctx context.Context, projectID, logicalKey string) (affectedWork, error) {
	c := t.ctx
	all, err := listStored[cstore.WorkRequest](ctx, c, "requests", inProject(projectID))
	if err != nil {
		return affectedWork{}, err
	}
	var work affectedWork
	ids := map[string]bool{}
	records := make([]requestshandler.Request, len(all))
	for i, request := range all {
		records[i] = requestshandler.Request{Value: request.value, Object: request.object}
		if request.value.LogicalKey == logicalKey {
			work.requests = append(work.requests, request)
			ids[request.value.ID] = true
		}
	}
	subtasks := map[string]bool{}
	for _, subtask := range requestshandler.SplitFrom(values(work.requests), records) {
		if subtask.Value.State != cstore.WorkRequestStateCancelled {
			subtasks[subtask.Value.ID] = true
		}
	}
	runs, err := listStored[cstore.RunsClass](ctx, c, "runs", inProject(projectID))
	if err != nil {
		return affectedWork{}, err
	}
	for _, run := range runs {
		if run.value.RequestID == nil {
			continue
		}
		if ids[*run.value.RequestID] {
			work.runs = append(work.runs, run)
		}
		if subtasks[*run.value.RequestID] {
			work.subtaskRuns = append(work.subtaskRuns, run)
		}
	}
	return work, nil
}

// judged is a ticket's state as one decision applies it.
type judged struct {
	connection *cstore.EventConnection
	actorID    string
	projectID  string
	logicalKey string
	snapshot   *cstore.TicketSnapshot
	settings   *ticket.Tracker
	status     *cstore.TicketStatusRecord
	readAt     int64
}

// executing reports whether a run is executing or parked for a session.
func executing(run *cstore.RunsClass) bool {
	return run.Status == cstore.RunStatusRunning || run.Stage == "worker_waiting"
}

// stopRun records stop intent on a run, which moves to stopping while it runs.
func (t *TicketReconciliation) stopRun(ctx context.Context, run stored[cstore.RunsClass], now int64, hold bool) error {
	object := budget.CancellationRequested(run.object.Clone(), run.value, float64(now), hold)
	if run.value.Status == cstore.RunStatusRunning {
		object.Set("stage", "stopping")
	}
	_, err := putStored[cstore.RunsClass](ctx, t.ctx, "runs", object.Set("updatedAt", now), run.value.Revision)
	return err
}

// decide is the effect of a ticket's current state, read at readAt, on its requests and their subtasks, inside
// the caller's transaction: its end, then what Milo's ticket review label says (see reviewAgain), then its hold
// or release.
func (t *TicketReconciliation) decide(ctx context.Context, j judged) (*outcome, error) {
	c := t.ctx
	work, err := t.affected(ctx, j.projectID, j.logicalKey)
	if err != nil {
		return nil, err
	}
	live := work.live()
	// A state Milo wrote, such as review, is Milo's progress, never a person moving the ticket. Once a person moved
	// the ticket out of the work states, only a person brings it back: as Symphony selects work, only a state in
	// the active states releases that hold, so a transition of Milo's that landed late neither releases it nor
	// keeps it from releasing once the ticket is active again.
	moved := slices.ContainsFunc(live, func(request stored[cstore.WorkRequest]) bool {
		hold, ok := request.value.Hold.Get()
		return ok && hold.Reason == cstore.Inactive
	})
	activity := ticket.TicketActivity(j.snapshot.State, j.settings)
	if !moved && ticket.WrittenByMilo(j.snapshot.State, j.status, trackerStates(j.settings)) {
		activity = ticket.Active
	}
	if activity == ticket.Terminal {
		return t.close(ctx, j, work, live)
	}
	reviewing, reviewed, err := t.reviewAgain(ctx, j, live, work.allRuns())
	if err != nil {
		return nil, err
	}
	if reviewed {
		if work, err = t.affected(ctx, j.projectID, j.logicalKey); err != nil {
			return nil, err
		}
		live = work.live()
	}
	// A state holds work only under the profile's active states, and a missing label only under its required
	// labels, each whether or not the other is named; a hold neither explains any more is released.
	var reason cstore.WorkRequestHoldReason
	switch {
	case ticketsdomain.StateExcludes(activity, j.settings):
		reason = cstore.Inactive
	case !ticket.Routable(j.snapshot.Labels, j.settings):
		reason = cstore.Unroutable
	}
	if reason != "" {
		held, err := t.hold(ctx, j.actorID, j.projectID, live, work.allRuns(), reason, j.snapshot.Identifier)
		if err != nil || (held == nil && !reviewed) {
			return nil, err
		}
		stopped := slices.Clone(reviewing)
		if held != nil {
			stopped = append(stopped, held.stopped...)
		}
		return &outcome{stopped: stopped}, nil
	}
	// A hold for the ticket's review is released by the review's pass, never by the ticket's state.
	var held []stored[cstore.WorkRequest]
	for _, request := range work.requests {
		if hold, ok := request.value.Hold.Get(); ok && hold.Reason != cstore.WorkRequestHoldReasonReview {
			held = append(held, request)
		}
	}
	if len(held) == 0 {
		if reviewed {
			return &outcome{stopped: reviewing}, nil
		}
		return nil, nil
	}
	for _, request := range held {
		if _, err := putStored[cstore.WorkRequest](ctx, c, "requests", request.object.Clone().Set("hold", nil).Set("updatedAt", c.Now()),
			request.value.Revision); err != nil {
			return nil, err
		}
		if err := c.Store.Audit(ctx, j.projectID, j.actorID, "request.released", request.value.ID, c.Now()); err != nil {
			return nil, err
		}
	}
	t.log("request.released", j.projectID, held, j.snapshot.Identifier, "")
	// The work the hold stopped, its subtasks' included, continues where it stopped; work it kept from starting
	// simply starts.
	var resume []string
	for _, run := range work.allRuns() {
		if run.value.Status == cstore.RunStatusCancelled && run.value.Stage == "held" {
			resume = append(resume, run.value.ID)
		}
	}
	return &outcome{stopped: reviewing, resume: resume}, nil
}

// close is the end a terminal state applies, the same as the source closing the ticket: work not started stops,
// running work is asked to, and the subtasks split from its request end with it.
func (t *TicketReconciliation) close(ctx context.Context, j judged, work affectedWork, live []stored[cstore.WorkRequest]) (*outcome, error) {
	c := t.ctx
	ended, stoppedSubtasks, err := requestshandler.EndSplitFrom(ctx, c, j.projectID, values(work.requests))
	if err != nil {
		return nil, err
	}
	if len(live) == 0 && len(ended) == 0 {
		return nil, nil
	}
	for _, request := range live {
		if _, err := putStored[cstore.WorkRequest](ctx, c, "requests", request.object.Clone().Set("state", string(cstore.WorkRequestStateCancelled)).
			Set("hold", nil).Set("updatedAt", c.Now()), request.value.Revision); err != nil {
			return nil, err
		}
	}
	stopped := slices.Clone(stoppedSubtasks)
	for _, run := range work.runs {
		if domain.RunEnded(run.value.Status) {
			continue
		}
		if _, err := putStored[cstore.RunsClass](ctx, c, "runs", budget.CancellationRequested(run.object.Clone(), run.value, float64(c.Now()), false).Set("updatedAt", c.Now()),
			run.value.Revision); err != nil {
			return nil, err
		}
		if executing(run.value) {
			stopped = append(stopped, run.value.ID)
		}
	}
	closed := slices.Clone(live)
	for _, subtask := range ended {
		closed = append(closed, stored[cstore.WorkRequest]{value: subtask.Value, object: subtask.Object})
	}
	for _, request := range closed {
		if err := c.Store.Audit(ctx, j.projectID, j.actorID, "request.source_closed", request.value.ID, c.Now()); err != nil {
			return nil, err
		}
	}
	t.log("ticket.closed", j.projectID, closed, j.snapshot.Identifier, "")
	return &outcome{stopped: stopped}, nil
}

// vanished holds the requests of a ticket the read no longer returns, with the subtasks split from them, until
// the ticket is seen again.
func (t *TicketReconciliation) vanished(ctx context.Context, actorID, projectID, logicalKey string) (*outcome, error) {
	work, err := t.affected(ctx, projectID, logicalKey)
	if err != nil {
		return nil, err
	}
	var identifier *string
	for _, request := range work.requests {
		if snapshot, ok := request.value.Ticket.Get(); ok && snapshot.Identifier != nil && *snapshot.Identifier != "" {
			identifier = snapshot.Identifier
			break
		}
	}
	return t.hold(ctx, actorID, projectID, work.live(), work.allRuns(), cstore.WorkRequestHoldReasonMissing, identifier)
}

// holdObject is a hold for reason, since the request's earlier hold began or now.
func holdObject(request *cstore.WorkRequest, reason cstore.WorkRequestHoldReason, now int64) *jsjson.Object {
	since := float64(now)
	if hold, ok := request.Hold.Get(); ok {
		since = hold.Since
	}
	return jsjson.Obj("reason", string(reason), "since", since)
}

// hold holds live for the ticket's state reason: no new run starts, and running work, or work parked for a
// session, receives stop intent while its branch, pull request and usage stay. A revision held for its ticket's
// review keeps that hold, which the ticket's state never releases.
func (t *TicketReconciliation) hold(ctx context.Context, actorID, projectID string, live []stored[cstore.WorkRequest],
	runs []stored[cstore.RunsClass], reason cstore.WorkRequestHoldReason, identifier *string) (*outcome, error) {
	c := t.ctx
	if len(live) == 0 {
		return nil, nil
	}
	var newly []stored[cstore.WorkRequest]
	for _, request := range live {
		hold, held := request.value.Hold.Get()
		if !held {
			newly = append(newly, request)
		}
		if held && (hold.Reason == reason || hold.Reason == cstore.WorkRequestHoldReasonReview) {
			continue
		}
		if _, err := putStored[cstore.WorkRequest](ctx, c, "requests", request.object.Clone().Set("hold", holdObject(request.value, reason, c.Now())).
			Set("updatedAt", c.Now()), request.value.Revision); err != nil {
			return nil, err
		}
	}
	var stopped []string
	for _, run := range runs {
		if !executing(run.value) || run.value.CancelRequested {
			continue
		}
		if err := t.stopRun(ctx, run, c.Now(), true); err != nil {
			return nil, err
		}
		stopped = append(stopped, run.value.ID)
	}
	for _, request := range newly {
		if err := c.Store.Audit(ctx, projectID, actorID, "request.held", request.value.ID, c.Now()); err != nil {
			return nil, err
		}
	}
	if len(newly) > 0 {
		t.log("request.held", projectID, newly, identifier, string(reason))
	}
	if len(newly) == 0 && len(stopped) == 0 {
		return nil, nil
	}
	return &outcome{stopped: stopped}, nil
}

// newestFirst orders requests from the newest, keeping the order of requests created at the same time.
func newestFirst(requests []stored[cstore.WorkRequest]) []stored[cstore.WorkRequest] {
	sorted := slices.Clone(requests)
	slices.SortStableFunc(sorted, func(a, b stored[cstore.WorkRequest]) int { return cmp.Compare(b.value.CreatedAt, a.value.CreatedAt) })
	return sorted
}

// withdraw withdraws a review's verdict, in the project's audit log as the actor's.
func (t *TicketReconciliation) withdraw(ctx context.Context, actorID, projectID string, review *cstore.TicketReview, now int64) error {
	c := t.ctx
	current, err := requireStored[cstore.TicketReview](ctx, c, "ticketReviews", review.ID)
	if err != nil {
		return err
	}
	if _, err := putStored[cstore.TicketReview](ctx, c, "ticketReviews", current.object.Clone().Set("withdrawnAt", now).Set("updatedAt", now),
		review.Revision); err != nil {
		return err
	}
	return c.Store.Audit(ctx, projectID, actorID, "ticket_review.withdrawn", review.ID, now)
}

// reviewAgain applies, inside the caller's transaction, what Milo's ticket review label on the re-read ticket
// says, before the ticket's state holds or releases anything:
//
//   - On a connection where the label is no signal (see LabelSignal), the edits recorded while it gated the ticket
//     become work input, so the newest content is reviewed as any changed content is.
//   - Where it is a signal, the label Milo confirmed for the newest verdict of the ticket, missing from a ticket
//     read after that confirmation, was taken off by a person. A label Milo never confirmed — its write refused
//     or unclear — is no signal either way. The verdict is withdrawn and the ticket's current content is reviewed
//     again, however it compares with the reviewed one: the newest recorded edit, a newer revision already
//     waiting for its review, or else the reviewed content itself as a new revision. The revisions the earlier
//     review admitted are held for the review (`review`): their running work receives stop intent and their
//     queued work is cancelled, while their branch, pull request and usage stay. As the new revision replaces
//     them, none of that work continues; the review starts once it has ended, and its pass releases the hold.
//
// Answers the runs whose execution to interrupt, and false when the label changed none of the requests.
func (t *TicketReconciliation) reviewAgain(ctx context.Context, j judged, live []stored[cstore.WorkRequest], runs []stored[cstore.RunsClass]) ([]string, bool, error) {
	c := t.ctx
	now := c.Now()
	if !LabelSignal(c, j.connection, j.settings) {
		applied, err := ApplyEdits(ctx, c, values(live))
		if err != nil || !applied {
			return nil, false, err
		}
		return []string{}, true, nil
	}
	// The newest verdict says whether the label is Milo's; a revision after it only waits for its review.
	var reviewed *stored[cstore.WorkRequest]
	var review *cstore.TicketReview
	for _, request := range newestFirst(live) {
		if isTrue(request.value.Unapplied) {
			continue
		}
		found, err := TicketReviewOf(ctx, c, request.value)
		if err != nil {
			return nil, false, err
		}
		if found != nil {
			reviewed, review = &request, found
			break
		}
	}
	if reviewed == nil || !LabelledPass(review) || slices.Contains(j.snapshot.Labels, ticket.ReviewLabel) {
		return nil, false, nil
	}
	if confirmed, _ := review.LabelConfirmedAt.Get(); float64(j.readAt) <= confirmed {
		return nil, false, nil
	}
	if err := t.withdraw(ctx, j.actorID, j.projectID, review, now); err != nil {
		return nil, false, err
	}
	// The label Milo confirmed is gone; its review's next pass writes it again.
	if j.status != nil {
		if marks, ok := j.status.TicketReview.Get(); ok && marks.Labeled && marks.Digest == review.Digest {
			status, err := requireStored[cstore.TicketStatusRecord](ctx, c, "ticketStatuses", j.status.ID)
			if err != nil {
				return nil, false, err
			}
			shown, _ := status.object.Object("ticketReview")
			if _, err := putStored[cstore.TicketStatusRecord](ctx, c, "ticketStatuses", status.object.Clone().
				Set("ticketReview", shown.Clone().Set("labeled", false)).Set("updatedAt", now), j.status.Revision); err != nil {
				return nil, false, err
			}
		}
	}
	if _, err := ApplyEdits(ctx, c, values(live)); err != nil {
		return nil, false, err
	}
	group, err := ticketRequests(ctx, c, j.projectID, reviewed.value.LogicalKey)
	if err != nil {
		return nil, false, err
	}
	current := newestFirst(slices.DeleteFunc(group, func(request stored[cstore.WorkRequest]) bool {
		return request.value.State == cstore.WorkRequestStateCancelled
	}))
	input := current[0]
	if input.value.ID == reviewed.value.ID {
		entity, err := c.Entity(j.projectID, "")
		if err != nil {
			return nil, false, err
		}
		object := entity.Object().Set("title", reviewed.value.Title).Set("body", reviewed.value.Body)
		if sourceBody, ok := reviewed.object.Get("sourceBody"); ok {
			object.Set("sourceBody", sourceBody)
		}
		if answers, ok := reviewed.object.Get("answers"); ok && answers != nil {
			object.Set("answers", answers)
		}
		source, _ := reviewed.object.Get("source")
		object.Set("initiatorId", j.actorID).Set("assigneeId", nil).Set("logicalKey", reviewed.value.LogicalKey).
			Set("predecessorId", reviewed.value.ID).Set("source", source).Set("state", string(cstore.Received)).
			Set("analysis", nil).Set("decisionIds", []any{}).Set("ticket", snapshotObject(j.snapshot))
		if input, err = putStored[cstore.WorkRequest](ctx, c, "requests", object, 0); err != nil {
			return nil, false, err
		}
	} else {
		// An edit back to content reviewed before is reviewed afresh too.
		again, err := TicketReviewOf(ctx, c, input.value)
		if err != nil {
			return nil, false, err
		}
		if again != nil {
			if err := t.withdraw(ctx, j.actorID, j.projectID, again, now); err != nil {
				return nil, false, err
			}
		}
	}
	var newly []stored[cstore.WorkRequest]
	for _, request := range current {
		if hold, ok := request.value.Hold.Get(); request.value.ID != input.value.ID && (!ok || hold.Reason != cstore.WorkRequestHoldReasonReview) {
			newly = append(newly, request)
		}
	}
	for _, request := range newly {
		if _, err := putStored[cstore.WorkRequest](ctx, c, "requests", request.object.Clone().
			Set("hold", holdObject(request.value, cstore.WorkRequestHoldReasonReview, now)).Set("updatedAt", now), request.value.Revision); err != nil {
			return nil, false, err
		}
	}
	// The work of the earlier revisions and of the subtasks split from them; the new revision's own review goes on.
	stopped := []string{}
	for _, run := range runs {
		if *run.value.RequestID == input.value.ID || run.value.CancelRequested ||
			!(run.value.Status == cstore.RunStatusQueued || run.value.Status == cstore.RunStatusRunning || run.value.Stage == "worker_waiting") {
			continue
		}
		if err := t.stopRun(ctx, run, now, false); err != nil {
			return nil, false, err
		}
		if run.value.Status != cstore.RunStatusQueued {
			stopped = append(stopped, run.value.ID)
		}
	}
	for _, request := range newly {
		if err := c.Store.Audit(ctx, j.projectID, j.actorID, "request.held", request.value.ID, now); err != nil {
			return nil, false, err
		}
	}
	t.log("request.held", j.projectID, newly, j.snapshot.Identifier, string(cstore.WorkRequestHoldReasonReview))
	return stopped, true, nil
}

// log writes one operational log entry per request, keyed by the project, the request, the ticket's identifier
// and code when given.
func (t *TicketReconciliation) log(event, projectID string, requests []stored[cstore.WorkRequest], identifier *string, code string) {
	for _, request := range requests {
		keys := platform.LogKeys{ProjectID: projectID, RequestID: request.value.ID, Code: code}
		if identifier != nil {
			keys.Ticket = *identifier
		}
		t.ctx.Log(event, keys)
	}
}
