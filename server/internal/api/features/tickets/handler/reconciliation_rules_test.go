package ticketshandler

import (
	"context"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	errs "github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recordedReread is the first recorded re-read of a test whose name starts with prefix and whose ticket read
// answered that many tickets.
func recordedReread(t *testing.T, prefix string, answered int) (*reconciliationFixture, reconciliationCase) {
	t.Helper()
	f, err := loadedReconciliation()
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range f.Cases {
		if c.Call == "reread" && strings.HasPrefix(c.Test, prefix) && len(c.Tracker) == 1 && len(c.Hooks) == 0 &&
			len(jsValue(t, c.Tracker[0].Answer).([]any)) == answered {
			return f, c
		}
	}
	t.Fatalf("no recorded re-read of %q", prefix)
	return nil, reconciliationCase{}
}

// The re-read whose ticket lost its required label: it holds the ticket's request.
const lostLabel = "ticket-reconciliation.test.ts > ticket refresh holds and resumes work > holds a request whose ticket lost a required label"

// The re-read that no longer finds the ticket: it holds the ticket's request as missing.
const deletedTicket = "ticket-reconciliation.test.ts > ticket refresh holds and resumes work > holds the work of a deleted ticket"

// scripted is a tracker port whose ticket reads answer what one recorded read answered, for every connection,
// after before (when set) lets them, and are noted.
type scripted struct {
	*rereads
	answer []events.IncomingEvent
	before func(ctx context.Context, connectionID string) error
	mu     sync.Mutex
	reads  []scriptedRead
	// ended receives each read once it answered.
	ended chan string
}

type scriptedRead struct {
	connectionID string
	ids          []string
	timeoutMS    *float64
}

func (s *scripted) FetchIssues(ctx context.Context, connection cstore.EventConnection, _ events.Credential, ids []string,
	_ map[string]string, timeoutMS *float64) ([]events.IncomingEvent, error) {
	s.mu.Lock()
	s.reads = append(s.reads, scriptedRead{connection.ID, slices.Clone(ids), timeoutMS})
	s.mu.Unlock()
	defer func() {
		if s.ended != nil {
			s.ended <- connection.ID
		}
	}()
	if s.before != nil {
		if err := s.before(ctx, connection.ID); err != nil {
			return nil, err
		}
	}
	return slices.Clone(s.answer), nil
}

func (s *scripted) made() []scriptedRead {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.reads)
}

// scriptedWorld is the recorded call's store, as it stood before the call, and a context whose clock stands at
// the time the recorded read answered and whose ticket reads are scripted. Its trackers are not polled.
func scriptedWorld(t *testing.T, f *reconciliationFixture, c reconciliationCase, state func(*store.Store) platform.StateStore) (*reconciliationWorld, *scripted, *store.Store) {
	t.Helper()
	db := apitest.NewDatabase(t)
	s := db.Store()
	pool := db.Pool(2)
	t.Cleanup(pool.Close)
	reset(t, &f.services, c.serviceCase, s, pool)
	var states platform.StateStore = s
	if state != nil {
		states = state(s)
	}
	w := newReconciliationWorld(t, c, states)
	w.now.Store(int64(c.Tracker[0].Now))
	port := &scripted{rereads: w.tracker}
	for provider, declared := range port.declared {
		declared.Poll = false
		port.declared[provider] = declared
	}
	for _, item := range jsValue(t, c.Tracker[0].Answer).([]any) {
		event, _ := eventOf(item)
		port.answer = append(port.answer, event)
	}
	ctx, err := platform.NewContext(platform.Dependencies{Store: states, Events: port, Origins: c.Origins,
		Now: func() int64 { return w.now.Load() },
		OperationsLog: func(entry platform.OperationsLogEntry) {
			w.mu.Lock()
			defer w.mu.Unlock()
			w.logs = append(w.logs, string(jsjson.MustStringify(entry.Object())))
		}})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = ctx
	return w, port, s
}

func connectionOf(t *testing.T, c reconciliationCase) string {
	t.Helper()
	id, _ := jsValue(t, c.Args).(*jsjson.Object).String("connectionId")
	return id
}

