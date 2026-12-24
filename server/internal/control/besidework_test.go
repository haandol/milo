package control

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"slices"
	"strings"
	"sync"
	"testing"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// tests/beside-work-processes.test.ts: the work a dispatcher pass starts beside its ticks — factory-definition
// reads, ticket write-back — runs under the background lease, which a scheduled pass lets go at its handoff whatever
// read or write it started still runs. A pass of another process (the conductor step's, which runs every announced
// pass) may then take the lease and do the same work. Two compositions of the services over one store and one lease
// store stand for the two processes here, on one clock, sharing the source and the tracker.

// bwComment is one comment a ticket carries.
type bwComment struct {
	ID, ObjectID, Body string
}

// bwTracker is a tracker keeping each ticket's comments and the stages it was moved to, in the order it applied
// them. A Milo comment is found by its id or its marker, else created, as the adapters do. hold keeps the next write
// from being applied until it is released, as a slow tracker answering it. Polls and reads answer as the world's
// tracker does, and it reads no tickets again (see Capabilities).
type bwTracker struct {
	*fakeTracker

	mu       sync.Mutex
	comments []bwComment
	moves    []string
	created  int
	held     chan struct{}
	holding  bool
}

var _ platform.EventPort = (*bwTracker)(nil)

// hold keeps the next write from being applied until the answer is called.
func (b *bwTracker) hold() (release func()) {
	b.mu.Lock()
	defer b.mu.Unlock()
	held := make(chan struct{})
	b.held = held
	var once sync.Once
	return func() { once.Do(func() { close(held) }) }
}

func (b *bwTracker) isHolding() bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.holding
}

func (b *bwTracker) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{State: "confirmed"}, nil
}

func (b *bwTracker) TicketWrite(_ context.Context, _ cstore.EventConnection, _ events.Credential, input events.TicketWrite,
	_ events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	b.mu.Lock()
	held := b.held
	if held != nil {
		b.held = nil
		b.holding = true
		b.mu.Unlock()
		<-held
		b.mu.Lock()
		b.holding = false
	}
	defer b.mu.Unlock()
	if input.Stage != nil {
		b.moves = append(b.moves, string(*input.Stage))
	}
	found := -1
	for i, comment := range b.comments {
		if input.CommentID != nil && comment.ID == *input.CommentID {
			found = i
			break
		}
	}
	if found < 0 {
		for i, comment := range b.comments {
			if comment.ObjectID == input.ObjectID && strings.Contains(comment.Body, input.Marker) {
				found = i
				break
			}
		}
	}
	var id string
	if found >= 0 {
		b.comments[found].Body = input.Body
		id = b.comments[found].ID
	} else {
		b.created++
		id = "comment-" + jsjson.FormatNumber(float64(b.created))
		b.comments = append(b.comments, bwComment{ID: id, ObjectID: input.ObjectID, Body: input.Body})
	}
	return events.TicketWriteOutcome{CommentID: id, Transitioned: input.Stage != nil}, nil
}

// Capabilities are the shipped tracker's, but for reading tickets again: the TypeScript fixture tracker has no
// ticket reads, so its tickets' work is claimed without one.
func (b *bwTracker) Capabilities(provider string) events.Capabilities {
	declared := b.fakeTracker.Capabilities(provider)
	declared.Reread = false
	return declared
}

// TicketReview writes the review marks: the TypeScript fixture tracker has no such write, so its write-back writes
// none; a Go tracker always has one, and this one applies them as a tracker that holds the reviewed content does.
func (b *bwTracker) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{Outcome: "written"}, nil
}

// commentsOf are the ids of the comments the ticket carries.
func (b *bwTracker) commentsOf(objectID string) []string {
	b.mu.Lock()
	defer b.mu.Unlock()
	var ids []string
	for _, comment := range b.comments {
		if comment.ObjectID == objectID {
			ids = append(ids, comment.ID)
		}
	}
	return ids
}

func (b *bwTracker) movesSoFar() []string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return slices.Clone(b.moves)
}

