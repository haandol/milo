package ticketshandler

import (
	"context"
	"math"
	"slices"
	"strings"
	"sync"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// TicketReadMS is how long one read of a connection's tickets beside a dispatcher's ticks takes at most, every
// provider request of it included — its re-read of the tickets with work, or its read of the tickets of work
// about to start: long enough for a normal tracker's answer, whatever the installation's polling intervals.
const TicketReadMS = 20_000

// LandingMS is how long before a pass hands over its reads end, so what the last of them read is written before
// it does.
const LandingMS = 1_000

// leastReadMS is the least time a read starts with: no read starts with less left, nor with less than its
// connection's last answer took.
const leastReadMS = 1_000

// readKind is one of the reads of a connection beside the ticks: a re-read of its tickets with work, a poll of
// its changes, or a claim's read of the tickets of the work a claim picked that no read sent after the pick
// reads.
type readKind string

const (
	rereadRead readKind = "reread"
	pollRead   readKind = "poll"
	claimRead  readKind = "claim"
)

func readTicketKey(connectionID, objectID string) string { return connectionID + "\x00" + objectID }

func readKindKey(connectionID string, kind readKind) string {
	return connectionID + "\x00" + string(kind)
}

// PassReads is what a dispatcher pass tells the reads beside its ticks.
type PassReads struct {
	// Periodic reports whether the pass reads each connection's tickets with work and polls it at its project's
	// interval (a scheduled pass), or only reads the tickets of the work it is about to start (a pass a
	// notification starts).
	Periodic bool
	// Until is the instant every read of the pass has ended by: LandingMS before it hands over or ends.
	Until func() int64
	// Next is the scheduled instant of the next pass, which reads what comes due from then, for a scheduled pass;
	// false otherwise.
	Next func() (int64, bool)
	// Interval is the polling interval that times the periodic reads of a project's connections: the one its next
	// tick was scheduled by, so a MILO.md change keeps a read already scheduled and times the ones after it, as it
	// does the project's ticks.
	Interval func(ctx context.Context, projectID string) (float64, error)
	// Leased reports whether the pass holds the lease what its reads landed is written under, renewing it when
	// its end is near; without it, the pass's next tick writes them under its own lease.
	Leased func(ctx context.Context) (bool, error)
}

// ClaimPick is how a dispatcher's claim takes queued work that would take a free place now; the runs feature,
// which imports this package, names it as its own.
type ClaimPick string

// The claim's picks: claim the work now, let it keep that place while its ticket is read, or let it keep none.
const (
	PickClaim ClaimPick = "claim"
	PickWait  ClaimPick = "wait"
	PickSkip  ClaimPick = "skip"
)

// flight is a read under way: when it ends at the latest, the tickets it reads once it knows them (nil before),
// and its place in the session's order once it went to its tracker (0 before).
type flight struct {
	deadline int64
	ids      map[string]bool
	order    int
}

// queuedWrite is what a read landed while the pass held no lease to write it under, for its next tick to write;
// done receives the write's outcome, or not_ready once the session dropped it.
type queuedWrite struct {
	work func(ctx context.Context) error
	done chan error
}

// TrackerReads are the tracker reads a dispatcher pass runs beside its ticks, and what this process learned from
// them (see ReadSession): when each connection's periodic reads began, and how long its last answers took.
type TrackerReads struct {
	ctx     *platform.Context
	intake  *Intake
	tickets *TicketReconciliation

	mu sync.Mutex
	// began is when each connection's periodic read of each kind last began.
	began map[string]int64
	// answers is how long each connection's last successful read of each kind took to answer (a poll's first
	// page).
	answers map[string]int64
}

// NewTrackerReads are the reads of the context's trackers, polling through intake and applying what they read
// through tickets.
func NewTrackerReads(c *platform.Context, intake *Intake, tickets *TicketReconciliation) *TrackerReads {
	return &TrackerReads{ctx: c, intake: intake, tickets: tickets, began: map[string]int64{}, answers: map[string]int64{}}
}

// Open begins the reads of one pass, which it closes as it hands over or ends.
func (t *TrackerReads) Open(pass PassReads) *ReadSession {
	return &ReadSession{shared: t, pass: pass, flights: map[string]*flight{}, picked: map[string]int{}, waiting: map[string]int{},
		landed: map[string]int{}, failed: map[string]int64{}, wake: make(chan struct{})}
}

// readLimit is how long one read of kind takes at most. A last answer that took longer (one that landed just past
// its deadline) counts as the limit, so a read the session finds due can always begin: otherwise it would stay due
// without ever starting and the pass would wake for it at once, again and again, until it hands over.
func readLimit(kind readKind) int64 {
	if kind == pollRead {
		return PollReadMS
	}
	return TicketReadMS
}

func (t *TrackerReads) answer(key string) int64 {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.answers[key]
}

func (t *TrackerReads) answered(key string, took int64) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.answers[key] = took
}

