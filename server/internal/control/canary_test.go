package control

import (
	"context"
	"fmt"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The factory canary's duty, as a scheduled dispatcher pass runs it over the composed services: the day's request,
// its judgment at its bound, and its cleanup. The worlds are the recorded case of an apply-mode pull request whose
// administrator is back, which Milo would merge once its CI passes.

const dayMS = 24 * 60 * 60 * 1000

// canaryWorld is that case's world with the operator back as the project's administrator, the canary on for its
// project, and every tracker write counted. It holds the alarm metrics sink and returns its lines: the sink is
// process-wide and every scheduled pass of a world with the canary on writes the canary's gauge to it, so holding it
// keeps another canary world's gauge out of these lines.
func canaryWorld(t *testing.T, provider string) (*tdWorld, *atomic.Int32, func() []string) {
	t.Helper()
	lines, _ := amLines(t)
	tw := tdNew(t, fmt.Sprintf("shows on %s that Milo neither re-runs, repairs nor merges it, and merges it once an administrator is back", provider), tdOptions{})
	tw.tdCReinstate()
	tw.services.Ctx.CanaryProject = tw.project
	writes := &atomic.Int32{}
	tw.tracker.mu.Lock()
	tw.tracker.write = func(events.TicketWrite) (events.TicketWriteOutcome, error) {
		writes.Add(1)
		return events.TicketWriteOutcome{}, nil
	}
	tw.tracker.mu.Unlock()
	return tw, writes, lines
}

// canaryRequests are the project's canary requests.
func (tw *tdWorld) canaryRequests() []*jsjson.Object {
	tw.t.Helper()
	var out []*jsjson.Object
	for _, request := range tw.list("requests") {
		if textAt(request, "projectId") == tw.project && member(request, "canary") != nil {
			out = append(out, request)
		}
	}
	return out
}

// markCanary makes the request of the case's pull request today's canary, due at deadline.
func (tw *tdWorld) markCanary(deadline int64) string {
	tw.t.Helper()
	run := tw.record("runs", textAt(tw.pullRecord(), "runId"))
	id := textAt(run, "requestId")
	tw.edit("requests", id, func(record *jsjson.Object) {
		record.Set("canary", jsjson.Obj("day", observabilitydomain.CanaryDay(tw.clock.Now()), "deadline", float64(deadline),
			"outcome", "running", "judgedAt", nil, "cleanedAt", nil))
	})
	return id
}

func (tw *tdWorld) due() error { return tw.services.Canary.Due(context.Background()) }

// cleaned reports whether the canary request's cleanup is recorded.
func (tw *tdWorld) cleaned(id string) bool {
	_, ok := member(tw.record("requests", id), "canary", "cleanedAt").(float64)
	return ok
}

func TestTheCanaryMakesOneRequestADayAndNoneWhileOff(t *testing.T) {
	t.Parallel()
	tw, writes, _ := canaryWorld(t, "GitHub")
	tw.services.Ctx.CanaryProject = ""
	if err := tw.due(); err != nil || len(tw.canaryRequests()) != 0 {
		t.Fatalf("an installation without a canary project made %d canary requests (%v)", len(tw.canaryRequests()), err)
	}
	tw.services.Ctx.CanaryProject = tw.project
	var wg sync.WaitGroup
	for range 3 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_ = tw.due()
		}()
	}
	wg.Wait()
	if err := tw.due(); err != nil {
		t.Fatal(err)
	}
	made := tw.canaryRequests()
	if len(made) != 1 {
		t.Fatalf("%d canary requests on one day, want 1", len(made))
	}
	day := observabilitydomain.CanaryDay(tw.clock.Now())
	title, body := observabilitydomain.CanaryRequest(day)
	first := made[0]
	if textAt(first, "title") != title || textAt(first, "body") != body || textAt(first, "source", "provider") != "direct" ||
		textAt(first, "initiatorId") != tw.actor.ID || textAt(first, "state") != "received" || member(first, "ticket") != nil {
		t.Fatalf("canary request %s", jsjson.MustStringify(first))
	}
	tdMatch(t, "the canary", member(first, "canary"), fmt.Sprintf(`{"day":%q,"outcome":"running","judgedAt":null,"cleanedAt":null}`, day))
	if deadline, _ := member(first, "canary").(*jsjson.Object).Number("deadline"); int64(deadline) != tw.clock.Now()+observabilitydomain.CanaryBoundMS {
		t.Fatalf("deadline %v", deadline)
	}
	// The next UTC day has a request of its own; the earlier one, past its bound without a pull request, fails.
	tw.clock.Add(dayMS)
	if err := tw.due(); err != nil {
		t.Fatal(err)
	}
	made = tw.canaryRequests()
	if len(made) != 2 {
		t.Fatalf("%d canary requests over two days, want 2", len(made))
	}
	if earlier := tw.record("requests", textAt(first, "id")); textAt(earlier, "canary", "outcome") != "failed" {
		t.Fatalf("yesterday's canary %s", jsjson.MustStringify(member(earlier, "canary")))
	}
	// A paused project gets no canary request, and the duty says why.
	tw.clock.Add(dayMS)
	tw.edit("projects", tw.project, func(record *jsjson.Object) { record.Set("status", "paused") })
	if err := tw.due(); err == nil {
		t.Fatal("a paused project's canary started")
	}
	if len(tw.canaryRequests()) != 2 {
		t.Fatal("a paused project got a canary request")
	}
	if writes.Load() != 0 {
		t.Fatalf("%d tracker writes", writes.Load())
	}
}