// bwProcesses are the dispatcher's process (the world's services, a) and the conductor step's (b), over one store,
// sharing the source, the tracker, the clock and the lease store (whose controller lease takes 200 ms of the clock).
type bwProcesses struct {
	t       *testing.T
	w       *world
	b       *services.Services
	tracker *bwTracker
}

// bwTwoProcesses composes both processes over the records the recorded test's first call began with, on its clock.
func bwTwoProcesses(t *testing.T, c *recordedTestCase) *bwProcesses {
	t.Helper()
	first := &c.Calls[0]
	for i := range c.Calls {
		if c.Calls[i].Now < first.Now {
			first = &c.Calls[i]
		}
	}
	tracker := &bwTracker{}
	w := amWorld(t, first, worldOptions{LatencyMS: 200, Configure: func(d *platform.Dependencies) { d.Events = tracker }})
	tracker.fakeTracker = w.tracker
	amAnswerSource(t, w, c)
	ctx, err := services.NewContext(platform.Dependencies{Store: w.store, Source: w.source, Events: tracker, Runner: newFakeRunner(),
		Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}, Concurrency: 2,
		Now: w.clock.Now})
	if err != nil {
		t.Fatal(err)
	}
	b, err := services.New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = b.Close(context.Background())
		forget(b)
	})
	return &bwProcesses{t: t, w: w, b: b, tracker: tracker}
}

// scheduled is the dispatcher's scheduled pass, which announces and hands over at its handoff.
func (p *bwProcesses) scheduled() {
	p.t.Helper()
	now := p.w.clock.Now()
	answer, err := DispatchPass(context.Background(), Application{Store: p.w.leases, Services: p.w.services}, newFakeConductors(),
		PassOptions{Now: p.w.clock.Now, TelemetryWait: Wait(0), ScheduledAt: MS(now), Sleep: p.w.clock.advancing(),
			Announce: func(context.Context) error { return nil }})
	if err != nil || answer.Status != Dispatched {
		p.t.Fatalf("the scheduled pass answered %v, %v", answer, err)
	}
}

// notified is a pass the conductor step runs for an announcement: one tick, and its own work beside it, which it
// waits for.
func (p *bwProcesses) notified() {
	p.t.Helper()
	answer, err := DispatchPass(context.Background(), Application{Store: p.w.leases, Services: p.b}, newFakeConductors(),
		PassOptions{Now: p.w.clock.Now, TelemetryWait: Wait(0), Notified: true, Sleep: p.w.clock.advancing()})
	if err != nil || answer.Status != Dispatched {
		p.t.Errorf("the notified pass answered %v, %v", answer, err)
	}
	p.b.Loop.Settled()
}

// status is the ticket's write-back record.
func (p *bwProcesses) status() *jsjson.Object {
	p.t.Helper()
	return amOne(p.t, p.w, "ticketStatuses", func(*jsjson.Object) bool { return true })
}

// expectStatus checks the write-back record's fields that are given; a nil writer is none.
func (p *bwProcesses) expectStatus(fields map[string]any) {
	p.t.Helper()
	status := p.status()
	for key, want := range fields {
		got, _ := status.Get(key)
		if asJSON(got) != asJSON(want) {
			p.t.Errorf("the status's %s is %s, want %s: %s", key, asJSON(got), asJSON(want), asJSON(status))
		}
	}
}

func (p *bwProcesses) expectComments(objectID string, want ...string) {
	p.t.Helper()
	if got := p.tracker.commentsOf(objectID); !slices.Equal(got, want) {
		p.t.Fatalf("the ticket's comments are %v, want %v", got, want)
	}
}

func (p *bwProcesses) expectMoves(want ...string) {
	p.t.Helper()
	if got := p.tracker.movesSoFar(); !slices.Equal(got, want) {
		p.t.Fatalf("the ticket was moved to %v, want %v", got, want)
	}
}