// ReadSession is the tracker reads of one dispatcher pass, beside its ticks: no tick waits for one, as Symphony
// keeps its workers running and tries again at its next tick when a refresh fails (SPEC 8.5). A scheduled pass
// reads each enabled connection of an active project whose polling interval since the connection's last read of
// the kind began passes before the next scheduled pass — its tickets with work (a re-read) and its changes (a
// poll) — so consecutive reads are at most an interval apart, and every pass reads, after a claim, the tickets of
// the work the claim picked (see Claims). At most one read of each kind runs per connection, each ending within
// its own time (TicketReadMS, a poll PollReadMS), never after PassReads.Until, so a slow or unresponsive tracker
// delays no other connection, tick or handoff. What a read
// returns is written as it lands, one read's writes at a time, under the lease the pass holds for them, or by the
// pass's next tick under its own when it holds none (see Apply). Once the pass closes the session, nothing it read
// is written: a read still under way is let go and begun again by the next pass. Its methods are safe for
// concurrent use.
type ReadSession struct {
	shared *TrackerReads
	pass   PassReads

	mu      sync.Mutex
	closed  bool
	flights map[string]*flight
	queued  []*queuedWrite
	// wanted is whether something landed that a tick should see: a change to work, events taken in, the read of a
	// ticket whose work waits for it, or the end of a read that work waited for.
	wanted bool
	// order counts the session's picks and its reads as each goes to its tracker, so a read after a pick shows as
	// such.
	order int
	// picked is the work the last claim picked that keeps its place while its ticket is read, by when the claims
	// first picked it.
	picked map[string]int
	// waiting is the tickets of that work, each by the latest pick of its work.
	waiting map[string]int
	// landed is each ticket's latest read of this session whose state was judged, by when it went to its tracker.
	landed map[string]int
	// failed is when each connection's last read of this pass failed.
	failed map[string]int64
	wake   chan struct{}
	// writing lets one read's writes happen at a time.
	writing sync.Mutex
}

// Ended reports whether the session was closed: nothing more it reads is written.
func (s *ReadSession) Ended() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.closed
}

// Start starts each periodic read due now (see ReadSession), none for a pass a notification starts; it answers
// once each went to its tracker, never waiting for an answer.
func (s *ReadSession) Start(ctx context.Context) error {
	dues, err := s.periodic(ctx)
	if err != nil {
		return err
	}
	var sending []func()
	for _, due := range dues {
		if due.at <= float64(s.shared.ctx.Now()) {
			sending = append(sending, s.begin(ctx, due.kind, due.connection, nil))
		}
	}
	for _, wait := range sending {
		wait()
	}
	return nil
}

// Due reports whether something landed that a tick should handle now: a write that waits for one, a change to
// work, events a poll took in, or the read of a ticket whose work the last claim picked — answered, failed or not
// needed.
func (s *ReadSession) Due() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.dueLocked()
}

func (s *ReadSession) dueLocked() bool { return !s.closed && (s.wanted || len(s.queued) > 0) }