func TestAScheduledPassStartsTheDaysCanary(t *testing.T) {
	t.Parallel()
	tw, writes, _ := canaryWorld(t, "CodeCommit")
	tw.scheduled().run(2)
	if made := tw.canaryRequests(); len(made) != 1 {
		t.Fatalf("%d canary requests after two scheduled passes, want 1", len(made))
	}
	if writes.Load() != 0 {
		t.Fatalf("%d tracker writes", writes.Load())
	}
}

func TestTheCanaryNeverMergesAndClosesItsPullRequestOnceItPasses(t *testing.T) {
	t.Parallel()
	for _, setup := range tdCSetups {
		t.Run(setup.Provider, func(t *testing.T) {
			tw, writes, _ := canaryWorld(t, setup.Provider)
			id := tw.markCanary(tw.clock.Now() + observabilitydomain.CanaryBoundMS)
			// With the duty held back the request stays a running canary while its pull request becomes mergeable,
			// as a notified pass, which runs no canary duty, reconciles it.
			tw.services.Ctx.CanaryProject = ""
			reconciled := tdCReconciling(tw)
			for range 8 {
				if tw.judged() {
					break
				}
				reconciled()
			}
			for _, approver := range setup.Approvers {
				tw.source.approve(tw.remote, approver)
			}
			// Every merge condition holds once the CI passes; the canary's pull request is still never merged.
			tdCCI(tw, "passed")
			for range 3 {
				reconciled()
			}
			if tw.source.merges() != 0 || textAt(tw.pullRecord(), "mergeState") != "blocked" {
				t.Fatalf("%d merges of the canary's pull request, merge state %s", tw.source.merges(), textAt(tw.pullRecord(), "mergeState"))
			}
			if !strings.Contains(tdReasons(tw.pullRecord()), reviewdomain.CanaryUnmerged) {
				t.Fatalf("merge reasons %q", tdReasons(tw.pullRecord()))
			}
			// The first close the provider refuses: the canary is judged, but its cleanup waits for a later pass.
			tw.services.Ctx.CanaryProject = tw.project
			refused := 0
			tw.source.wrap("closePull", func(args []any, next func() (any, error)) (any, error) {
				if refused == 0 {
					refused++
					return nil, domain.NewError(domain.ProviderUnavailable)
				}
				return next()
			})
			reconciled()
			if refused != 1 || tw.cleaned(id) || textAt(tw.record("requests", id), "canary", "outcome") != "passed" {
				t.Fatalf("refused %d, cleaned %v, canary %s", refused, tw.cleaned(id), jsjson.MustStringify(member(tw.record("requests", id), "canary")))
			}
			for n := 0; n < 12 && !tw.cleaned(id); n++ {
				reconciled()
			}
			if tw.source.merges() != 0 {
				t.Fatalf("%d merges of the canary's pull request", tw.source.merges())
			}
			request := tw.record("requests", id)
			tdMatch(t, "the canary", member(request, "canary"), `{"outcome":"passed"}`)
			if !tw.cleaned(id) {
				t.Fatalf("the canary was not cleaned up: %s", jsjson.MustStringify(member(request, "canary")))
			}
			if textAt(request, "state") != "cancelled" {
				t.Fatalf("request state %s, want cancelled", textAt(request, "state"))
			}
			if got := tw.source.pull(tw.remote); got.State != cstore.RemotePullStateClosed {
				t.Fatalf("provider pull request %s, want closed", got.State)
			}
			tw.source.mu.Lock()
			deleted := tw.source.deleted[tw.source.pulls[tw.remote].Branch]
			tw.source.mu.Unlock()
			if !deleted {
				t.Fatal("the canary's branch was not deleted")
			}
			// A later pass changes neither the judgment nor the cleanup, and sends no other close.
			mark := tw.source.mark()
			judged := member(request, "canary", "judgedAt")
			reconciled()
			if after := tw.record("requests", id); member(after, "canary", "judgedAt") != judged || textAt(after, "canary", "outcome") != "passed" {
				t.Fatal("a later pass changed the judgment")
			}
			if n := tw.source.count(mark, "closePull", nil); n != 0 {
				t.Fatalf("%d closes after the cleanup", n)
			}
			if writes.Load() != 0 {
				t.Fatalf("%d tracker writes", writes.Load())
			}
		})
	}
}

