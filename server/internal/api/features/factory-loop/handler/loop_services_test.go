package factoryloophandler_test

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"

	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// hookCall is one call a recorded call made on the runs or delivery service, as the recorder kept it: its
// arguments, its answer or failure, and the records and audit entries it wrote.
type hookCall struct {
	Hook    string          `json:"hook"`
	Args    json.RawMessage `json:"args"`
	Answer  json.RawMessage `json:"answer"`
	Failure *string         `json:"failure"`
	Writes  []struct {
		Kind   string `json:"kind"`
		Record int    `json:"record"`
	} `json:"writes"`
	Audits []struct {
		ProjectID string  `json:"projectId"`
		ActorID   string  `json:"actorId"`
		Action    string  `json:"action"`
		TargetID  string  `json:"targetId"`
		At        float64 `json:"at"`
	} `json:"audits"`
}

// loopFixture is testdata/typescript-factory-loop-evolutions.json.gz (the recorded TypeScript behavior) with its
// interned parts expanded: the replay fixture and, by case, the hook calls it made.
type loopFixture struct {
	*replaytest.Fixture
	hooks map[string][][]hookCall
	uuids map[string][][]string
	taken map[string]int
	mu    sync.Mutex
}

var (
	loopOnce    sync.Once
	loopLoaded  *loopFixture
	loopErr     error
	placeholder = regexp.MustCompile(`"\\u0000(\d+)"`)
)

func caseKey(c replaytest.Case) string {
	return fmt.Sprintf("%s\x00%s\x00%v\x00%d\x00%s", c.Test, c.Call, c.Now, c.Before, c.Args)
}

func readLoopFixture() (*loopFixture, error) {
	file, err := os.Open("testdata/typescript-factory-loop-evolutions.json.gz")
	if err != nil {
		return nil, err
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		return nil, err
	}
	data, err := io.ReadAll(reader)
	if err != nil {
		return nil, err
	}
	var raw struct {
		Values  []string           `json:"values"`
		Records []string           `json:"records"`
		States  []map[string][]int `json:"states"`
		Cases   []json.RawMessage  `json:"cases"`
	}
	if err := json.Unmarshal(data, &raw); err != nil {
		return nil, err
	}
	expanded := make([]*string, len(raw.Values))
	var expand func(text string) string
	expand = func(text string) string {
		return placeholder.ReplaceAllStringFunc(text, func(match string) string {
			index, _ := strconv.Atoi(placeholder.FindStringSubmatch(match)[1])
			if expanded[index] == nil {
				value := expand(raw.Values[index])
				expanded[index] = &value
			}
			return *expanded[index]
		})
	}
	f := &loopFixture{Fixture: &replaytest.Fixture{States: raw.States}, hooks: map[string][][]hookCall{}, uuids: map[string][][]string{}, taken: map[string]int{}}
	for _, record := range raw.Records {
		text, err := withPointEnforcement(expand(record))
		if err != nil {
			return nil, err
		}
		f.Records = append(f.Records, text)
	}
	for _, item := range raw.Cases {
		expandedCase, err := withPointEnforcement(expand(string(item)))
		if err != nil {
			return nil, err
		}
		text := []byte(expandedCase)
		var c replaytest.Case
		var extra struct {
			HookCalls []hookCall `json:"hookCalls"`
			UUIDs     []string   `json:"uuids"`
		}
		if err := json.Unmarshal(text, &c); err != nil {
			return nil, err
		}
		if err := json.Unmarshal(text, &extra); err != nil {
			return nil, err
		}
		f.Cases = append(f.Cases, c)
		f.hooks[caseKey(c)] = append(f.hooks[caseKey(c)], extra.HookCalls)
		f.uuids[caseKey(c)] = append(f.uuids[caseKey(c)], extra.UUIDs)
	}
	return f, nil
}

// enforcementWords are the words an improvement request's scenario shows for each enforcement kind.
var enforcementWords = map[string]string{"registered": "등록 검사", "harness_check": "하네스 검사", "guidance": "지침 문장"}

