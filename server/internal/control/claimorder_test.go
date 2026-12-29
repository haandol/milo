package control

import (
	"context"
	"fmt"
	"regexp"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The cases of tests/claim-order-beside-reads.test.ts: a claim picks the queued work that would take the free
// places now, in the claim order, and keeps each place of ticket work while a read of its ticket sent after the
// pick is under way: no work later in the order takes it then. They run on the harness of trackerreads_test.go.

// coPriority is the TypeScript priorityWorld: an installation of one place, held by ticketless analysis X. Queued
// after it: Y — a ticketless request's analysis, or with lowerTicket the analysis of a priority-3 ticket of another
// connection whose tracker answers at once — and later P, the analysis of a priority-1 ticket whose tracker
// answers in latency ms. With ownerLoss, P's connection is a second administrator's, whom an administrator then
// makes a contributor or removes from the members before X ends (the records the members route left, carried over
// from the recording).
type coPriority struct {
	*trBase
	project                            string
	xRun, xConductor                   string
	yRun, pRun                         string
	yRevision                          float64
	afterFirstStep, nextAfterFirstStep *recordedCall
}

type coPriorityOptions struct {
	latency     int64
	lowerTicket bool
	ownerLoss   bool
}

func newCoPriority(t *testing.T, name string, options coPriorityOptions) *coPriority {
	t.Helper()
	b := newTrBase(t, name, 1, func(rec *recordedTestCase) *recordedCall { return rec.call(t, "dispatchPass", 0) })
	f := &coPriority{trBase: b, project: b.projectNamed("Test project")}
	b.events.answers("team/repository", options.latency)
	b.runner.hold()
	f.xRun = b.runOf("analysis", b.requestOf("", "Direct X"))
	b.announced()
	f.xConductor = b.conductorOf(f.xRun)
	b.firstStep(f.xRun)
	b.line.add(1_000)
	if options.lowerTicket {
		b.events.setTicket("903", trTicket("Todo", "ABC-3", trPriority(3)))
	}
	b.line.add(1_000)
	b.events.setTicket("901", trTicket("Todo", "ABC-9", trPriority(1)))
	// Y and P, queued after X, and with ownerLoss the members route's change: the records the TypeScript fixture
	// made for them.
	f.afterFirstStep = b.rec.call(t, "runs.advance", 0)
	for i := range b.rec.Calls {
		if &b.rec.Calls[i] == f.afterFirstStep {
			f.nextAfterFirstStep = &b.rec.Calls[i+1]
		}
	}
	// The runs the Go services change themselves (X's cancellation, say) are not carried over.
	b.carry(*f.afterFirstStep.After, f.nextAfterFirstStep.Before, func(kind string) bool { return kind != "runs" }, f.nextAfterFirstStep)
	if options.lowerTicket {
		f.yRun = b.runOf("analysis", b.requestOf("903", ""))
	} else {
		f.yRun = b.runOf("analysis", b.requestOf("", "Direct Y"))
	}
	f.pRun = b.runOf("analysis", b.requestOf("901", ""))
	f.yRevision = numberAt(b.record("runs", f.yRun), "revision")
	for _, run := range []string{f.yRun, f.pRun} {
		if status := textAt(b.record("runs", run), "status"); status != "queued" {
			t.Fatalf("run %s is %s, want queued", run, status)
		}
	}
	return f
}

// endX ends X's round and its conductor's execution, or with cancel cancels X first, queueing nothing of its own.
func (f *coPriority) endX(cancel bool) {
	f.t.Helper()
	if cancel {
		run := f.record("runs", f.xRun)
		if _, err := f.services.Runs.Cancel(context.Background(), f.actor, f.project, f.xRun, numberAt(run, "revision")); err != nil {
			f.t.Fatalf("X's cancellation failed: %v", err)
		}
	}
	f.runner.release()
	f.line.add(1_000)
	for range 5 {
		if next := f.advance(f.xRun, f.xConductor, 5_000); next == ports.End {
			break
		}
		f.line.add(1_000)
	}
	if status := textAt(f.record("runs", f.xRun), "status"); !regexp.MustCompile(`completed|cancelled`).MatchString(status) {
		f.t.Fatalf("X is %s, want completed or cancelled", status)
	}
	f.conductors.end(f.xConductor)
}

// priorityFirst checks that P runs, claimed once a read of its ticket sent after the place freed answered, and that
// Y keeps waiting, unchanged.
func (f *coPriority) priorityFirst(freedAt int64) {
	f.t.Helper()
	f.startedRun(f.pRun)
	p := f.record("runs", f.pRun)
	index := slices.IndexFunc(f.events.readsSoFar(), func(read trRead) bool { return read.reads("901") && read.OK && read.Sent >= freedAt })
	if index < 0 {
		f.t.Fatal("no read of P's ticket after the place freed answered")
	}
	read := f.events.readsSoFar()[index]
	if activeSince := numberAt(p, "activeSince"); !(activeSince >= float64(read.Ended)) {
		f.t.Errorf("P became active at %v, before the read ended at %d", activeSince, read.Ended)
	}
	y := f.record("runs", f.yRun)
	if textAt(y, "status") != "queued" || numberAt(y, "revision") != f.yRevision || !nullAt(y, "conductor") {
		f.t.Errorf("Y changed: %s", asJSON(y))
	}
	if slices.Contains(f.conductors.startedRuns(), f.yRun) {
		f.t.Error("Y's conductor was started")
	}
}

const coPriorityCase = "the only free place, wanted by a priority-1 ticket queued after work of lower priority > "

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket queued after work of
// lower priority > goes to the priority-1 ticket in the pass the end of a conductor starts
func TestClaimOrderGivesTheFreePlaceToThePriorityTicketInAnAnnouncedPass(t *testing.T) {
	t.Parallel()
	f := newCoPriority(t, coPriorityCase+"goes to the priority-1 ticket in the pass the end of a conductor starts", coPriorityOptions{})
	f.endX(false)
	freedAt := f.clock.Now()
	f.announced()
	f.priorityFirst(freedAt)
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket queued after work of
// lower priority > goes to the priority-1 ticket in the next scheduled pass once that notice was lost (its tracker
// answers in %i ms)
func TestClaimOrderGivesTheFreePlaceToThePriorityTicketInTheNextScheduledPass(t *testing.T) {
	t.Parallel()
	for _, latency := range []int64{0, 1_000} {
		t.Run(fmt.Sprint(latency), func(t *testing.T) {
			t.Parallel()
			f := newCoPriority(t, fmt.Sprintf("%sgoes to the priority-1 ticket in the next scheduled pass once that notice was lost (its tracker answers in %d ms)", coPriorityCase, latency),
				coPriorityOptions{latency: latency})
			f.endX(false)
			freedAt := f.clock.Now()
			at := freedAt + trMinute
			f.line.advance(at, nil)
			f.scheduled(at)
			f.priorityFirst(freedAt)
		})
	}
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket queued after work of
// lower priority > reads the priority-1 ticket once in that scheduled pass, by the re-read its claim tick starts
// (its tracker answers in %i ms)
func TestClaimOrderReadsThePriorityTicketOnceInThatScheduledPass(t *testing.T) {
	t.Parallel()
	for _, latency := range []int64{1_000, 3_000} {
		t.Run(fmt.Sprint(latency), func(t *testing.T) {
			t.Parallel()
			f := newCoPriority(t, fmt.Sprintf("%sreads the priority-1 ticket once in that scheduled pass, by the re-read its claim tick starts (its tracker answers in %d ms)", coPriorityCase, latency),
				coPriorityOptions{latency: latency})
			f.endX(false)
			freedAt := f.clock.Now()
			at := freedAt + trMinute
			f.line.advance(at, nil)
			f.scheduled(at)
			f.priorityFirst(freedAt)
			// The re-read due as the claim picked P was still under way when the claim's reads began: no read of P's
			// ticket of its own went to the tracker beside it.
			activeSince := numberAt(f.record("runs", f.pRun), "activeSince")
			var reads []trRead
			for _, read := range f.events.readsSoFar() {
				if read.Scope == "team/repository" && read.Sent >= freedAt && float64(read.Sent) <= activeSince {
					reads = append(reads, read)
				}
			}
			if len(reads) != 1 || !slices.Equal(reads[0].IDs, []string{"901"}) || !reads[0].OK {
				t.Fatalf("the reads before P started were %+v, want one answered read of 901", reads)
			}
			if took := reads[0].Ended - reads[0].Sent; took != latency {
				t.Errorf("the read took %d ms, want %d", took, latency)
			}
		})
	}
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket queued after work of
// lower priority > goes to the priority-1 ticket before a priority-3 ticket of another connection whose tracker
// answers sooner
func TestClaimOrderGivesTheFreePlaceToThePriorityTicketBeforeASoonerLowerTicket(t *testing.T) {
	t.Parallel()
	f := newCoPriority(t, coPriorityCase+"goes to the priority-1 ticket before a priority-3 ticket of another connection whose tracker answers sooner",
		coPriorityOptions{latency: 3_000, lowerTicket: true})
	f.endX(true)
	freedAt := f.clock.Now()
	f.announced()
	f.priorityFirst(freedAt)
	// Only the ticket of the work that would take the place was read for the claim.
	if slices.ContainsFunc(f.events.readsSoFar(), func(read trRead) bool { return read.reads("903") }) {
		t.Error("the priority-3 ticket was read")
	}
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket queued after work of
// lower priority > goes to the priority-1 ticket after this process read that ticket within the interval before
func TestClaimOrderGivesTheFreePlaceToThePriorityTicketAfterThisProcessReadIt(t *testing.T) {
	t.Parallel()
	f := newCoPriority(t, coPriorityCase+"goes to the priority-1 ticket after this process read that ticket within the interval before", coPriorityOptions{})
	// A scheduled pass of this process reads P's ticket beside its ticks while X still holds the place.
	at := f.clock.Now() + trMinute
	f.line.advance(at, nil)
	f.scheduled(at)
	if !slices.ContainsFunc(f.events.readsSoFar(), func(read trRead) bool { return read.OK && read.reads("901") }) {
		t.Fatal("the scheduled pass read no answer of P's ticket")
	}
	if status := textAt(f.record("runs", f.yRun), "status"); status != "queued" {
		t.Fatalf("Y is %s, want queued", status)
	}
	f.endX(false)
	freedAt := f.clock.Now()
	f.announced()
	f.priorityFirst(freedAt)
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket queued after work of
// lower priority > goes to the work after it while the read of the priority-1 ticket fails, which changes nothing
// of that work
func TestClaimOrderGivesTheFreePlaceToTheNextWorkWhileThePriorityTicketsReadFails(t *testing.T) {
	t.Parallel()
	f := newCoPriority(t, coPriorityCase+"goes to the work after it while the read of the priority-1 ticket fails, which changes nothing of that work", coPriorityOptions{})
	f.events.answers("team/repository", trNever)
	f.endX(false)
	before := f.record("runs", f.pRun)
	request := f.record("requests", textAt(before, "requestId"))
	f.announced()
	if status := textAt(f.record("runs", f.yRun), "status"); status != "running" {
		t.Fatalf("Y is %s, want running", status)
	}
	p := f.record("runs", f.pRun)
	if textAt(p, "status") != "queued" || numberAt(p, "revision") != numberAt(before, "revision") || !nullAt(p, "conductor") {
		t.Errorf("P changed: %s", asJSON(p))
	}
	if after := f.record("requests", textAt(request, "id")); textAt(after, "state") != textAt(request, "state") ||
		numberAt(after, "revision") != numberAt(request, "revision") {
		t.Errorf("P's request changed: %s", asJSON(after))
	}
}

// coUnchangedTicketWork checks that ticket work before and its request are as they were: queued, without a
// conductor, unchanged.
func (b *trBase) coUnchangedTicketWork(before, request *jsjson.Object) {
	b.t.Helper()
	run := b.record("runs", textAt(before, "id"))
	if textAt(run, "status") != "queued" || numberAt(run, "revision") != numberAt(before, "revision") || !nullAt(run, "conductor") {
		b.t.Errorf("the ticket work changed: %s", asJSON(run))
	}
	after := b.record("requests", textAt(request, "id"))
	if textAt(after, "state") != textAt(request, "state") || asJSON(member(after, "ticket")) != asJSON(member(request, "ticket")) ||
		numberAt(after, "revision") != numberAt(request, "revision") || !nullAt(after, "hold") {
		b.t.Errorf("its request changed: %s", asJSON(after))
	}
}

const coOwnerCase = "the only free place, wanted by a priority-1 ticket whose connection's owner is no longer an administrator > "

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket whose connection's
// owner is no longer an administrator > goes to the work after it in the pass the end of a conductor starts, which
// reads that ticket once (owner %s)
func TestClaimOrderGivesThePlaceOnInAnAnnouncedPassWhenTheConnectionOwnerIsNoAdministrator(t *testing.T) {
	t.Parallel()
	for _, loss := range []string{"contributor", "removed"} {
		t.Run(loss, func(t *testing.T) {
			t.Parallel()
			f := newCoPriority(t, fmt.Sprintf("%sgoes to the work after it in the pass the end of a conductor starts, which reads that ticket once (owner %s)", coOwnerCase, loss),
				coPriorityOptions{ownerLoss: true})
			f.endX(false)
			freedAt := f.clock.Now()
			before := f.record("runs", f.pRun)
			request := f.record("requests", textAt(before, "requestId"))
			f.announced()
			f.startedRun(f.yRun)
			f.coUnchangedTicketWork(before, request)
			// The tracker answered, but its answer could not be applied; the pass read that ticket for its claim once.
			var reads []trRead
			for _, read := range f.events.readsSoFar() {
				if read.reads("901") && read.Sent >= freedAt {
					reads = append(reads, read)
				}
			}
			if len(reads) != 1 || !reads[0].OK {
				t.Errorf("the reads of P's ticket were %+v, want one that answered", reads)
			}
			if slices.Contains(f.conductors.startedRuns(), f.pRun) {
				t.Error("P's conductor was started")
			}
		})
	}
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket whose connection's
// owner is no longer an administrator > goes to the work after it in the next scheduled pass once that notice was
// lost (owner %s)
func TestClaimOrderGivesThePlaceOnInTheNextScheduledPassWhenTheConnectionOwnerIsNoAdministrator(t *testing.T) {
	t.Parallel()
	for _, loss := range []string{"contributor", "removed"} {
		t.Run(loss, func(t *testing.T) {
			t.Parallel()
			f := newCoPriority(t, fmt.Sprintf("%sgoes to the work after it in the next scheduled pass once that notice was lost (owner %s)", coOwnerCase, loss),
				coPriorityOptions{ownerLoss: true})
			f.endX(false)
			freedAt := f.clock.Now()
			before := f.record("runs", f.pRun)
			request := f.record("requests", textAt(before, "requestId"))
			at := freedAt + trMinute
			f.line.advance(at, nil)
			f.scheduled(at)
			f.startedRun(f.yRun)
			// Y took the place once a read of the ticket answered.
			index := slices.IndexFunc(f.events.readsSoFar(), func(read trRead) bool { return read.reads("901") && read.OK && read.Sent >= freedAt })
			if index < 0 {
				t.Fatal("no read of P's ticket after the place freed answered")
			}
			read := f.events.readsSoFar()[index]
			if activeSince := numberAt(f.record("runs", f.yRun), "activeSince"); !(activeSince >= float64(read.Ended)) {
				t.Errorf("Y became active at %v, before the read ended at %d", activeSince, read.Ended)
			}
			f.coUnchangedTicketWork(before, request)
			if slices.Contains(f.conductors.startedRuns(), f.pRun) {
				t.Error("P's conductor was started")
			}
		})
	}
}

// tests/claim-order-beside-reads.test.ts > the only free place, wanted by a priority-1 ticket whose connection's
// owner is no longer an administrator > leaves every free place to the work after three such tickets in the next
// scheduled pass
func TestClaimOrderLeavesEveryPlaceToTheWorkAfterThreeSuchTickets(t *testing.T) {
	t.Parallel()
	b := newTrBase(t, coOwnerCase+"leaves every free place to the work after three such tickets in the next scheduled pass", 3,
		func(rec *recordedTestCase) *recordedCall { return rec.call(t, "dispatchPass", 0) })
	var tickets []*jsjson.Object
	var requests []*jsjson.Object
	for _, id := range []string{"911", "912", "913"} {
		b.events.setTicket(id, trTicket("Todo", "ABC-"+id, trPriority(1)))
		request := b.record("requests", b.requestOf(id, ""))
		requests = append(requests, request)
		tickets = append(tickets, b.record("runs", b.runOf("analysis", textAt(request, "id"))))
	}
	yRun := b.runOf("analysis", b.requestOf("", "Direct Y"))
	b.scheduled(trScheduledAt(t, b.rec.call(t, "dispatchPass", 0)))
	b.startedRun(yRun)
	if started := b.conductors.startedRuns(); !slices.Equal(started, []string{yRun}) {
		t.Errorf("conductors started for %v, want Y's alone", started)
	}
	for i := range tickets {
		b.coUnchangedTicketWork(tickets[i], requests[i])
	}
}

// coImprovement is the TypeScript improvementWorld: an installation of one free place with queued
// factory-improvement work — a pattern review an administrator started, the improvement request that follows it,
// or the first replay of the comparison that request's evaluation started while the request waits for it — and the
// analysis of a request queued after it: a tracker ticket's, or a request without a ticket.
type coImprovement struct {
	*trBase
	analysis, improvement string
	analysisRevision      float64
}

func newCoImprovement(t *testing.T, name string, ticket bool, latency int64, kind string) *coImprovement {
	t.Helper()
	b := newTrBase(t, name, 1, func(rec *recordedTestCase) *recordedCall { return rec.call(t, "dispatchPass", 0) })
	f := &coImprovement{trBase: b}
	if ticket {
		b.events.setTicket("701", trTicket("In Progress", "ABC-701", trPriority(2)))
		b.events.answers("team/repository", latency)
		f.analysis = b.runOf("analysis", b.requestOf("701", ""))
	} else {
		f.analysis = b.runOf("analysis", b.requestOf("", "Later"))
	}
	f.analysisRevision = numberAt(b.record("runs", f.analysis), "revision")
	for _, run := range b.list("runs") {
		if textAt(run, "status") != "queued" {
			continue
		}
		if (kind == "pattern" && textAt(run, "kind") == "review" && nullAt(run, "requestId")) ||
			(kind == "batch" && jsjson.Truthy(member(run, "improvement"))) ||
			(kind == "replay" && jsjson.Truthy(member(run, "benchmark"))) {
			f.improvement = textAt(run, "id")
			break
		}
	}
	if f.improvement == "" {
		t.Fatalf("no queued %s work", kind)
	}
	return f
}

func (f *coImprovement) pass() { f.scheduled(f.clock.Now()) }

// order is the claims in order: the request's work, the improvement work, or another run's id.
func (f *coImprovement) order() []string {
	var order []string
	for _, run := range f.conductors.startedRuns() {
		switch run {
		case f.analysis:
			order = append(order, "request")
		case f.improvement:
			order = append(order, "improvement")
		default:
			order = append(order, run)
		}
	}
	return order
}

const coImprovementCase = "one free place wanted by factory-improvement work and request work queued after it > "

// tests/claim-order-beside-reads.test.ts > one free place wanted by factory-improvement work and request work
// queued after it > goes to the request work of a ticket before %s in a scheduled pass (the ticket's tracker
// answers in %i ms)
func TestClaimOrderGivesThePlaceToTicketRequestWorkBeforeImprovementWork(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		label   string
		latency int64
		kind    string
	}{{"a pattern review", 0, "pattern"}, {"a pattern review", 3_000, "pattern"}, {"a pattern review", 6_000, "pattern"},
		{"an improvement request", 3_000, "batch"}, {"an improvement request", 6_000, "batch"},
		{"a comparison replay", 3_000, "replay"}, {"a comparison replay", 6_000, "replay"}} {
		t.Run(fmt.Sprint(c.kind, c.latency), func(t *testing.T) {
			t.Parallel()
			f := newCoImprovement(t, fmt.Sprintf("%sgoes to the request work of a ticket before %s in a scheduled pass (the ticket's tracker answers in %d ms)", coImprovementCase, c.label, c.latency),
				true, c.latency, c.kind)
			f.pass()
			if order := f.order(); len(order) == 0 || order[0] != "request" {
				t.Fatalf("the claims went %v, want the request's work first", order)
			}
			if status := textAt(f.record("runs", f.analysis), "status"); status != "running" {
				t.Errorf("the request's work is %s, want running", status)
			}
			// The improvement work waits for a place of its own; it took none meanwhile.
			if improvement := f.record("runs", f.improvement); textAt(improvement, "status") != "queued" || !nullAt(improvement, "conductor") {
				t.Errorf("the improvement work changed: %s", asJSON(improvement))
			}
		})
	}
}

// tests/claim-order-beside-reads.test.ts > one free place wanted by factory-improvement work and request work
// queued after it > goes to the request work of a request without a ticket before a pattern review in a scheduled
// pass
func TestClaimOrderGivesThePlaceToTicketlessRequestWorkBeforeAPatternReview(t *testing.T) {
	t.Parallel()
	f := newCoImprovement(t, coImprovementCase+"goes to the request work of a request without a ticket before a pattern review in a scheduled pass",
		false, 0, "pattern")
	f.pass()
	if order := f.order(); !slices.Equal(order, []string{"request"}) {
		t.Fatalf("the claims went %v, want the request's work alone", order)
	}
}

// tests/claim-order-beside-reads.test.ts > one free place wanted by factory-improvement work and request work
// queued after it > goes to the pattern review while the read of the request ticket fails, which changes nothing
// of that request
func TestClaimOrderGivesThePlaceToThePatternReviewWhileTheTicketReadFails(t *testing.T) {
	t.Parallel()
	// The reviewed requests' pull requests are closed (the source answers as it answered the TypeScript case), so
	// no review of theirs is request work waiting meanwhile.
	f := newCoImprovement(t, coImprovementCase+"goes to the pattern review while the read of the request ticket fails, which changes nothing of that request",
		true, trNever, "pattern")
	request := f.record("requests", textAt(f.record("runs", f.analysis), "requestId"))
	f.pass()
	if order := f.order(); !slices.Equal(order, []string{"improvement"}) {
		t.Fatalf("the claims went %v, want the improvement work alone", order)
	}
	// The request work kept the place while the read of its ticket was under way, and gave it up once it failed.
	index := slices.IndexFunc(f.events.readsSoFar(), func(read trRead) bool { return read.reads("701") })
	if index < 0 {
		t.Fatal("the request's ticket was never read")
	}
	failed := f.events.readsSoFar()[index]
	if failed.OK {
		t.Fatal("the read of the request's ticket answered")
	}
	improvement := f.record("runs", f.improvement)
	if textAt(improvement, "status") != "running" || !(numberAt(improvement, "activeSince") >= float64(failed.Ended)) {
		t.Errorf("the improvement work is %s since %v; the read failed at %d", textAt(improvement, "status"),
			numberAt(improvement, "activeSince"), failed.Ended)
	}
	analysis := f.record("runs", f.analysis)
	if textAt(analysis, "status") != "queued" || numberAt(analysis, "revision") != f.analysisRevision || !nullAt(analysis, "conductor") {
		t.Errorf("the request's work changed: %s", asJSON(analysis))
	}
	if after := f.record("requests", textAt(request, "id")); textAt(after, "state") != textAt(request, "state") ||
		numberAt(after, "revision") != numberAt(request, "revision") || !nullAt(after, "hold") {
		t.Errorf("the request changed: %s", asJSON(after))
	}
}