func recordedLogs(t *testing.T, c reconciliationCase) []string {
	var logs []string
	for _, raw := range c.Logs {
		logs = append(logs, string(jsjson.MustStringify(jsValue(t, raw))))
	}
	return logs
}

// A removal a tracker reports holds the ticket's work exactly as a re-read that no longer finds the ticket, without
// reading it; a removal of a ticket without work changes nothing.
func TestRemovedHoldsAsAReadThatNoLongerFindsTheTicket(t *testing.T) {
	f, c := recordedReread(t, deletedTicket, 0)
	w, port, s := scriptedWorld(t, f, c, nil)
	service := NewTicketReconciliation(w.ctx, w.runs)
	connectionID := connectionOf(t, c)
	if err := service.Removed(t.Context(), connectionID, "a ticket without work"); err != nil {
		t.Fatal(err)
	}
	expectReconciled(t, &f.services, serviceCase{Before: c.Before, After: c.Before}, s)
	if err := service.Removed(t.Context(), connectionID, "701"); err != nil {
		t.Fatal(err)
	}
	if reads := port.made(); len(reads) != 0 {
		t.Fatalf("a removal read %v", reads)
	}
	mapping := expectReconciled(t, &f.services, c.serviceCase, s)
	expectAudits(t, &f.services, c.serviceCase, s, mapping)
	if !slices.Equal(w.logs, recordedLogs(t, c)) {
		t.Errorf("log entries %q, want %q", w.logs, recordedLogs(t, c))
	}
}

// failingAtomic refuses every transaction with conflict, as a concurrent change or a lost lease does.
type failingAtomic struct{ *store.Store }

func (failingAtomic) Atomic(context.Context, func(ctx context.Context) error) error {
	return errs.NewError(errs.Conflict)
}

// A ticket whose judgement cannot be written — lost authority, a concurrent change, a lease no longer held — is not
// settled, and its requests and runs stay as they were.
func TestAJudgementThatCannotBeWrittenChangesNothing(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, s := scriptedWorld(t, f, c, func(s *store.Store) platform.StateStore { return failingAtomic{s} })
	service := NewTicketReconciliation(w.ctx, w.runs)
	read, err := service.Read(t.Context(), connectionOf(t, c), allPending, 0, nil)
	if err != nil || read == nil {
		t.Fatalf("read = %v, %v", read, err)
	}
	applied, err := service.ApplyRead(t.Context(), read)
	if err != nil {
		t.Fatal(err)
	}
	if applied.Count != 1 || len(applied.Settled) != 0 || applied.Changed {
		t.Errorf("applied %+v, want one ticket back, none settled", applied)
	}
	if len(port.made()) != 1 || len(w.runs.calls) != 0 {
		t.Errorf("reads %v, runs calls %v", port.made(), w.runs.calls)
	}
	expectReconciled(t, &f.services, serviceCase{Before: c.Before, After: c.Before}, s)
	// The re-read answers the read back, and fails nothing: the next interval reads again.
	if count, err := service.Reconcile(t.Context(), connectionOf(t, c)); err != nil || count != 1 {
		t.Errorf("reconcile = %d, %v", count, err)
	}
}

// A read whose bound has passed sends no request and changes nothing; it is logged as the tracker being
// unavailable, and the caller is not told it was sent.
func TestAReadPastItsBoundSendsNothing(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, s := scriptedWorld(t, f, c, nil)
	service := NewTicketReconciliation(w.ctx, w.runs)
	sent := 0
	read, err := service.Read(t.Context(), connectionOf(t, c), allPending, w.now.Load(), func() { sent++ })
	if err != nil || read != nil {
		t.Fatalf("read = %v, %v; want none", read, err)
	}
	if sent != 0 || len(port.made()) != 0 {
		t.Errorf("sent %d, reads %v", sent, port.made())
	}
	if len(w.logs) != 1 || !strings.Contains(w.logs[0], `"event":"ticket.refresh_failed"`) || !strings.Contains(w.logs[0], `"code":"provider_unavailable"`) {
		t.Errorf("log entries %q", w.logs)
	}
	expectReconciled(t, &f.services, serviceCase{Before: c.Before, After: c.Before}, s)
	// A bound still ahead is the read's timeout.
	read, err = service.Read(t.Context(), connectionOf(t, c), allPending, w.now.Load()+5_000, func() { sent++ })
	if err != nil || read == nil || sent != 1 {
		t.Fatalf("read = %v, %v, sent %d", read, err, sent)
	}
	if reads := port.made(); len(reads) != 1 || reads[0].timeoutMS == nil || *reads[0].timeoutMS != 5_000 {
		t.Errorf("reads %+v", reads)
	}
}