// withRequestEnforcement is a batch run's subtree with the improvement request it states showing each point's
// enforcement: the point's line of the request body gains it, and so does the criterion of the point's scenario.
func withRequestEnforcement(value any, kinds map[string]string) {
	switch node := value.(type) {
	case []any:
		for _, item := range node {
			withRequestEnforcement(item, kinds)
		}
	case *jsjson.Object:
		for _, key := range node.Keys() {
			child, _ := node.Get(key)
			if text, ok := child.(string); ok && strings.HasPrefix(text, "The recurring causes to fix, one improvement point each.") {
				lines := strings.Split(text, "\n")
				for i, line := range lines {
					parsed, err := jsjson.Parse(line)
					point, ok := parsed.(*jsjson.Object)
					if err != nil || !ok {
						continue
					}
					if id, _ := point.String("id"); kinds[id] != "" {
						lines[i] = string(jsjson.MustStringify(point.Set("enforcement", kinds[id])))
					}
				}
				node.Set(key, strings.Join(lines, "\n"))
				continue
			}
			if text, ok := child.(string); ok && key == "criterion" && strings.HasPrefix(text, "실패 원인 ") {
				if id, _ := node.String("id"); kinds[id] != "" {
					node.Set(key, text+" · 강제 방식: "+enforcementWords[kinds[id]])
				}
				continue
			}
			withRequestEnforcement(child, kinds)
		}
	}
}

// withPointEnforcement is a recorded text whose improvement points each carry the enforcement their proposal
// plans, as the improvement request they make states it. Contract change (projects/evolution, 2026-12-09): every
// improvement point records how it is enforced, which a batch's point takes from its proposal when the batch
// starts (a registered check when the proposal describes one, guidance otherwise), and its request's body and
// scenario show it; the recorded TypeScript points predate it. Nothing else changes.
func withPointEnforcement(text string) (string, error) {
	if !strings.Contains(text, `"points"`) {
		return text, nil
	}
	value, err := jsjson.Parse(text)
	if err != nil {
		return "", err
	}
	var walk func(value any)
	walk = func(value any) {
		switch node := value.(type) {
		case []any:
			for _, item := range node {
				walk(item)
			}
		case *jsjson.Object:
			if improvement, ok := node.Object("improvement"); ok {
				points, _ := improvement.Get("points")
				list, _ := points.([]any)
				kinds := map[string]string{}
				for _, item := range list {
					point, ok := item.(*jsjson.Object)
					if _, has := point.Get("enforcement"); !ok || has {
						continue
					}
					kind := "guidance"
					if proposal, ok := point.Object("proposal"); ok {
						if check, ok := proposal.String("registeredCheck"); ok && jsjson.Trim(check) != "" {
							kind = "registered"
						}
					}
					point.Set("enforcement", kind)
					id, _ := point.String("id")
					kinds[id] = kind
				}
				if len(kinds) > 0 {
					withRequestEnforcement(node, kinds)
				}
			}
			for _, key := range node.Keys() {
				child, _ := node.Get(key)
				walk(child)
			}
		}
	}
	walk(value)
	return string(jsjson.MustStringify(value)), nil
}

func loopFixtureOf(t *testing.T) *loopFixture {
	loopOnce.Do(func() { loopLoaded, loopErr = readLoopFixture() })
	if loopErr != nil {
		t.Fatal(loopErr)
	}
	return loopLoaded
}

// hooksOf are the hook calls the recorded call made, in order, and the UUIDs its own code made.
func (f *loopFixture) hooksOf(c replaytest.Case) ([]hookCall, []string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	key := caseKey(c)
	calls := f.hooks[key]
	index := f.taken[key] % len(calls)
	f.taken[key]++
	return calls[index], slices.Clone(f.uuids[key][index])
}

// hooks answers the runs and delivery calls a replayed call makes as the recorded hooks answered them, and writes
// what each wrote, in the recorded order.
type hooks struct {
	t     *testing.T
	f     *loopFixture
	w     *replaytest.World
	calls []hookCall
	next  int
	errs  []string
}