// WakeAt is when the pass should next wake for its reads: now when one is Due, else the earliest of a periodic
// read coming due and the end of a read under way; false with none.
func (s *ReadSession) WakeAt(ctx context.Context) (int64, bool, error) {
	now := s.shared.ctx.Now()
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return 0, false, nil
	}
	if s.dueLocked() {
		s.mu.Unlock()
		return now, true, nil
	}
	// A read past its end that has not settled yet is looked at again shortly; its settling wakes the pass sooner.
	earliest := math.Inf(1)
	for _, f := range s.flights {
		earliest = math.Min(earliest, math.Max(float64(f.deadline+LandingMS/2), float64(now+LandingMS/4)))
	}
	s.mu.Unlock()
	dues, err := s.periodic(ctx)
	if err != nil {
		return 0, false, err
	}
	for _, due := range dues {
		earliest = math.Min(earliest, due.at)
	}
	if math.IsInf(earliest, 1) {
		return 0, false, nil
	}
	return int64(earliest), true, nil
}

// Signal is closed once something lands or a read ends, which the pass's wait between its ticks ends on; already
// closed while the session is Due.
func (s *ReadSession) Signal() <-chan struct{} {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.dueLocked() {
		closed := make(chan struct{})
		close(closed)
		return closed
	}
	return s.wake
}

// Busy reports whether a read is under way.
func (s *ReadSession) Busy() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.flights) > 0
}

// Apply writes, inside a tick and under its lease (ctx), what landed while the pass held no lease of its own for
// it, one read's writes at a time; answers whether there was any.
func (s *ReadSession) Apply(ctx context.Context) bool {
	s.mu.Lock()
	s.wanted = false
	s.mu.Unlock()
	any := false
	for {
		s.mu.Lock()
		if s.closed || len(s.queued) == 0 {
			s.mu.Unlock()
			return any
		}
		item := s.queued[0]
		s.queued = s.queued[1:]
		s.mu.Unlock()
		any = true
		s.writing.Lock()
		item.done <- item.work(ctx)
		s.writing.Unlock()
	}
}

// Close closes the session: nothing more it reads is written, what waits for a tick is dropped, and each periodic
// read still under way is begun again by the next pass.
func (s *ReadSession) Close() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	dropped := s.queued
	s.queued = nil
	s.shared.mu.Lock()
	for key := range s.flights {
		if !strings.HasSuffix(key, "\x00"+string(claimRead)) {
			delete(s.shared.began, key)
		}
	}
	s.shared.mu.Unlock()
	s.flights = map[string]*flight{}
	s.notifyLocked()
	s.mu.Unlock()
	for _, item := range dropped {
		item.done <- domain.NewError(domain.NotReady)
	}
}

// Drain waits for the write in progress of what a read landed, so the lease it is made under can be let go after
// it.
func (s *ReadSession) Drain() {
	s.writing.Lock()
	s.writing.Unlock()
}

// dueRead is a periodic read of a scheduled pass and the instant it is due.
type dueRead struct {
	kind       readKind
	connection *cstore.EventConnection
	at         float64
}