// tests/beside-work-processes.test.ts > ticket write-back of two processes > leaves one Milo comment when the other
// process writes the ticket while a write a scheduled pass left at its handoff is on its way
func TestOneMiloCommentWhenTheOtherProcessWritesWhileAWriteLeftAtTheHandoffIsOnItsWay(t *testing.T) {
	t.Parallel()
	p := bwTwoProcesses(t, recordedTest(t, "leaves one Milo comment when the other process writes the ticket while a write a scheduled pass left"))
	release := p.tracker.hold()
	t.Cleanup(release)
	p.scheduled()
	if !p.tracker.isHolding() {
		t.Fatal("the scheduled pass left no write on its way")
	}
	if p.w.leases.other(BackgroundLease) != nil {
		t.Fatal("the scheduled pass kept the background lease past its handoff")
	}
	// The conductor step's pass takes the background lease and writes back while that write is on its way.
	p.notified()
	p.expectComments("701")
	release()
	p.w.services.Loop.Settled()
	p.expectComments("701", "comment-1")
	p.expectStatus(map[string]any{"commentId": "comment-1", "stage": "started", "writer": nil})
	// Later passes of either process keep that one comment.
	p.notified()
	p.scheduled()
	p.w.services.Loop.Settled()
	p.expectComments("701", "comment-1")
	p.expectMoves("started")
}

// tests/beside-work-processes.test.ts > ticket write-back of two processes > leaves one Milo comment when a scheduled
// pass comes while the other process’s write is on its way
func TestOneMiloCommentWhenAScheduledPassComesWhileTheOtherProcesssWriteIsOnItsWay(t *testing.T) {
	t.Parallel()
	p := bwTwoProcesses(t, recordedTest(t, "leaves one Milo comment when a scheduled pass comes while the other process"))
	release := p.tracker.hold()
	t.Cleanup(release)
	notified := make(chan struct{})
	go func() {
		defer close(notified)
		p.notified()
	}()
	eventually(t, "the other process's write on its way", p.tracker.isHolding)
	// The other process's pass holds the background lease until its write lands; it lets it go once its budget is
	// over, the write still on its way.
	held := p.w.leases.other(BackgroundLease)
	if held == nil {
		t.Fatal("the other process's pass holds no background lease")
	}
	if err := p.w.leases.ReleaseLease(context.Background(), *held); err != nil {
		t.Fatal(err)
	}
	p.scheduled()
	p.w.services.Loop.Settled()
	p.expectComments("701")
	release()
	<-notified
	p.expectComments("701", "comment-1")
	p.scheduled()
	p.w.services.Loop.Settled()
	p.expectComments("701", "comment-1")
	p.expectMoves("started")
	p.expectStatus(map[string]any{"stage": "started", "writer": nil})
}

