package control

import (
	"cmp"
	"context"
	"encoding/json"
	"regexp"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// tests/dispatch-improvement-duties.test.ts: a project's scheduled pattern period and its comparisons' replays
// are started by the deployed entry point — the dispatcher's scheduled passes, whose ticks run the control pass
// and the remote reconciliation. Each case starts from the records its TypeScript fixture built before its first
// scheduled pass (the pattern review's schedule, the reviewed requests, the improvement request), and its runner
// answers each run's work as the TypeScript fixture runner answered the same run's.

const idMinute = 60_000

// idSlot is today's slot of the daily schedule the cases' projects have: 09:00 UTC.
var idSlot = int64(js.DateParse("2026-11-25T09:00:00Z"))

// idRunKey names a run by what it is: its id when the recorded test's first call began with it, otherwise its
// kind, request and comparison replay, which the TypeScript and Go runs share.
func idRunKey(run *jsjson.Object, seeded map[string]bool) string {
	if id := textAt(run, "id"); seeded[id] {
		return "id:" + id
	}
	return strings.Join([]string{textAt(run, "kind"), textAt(run, "requestId"), textAt(run, "benchmark", "caseKey"),
		textAt(run, "benchmark", "arm")}, "|")
}

// idScheduled is the scheduled dispatcher passes of a world a minute apart, as EventBridge Scheduler starts them,
// one at a time, and the conductors they start, which run nothing until conduct steps one as its execution would.
// The runner answers the work of the run being stepped as the recorded test's runner answered that run's.
type idScheduled struct {
	t    *testing.T
	w    *world
	next int64

	mu      sync.Mutex
	current string
	seeded  map[string]bool
	answers map[string]map[string][]json.RawMessage
	taken   map[string]int
}

// idSchedule begins the scheduled passes from the world's clock, answering the runner from the recorded test.
func idSchedule(t *testing.T, w *world, c *recordedTestCase) *idScheduled {
	t.Helper()
	f := recordedFixture(t)
	s := &idScheduled{t: t, w: w, next: w.clock.Now(), seeded: map[string]bool{},
		answers: map[string]map[string][]json.RawMessage{}, taken: map[string]int{}}
	for id := range stateRecords(t, f, c.Calls[0].Before)["runs"] {
		s.seeded[id] = true
	}
	for _, call := range c.Calls {
		if call.Call != "conductorStep" {
			continue
		}
		var args struct {
			Event struct {
				RunID string `json:"runId"`
			} `json:"event"`
		}
		if err := json.Unmarshal(call.Args, &args); err != nil {
			t.Fatal(err)
		}
		text, ok := stateRecords(t, f, call.Before)["runs"][args.Event.RunID]
		if !ok {
			t.Fatalf("no recorded run %s", args.Event.RunID)
		}
		key := idRunKey(parsedObject(t, []byte(text)), s.seeded)
		for _, p := range call.Ports {
			if p.Port != "runner" || p.Failure != nil || p.Pending {
				continue
			}
			phase := p.Operation
			if p.Operation == "perform" {
				var input struct {
					Phase string `json:"phase"`
				}
				if err := json.Unmarshal(amArgs(t, p)[0], &input); err != nil {
					t.Fatal(err)
				}
				phase = input.Phase
			}
			if s.answers[key] == nil {
				s.answers[key] = map[string][]json.RawMessage{}
			}
			s.answers[key][phase] = append(s.answers[key][phase], p.Answer)
		}
	}
	w.runner.mu.Lock()
	w.runner.respond = func(_ context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
		raw, ok := s.answer(phaseOf(input))
		if !ok {
			return nil, &runtimeplatform.InfrastructureFailure{Code: "tool_unavailable"}
		}
		result := &runtimeplatform.WorkResult{WorkID: workID}
		if err := json.Unmarshal(raw, &result.RuntimeWorkResult); err != nil {
			return nil, err
		}
		return result, nil
	}
	w.runner.assess = func(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
		raw, ok := s.answer("assess")
		if !ok {
			return nil, &runtimeplatform.InfrastructureFailure{Code: "tool_unavailable"}
		}
		var result rt.RuntimeReviewResult
		if err := json.Unmarshal(raw, &result); err != nil {
			return nil, err
		}
		return &result, nil
	}
	w.runner.mu.Unlock()
	return s
}

// answer is the recorded answer of the phase of the run being stepped: the n-th call takes the n-th, the last one
// again past them.
func (s *idScheduled) answer(phase string) (json.RawMessage, bool) {
	s.mu.Lock()
	current := s.current
	s.mu.Unlock()
	if current == "" {
		return nil, false
	}
	key := idRunKey(s.w.record("runs", current), s.seeded)
	s.mu.Lock()
	defer s.mu.Unlock()
	recorded := s.answers[key][phase]
	if len(recorded) == 0 {
		return nil, false
	}
	n := s.taken[key+"\x00"+phase]
	s.taken[key+"\x00"+phase]++
	return recorded[min(n, len(recorded)-1)], true
}

// idSleep is a scheduled pass's wait on the world's clock, which it moves by what it waits, as the TypeScript
// cases' sleep does. The work beside the ticks (the definition reads and ticket write-back of the control loop) takes
// none of the clock, as the TypeScript fixture's in-memory work settles before the pass looks at it again: the wait
// lets it settle first, and ends without moving the clock once its wake (that work's settling, or a read landing)
// came.
func idSleep(w *world) Sleep {
	return func(_ context.Context, ms float64, wake <-chan struct{}) {
		for deadline := time.Now().Add(10 * time.Second); !w.services.Loop.Quiet() && time.Now().Before(deadline); {
			time.Sleep(time.Millisecond)
		}
		if wake != nil {
			timer := time.NewTimer(20 * time.Millisecond)
			defer timer.Stop()
			select {
			case <-wake:
				return
			case <-timer.C:
			}
		}
		w.clock.Add(int64(ms))
	}
}

// passes runs count scheduled passes, each at the next scheduled instant or now when that has passed.
func (s *idScheduled) passes(count int) {
	s.t.Helper()
	for range count {
		at := max(s.next, s.w.clock.Now())
		s.w.clock.Set(at)
		answer, err := s.w.pass(PassOptions{ScheduledAt: MS(at), Sleep: idSleep(s.w)})
		if err != nil || answer.Status != Dispatched {
			s.t.Fatalf("the pass at %s answered %v, %v", js.ISOString(float64(at)), answer, err)
		}
		s.next = at + idMinute
	}
}

// conduct steps the conductor of the run until its execution ends.
func (s *idScheduled) conduct(runID string) {
	s.t.Helper()
	s.mu.Lock()
	s.current = runID
	s.mu.Unlock()
	defer func() {
		s.mu.Lock()
		s.current = ""
		s.mu.Unlock()
	}()
	for loop := range 40 {
		conductor, ok := s.w.run(runID).Conductor.Get()
		if !ok {
			return
		}
		event, _ := json.Marshal(map[string]any{"runId": runID, "conductor": conductor.ID, "loop": loop})
		answer, err := conductorStep(context.Background(), s.w.services.Runs, s.w.services.FactoryTelemetry, event,
			s.w.conductors, 10_000, 0)
		if err != nil {
			s.t.Fatalf("the step of %s answered %v", runID, err)
		}
		if answer.Next == "end" {
			return
		}
		if answer.Until != nil {
			s.w.clock.MoveTo(int64(js.DateParse(*answer.Until)))
		}
	}
	s.t.Fatal("The conductor did not end.")
}

// conductRequestWork steps the conductor of each request's queued or running work, none of a replay, until each
// one ended.
func (s *idScheduled) conductRequestWork() {
	s.t.Helper()
	for _, run := range s.w.list("runs") {
		status := textAt(run, "status")
		if member(run, "conductor") != nil && member(run, "benchmark") == nil && (status == "queued" || status == "running") {
			s.conduct(textAt(run, "id"))
		}
	}
}

// idWorld is a world over the records the recorded test's first scheduled pass began with, its source answering
// as the recorded test's did.
func idWorld(t *testing.T, name string) (*world, *recordedTestCase, *jsjson.Object, *cstore.User) {
	t.Helper()
	c := recordedTest(t, name)
	w := amWorld(t, c.call(t, "dispatchPass", 0), worldOptions{})
	amAnswerSource(t, w, c)
	project := amOne(t, w, "projects", func(*jsjson.Object) bool { return true })
	actor := w.user(textAt(amOne(t, w, "users", func(*jsjson.Object) bool { return true }), "id"))
	return w, c, project, actor
}

// idPeriods are the project's pattern periods as its administrator lists them.
func idPeriods(t *testing.T, w *world, actor *cstore.User, projectID string) []*jsjson.Object {
	t.Helper()
	raws, err := w.services.PatternPeriods.List(context.Background(), actor, projectID)
	if err != nil {
		t.Fatal(err)
	}
	out := make([]*jsjson.Object, len(raws))
	for i, raw := range raws {
		out[i] = parsedObject(t, raw)
	}
	return out
}

// idWaitingWork is the project's queued or running request work: neither a replay nor the request waiting for its
// comparison.
func idWaitingWork(w *world) []*jsjson.Object {
	var out []*jsjson.Object
	for _, run := range w.list("runs") {
		status := textAt(run, "status")
		if member(run, "benchmark") == nil && (status == "queued" || status == "running") {
			out = append(out, run)
		}
	}
	return out
}

// idReplays are the replays of the comparison, in the order they were queued.
func idReplays(w *world, benchmarkID string) []*jsjson.Object {
	var out []*jsjson.Object
	for _, run := range w.list("runs") {
		if textAt(run, "benchmark", "id") == benchmarkID {
			out = append(out, run)
		}
	}
	slices.SortStableFunc(out, func(a, b *jsjson.Object) int {
		x, _ := a.Number("createdAt")
		y, _ := b.Number("createdAt")
		return cmp.Compare(x, y)
	})
	return out
}

func idStatuses(runs []*jsjson.Object) []string {
	out := make([]string, len(runs))
	for i, run := range runs {
		out[i] = textAt(run, "status")
	}
	return out
}

// idComparing is the improvement request of the project's finished pattern review, claimed by a scheduled pass and
// conducted through its plan and build to its evaluation, which starts the comparison of the definition it built
// and parks the request until that comparison ends. The reviews of the reviewed requests' pull requests the same
// pass queued are request work that still waits, so the comparison queued no replay yet.
func idComparing(t *testing.T, w *world, c *recordedTestCase) (s *idScheduled, requestID, benchmarkID string) {
	t.Helper()
	started := amOne(t, w, "runs", func(run *jsjson.Object) bool {
		return member(run, "improvement") != nil && textAt(run, "status") == "queued"
	})
	requestID = textAt(started, "id")
	s = idSchedule(t, w, c)
	s.passes(1)
	if member(w.record("runs", requestID), "conductor") == nil {
		t.Fatal("the scheduled pass claimed no conductor for the improvement request")
	}
	s.conduct(requestID)
	parked := w.record("runs", requestID)
	if textAt(parked, "status") != "awaiting_external" || textAt(parked, "stage") != "benchmark" {
		t.Fatalf("the improvement request is %s at %s, want awaiting_external at benchmark", textAt(parked, "status"),
			textAt(parked, "stage"))
	}
	benchmarkID = textAt(parked, "improvement", "benchmarkId")
	benchmark := w.record("benchmarks", benchmarkID)
	if benchmark == nil || textAt(benchmark, "status") != "running" {
		t.Fatalf("the comparison is %s", asJSON(benchmark))
	}
	if cases, _ := member(benchmark, "cases").([]any); len(cases) == 0 {
		t.Fatal("the comparison has no cases")
	}
	if len(idWaitingWork(w)) == 0 {
		t.Fatal("no request work waits")
	}
	return s, requestID, benchmarkID
}

// idChange sets the project's status as its administrator does.
func idChange(t *testing.T, w *world, actor *cstore.User, projectID, status string) {
	t.Helper()
	project := w.record("projects", projectID)
	revision, _ := project.Number("revision")
	if _, err := w.services.Projects.Change(context.Background(), actor, projectID,
		jsjson.Obj("revision", revision, "status", status)); err != nil {
		t.Fatal(err)
	}
}

var idQueuedOrRunning = regexp.MustCompile(`^(queued|running)$`)

func TestTheImprovementDutiesOfScheduledDispatcherPasses(t *testing.T) {
	t.Parallel()
	for _, tc := range []struct {
		interval int64
		first    string
	}{{30_000, "2026-11-25T09:00:10Z"}, {600_000, "2026-11-25T09:05:10Z"}} {
		// tests/dispatch-improvement-duties.test.ts > the factory improvement duties of scheduled dispatcher passes >
		// opens the period of a daily schedule at the first tick after its slot when the project is polled every %i ms
		t.Run("opens the period of a daily schedule at the first tick after its slot, polled every "+
			jsjson.FormatNumber(float64(tc.interval))+" ms", func(t *testing.T) {
			w, c, project, actor := idWorld(t, "opens the period of a daily schedule at the first tick after its slot when the project is polled every "+
				jsjson.FormatNumber(float64(tc.interval))+" ms")
			projectID := textAt(project, "id")
			// The project's polling interval is the recorded test's: its applied definition's.
			definition := amOne(t, w, "factoryDefinitions", func(*jsjson.Object) bool { return true })
			if got := member(definition, "operations", "pollIntervalMs"); got != float64(tc.interval) {
				t.Fatalf("the polling interval is %v", got)
			}
			s := idSchedule(t, w, c)
			// Passes a minute apart from five minutes before the slot; the period opens in the tick named first.
			var opened *float64
			for opened == nil && w.clock.Now() < idSlot+20*idMinute {
				s.passes(1)
				if periods := idPeriods(t, w, actor, projectID); len(periods) > 0 {
					if to, _ := periods[0].Number("to"); len(periods) != 1 || to != float64(idSlot) {
						t.Fatalf("the periods are %s", asJSON(periods))
					}
					at, _ := periods[0].Number("createdAt")
					opened = &at
				}
			}
			if opened == nil || *opened != js.DateParse(tc.first) {
				t.Fatalf("the period opened at %v, want %s", opened, tc.first)
			}
		})
	}
}

// tests/dispatch-improvement-duties.test.ts > the factory improvement duties of scheduled dispatcher passes > queues
// a started comparison’s first replay at a scheduled pass once the request work it waited for ended, while the
// improvement request waits for it
func TestAScheduledPassQueuesAComparisonsFirstReplayOnceTheRequestWorkItWaitedForEnded(t *testing.T) {
	t.Parallel()
	w, c, _, _ := idWorld(t, "queues a started comparison’s first replay at a scheduled pass once the request work it waited for ended")
	s, requestID, benchmarkID := idComparing(t, w, c)
	if replays := idReplays(w, benchmarkID); len(replays) != 0 {
		t.Fatalf("replays %v were queued while request work waited", idStatuses(replays))
	}
	// The request work ends pass by pass; the comparison queues its first replay only at a pass that found none of
	// it queued or running.
	for round := 0; round < 8 && len(idReplays(w, benchmarkID)) == 0; round++ {
		s.conductRequestWork()
		waited := len(idWaitingWork(w))
		s.passes(1)
		if len(idReplays(w, benchmarkID)) > 0 && waited != 0 {
			t.Fatalf("a pass that found %d pieces of request work waiting queued a replay", waited)
		}
	}
	// The improvement request waiting for this comparison holds back none of its replays.
	statuses := idStatuses(idReplays(w, benchmarkID))
	if len(statuses) != 1 || !idQueuedOrRunning.MatchString(statuses[0]) {
		t.Fatalf("the replays are %v, want one queued or running", statuses)
	}
	if run := w.record("runs", requestID); textAt(run, "status") != "awaiting_external" || textAt(run, "stage") != "benchmark" {
		t.Fatalf("the improvement request is %s at %s", textAt(run, "status"), textAt(run, "stage"))
	}
}

// tests/dispatch-improvement-duties.test.ts > the factory improvement duties of scheduled dispatcher passes > queues
// the next replay at a scheduled pass once the request work it waited for ended
func TestAScheduledPassQueuesTheNextReplayOnceTheRequestWorkItWaitedForEnded(t *testing.T) {
	t.Parallel()
	w, c, project, actor := idWorld(t, "queues the next replay at a scheduled pass once the request work it waited for ended")
	projectID := textAt(project, "id")
	s, _, benchmarkID := idComparing(t, w, c)
	// The reviews of the requests' pull requests go first; then a pass queues the first replay and a pass claims it.
	for round := 0; round < 8; round++ {
		if replays := idReplays(w, benchmarkID); len(replays) > 0 && member(replays[0], "conductor") != nil {
			break
		}
		s.conductRequestWork()
		s.passes(1)
	}
	replays := idReplays(w, benchmarkID)
	if len(replays) == 0 || textAt(replays[0], "status") != "running" || member(replays[0], "conductor") == nil {
		t.Fatalf("the first replay is %v", idStatuses(replays))
	}
	first := replays[0]
	// Request work comes in while the first replay runs; the replay ends, and the next one waits for that work,
	// also at the scheduled pass that claims it.
	request, err := w.services.Requests.Create(context.Background(), actor, projectID,
		jsjson.Obj("title", "Later", "body", "Analyse later."), nil)
	if err != nil {
		t.Fatal(err)
	}
	laterID := request.Value.ID
	enqueued, err := w.services.Runs.Enqueue(context.Background(), actor, projectID, cstore.TaskKindAnalysis, &laterID,
		runshandler.EnqueueOptions{})
	if err != nil {
		t.Fatal(err)
	}
	workID := textAt(parsedObject(t, enqueued), "id")
	s.conduct(textAt(first, "id"))
	if statuses := idStatuses(idReplays(w, benchmarkID)); !slices.Equal(statuses, []string{"completed"}) {
		t.Fatalf("the replays are %v, want the first completed", statuses)
	}
	s.passes(1)
	if status := textAt(w.record("runs", workID), "status"); status != "running" {
		t.Fatalf("the request work is %s, want running", status)
	}
	if statuses := idStatuses(idReplays(w, benchmarkID)); !slices.Equal(statuses, []string{"completed"}) {
		t.Fatalf("the replays are %v while request work runs", statuses)
	}
	// The request work ends; the next scheduled pass queues the next replay.
	claimed := w.record("runs", workID)
	revision, _ := claimed.Number("revision")
	if _, err := w.services.Runs.Cancel(context.Background(), actor, projectID, workID, revision); err != nil {
		t.Fatal(err)
	}
	s.conduct(workID)
	if status := textAt(w.record("runs", workID), "status"); status != "cancelled" {
		t.Fatalf("the request work is %s, want cancelled", status)
	}
	if statuses := idStatuses(idReplays(w, benchmarkID)); !slices.Equal(statuses, []string{"completed"}) {
		t.Fatalf("the replays are %v before the next pass", statuses)
	}
	s.passes(1)
	// Its second tick, 30 seconds on, may already have claimed it.
	replays = idReplays(w, benchmarkID)
	if len(replays) != 2 || !idQueuedOrRunning.MatchString(textAt(replays[1], "status")) {
		t.Fatalf("the replays are %v, want a next one queued or running", idStatuses(replays))
	}
	if textAt(replays[1], "benchmark", "caseKey") == textAt(first, "benchmark", "caseKey") &&
		textAt(replays[1], "benchmark", "arm") == textAt(first, "benchmark", "arm") {
		t.Fatalf("the next replay replays the first's case and arm again: %s", asJSON(member(replays[1], "benchmark")))
	}
}

func TestTheImprovementDutiesOfAProjectThatIsNotActive(t *testing.T) {
	t.Parallel()
	for _, status := range []string{"paused", "disconnected"} {
		// tests/dispatch-improvement-duties.test.ts > the factory improvement duties of scheduled dispatcher passes >
		// for a %s project > opens no scheduled period, and opens it at the first scheduled pass once the project is
		// active again
		t.Run("opens no scheduled period for a "+status+" project, and opens it once it is active again", func(t *testing.T) {
			w, c, project, actor := idWorld(t, "for a "+status+" project > opens no scheduled period")
			projectID := textAt(project, "id")
			if textAt(project, "status") != status {
				t.Fatalf("the seeded project is %s", textAt(project, "status"))
			}
			s := idSchedule(t, w, c)
			// Scheduled passes run a minute apart through the slot and well past it.
			s.passes(15)
			if w.clock.Now() <= idSlot+5*idMinute {
				t.Fatalf("the passes ended at %s", js.ISOString(float64(w.clock.Now())))
			}
			if periods := idPeriods(t, w, actor, projectID); len(periods) != 0 {
				t.Fatalf("a %s project's period opened: %s", status, asJSON(periods))
			}
			idChange(t, w, actor, projectID, "active")
			resumed := w.clock.Now()
			s.passes(1)
			periods := idPeriods(t, w, actor, projectID)
			if len(periods) != 1 {
				t.Fatalf("the periods are %s", asJSON(periods))
			}
			to, _ := periods[0].Number("to")
			created, _ := periods[0].Number("createdAt")
			if to != float64(idSlot) || created < float64(resumed) {
				t.Fatalf("the period is %s, resumed at %d", asJSON(periods[0]), resumed)
			}
		})

		// tests/dispatch-improvement-duties.test.ts > the factory improvement duties of scheduled dispatcher passes >
		// for a %s project > queues no replay of its comparison, and queues the next one at the first scheduled pass
		// once the project is active again
		t.Run("queues no replay for a "+status+" project, and queues the next one once it is active again", func(t *testing.T) {
			w, c, project, actor := idWorld(t, "for a "+status+" project > queues no replay of its comparison")
			projectID := textAt(project, "id")
			s, _, benchmarkID := idComparing(t, w, c)
			// The request work the comparison waited for ends once the project is no longer active.
			idChange(t, w, actor, projectID, status)
			for _, run := range idWaitingWork(w) {
				revision, _ := run.Number("revision")
				if _, err := w.services.Runs.Cancel(context.Background(), actor, projectID, textAt(run, "id"), revision); err != nil {
					t.Fatal(err)
				}
				s.conduct(textAt(run, "id"))
			}
			if waiting := idWaitingWork(w); len(waiting) != 0 {
				t.Fatalf("%d pieces of request work still wait", len(waiting))
			}
			s.passes(5)
			if replays := idReplays(w, benchmarkID); len(replays) != 0 {
				t.Fatalf("a %s project's comparison queued %v", status, idStatuses(replays))
			}
			idChange(t, w, actor, projectID, "active")
			s.passes(1)
			if statuses := idStatuses(idReplays(w, benchmarkID)); !slices.Equal(statuses, []string{"queued"}) {
				t.Fatalf("the replays are %v, want one queued", statuses)
			}
		})
	}
}