// periodic are the periodic reads due now in a scheduled pass; none comes due later within it.
func (s *ReadSession) periodic(ctx context.Context) ([]dueRead, error) {
	c := s.shared.ctx
	if s.Ended() || !s.pass.Periodic {
		return nil, nil
	}
	now := float64(c.Now())
	until := float64(s.pass.Until())
	nextAt, hasNext := s.pass.Next()
	next := float64(nextAt)
	if until-now < leastReadMS {
		return nil, nil
	}
	// A poll checks its owner's authority as it begins, which needs the pass's lease.
	polls, err := s.pass.Leased(ctx)
	if err != nil {
		return nil, err
	}
	connections, err := connectionsOf(ctx, c, nil)
	if err != nil {
		return nil, err
	}
	var dues []dueRead
	intervals := map[string]float64{}
	for _, connection := range connections {
		if !connection.Enabled {
			continue
		}
		var kinds []readKind
		if c.Events != nil && capabilities(c, string(connection.Provider)).Reread {
			kinds = append(kinds, rereadRead)
		}
		if polls && c.Events != nil && ticketsdomain.PolledTracker(c.Events, string(connection.Provider)) {
			kinds = append(kinds, pollRead)
		}
		if len(kinds) == 0 {
			continue
		}
		interval, known := intervals[connection.ProjectID]
		if !known {
			project, err := getValue[cstore.Project](ctx, c.Store, "projects", connection.ProjectID)
			if err != nil {
				return nil, err
			}
			if project != nil && project.Status == cstore.ProjectStatusActive {
				if interval, err = s.pass.Interval(ctx, project.ID); err != nil {
					return nil, err
				}
			}
			intervals[connection.ProjectID] = interval
		}
		if interval == 0 || math.IsNaN(interval) {
			continue
		}
		for _, kind := range kinds {
			key := readKindKey(connection.ID, kind)
			s.mu.Lock()
			_, flying := s.flights[key]
			s.shared.mu.Lock()
			began, read := s.shared.began[key]
			answer := float64(min(s.shared.answers[key], readLimit(kind)))
			s.shared.mu.Unlock()
			s.mu.Unlock()
			if flying {
				continue
			}
			// A read is due once its interval passed, or when it would pass before the next scheduled pass, where the
			// read would come late. None comes due later within the pass, which ends without waiting for one.
			if due := float64(began) + interval; read && ((hasNext && due >= next) || (!hasNext && due > now)) {
				continue
			}
			if until-now >= math.Max(leastReadMS, answer) {
				dues = append(dues, dueRead{kind: kind, connection: connection, at: now})
			}
		}
	}
	return dues, nil
}

// begin begins a read of kind through connection unless one runs already or too little time is left for it; a
// claim's read reads only objectIDs. The answer waits until the read went to its tracker, or ended without a
// request: the caller waits for what the read prepares from the store, never for the tracker. The read goes on
// apart from ctx's cancellation.
func (s *ReadSession) begin(ctx context.Context, kind readKind, connection *cstore.EventConnection, objectIDs []string) func() {
	c := s.shared.ctx
	key := readKindKey(connection.ID, kind)
	none := func() {}
	s.mu.Lock()
	if _, flying := s.flights[key]; s.closed || flying {
		s.mu.Unlock()
		return none
	}
	began := c.Now()
	limit := readLimit(kind)
	until := min(began+limit, s.pass.Until())
	if until-began < max(leastReadMS, min(s.shared.answer(key), limit)) {
		s.mu.Unlock()
		return none
	}
	f := &flight{deadline: until}
	s.flights[key] = f
	if kind != claimRead {
		s.shared.mu.Lock()
		s.shared.began[key] = began
		s.shared.mu.Unlock()
	}
	s.mu.Unlock()
	sent, ended := make(chan struct{}), make(chan struct{})
	var once sync.Once
	sending := func() { once.Do(func() { close(sent) }) }
	reading := context.WithoutCancel(ctx)
	go func() {
		defer func() {
			s.mu.Lock()
			if s.flights[key] == f {
				delete(s.flights, key)
			}
			s.notifyLocked()
			s.mu.Unlock()
			close(ended)
		}()
		// A failure category is kept with the connection or logged; a later read tries again.
		if kind == pollRead {
			s.poll(reading, connection, key, began, until, sending)
		} else {
			s.ticketsOf(reading, connection, key, f, objectIDs, began, until, sending)
		}
	}()
	return func() {
		select {
		case <-sent:
		case <-ended:
		}
	}
}