// tests/beside-work-processes.test.ts > ticket write-back of two processes > moves a merged ticket to done after a
// review write left at a handoff lands, and no further
func TestAMergedTicketMovesToDoneAfterAReviewWriteLeftAtAHandoffLands(t *testing.T) {
	t.Parallel()
	c := recordedTest(t, "moves a merged ticket to done after a review write left at a handoff lands")
	p := bwTwoProcesses(t, c)
	// The ticket carries the Milo comment the TypeScript tracker kept from the write-back before the first pass,
	// which moved it nowhere.
	status := p.status()
	if textAt(status, "commentId") != "comment-1" || member(status, "stage") != nil {
		t.Fatalf("the seeded status is %s", asJSON(status))
	}
	p.tracker.comments = []bwComment{{ID: "comment-1", ObjectID: "701", Body: "Milo"}}
	p.tracker.created = 1
	// The pull request merges once the test says so.
	pulls := amPorts(c, "source", "pull")
	if len(pulls) == 0 {
		t.Fatal("no recorded pull request read")
	}
	var mu sync.Mutex
	merged := false
	p.w.source.on("pull", func(...any) (any, error) {
		pull := amDecode[cstore.RemotePull](t, pulls[len(pulls)-1].Answer)
		mu.Lock()
		defer mu.Unlock()
		if merged {
			pull.State = "merged"
		}
		return pull, nil
	})
	// The review stage is due; its write is on its way when the scheduled pass hands over.
	release := p.tracker.hold()
	t.Cleanup(release)
	p.scheduled()
	if !p.tracker.isHolding() {
		t.Fatal("the scheduled pass left no write on its way")
	}
	// The pull request merges, and the conductor step's pass writes back meanwhile.
	pull := amOne(t, p.w, "pulls", func(*jsjson.Object) bool { return true })
	mu.Lock()
	merged = true
	mu.Unlock()
	actor := p.w.user(textAt(amOne(t, p.w, "users", func(*jsjson.Object) bool { return true }), "id"))
	if _, err := p.w.services.Delivery.Refresh(context.Background(), actor, textAt(pull, "projectId"), textAt(pull, "id")); err != nil {
		t.Fatal(err)
	}
	p.notified()
	release()
	p.w.services.Loop.Settled()
	p.expectMoves("review")
	p.expectStatus(map[string]any{"stage": "review", "writer": nil})
	// The next pass moves it to done, and later ones move it no further.
	p.notified()
	p.expectStatus(map[string]any{"stage": "done", "writer": nil})
	p.scheduled()
	p.w.services.Loop.Settled()
	p.notified()
	p.expectMoves("review", "done")
	p.expectStatus(map[string]any{"stage": "done"})
	p.expectComments("701", "comment-1")
}

// tests/beside-work-processes.test.ts > ticket write-back of two processes > takes over a ticket whose write was left
// without an outcome once the hold on it is over
func TestATicketWhoseWriteWasLeftWithoutAnOutcomeIsTakenOverOnceTheHoldIsOver(t *testing.T) {
	t.Parallel()
	p := bwTwoProcesses(t, recordedTest(t, "takes over a ticket whose write was left without an outcome once the hold on it is over"))
	// The scheduled pass's process ends for good with its write on its way: nothing ever answers it.
	release := p.tracker.hold()
	t.Cleanup(release)
	p.scheduled()
	if !p.tracker.isHolding() {
		t.Fatal("the scheduled pass left no write on its way")
	}
	p.notified()
	p.expectComments("701")
	// Sixteen minutes on, the hold is over and the other process writes the ticket.
	p.w.clock.Add(16 * 60_000)
	p.notified()
	p.expectComments("701", "comment-1")
	p.expectMoves("started")
	p.expectStatus(map[string]any{"stage": "started", "writer": nil})
}

// bwSnapshot is the recorded snapshot with MILO.md set to text, at sha.
func bwSnapshot(base *rt.RuntimeSnapshot, sha, text string) *rt.RuntimeSnapshot {
	snapshot := &rt.RuntimeSnapshot{SHA: sha, Complete: base.Complete}
	digest := sha256.Sum256([]byte(text))
	for _, file := range base.Files {
		if file.Path == "MILO.md" {
			file.Content = &text
			file.Digest = hex.EncodeToString(digest[:])
		}
		snapshot.Files = append(snapshot.Files, file)
	}
	return snapshot
}