// secondConnection stores a second connection of the recorded connection's project with the same credential, and
// a copy of each of its ticket requests under that connection; answers the new connection's id.
func secondConnection(t *testing.T, s *store.Store, connectionID string) string {
	t.Helper()
	const id = "second-connection"
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		raw, err := s.Require(ctx, "eventConnections", connectionID)
		if err != nil {
			return err
		}
		connection := jsValue(t, raw).(*jsjson.Object)
		project, _ := connection.String("projectId")
		if _, err := s.Put(ctx, "eventConnections", jsjson.MustStringify(connection.Clone().Set("id", id).Set("revision", float64(0))), 0); err != nil {
			return err
		}
		requests, err := s.List(ctx, "requests", &project)
		if err != nil {
			return err
		}
		for index, raw := range requests {
			request := jsValue(t, raw).(*jsjson.Object)
			key, _ := request.String("logicalKey")
			source, _ := request.Object("source")
			objectID, _ := source.String("objectId")
			if key != ticketsdomain.TicketKey(connectionID, objectID) {
				continue
			}
			copied := request.Clone().Set("id", id+"-request-"+jsjson.FormatNumber(float64(index))).Set("revision", float64(0)).
				Set("logicalKey", ticketsdomain.TicketKey(id, objectID))
			if _, err := s.Put(ctx, "requests", jsjson.MustStringify(copied), 0); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return id
}

func heldRequests(t *testing.T, s *store.Store, logicalKey string) int {
	t.Helper()
	// Called from a tracker's read as well, so failures are reported without ending the test there.
	raws, err := s.List(t.Context(), "requests", nil)
	if err != nil {
		t.Error(err)
		return 0
	}
	held := 0
	for _, raw := range raws {
		request, err := decode[cstore.WorkRequest]("requests", raw)
		if err != nil {
			t.Error(err)
			return 0
		}
		if _, ok := request.Hold.Get(); ok && request.LogicalKey == logicalKey {
			held++
		}
	}
	return held
}

// The connections are read side by side, each read judged as it lands: a connection whose tracker has not
// answered yet delays no other connection's judgement.
func TestConnectionsAreReadSideBySide(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, s := scriptedWorld(t, f, c, nil)
	first := connectionOf(t, c)
	second := secondConnection(t, s, first)
	// The connection read first answers only once the other's hold is written: read one after the other, it would
	// time out.
	var arrived atomic.Bool
	port.before = func(ctx context.Context, connectionID string) error {
		if arrived.Swap(true) {
			return nil
		}
		other := map[bool]string{true: second, false: first}[connectionID == first]
		for deadline := time.Now().Add(5 * time.Second); time.Now().Before(deadline); time.Sleep(10 * time.Millisecond) {
			if heldRequests(t, s, ticketsdomain.TicketKey(other, "701")) > 0 {
				return nil
			}
		}
		return errs.NewError(errs.ProviderUnavailable)
	}
	if err := NewTicketReconciliation(w.ctx, w.runs).ReconcileAll(t.Context()); err != nil {
		t.Fatal(err)
	}
	if reads := port.made(); len(reads) != 2 {
		t.Fatalf("reads %+v", reads)
	}
	if heldRequests(t, s, ticketsdomain.TicketKey(first, "701")) == 0 || heldRequests(t, s, ticketsdomain.TicketKey(second, "701")) == 0 {
		t.Error("a connection's tickets were not held")
	}
}

// Each connection is read again only once its project's interval passed since this process last read it; a
// process that starts afresh (a restart) reads at once, and the hold its predecessor wrote stays.
func TestReconcileAllReadsAtTheIntervalThisProcessKeeps(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, s := scriptedWorld(t, f, c, nil)
	service := NewTicketReconciliation(w.ctx, w.runs)
	for range 2 {
		if err := service.ReconcileAll(t.Context()); err != nil {
			t.Fatal(err)
		}
	}
	if reads := port.made(); len(reads) != 1 {
		t.Fatalf("%d reads within the interval", len(reads))
	}
	expectReconciled(t, &f.services, c.serviceCase, s)
	w.now.Add(60_000 - 1)
	_ = service.ReconcileAll(t.Context())
	if len(port.made()) != 1 {
		t.Fatal("read before the interval passed")
	}
	w.now.Add(1)
	_ = service.ReconcileAll(t.Context())
	if len(port.made()) != 2 {
		t.Fatal("not read once the interval passed")
	}
	if err := NewTicketReconciliation(w.ctx, w.runs).ReconcileAll(t.Context()); err != nil {
		t.Fatal(err)
	}
	if len(port.made()) != 3 {
		t.Fatal("a fresh process did not read at once")
	}
	if heldRequests(t, s, ticketsdomain.TicketKey(connectionOf(t, c), "701")) == 0 {
		t.Error("the hold did not stay")
	}
}

// pass is a dispatcher pass for the reads beside its ticks: until two minutes from its start, polled every 60
// seconds, holding its lease while leased is set.
type pass struct {
	leased atomic.Bool
	reads  PassReads
}

func newPass(w *reconciliationWorld, periodic bool) *pass {
	p := &pass{}
	until := w.now.Load() + 120_000
	p.reads = PassReads{Periodic: periodic, Until: func() int64 { return until }, Next: func() (int64, bool) { return 0, false },
		Interval: func(context.Context, string) (float64, error) { return 60_000, nil },
		Leased:   func(context.Context) (bool, error) { return p.leased.Load(), nil }}
	return p
}

// await waits until the session's signal or a read's end says something happened, for at most ten seconds.
func await(t *testing.T, session *ReadSession, done func() bool) {
	t.Helper()
	deadline := time.After(10 * time.Second)
	for !done() {
		select {
		case <-session.Signal():
			if done() {
				return
			}
			time.Sleep(time.Millisecond)
		case <-time.After(5 * time.Millisecond):
		case <-deadline:
			t.Fatal("nothing happened")
		}
	}
}

// A scheduled pass starts each connection's due re-read without waiting for its answer, at most one at a time, and
// writes what it read as it lands under the pass's lease; the changed work wants a tick.
func TestStartSendsEachDueReadWithoutWaitingForItsAnswer(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, s := scriptedWorld(t, f, c, nil)
	gate := make(chan struct{})
	port.before = func(ctx context.Context, _ string) error { <-gate; return nil }
	p := newPass(w, true)
	p.leased.Store(true)
	session := NewTrackerReads(w.ctx, NewIntake(w.ctx), NewTicketReconciliation(w.ctx, w.runs)).Open(p.reads)
	if err := session.Start(t.Context()); err != nil {
		t.Fatal(err)
	}
	if !session.Busy() || session.Due() {
		t.Fatalf("busy %v, due %v while the tracker has not answered", session.Busy(), session.Due())
	}
	if err := session.Start(t.Context()); err != nil {
		t.Fatal(err)
	}
	if reads := port.made(); len(reads) != 1 || reads[0].timeoutMS == nil || *reads[0].timeoutMS != TicketReadMS {
		t.Fatalf("reads %+v", reads)
	}
	// The read under way ends by its deadline at the latest, which the pass wakes for shortly after.
	if at, ok, err := session.WakeAt(t.Context()); err != nil || !ok || at != w.now.Load()+TicketReadMS+LandingMS/2 {
		t.Errorf("wake at %d, %v, %v", at, ok, err)
	}
	close(gate)
	await(t, session, func() bool { return session.Due() && !session.Busy() })
	expectReconciled(t, &f.services, c.serviceCase, s)
	if at, ok, err := session.WakeAt(t.Context()); err != nil || !ok || at != w.now.Load() {
		t.Errorf("wake at %d, %v, %v while due", at, ok, err)
	}
	session.Apply(t.Context())
	// No read comes due later within the pass, which waits for none: the next read is due once an interval passed
	// since this one began.
	if at, ok, err := session.WakeAt(t.Context()); err != nil || ok {
		t.Errorf("wake at %d, %v, %v after the read", at, ok, err)
	}
	w.now.Add(60_000 - 1)
	if at, ok, err := session.WakeAt(t.Context()); err != nil || ok {
		t.Errorf("wake at %d, %v, %v within the interval", at, ok, err)
	}
	w.now.Add(1)
	if at, ok, err := session.WakeAt(t.Context()); err != nil || !ok || at != w.now.Load() {
		t.Errorf("wake at %d, %v, %v once the interval passed", at, ok, err)
	}
}

// What lands while the pass holds no lease waits for its next tick, which writes it under its own; a session
// closed meanwhile writes nothing of it, and the next pass reads again at once what was under way.
func TestALandingWithoutTheLeaseWaitsForATick(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, _, s := scriptedWorld(t, f, c, nil)
	p := newPass(w, true)
	session := NewTrackerReads(w.ctx, NewIntake(w.ctx), NewTicketReconciliation(w.ctx, w.runs)).Open(p.reads)
	if err := session.Start(t.Context()); err != nil {
		t.Fatal(err)
	}
	await(t, session, session.Due)
	expectReconciled(t, &f.services, serviceCase{Before: c.Before, After: c.Before}, s)
	if !session.Apply(t.Context()) {
		t.Fatal("nothing waited for the tick")
	}
	await(t, session, func() bool { return !session.Busy() })
	expectReconciled(t, &f.services, c.serviceCase, s)
	if session.Apply(t.Context()) {
		t.Error("written twice")
	}
}

func TestAClosedSessionWritesNothingItRead(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, s := scriptedWorld(t, f, c, nil)
	gate := make(chan struct{})
	port.before = func(ctx context.Context, _ string) error { <-gate; return nil }
	port.ended = make(chan string, 4)
	reads := NewTrackerReads(w.ctx, NewIntake(w.ctx), NewTicketReconciliation(w.ctx, w.runs))
	p := newPass(w, true)
	p.leased.Store(true)
	session := reads.Open(p.reads)
	if err := session.Start(t.Context()); err != nil {
		t.Fatal(err)
	}
	session.Close()
	close(gate)
	<-port.ended
	session.Drain()
	if !session.Ended() || session.Busy() || session.Due() || session.Apply(t.Context()) {
		t.Error("a closed session is still at work")
	}
	expectReconciled(t, &f.services, serviceCase{Before: c.Before, After: c.Before}, s)
	// The next pass reads at once what was let go, and writes it.
	next := reads.Open(p.reads)
	if err := next.Start(t.Context()); err != nil {
		t.Fatal(err)
	}
	<-port.ended
	await(t, next, func() bool { return !next.Busy() })
	if len(port.made()) != 2 {
		t.Fatalf("reads %+v", port.made())
	}
	expectReconciled(t, &f.services, c.serviceCase, s)
}

// Ticket work a claim picks keeps its place while a read of its ticket sent after the pick is under way, and is
// claimed once it landed; while a read of its connection failed within its project's interval it keeps no place.
func TestClaimsWaitForAReadOfTheTicketSentAfterThePick(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, _ := scriptedWorld(t, f, c, nil)
	requestID := ""
	for _, item := range f.States[*c.Before]["requests"] {
		request := jsValue(t, []byte(f.Records[item])).(*jsjson.Object)
		if key, _ := request.String("logicalKey"); key == ticketsdomain.TicketKey(connectionOf(t, c), "701") {
			requestID, _ = request.String("id")
		}
	}
	project, _ := jsValue(t, []byte(f.Records[f.States[*c.Before]["projects"][0]])).(*jsjson.Object).String("id")
	run := &cstore.RunsClass{ID: "queued-run", ProjectID: project, RequestID: &requestID}
	var failing atomic.Bool
	port.before = func(context.Context, string) error {
		if failing.Load() {
			return errs.NewError(errs.ProviderUnavailable)
		}
		return nil
	}
	p := newPass(w, false)
	p.leased.Store(true)
	session := NewTrackerReads(w.ctx, NewIntake(w.ctx), NewTicketReconciliation(w.ctx, w.runs)).Open(p.reads)
	ticketless := &cstore.RunsClass{ID: "ticketless", ProjectID: project}
	claims := session.Claims()
	if pick, err := claims.Pick(t.Context(), ticketless); err != nil || pick != PickClaim {
		t.Fatalf("work without a ticket: %v, %v", pick, err)
	}
	if pick, err := claims.Pick(t.Context(), run); err != nil || pick != PickWait {
		t.Fatalf("ticket work: %v, %v", pick, err)
	}
	if err := claims.Read(t.Context()); err != nil {
		t.Fatal(err)
	}
	await(t, session, func() bool { return session.Due() && !session.Busy() })
	if reads := port.made(); len(reads) != 1 || !slices.Equal(reads[0].ids, []string{"701"}) {
		t.Fatalf("reads %+v", reads)
	}
	session.Apply(t.Context())
	if pick, err := session.Claims().Pick(t.Context(), run); err != nil || pick != PickClaim {
		t.Fatalf("after the read landed: %v, %v", pick, err)
	}
	// Work a claim no longer picks gives its place up; picked again, only a read sent after that pick claims it.
	if err := session.Claims().Read(t.Context()); err != nil {
		t.Fatal(err)
	}
	claims = session.Claims()
	if pick, err := claims.Pick(t.Context(), run); err != nil || pick != PickWait {
		t.Fatalf("picked again: %v, %v", pick, err)
	}
	// A failed read of the connection: the work keeps no place within the interval.
	failing.Store(true)
	if err := claims.Read(t.Context()); err != nil {
		t.Fatal(err)
	}
	await(t, session, func() bool { return session.Due() && !session.Busy() })
	session.Apply(t.Context())
	if pick, err := session.Claims().Pick(t.Context(), run); err != nil || pick != PickSkip {
		t.Fatalf("after a failed read: %v, %v", pick, err)
	}
	w.now.Add(60_000)
	if pick, err := session.Claims().Pick(t.Context(), run); err != nil || pick != PickWait {
		t.Fatalf("once the interval passed: %v, %v", pick, err)
	}
}

// A connection whose last answer took longer than a read may take (it landed just past its deadline) is read
// again as one that took the whole limit: the read that comes due begins, and the pass does not wake for it at
// once again and again.
func TestAReadWhoseLastAnswerTookPastItsLimitBegins(t *testing.T) {
	f, c := recordedReread(t, lostLabel, 1)
	w, port, _ := scriptedWorld(t, f, c, nil)
	gate := make(chan struct{})
	port.before = func(ctx context.Context, _ string) error { <-gate; return nil }
	p := newPass(w, true)
	p.leased.Store(true)
	reads := NewTrackerReads(w.ctx, NewIntake(w.ctx), NewTicketReconciliation(w.ctx, w.runs))
	session := reads.Open(p.reads)
	connections, err := w.ctx.Store.List(t.Context(), "eventConnections", nil)
	if err != nil || len(connections) == 0 {
		t.Fatalf("connections %d, %v", len(connections), err)
	}
	var connection cstore.EventConnection
	if err := cstore.Decode("eventConnections", connections[0], &connection); err != nil {
		t.Fatal(err)
	}
	reads.answered(readKindKey(connection.ID, rereadRead), TicketReadMS+50)
	if err := session.Start(t.Context()); err != nil {
		t.Fatal(err)
	}
	if !session.Busy() {
		t.Fatal("the due read did not begin")
	}
	if at, ok, err := session.WakeAt(t.Context()); err != nil || !ok || at <= w.now.Load() {
		t.Errorf("wake at %d, %v, %v: the pass would wake at once", at, ok, err)
	}
	close(gate)
	await(t, session, func() bool { return !session.Busy() })
}