// ticketsOf reads the connection's tickets with work (only objectIDs when given) and writes their state as it
// lands, noting for the claims each ticket whose state was judged, or is being read, and when its read went to
// the tracker. A ticket of objectIDs without work to read again needs no read for its work to be claimed. A tick
// is wanted once the read changed work, judged a ticket whose work waits for it, or failed while such work waited
// — that work then keeps its place no longer, as when the read answered but left such a ticket unjudged, which
// counts as a failed read of the connection — and once a claim's read ended while work waited for a ticket it did
// not read.
func (s *ReadSession) ticketsOf(ctx context.Context, connection *cstore.EventConnection, key string, f *flight, objectIDs []string,
	began, until int64, sending func()) {
	c := s.shared.ctx
	asked := map[string]bool{}
	for _, id := range objectIDs {
		asked[id] = true
	}
	sent := began
	pick := func(pending Pending) []string {
		ids := pending.IDs
		if objectIDs != nil {
			ids = []string{}
			for _, id := range pending.IDs {
				if asked[id] {
					ids = append(ids, id)
				}
			}
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		f.ids = map[string]bool{}
		for _, id := range ids {
			f.ids[id] = true
		}
		for _, id := range objectIDs {
			if !f.ids[id] {
				s.order++
				s.landed[readTicketKey(connection.ID, id)] = s.order
				if _, waits := s.waiting[readTicketKey(connection.ID, id)]; waits {
					s.wantLocked()
				}
			}
		}
		return ids
	}
	read, err := s.shared.tickets.Read(ctx, connection.ID, pick, until, func() {
		sent = c.Now()
		s.mu.Lock()
		s.order++
		f.order = s.order
		s.mu.Unlock()
		sending()
	})
	if err != nil {
		read = nil
	}
	landed := c.Now()
	s.mu.Lock()
	waited := s.awaitedLocked(connection.ID)
	// One claim's read runs per connection: work picked while it was under way has its ticket read next.
	if objectIDs != nil {
		for _, id := range waited {
			if !asked[id] {
				s.wantLocked()
				break
			}
		}
	}
	if read == nil {
		s.failed[connection.ID] = landed
		if len(waited) > 0 {
			s.wantLocked()
		}
		s.mu.Unlock()
		return
	}
	order := f.order
	s.mu.Unlock()
	if len(read.IDs) == 0 || order == 0 {
		return
	}
	s.shared.answered(key, landed-sent)
	_ = s.land(ctx, func(ctx context.Context) error {
		applied, err := s.shared.tickets.ApplyRead(ctx, read)
		if err != nil {
			return err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		settled := map[string]bool{}
		for _, id := range applied.Settled {
			settled[id] = true
			s.landed[readTicketKey(connection.ID, id)] = order
		}
		waitedBefore := func(id string) bool {
			at, waits := s.waiting[readTicketKey(connection.ID, id)]
			return waits && at < order
		}
		// A ticket whose work waits for this read but whose state it left unjudged — its connection's owner no
		// longer an administrator, say — is read no better than by a failed read: that work keeps its place no
		// longer, and the connection is not read for a claim within its interval (Symphony SPEC 11.4).
		for _, id := range read.IDs {
			if !settled[id] && waitedBefore(id) {
				s.failed[connection.ID] = landed
				s.wantLocked()
				break
			}
		}
		changed := applied.Changed
		for _, id := range applied.Settled {
			changed = changed || waitedBefore(id)
		}
		if changed {
			s.wantLocked()
		}
		return nil
	})
}

// readLanding writes the pages of a session's periodic poll as they land (see PollLanding).
type readLanding struct {
	session *ReadSession
	key     string
	sent    int64
	sending func()
	first   bool
}

var _ PollLanding = (*readLanding)(nil)

// Apply writes a page through the session; refused once the session is closed.
func (l *readLanding) Apply(ctx context.Context, work func(ctx context.Context) error) error {
	return l.session.land(ctx, work)
}

// Sending tells the session the poll went to its tracker.
func (l *readLanding) Sending() { l.sending() }

// Took notes how long the first page took to answer, and wants a tick once a page took in events.
func (l *readLanding) Took(count int) {
	if l.first {
		l.first = false
		l.session.shared.answered(l.key, l.session.shared.ctx.Now()-l.sent)
	}
	if count > 0 {
		l.session.mu.Lock()
		l.session.wantLocked()
		l.session.mu.Unlock()
	}
}

// poll polls the connection, each page written as it lands; a page that took in events wants a tick.
func (s *ReadSession) poll(ctx context.Context, connection *cstore.EventConnection, key string, sent, until int64, sending func()) {
	_, _ = s.shared.intake.PollScheduled(ctx, connection.ID, until, &readLanding{session: s, key: key, sent: sent, sending: sending, first: true})
}

// land writes what a read landed, one read's writes at a time: under the pass's lease for them when it holds it,
// by its next tick otherwise; refused with not_ready once the session is closed.
func (s *ReadSession) land(ctx context.Context, work func(ctx context.Context) error) error {
	s.writing.Lock()
	if s.Ended() {
		s.writing.Unlock()
		return domain.NewError(domain.NotReady)
	}
	if leased, err := s.pass.Leased(ctx); err == nil && leased {
		defer s.writing.Unlock()
		return work(ctx)
	}
	item := &queuedWrite{work: work, done: make(chan error, 1)}
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		s.writing.Unlock()
		return domain.NewError(domain.NotReady)
	}
	s.queued = append(s.queued, item)
	s.wantLocked()
	s.mu.Unlock()
	s.writing.Unlock()
	return <-item.done
}

// awaitedLocked are the tickets of connectionID the work the last claim picked waits to be read.
func (s *ReadSession) awaitedLocked(connectionID string) []string {
	prefix := readTicketKey(connectionID, "")
	var ids []string
	for key := range s.waiting {
		if strings.HasPrefix(key, prefix) {
			ids = append(ids, strings.TrimPrefix(key, prefix))
		}
	}
	return ids
}

func (s *ReadSession) wantLocked() {
	s.wanted = true
	s.notifyLocked()
}

func (s *ReadSession) notifyLocked() {
	close(s.wake)
	s.wake = make(chan struct{})
}

// Claims is a claim's judgement of the queued work that would take the free places now, in the claim's order, as
// Symphony reconciles, reads its candidates and then dispatches them in order (SPEC 8.1, 16.2): work without a
// ticket its connection reads again is claimed at once; ticket work is claimed on a read of its ticket sent after
// the claims of this pass first picked it, and until that read lands it keeps its place, which no work later in
// the order takes, while Read sends one read per connection of just those tickets — or a re-read that went to its
// tracker after the pick reads them. The tick that read's landing runs claims the work whose ticket is still
// eligible then. A connection whose read in this pass failed, reached its limit, or answered without judging a
// ticket whose work waited for it (its owner no longer an administrator, say) within its project's interval is not
// read for a claim, and its work keeps no place, as Symphony skips dispatch when its candidate fetch fails (SPEC
// 11.4): an unresponsive tracker holds no place another connection's work could take. Work the claims of this
// pass no longer pick, a later one in the order having taken its place, gives that place up, and when it is picked
// again only a read sent after that pick claims it. One caller calls Pick for each piece of work in order, then
// Read.
type Claims struct {
	session   *ReadSession
	intervals map[string]float64
	picked    map[string]int
	waiting   map[string]int
	reading   []*claimTickets
}

// claimTickets are the tickets of one connection a claim reads.
type claimTickets struct {
	connectionID, projectID string
	objectIDs               []string
}

// Claims begins a claim's judgement (see Claims).
func (s *ReadSession) Claims() *Claims {
	return &Claims{session: s, intervals: map[string]float64{}, picked: map[string]int{}, waiting: map[string]int{}}
}

func (c *Claims) interval(ctx context.Context, projectID string) (float64, error) {
	if interval, ok := c.intervals[projectID]; ok {
		return interval, nil
	}
	operations, err := projectshandler.ProjectOperations(ctx, c.session.shared.ctx, projectID)
	if err != nil {
		return 0, err
	}
	c.intervals[projectID] = operations.PollIntervalMS
	return operations.PollIntervalMS, nil
}

// failedWithin reports whether a read of the connection failed in this pass within its project's interval.
func (c *Claims) failedWithin(ctx context.Context, connectionID, projectID string) (bool, error) {
	interval, err := c.interval(ctx, projectID)
	if err != nil {
		return false, err
	}
	s := c.session
	s.mu.Lock()
	at, failed := s.failed[connectionID]
	s.mu.Unlock()
	return failed && float64(at) > float64(s.shared.ctx.Now())-interval, nil
}

// Pick is how queued run, which would take a free place now, is claimed: at once (PickClaim) when it has no
// ticket its connection reads again or a read of its ticket sent after the claims of this pass first picked it
// landed; otherwise it keeps that place while its ticket is read (PickWait), or keeps none (PickSkip) while a read
// of its connection failed within its project's interval — one that answered without judging a ticket work waited
// for included.
func (c *Claims) Pick(ctx context.Context, run *cstore.RunsClass) (ClaimPick, error) {
	s := c.session
	ref, err := s.shared.tickets.TicketOf(ctx, run)
	if err != nil {
		return "", err
	}
	if ref == nil {
		return PickClaim, nil
	}
	if failed, err := c.failedWithin(ctx, ref.ConnectionID, run.ProjectID); err != nil || failed {
		return PickSkip, err
	}
	key := readTicketKey(ref.ConnectionID, ref.ObjectID)
	s.mu.Lock()
	at, ok := s.picked[run.ID]
	if !ok {
		s.order++
		at = s.order
	}
	landed, read := s.landed[key]
	s.mu.Unlock()
	if read && landed > at {
		return PickClaim, nil
	}
	c.picked[run.ID] = at
	if earlier, ok := c.waiting[key]; !ok || earlier < at {
		c.waiting[key] = at
	}
	var entry *claimTickets
	for _, item := range c.reading {
		if item.connectionID == ref.ConnectionID {
			entry = item
		}
	}
	if entry == nil {
		entry = &claimTickets{connectionID: ref.ConnectionID, projectID: run.ProjectID}
		c.reading = append(c.reading, entry)
	}
	if !slices.Contains(entry.objectIDs, ref.ObjectID) {
		entry.objectIDs = append(entry.objectIDs, ref.ObjectID)
	}
	return PickWait, nil
}

// Read starts the reads due now, then for each connection one read of the tickets of the work that keeps its
// place that no read sent after the pick reads.
func (c *Claims) Read(ctx context.Context) error {
	s := c.session
	s.mu.Lock()
	s.picked, s.waiting = c.picked, c.waiting
	s.mu.Unlock()
	// The reads due now start first: a re-read among them reads the tickets of the work picked as well.
	if err := s.Start(ctx); err != nil {
		return err
	}
	var sending []func()
	for _, entry := range c.reading {
		// A connection whose read failed meanwhile is not read again for a claim within its interval.
		failed, err := c.failedWithin(ctx, entry.connectionID, entry.projectID)
		if err != nil {
			return err
		}
		if failed {
			continue
		}
		var left []string
		s.mu.Lock()
		for _, id := range entry.objectIDs {
			if !s.readAfterPickLocked(entry.connectionID, id) {
				left = append(left, id)
			}
		}
		s.mu.Unlock()
		if len(left) == 0 {
			continue
		}
		connection, err := getValue[cstore.EventConnection](ctx, s.shared.ctx.Store, "eventConnections", entry.connectionID)
		if err != nil {
			return err
		}
		if connection != nil {
			sending = append(sending, s.begin(ctx, claimRead, connection, left))
		}
	}
	for _, wait := range sending {
		wait()
	}
	// A read that landed while the claim judged is for the next tick to claim on.
	s.mu.Lock()
	defer s.mu.Unlock()
	for key, at := range c.waiting {
		if landed, ok := s.landed[key]; ok && landed > at {
			s.wantLocked()
		}
	}
	return nil
}

// readAfterPickLocked reports whether a read of ticket objectID of connectionID went to its tracker after the
// latest pick of the work that waits for it: one whose state was judged, or a re-read or claim's read of it still
// under way.
func (s *ReadSession) readAfterPickLocked(connectionID, objectID string) bool {
	key := readTicketKey(connectionID, objectID)
	pick := s.waiting[key]
	if landed, ok := s.landed[key]; ok && landed > pick {
		return true
	}
	for _, kind := range []readKind{rereadRead, claimRead} {
		if f := s.flights[readKindKey(connectionID, kind)]; f != nil && f.order > pick && f.ids[objectID] {
			return true
		}
	}
	return false
}