// tests/beside-work-processes.test.ts > factory-definition reads of two processes > keeps the head’s record and
// polling interval when a read a scheduled pass left at its handoff lands after the other process read the head
func TestADefinitionReadLeftAtTheHandoffKeepsTheHeadsRecordAndPollingInterval(t *testing.T) {
	t.Parallel()
	c := recordedTest(t, "keeps the head’s record and polling interval when a read a scheduled pass left at its handoff lands")
	p := bwTwoProcesses(t, c)
	project := amOne(t, p.w, "projects", func(*jsjson.Object) bool { return true })
	projectID := textAt(project, "id")
	// The two commits of the recorded test: an older one polled every 10 minutes and the head polled every 10
	// seconds (now read as the 60-second floor), read from the snapshot the TypeScript source answered for the head.
	probes := amPorts(c, "source", "probe")
	var heads []string
	for _, probe := range probes {
		sha := amDecode[sourceport.ProbeResult](t, probe.Answer).BranchSHA
		if !slices.Contains(heads, sha) {
			heads = append(heads, sha)
		}
	}
	snapshots := amPorts(c, "source", "snapshot")
	if len(heads) != 2 || len(snapshots) != 1 {
		t.Fatalf("recorded heads %v and %d snapshots", heads, len(snapshots))
	}
	older, head := heads[0], heads[1]
	recorded := amDecode[rt.RuntimeSnapshot](t, snapshots[0].Answer)
	if recorded.SHA != head {
		t.Fatalf("the recorded snapshot is of %s", recorded.SHA)
	}
	headText := ""
	for _, file := range recorded.Files {
		if file.Path == "MILO.md" && file.Content != nil {
			headText = *file.Content
			if sum := sha256.Sum256([]byte(headText)); hex.EncodeToString(sum[:]) != file.Digest {
				t.Fatal("a file's digest is not the SHA-256 of its content")
			}
		}
	}
	if headText != "---\npolling:\n  interval_ms: 10000\n---\n" {
		t.Fatalf("the head's MILO.md is %q", headText)
	}
	byCommit := map[string]*rt.RuntimeSnapshot{
		older: bwSnapshot(recorded, older, "---\npolling:\n  interval_ms: 600000\n---\n"),
		head:  recorded,
	}
	var mu sync.Mutex
	branch := older
	probe := amDecode[sourceport.ProbeResult](t, probes[0].Answer)
	p.w.source.on("probe", func(...any) (any, error) {
		mu.Lock()
		defer mu.Unlock()
		copied := *probe
		copied.BranchSHA = branch
		return &copied, nil
	})
	// The scheduled pass's read of the older commit answers only once released.
	held := make(chan struct{})
	var once sync.Once
	release := func() { once.Do(func() { close(held) }) }
	t.Cleanup(release)
	reading := make(chan struct{})
	var readingOnce sync.Once
	p.w.source.on("snapshot", func(args ...any) (any, error) {
		sha := args[1].(string)
		if sha == older {
			readingOnce.Do(func() { close(reading) })
			<-held
		}
		snapshot := byCommit[sha]
		if snapshot == nil {
			return nil, nil
		}
		copied := *snapshot
		copied.Files = slices.Clone(snapshot.Files)
		return &copied, nil
	})
	p.scheduled()
	// The read the pass started beside its ticks is under way (it may not have reached the source by the time the
	// pass, whose waits take no real time, handed over).
	eventually(t, "the scheduled pass's read of the older commit", func() bool {
		select {
		case <-reading:
			return true
		default:
			return false
		}
	})
	// The branch moves on, and the conductor step's pass records the head.
	mu.Lock()
	branch = head
	mu.Unlock()
	p.notified()
	record := func() *jsjson.Object {
		return p.w.record("factoryDefinitions", profilehandler.FactoryDefinitionRecordID(projectID))
	}
	recordedHead := record()
	if textAt(recordedHead, "commit") != head || textAt(recordedHead, "status") != "applied" {
		t.Fatalf("the definition is %s, want the head applied", asJSON(recordedHead))
	}
	revision, _ := recordedHead.Number("revision")
	release()
	p.w.services.Loop.Settled()
	after := record()
	if got, _ := after.Number("revision"); textAt(after, "commit") != head || got != revision {
		t.Fatalf("the definition is %s after the older read landed, want the head's at revision %v", asJSON(after), revision)
	}
	operations, err := projectshandler.ProjectOperations(context.Background(), p.w.services.Ctx, projectID)
	if err != nil {
		t.Fatal(err)
	}
	// The head's 10 seconds move to the 60-second floor of the polling interval, still far from the older commit's
	// 10 minutes.
	if operations.PollIntervalMS != 60_000 {
		t.Fatalf("the polling interval is %v, want the head's 10000 moved to 60000", operations.PollIntervalMS)
	}
}