func (h *hooks) take(name string, args *jsjson.Object) (*hookCall, error) {
	if h.next >= len(h.calls) {
		h.errs = append(h.errs, "an extra "+name+" call")
		return nil, errors.New("an unexpected hook call")
	}
	call := &h.calls[h.next]
	h.next++
	if call.Hook != name {
		h.errs = append(h.errs, fmt.Sprintf("hook %d: %s, TypeScript called %s", h.next, name, call.Hook))
		return nil, errors.New("an unexpected hook call")
	}
	if got, want := string(jsjson.MustStringify(args)), string(jsjson.MustStringify(replaytest.Value(h.t, call.Args))); got != want {
		h.errs = append(h.errs, fmt.Sprintf("hook %d %s:\n got %s\nwant %s", h.next, name, got, want))
	}
	return call, nil
}

// apply writes what the hook wrote, each record at its recorded revision, and its audit entries, and fails as it
// failed.
func (h *hooks) apply(ctx context.Context, call *hookCall) error {
	s := h.w.Store
	err := s.Atomic(ctx, func(ctx context.Context) error {
		for _, write := range call.Writes {
			text := h.f.Records[write.Record]
			object := replaytest.Object(h.t, []byte(text))
			id, _ := object.String("id")
			revision, _ := object.Number("revision")
			for {
				current, err := s.Get(ctx, store.Kind(write.Kind), id)
				if err != nil {
					return err
				}
				at := 0.0
				if current != nil {
					at, _ = replaytest.Object(h.t, current).Number("revision")
				}
				if at >= revision {
					break
				}
				if _, err := s.Put(ctx, store.Kind(write.Kind), json.RawMessage(text), int64(at)); err != nil {
					return err
				}
			}
		}
		for _, audit := range call.Audits {
			if err := s.Audit(ctx, audit.ProjectID, audit.ActorID, audit.Action, audit.TargetID, int64(audit.At)); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return err
	}
	if call.Failure != nil {
		if *call.Failure == "thrown" {
			return errors.New("the hook failed")
		}
		return domain.NewError(domain.Code(*call.Failure))
	}
	return nil
}

func (h *hooks) Enqueue(ctx context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind, requestID *string,
	review factoryloophandler.ReviewWork) (json.RawMessage, error) {
	var request any
	if requestID != nil {
		request = *requestID
	}
	call, err := h.take("runs.enqueue", jsjson.Obj("actor", actor.ID, "projectId", projectID, "kind", string(kind), "requestId", request,
		"options", jsjson.Obj("reviewId", review.ReviewID, "reviewRevision", review.ReviewRevision)))
	if err != nil {
		return nil, err
	}
	if err := h.apply(ctx, call); err != nil {
		return nil, err
	}
	return call.Answer, nil
}

func (h *hooks) Cancel(ctx context.Context, actor *cstore.User, projectID, runID string, revision float64) (json.RawMessage, error) {
	call, err := h.take("runs.cancel", jsjson.Obj("actor", actor.ID, "projectId", projectID, "id", runID, "revision", revision))
	if err != nil {
		return nil, err
	}
	if err := h.apply(ctx, call); err != nil {
		return nil, err
	}
	return call.Answer, nil
}

func (h *hooks) PublishImprovement(ctx context.Context, actor *cstore.User, projectID, runID string) error {
	call, err := h.take("delivery.publishImprovement", jsjson.Obj("actor", actor.ID, "projectId", projectID, "runId", runID))
	if err != nil {
		return err
	}
	return h.apply(ctx, call)
}

func (h *hooks) EndsWithBatch(ctx context.Context, receipt *cstore.Operation) (bool, error) {
	raw, err := h.w.Store.Require(ctx, "operations", receipt.ID)
	if err != nil {
		return false, err
	}
	call, err := h.take("delivery.endsWithBatch", jsjson.Obj("receipt", replaytest.Value(h.t, raw)))
	if err != nil {
		return false, err
	}
	if err := h.apply(ctx, call); err != nil {
		return false, err
	}
	var ends bool
	if err := json.Unmarshal(call.Answer, &ends); err != nil {
		return false, err
	}
	return ends, nil
}

// loopServices are the factory loop services of a context, with the real review, approval and request rules
// and the given runs and delivery services, composed as the server composes them.
type loopServices struct {
	evolutions   *factoryloophandler.Evolutions
	improvements *factoryloophandler.Improvements
	periods      *factoryloophandler.PatternPeriods
}

func composed(c *platform.Context, runs factoryloophandler.Runs, delivery factoryloophandler.ImprovementDelivery,
	newID func() (string, error)) loopServices {
	approvals := projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c})
	benchmarks := factoryloophandler.NewBenchmarks(c)
	evolutions := factoryloophandler.NewEvolutions(c, factoryloophandler.EvolutionPorts{
		Runs:       runs,
		Benchmarks: benchmarks,
		Review: factoryloophandler.ReviewRules{EvidenceDigest: reviewhandler.ReviewEvidenceDigest, ExactTarget: reviewhandler.ExactTarget,
			ReviewOwner: reviewhandler.ReviewOwner, AssertReviewAdmission: reviewhandler.AssertReviewAdmission},
		Approvals: approvals,
		NewID:     newID,
		MeaningReconfirmation: func(ctx context.Context, projectID, actorID string) error {
			_, err := requestshandler.RequireMeaningReconfirmation(ctx, c, ticketshandler.Reviews{Ctx: c}, approvals, projectID, actorID, nil)
			return err
		},
	})
	improvements := factoryloophandler.NewImprovements(c, evolutions, benchmarks, delivery, runs)
	benchmarks.OnFinished = func(ctx context.Context, benchmark *cstore.Benchmark) error {
		return improvements.Compared(ctx, benchmark, false)
	}
	return loopServices{evolutions: evolutions, improvements: improvements, periods: factoryloophandler.NewPatternPeriods(c, evolutions, improvements)}
}

