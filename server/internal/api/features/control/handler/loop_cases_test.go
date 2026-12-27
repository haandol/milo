package controlhandler

import (
	"context"
	"errors"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// lpCase is the first recorded call of the call kind whose test name holds test.
func lpCase(t *testing.T, test, call string) *jsjson.Object {
	t.Helper()
	for _, value := range lpList(lpFixture(), "cases") {
		item := value.(*jsjson.Object)
		if strings.Contains(lpText(item, "test"), test) && lpText(item, "call") == call {
			return item
		}
	}
	t.Fatalf("no recorded %s call of %q", call, test)
	return nil
}

// lpEdit changes one record of a set by its kind and id.
func lpEdit(kind, id string, change func(record *jsjson.Object)) func(set map[string]map[string]string) {
	return func(set map[string]map[string]string) {
		value, _ := jsjson.Parse(set[kind][id])
		record := value.(*jsjson.Object).Clone()
		change(record)
		set[kind][id] = lpJSON(record)
	}
}

// lpEach changes each record of the kind.
func lpEach(kind string, change func(record *jsjson.Object)) func(set map[string]map[string]string) {
	return func(set map[string]map[string]string) {
		for id := range set[kind] {
			lpEdit(kind, id, change)(set)
		}
	}
}

// pullCalls are the calls a world's loop made on the pull request id, by method.
func (w *loopWorld) pullCalls(id string) []string {
	var out []string
	for _, call := range w.calls {
		if strings.Contains(call, id) {
			out = append(out, strings.SplitN(call, " ", 2)[0])
		}
	}
	return out
}

// queuedMerge is the recorded pass that withdraws the provider merge queue Milo started for a pull request once
// its delivering run is stopped, and that pull request.
func queuedMerge(t *testing.T) (*jsjson.Object, string) {
	item := lpCase(t, "cancels the provider queue Milo started and merges nothing new once the delivering run is stopped", "pass")
	for _, entry := range lpList(item, "services") {
		if lpText(entry, "method") == "cancelQueued" {
			return item, lpText(lpList(entry, "args")[2])
		}
	}
	t.Fatal("the recorded pass withdraws no merge queue")
	return nil, ""
}

// A merge Milo queued for a pull request of a project outside apply mode is withdrawn before its tier processing,
// whatever the change's request and judgment show, and nothing is merged or landed.
func TestAQueuedMergeOutsideApplyIsWithdrawnBeforeTierProcessing(t *testing.T) {
	item, pullID := queuedMerge(t)
	w := newLoopWorld(t, item, lpEach("projects", func(project *jsjson.Object) { project.Set("reviewMode", "display") }),
		lpEach("runs", func(run *jsjson.Object) { run.Set("cancelRequested", false) }))
	if err := w.call(); err != nil {
		t.Fatal(err)
	}
	want := []string{"automation.reconciler", "delivery.refresh", "automation.cancelQueued", "automation.classify", "automation.showAdministered"}
	if got := w.pullCalls(pullID); !slices.Equal(got, want) {
		t.Fatalf("calls on the pull request %v, want %v", got, want)
	}
}

// Without an enabled administrator, a merge Milo queued whose change stopped is left as it is — nobody's
// authority withdraws it — and the pull request gets nothing more in that pass, neither tier processing nor a
// merge.
func TestAQueuedMergeThatStopsWithoutAnAdministratorIsLeftAlone(t *testing.T) {
	item, pullID := queuedMerge(t)
	w := newLoopWorld(t, item, lpEach("memberships", func(member *jsjson.Object) {
		if role, _ := member.String("role"); role == "admin" {
			member.Set("role", "viewer")
		}
	}))
	if err := w.call(); err != nil {
		t.Fatal(err)
	}
	if got, want := w.pullCalls(pullID), []string{"automation.reconciler", "delivery.refresh"}; !slices.Equal(got, want) {
		t.Fatalf("calls on the pull request %v, want %v", got, want)
	}
	for _, call := range w.calls {
		if strings.HasPrefix(call, "automation.withdrawAllDisallowed") {
			t.Fatalf("a duty ran without an administrator: %s", call)
		}
	}
}

// A lease the controller lost by the time a request's premises are checked refuses that check's transaction: the
// request keeps its record and nothing is audited or admitted for it, and the pass goes on.
func TestALeaseLostAtThePremiseCheckChangesNothing(t *testing.T) {
	item := lpCase(t, "moves the request to confirmation after the source moves and re-analyses it against the renewed baseline", "pass")
	if len(lpList(item, "own")) == 0 {
		t.Fatal("the recorded pass moves no request")
	}
	w := newLoopWorld(t, item)
	// The branch observation's checks pass; the premise check's transaction is refused.
	w.controls = append(slices.Clone(w.controls[:len(w.controls)-1]), "not_ready")
	if err := w.call(); err != nil {
		t.Fatal(err)
	}
	before := lpState(lpAt(item, "before"))
	for id, body := range before["requests"] {
		raw, err := w.store.Get(context.Background(), "requests", id)
		if err != nil {
			t.Fatal(err)
		}
		if string(raw) != body {
			t.Errorf("request %s changed:\n%s\nwant\n%s", id, raw, body)
		}
	}
	for id := range before["projects"] {
		entries, err := w.store.History(context.Background(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			if strings.HasPrefix(entry.Action, "request.") {
				t.Errorf("audited %s", entry.Action)
			}
		}
	}
	for _, call := range w.calls {
		if strings.HasPrefix(call, "runs.enqueue") {
			t.Errorf("admitted %s", call)
		}
	}
	if !slices.ContainsFunc(w.calls, func(call string) bool { return strings.HasPrefix(call, "telemetry.snapshot") }) {
		t.Errorf("the pass stopped at the refused check: %v", w.calls)
	}
}

// sideBySide polls are answered only once every connection's poll started; one connection's poll fails.
type sideBySide struct {
	mu      sync.Mutex
	started []string
	all     chan struct{}
	want    int
	failing string
}

func (s *sideBySide) PollScheduled(_ context.Context, id string, _ int64, _ ticketshandler.PollLanding) (int, error) {
	s.mu.Lock()
	s.started = append(s.started, id)
	if len(s.started) == s.want {
		close(s.all)
	}
	s.mu.Unlock()
	select {
	case <-s.all:
	case <-time.After(5 * time.Second):
		return 0, errors.New("polled one after another")
	}
	if id == s.failing {
		return 0, domain.NewError(domain.ProviderUnavailable)
	}
	return 1, nil
}

// The connections due for a poll are polled side by side, so no tracker delays another connection's poll, and a
// failing poll stops neither the others nor the pass.
func TestConnectionsArePolledSideBySide(t *testing.T) {
	item := lpCase(t, "moves the request to confirmation after the source moves and re-analyses it against the renewed baseline", "pass")
	var first string
	w := newLoopWorld(t, item, func(set map[string]map[string]string) {
		for id := range set["eventConnections"] {
			first = id
		}
		value, _ := jsjson.Parse(set["eventConnections"][first])
		set["eventConnections"]["second"] = lpJSON(value.(*jsjson.Object).Clone().Set("id", "second"))
	})
	polls := &sideBySide{all: make(chan struct{}), want: 2, failing: first}
	w.loop.s.Intake = polls
	if err := w.call(); err != nil {
		t.Fatal(err)
	}
	slices.Sort(polls.started)
	if !slices.Equal(polls.started, []string{first, "second"}) || first == "" {
		t.Fatalf("polled %v", polls.started)
	}
	if !slices.ContainsFunc(w.calls, func(call string) bool { return strings.HasPrefix(call, "patternPeriods.due") }) {
		t.Fatalf("the pass stopped at the failing poll: %v", w.calls)
	}
}

// A baseline invalidated without a new version, by a changed harness or a reconnected repository, is prepared
// again although a run from before the invalidation read the same version; a run since then is not repeated.
func TestABaselineInvalidatedAtItsOwnVersionIsPreparedAgain(t *testing.T) {
	item := lpCase(t, "waits for an administrator after the repository was reconnected, even when only a Milo change is merged afterwards", "pass")
	branch := lpText(lpList(item, "ports")[0], "answer", "branchSha")
	if branch == "" {
		t.Fatal("the recorded pass observes no branch")
	}
	for _, test := range []struct {
		name     string
		since    float64
		prepares bool
	}{
		{"prepared before the invalidation", -1, true},
		{"prepared since the invalidation", 1, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			t.Parallel()
			w := newLoopWorld(t, item, func(set map[string]map[string]string) {
				var invalidated float64
				lpEach("baselines", func(baseline *jsjson.Object) {
					baseline.Set("sourceSha", branch).Set("adoptedSha", branch).Set("invalidatedBy", "harness")
					invalidated, _ = baseline.Number("updatedAt")
				})(set)
				lpEach("runs", func(run *jsjson.Object) {
					if kind, _ := run.String("kind"); kind == "baseline" {
						run.Set("sourceSha", branch).Set("createdAt", invalidated+test.since)
					}
				})(set)
			})
			if err := w.call(); err != nil {
				t.Fatal(err)
			}
			prepared := slices.ContainsFunc(w.calls, func(call string) bool {
				return strings.HasPrefix(call, "runs.enqueue") && strings.Contains(call, `"baseline"`)
			})
			if prepared != test.prepares {
				t.Fatalf("prepared %v, want %v: %v", prepared, test.prepares, w.calls)
			}
		})
	}
}
