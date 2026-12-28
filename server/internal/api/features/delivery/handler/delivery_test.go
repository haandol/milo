package deliveryhandler

import (
	"context"
	"encoding/json"
	"os"
	"slices"
	"strconv"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recorded is what the TypeScript delivery rules answered (the recorded TypeScript behavior,
// testdata/typescript-delivery.json).
var recorded = func() *jsjson.Object {
	raw, err := os.ReadFile("testdata/typescript-delivery.json")
	if err != nil {
		panic(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
}()

func at(value any, path ...string) any {
	for _, key := range path {
		value, _ = value.(*jsjson.Object).Get(key)
	}
	return value
}

func list(value any, path ...string) []any {
	items, _ := at(value, path...).([]any)
	return items
}

func text(value any, path ...string) string {
	s, _ := at(value, path...).(string)
	return s
}

func asJSON(value any) string {
	if stops, ok := value.([]PullWorkStop); ok {
		items := make([]any, len(stops))
		for i, stop := range stops {
			items[i] = string(stop)
		}
		value = items
	}
	return string(jsjson.MustStringify(value))
}

// as decodes a recorded JSON value into a contract value.
func as[T any](t *testing.T, value any) *T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

func errorCode(err error) string {
	if public, ok := err.(*domain.Error); ok {
		return string(public.Code)
	}
	return err.Error()
}

// seed stores every record of state at its recorded revision.
func seed(t *testing.T, s *store.Store, state *jsjson.Object, more ...[]any) {
	t.Helper()
	put := func(ctx context.Context, kind string, items []any) error {
		for _, item := range items {
			object := item.(*jsjson.Object)
			revision, _ := object.Number("revision")
			for expected := int64(0); expected < int64(revision); expected++ {
				if _, err := s.Put(ctx, store.Kind(kind), jsjson.MustStringify(object), expected); err != nil {
					return err
				}
			}
		}
		return nil
	}
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, kind := range state.Keys() {
			if err := put(ctx, kind, list(state, kind)); err != nil {
				return err
			}
		}
		for _, requests := range more {
			if err := put(ctx, "requests", requests); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
}

// recordedWaits answers WaitsForTicket as the TypeScript ticket rule answered for each request.
type recordedWaits map[string]bool

func (w recordedWaits) WaitsForTicket(_ context.Context, request *cstore.WorkRequest) (bool, error) {
	return w[request.ID], nil
}

// tests/pull-work-stops.test.ts, tests/ticket-rereview.test.ts: what Milo leaves to people on the pull request
// of a request that no longer stands behind its change, and the reason it shows.
func TestPullWorkStops(t *testing.T) {
	state := at(recorded, "state").(*jsjson.Object)
	for _, item := range list(recorded, "stops") {
		t.Run(text(item, "name"), func(t *testing.T) {
			s := apitest.NewDatabase(t).Store()
			seed(t, s, state, list(item, "requests"))
			raw, err := s.Require(t.Context(), "runs", text(item, "runId"))
			if err != nil {
				t.Fatal(err)
			}
			var run cstore.RunsClass
			if err := cstore.Decode("runs", raw, &run); err != nil {
				t.Fatal(err)
			}
			waits := recordedWaits{}
			for _, key := range at(item, "waits").(*jsjson.Object).Keys() {
				waits[key], _ = at(item, "waits", key).(bool)
			}
			for _, draft := range []bool{false, true} {
				stops, err := PullWorkStops(t.Context(), s, waits, &run, draft)
				if err != nil {
					t.Fatal(err)
				}
				want, reason := "stops", "reason"
				if draft {
					want, reason = "draftStops", "draftReason"
				}
				if asJSON(stops) != asJSON(at(item, want)) {
					t.Errorf("draft %v: stops %s, want %s", draft, asJSON(stops), asJSON(at(item, want)))
				}
				if PullWorkReason(stops) != text(item, reason) {
					t.Errorf("draft %v: reason %q, want %q", draft, PullWorkReason(stops), text(item, reason))
				}
			}
		})
	}
}

func TestPullWorkStopsOfAMissingRequestFails(t *testing.T) {
	s := apitest.NewDatabase(t).Store()
	missing := "missing-request"
	_, err := PullWorkStops(t.Context(), s, recordedWaits{}, &cstore.RunsClass{RequestID: &missing}, false)
	if err == nil || errorCode(err) != string(domain.NotFound) {
		t.Fatalf("got %v, want not_found", err)
	}
}

func TestPullWorkReason(t *testing.T) {
	for _, item := range list(recorded, "reasons") {
		var stops []PullWorkStop
		for _, stop := range list(item, "stops") {
			stops = append(stops, PullWorkStop(stop.(string)))
		}
		if got := PullWorkReason(stops); got != text(item, "reason") {
			t.Errorf("%v: %q, want %q", stops, got, text(item, "reason"))
		}
	}
}

func TestStoppedOrUnconfirmed(t *testing.T) {
	for _, item := range list(recorded, "unconfirmed") {
		run := as[cstore.RunsClass](t, item)
		if got := StoppedOrUnconfirmed(run); got != at(item, "result") {
			t.Errorf("%s: %v", asJSON(item), got)
		}
	}
}

func TestConstants(t *testing.T) {
	constants := at(recorded, "constants")
	for _, pair := range [][2]string{
		{HeldPullWork, text(constants, "held")},
		{ReviewingPullWork, text(constants, "reviewing")},
		{UnadmittedPullWork, text(constants, "unadmitted")},
		{ManualReview, text(constants, "manualReview")},
		{BootstrapReview, text(constants, "bootstrapReview")},
		{BootstrapTitle, text(constants, "bootstrapTitle")},
		{PersonsPullOpen, text(constants, "personsPullOpen")},
		{EndedPullOpen, text(constants, "endedPullOpen")},
		{AppliedRewritten.Action, text(constants, "applied", "rewritten", "action")},
		{AppliedRewritten.Reason, text(constants, "applied", "rewritten", "reason")},
		{AppliedUnidentified.Action, text(constants, "applied", "unidentified", "action")},
		{AppliedUnidentified.Reason, text(constants, "applied", "unidentified", "reason")},
		{LaterCommitNames[Integration], text(constants, "laterCommit", "integration")},
		{LaterCommitNames[ConflictResolution], text(constants, "laterCommit", "conflict_resolution")},
		{LaterCommitNames[CIRepair], text(constants, "laterCommit", "ci_repair")},
		{HeadKeyPrefix("pull-1", "head-1"), text(constants, "headKeyPrefix")},
	} {
		if pair[0] != pair[1] {
			t.Errorf("%q, want %q", pair[0], pair[1])
		}
	}
}

// tests/workflow.test.ts, tests/bootstrap-change.test.ts: the description puts the fixed decision revisions
// and check evidence before the request text, and a bootstrap change says it is one. Milo ships no screen of its
// own, so the line of the screen evidence names the run where the recorded one names a console.
func TestPublicationBodyAndTitle(t *testing.T) {
	for _, item := range list(recorded, "bodies") {
		t.Run(text(item, "name"), func(t *testing.T) {
			run := as[cstore.RunsClass](t, at(item, "run"))
			request := PublicationRequest{ID: text(item, "request", "id"), Title: text(item, "request", "title"), Body: text(item, "request", "body")}
			if got := PublicationTitle(request.Title, run); got != text(item, "title") {
				t.Errorf("title %q, want %q", got, text(item, "title"))
			}
			for _, body := range list(item, "bodies") {
				var later *LaterCommit
				if object, ok := at(body, "later").(*jsjson.Object); ok {
					later = &LaterCommit{Kind: LaterCommitKind(text(object, "kind")), Label: text(object, "label"), TargetSHA: text(object, "targetSha")}
					if head, ok := at(object, "evidenceHead").(string); ok {
						later.EvidenceHead = &head
					}
					if round, ok := at(object, "round").(*jsjson.Object); ok {
						later.Round = as[cstore.RunsClass](t, round)
					}
				}
				want := strings.Replace(text(body, "body"), "Milo 콘솔의 실행 "+run.ID+" 상세에서 확인", "Milo 실행 "+run.ID+"에서 확인", 1)
				if got := PublicationBody(request, run, later); got != want {
					t.Errorf("later %s:\n%s\nwant\n%s", asJSON(at(body, "later")), got, want)
				}
			}
		})
	}
}

func TestWithTemplateError(t *testing.T) {
	for _, item := range list(recorded, "templateErrors") {
		run := &cstore.RunsClass{}
		if value, ok := at(item, "templateError").(string); ok {
			run.TemplateError = cstore.Of(value)
		}
		var reason *string
		if value, ok := at(item, "reason").(string); ok {
			reason = &value
		}
		got := WithTemplateError(run, reason)
		if asJSON(orNil(got)) != asJSON(at(item, "result")) {
			t.Errorf("%s: %v", asJSON(item), asJSON(orNil(got)))
		}
	}
}

func orNil(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// TestImprovementBody replays the recorded bodies. Since every point shows its enforcement and the body counts
// the points only guidance enforces, each recorded point line gains its
// enforcement, which a point recorded without a kind or a registered check reads as guidance, and the count
// follows the points; every other line is as recorded.
func TestImprovementBody(t *testing.T) {
	for _, item := range list(recorded, "improvements") {
		run := as[cstore.RunsClass](t, at(item, "run"))
		want := text(item, "body")
		for _, point := range run.Improvement.Points {
			line := "- " + point.ID + " (" + string(point.Cause) + "): 근거 요청 " + strings.Join(point.RequestIDS, ", ")
			want = strings.Replace(want, line+"\n", line+" · 강제 방식: 지침 문장\n", 1)
		}
		want = strings.Replace(want, "\n\n바뀐 파일:", "\n지침 문장만으로 고친 개선점: "+strconv.Itoa(len(run.Improvement.Points))+"개\n\n바뀐 파일:", 1)
		if got := ImprovementBody(run); got != want {
			t.Errorf("%s\nwant\n%s", got, want)
		}
	}
}

func TestImprovementBodyShowsEachPointsEnforcementAndCountsGuidanceOnly(t *testing.T) {
	check := "lint가 아키텍처 규칙을 확인합니다."
	registered, harness, guidance := cstore.Registered, cstore.HarnessCheck, cstore.Guidance
	run := &cstore.RunsClass{Improvement: &cstore.RunImprovement{Points: []cstore.ImprovementPoint{
		{ID: "p-1", Cause: cstore.InstructionIgnored, RequestIDS: []string{"r-1", "r-2"}, Enforcement: &registered},
		{ID: "p-2", Cause: cstore.WorkflowInefficient, RequestIDS: []string{"r-3"}, Enforcement: &harness},
		{ID: "p-3", Cause: cstore.EnvironmentGap, RequestIDS: []string{"r-4"}, Enforcement: &guidance},
		// Recorded before points had a kind: its proposal plans a registered check.
		{ID: "p-4", Cause: cstore.InstructionIgnored, RequestIDS: []string{"r-5"},
			Proposal: cstore.ImprovementPointProposal{RegisteredCheck: &check}},
	}}}
	body := ImprovementBody(run)
	for _, line := range []string{
		"- p-1 (instruction_ignored): 근거 요청 r-1, r-2 · 강제 방식: 등록 검사",
		"- p-2 (workflow_inefficient): 근거 요청 r-3 · 강제 방식: 하네스 검사",
		"- p-3 (environment_gap): 근거 요청 r-4 · 강제 방식: 지침 문장",
		"- p-4 (instruction_ignored): 근거 요청 r-5 · 강제 방식: 등록 검사",
		"지침 문장만으로 고친 개선점: 1개",
	} {
		if !strings.Contains(body, line+"\n") {
			t.Errorf("the body lacks %q:\n%s", line, body)
		}
	}
}

func operations(t *testing.T) map[string]*cstore.Operation {
	byID := map[string]*cstore.Operation{}
	for _, item := range list(recorded, "operations") {
		operation := as[cstore.Operation](t, item)
		byID[operation.ID] = operation
	}
	return byID
}

// The settlement and read-back rules: a commit whose outcome is unclear is read again until an invocation that
// could still send it has surely ended; an administrator's settlement is its outcome.
func TestUnsettledCommitAndStoppedWrite(t *testing.T) {
	now, _ := recorded.Number("now")
	byID := operations(t)
	pulls := map[string]*cstore.PullsClass{"no pull": nil}
	for _, item := range list(recorded, "pulls") {
		pulls[text(item, "name")] = as[cstore.PullsClass](t, at(item, "pull"))
	}
	for _, item := range list(recorded, "commits") {
		operation, pull := byID[text(item, "operation")], pulls[text(item, "pull")]
		if got := UnsettledCommit(operation, pull, now); got != at(item, "unsettled") {
			t.Errorf("%s with %s: %v", operation.ID, text(item, "pull"), got)
		}
	}
	for _, item := range list(recorded, "stopped") {
		if got := StoppedWrite(byID[text(item, "operation")], now); got != at(item, "stopped") {
			t.Errorf("%s: %v", text(item, "operation"), got)
		}
	}
	for _, item := range list(recorded, "heads") {
		pull := pulls[text(item, "name")]
		if got := RecordedHeads(pull); asJSON(got) != asJSON(at(item, "heads")) {
			t.Errorf("%s: %v", text(item, "name"), got)
		}
	}
}

func TestUnsettledWrites(t *testing.T) {
	var all []*cstore.Operation
	for _, item := range list(recorded, "operations") {
		all = append(all, as[cstore.Operation](t, item))
	}
	if got := asJSON(UnsettledWrites(all)); got != asJSON(at(recorded, "unsettled")) {
		t.Errorf("%s\nwant\n%s", got, asJSON(at(recorded, "unsettled")))
	}
	if got := asJSON(UnsettledWrites(nil)); got != "[]" {
		t.Errorf("none: %s", got)
	}
}

// The merges an administrator may settle are those still sent or unknown, shown as the commit writes are.
func TestUnsettledMerges(t *testing.T) {
	var all []*cstore.Operation
	for _, item := range list(recorded, "operations") {
		all = append(all, as[cstore.Operation](t, item))
	}
	var want []any
	for _, operation := range all {
		if operation.Kind == cstore.Merge && (operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown) {
			want = append(want, jsjson.Obj("id", operation.ID, "kind", "merge", "targetId", operation.TargetID,
				"state", string(operation.State), "revision", operation.Revision, "updatedAt", operation.UpdatedAt))
		}
	}
	if len(want) != 2 {
		t.Fatalf("the operations hold %d unclear merges, want a sent and an unknown one", len(want))
	}
	got := UnsettledMerges(all)
	if len(got) != len(want) {
		t.Fatalf("UnsettledMerges = %s", asJSON(got))
	}
	for i := range want {
		if asJSON(got[i]) != asJSON(want[i]) {
			t.Errorf("UnsettledMerges[%d] = %s, want %s", i, asJSON(got[i]), asJSON(want[i]))
		}
	}
	if got := asJSON(UnsettledMerges(nil)); got != "[]" {
		t.Errorf("none: %s", got)
	}
}

// What a read records of a pull request: a judgment, its basis and passed checks belong to one head and target,
// and an ended pull request keeps no reason Milo waited.
func TestObservedPull(t *testing.T) {
	for _, item := range list(recorded, "observed") {
		current := at(item, "current").(*jsjson.Object)
		before := asJSON(current)
		got := ObservedPull(current, at(item, "remote").(*jsjson.Object))
		if asJSON(got) != asJSON(at(item, "observed")) {
			t.Errorf("%s:\n%s\nwant\n%s", text(item, "name"), asJSON(got), asJSON(at(item, "observed")))
		}
		if asJSON(current) != before {
			t.Errorf("%s: the current record changed", text(item, "name"))
		}
	}
	for _, item := range list(recorded, "ended") {
		got := EndedMerge(cstore.RemotePullState(text(item, "remote", "state")))
		var value any
		if got != nil {
			value = got
		}
		if asJSON(value) != asJSON(at(item, "merge")) {
			t.Errorf("%s: %s", text(item, "remote", "state"), asJSON(value))
		}
	}
}

// The changes that turn the target tip into the repaired head.
func TestRepairedFromTip(t *testing.T) {
	for _, item := range list(recorded, "repairs") {
		t.Run(text(item, "name"), func(t *testing.T) {
			tip := as[runtime.RuntimeSnapshot](t, at(item, "tip"))
			head := as[runtime.RuntimeSnapshot](t, at(item, "head"))
			repair := *as[[]cstore.FileChange](t, at(item, "repair"))
			got, err := RepairedFromTip(*tip, *head, repair)
			if failure, ok := at(item, "failure").(string); ok {
				if err == nil || errorCode(err) != failure {
					t.Fatalf("got %v, want %s", err, failure)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			want := *as[[]cstore.FileChange](t, at(item, "changes"))
			if !slices.EqualFunc(got, want, func(a, b cstore.FileChange) bool {
				data, _ := json.Marshal(a)
				other, _ := json.Marshal(b)
				return string(data) == string(other)
			}) {
				gotJSON, _ := json.Marshal(got)
				wantJSON, _ := json.Marshal(want)
				t.Errorf("%s\nwant\n%s", gotJSON, wantJSON)
			}
		})
	}
}