func TestTheCanaryFailsAtItsBoundAndEndsItsWork(t *testing.T) {
	t.Parallel()
	tw, writes, lines := canaryWorld(t, "GitHub")
	deadline := tw.clock.Now() + 60_000
	id := tw.markCanary(deadline)
	// The pull request's required CI fails, as the provider and Milo's record show it.
	tdCCI(tw, "failed")
	tw.edit("pulls", tw.pullID, func(record *jsjson.Object) {
		remote, _ := record.Object("remote")
		remote.Set("checks", []any{})
	})
	reconciled := tdCReconciling(tw)
	reconciled()
	if got := textAt(tw.record("requests", id), "canary", "outcome"); got != "running" {
		t.Fatalf("outcome %s before the bound, want running", got)
	}
	// The CI passes only once the bound came: the canary failed.
	tw.clock.MoveTo(deadline)
	tdCCI(tw, "passed")
	for n := 0; n < 12 && !tw.cleaned(id); n++ {
		reconciled()
	}
	request := tw.record("requests", id)
	tdMatch(t, "the canary", member(request, "canary"), `{"outcome":"failed"}`)
	if textAt(request, "state") != "cancelled" || !tw.cleaned(id) {
		t.Fatalf("request %s", jsjson.MustStringify(request))
	}
	for _, run := range tw.runsOf() {
		if textAt(run, "requestId") == id && !strings.Contains("completed failed cancelled", textAt(run, "status")) {
			t.Fatalf("run %s of the failed canary is %s", textAt(run, "id"), textAt(run, "status"))
		}
	}
	if got := tw.source.pull(tw.remote); got.State != cstore.RemotePullStateClosed || tw.source.merges() != 0 {
		t.Fatalf("provider pull request %s, %d merges", got.State, tw.source.merges())
	}
	// Each scheduled pass records the canary's gauge: 1 while the latest canary failed.
	var failing *float64
	for _, document := range amDocuments(t, lines()) {
		if value, ok := document.Number("CanaryFailing"); ok {
			failing = &value
		}
	}
	if failing == nil || *failing != 1 {
		t.Fatalf("CanaryFailing %v, want 1", failing)
	}
	if writes.Load() != 0 {
		t.Fatalf("%d tracker writes", writes.Load())
	}
}