func withDecisionBasis(dependencies *platform.Dependencies) {
	dependencies.DecisionBasis = requestshandler.RelevantDecisionBasis
}

func rawAnswer(t *testing.T, raw json.RawMessage, err error) (any, error) {
	if err != nil || raw == nil {
		return nil, err
	}
	return replaytest.Value(t, raw), nil
}

func rawList(t *testing.T, raws []json.RawMessage, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return replaytest.Raw(t, raws...), nil
}

func decode[T any](t *testing.T, kind string, value any) *T {
	t.Helper()
	var out T
	if err := cstore.Decode(kind, jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

// kindsBeyondReplay are the kinds the recorder lists that the replay harness does not compare itself.
var kindsBeyondReplay = []string{"patternPeriods", "factoryDrafts", "ticketStatuses", "ticketReviews", "screens", "eventConnections"}

// expectOtherKinds compares the records of the kinds the replay harness leaves out with those the TypeScript
// call left; their ids are fixed by their content, so no id is mapped.
func expectOtherKinds(t *testing.T, f *loopFixture, c replaytest.Case, w *replaytest.World) {
	t.Helper()
	want := replaytest.StateRecords(t, f.Fixture, c.After)
	for _, kind := range kindsBeyondReplay {
		raws, err := w.Store.List(t.Context(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
		}
		got := map[string]string{}
		for _, raw := range raws {
			id, text := replaytest.RecordText(t, raw)
			got[id] = text
		}
		for id, text := range want[kind] {
			if got[id] != text {
				t.Errorf("%s %s:\n got %s\nwant %s", kind, id, got[id], text)
			}
		}
		for id := range got {
			if _, ok := want[kind][id]; !ok {
				t.Errorf("%s %s was written, TypeScript wrote no such record", kind, id)
			}
		}
	}
}

// callLoop makes one recorded call on the Go services.
func callLoop(f *loopFixture) func(t *testing.T, c replaytest.Case, w *replaytest.World) (any, error) {
	return func(t *testing.T, c replaytest.Case, w *replaytest.World) (any, error) {
		calls, uuids := f.hooksOf(c)
		h := &hooks{t: t, f: f, w: w, calls: calls}
		services := composed(w.Ctx, h, h, func() (string, error) {
			if len(uuids) == 0 {
				return platform.RandomUUID()
			}
			id := uuids[0]
			uuids = uuids[1:]
			return id, nil
		})
		result, err := callOne(t, c, services)
		if len(h.errs) > 0 {
			t.Errorf("hook calls:\n%v", h.errs)
		}
		if h.next != len(h.calls) {
			t.Errorf("hook calls: %d made, TypeScript made %d", h.next, len(h.calls))
		}
		expectOtherKinds(t, f, c, w)
		return result, err
	}
}

func callOne(t *testing.T, c replaytest.Case, s loopServices) (any, error) {
	ctx := t.Context()
	args := replaytest.Object(t, c.Args)
	str := func(key string) string { value, _ := args.String(key); return value }
	num := func(key string) float64 { value, _ := args.Number(key); return value }
	get := func(key string) any { value, _ := args.Get(key); return value }
	actor := func() *cstore.User {
		if args.Has("admin") {
			return replaytest.Actor(t, get("admin"))
		}
		return replaytest.Actor(t, get("actor"))
	}
	answer := func(raw json.RawMessage, err error) (any, error) { return rawAnswer(t, raw, err) }
	list := func(raws []json.RawMessage, err error) (any, error) { return rawList(t, raws, err) }
	switch c.Call {
	case "patterns":
		groups, err := s.evolutions.Patterns(ctx, actor(), str("projectId"))
		if err != nil {
			return nil, err
		}
		out := []any{}
		for _, group := range groups {
			out = append(out, group.Object())
		}
		return out, nil
	case "patternFindings":
		set, err := s.evolutions.PatternFindings(ctx, actor(), str("projectId"))
		if err != nil {
			return nil, err
		}
		return set.Object(), nil
	case "startPattern":
		return answer(s.evolutions.StartPattern(ctx, actor(), str("projectId"), get("raw")))
	case "requestReview":
		return answer(s.evolutions.RequestReview(ctx, actor(), str("projectId"), str("id"), num("revision")))
	case "generate":
		return answer(s.evolutions.Generate(ctx, actor(), str("projectId"), str("id"), get("raw")))
	case "prepare":
		return answer(s.evolutions.Prepare(ctx, actor(), str("projectId"), str("id"), get("raw")))
	case "prepareBatch":
		return answer(s.evolutions.PrepareBatch(ctx, actor(), str("projectId"), str("id"), get("raw")))
	case "confirm":
		return answer(s.evolutions.Confirm(ctx, actor(), str("projectId"), str("id"), get("raw")))
	case "reject":
		return answer(s.evolutions.Reject(ctx, actor(), str("projectId"), str("id"), num("revision")))
	case "activate":
		return answer(s.evolutions.Activate(ctx, actor(), str("projectId"), str("id"), get("raw")))
	case "rework":
		return answer(s.evolutions.Rework(ctx, actor(), str("projectId"), str("id"), get("raw")))
	case "actions":
		actions, err := s.improvements.Actions(ctx, actor(), str("projectId"), str("runId"))
		if err != nil {
			return nil, err
		}
		return actions.Object(), nil
	case "recompare":
		return answer(s.improvements.Recompare(ctx, actor(), str("projectId"), str("runId"), get("raw")))
	case "end":
		return answer(s.improvements.End(ctx, actor(), str("projectId"), str("runId"), get("raw")))
	case "evaluate":
		return nil, s.improvements.Evaluate(ctx, str("runId"))
	case "compared":
		again, _ := get("again").(bool)
		return nil, s.improvements.Compared(ctx, decode[cstore.Benchmark](t, "benchmarks", get("benchmark")), again)
	case "presented":
		return nil, s.improvements.Presented(ctx, str("runId"))
	case "startPending":
		return answer(s.improvements.StartPending(ctx, str("projectId")))
	case "due":
		if at, ok := args.Number("checkedAt"); ok {
			s.periods.CheckedAt = at
		}
		return nil, s.periods.Due(ctx)
	case "list":
		return list(s.periods.List(ctx, actor(), str("projectId")))
	case "start":
		return answer(s.periods.Start(ctx, actor(), str("projectId"), get("raw")))
	}
	t.Fatalf("unknown call %s", c.Call)
	return nil, nil
}

// Every call the TypeScript tests made on the evolutions, the improvement requests and the pattern periods (as
// testdata/typescript-factory-loop-evolutions.json.gz records them) answers, writes and audits on the Go services
// exactly what it did on the TypeScript ones, failures included, with the source provider answering as it did and
// the runs and delivery services answering and writing as they did.
func TestFactoryLoopEvolutionsAsTypeScript(t *testing.T) {
	f := loopFixtureOf(t)
	replaytest.Replay(t, f.Fixture, nil, callLoop(f), withDecisionBasis)
}
