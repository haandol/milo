package runshandler

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// candidateCalls are the calls the TypeScript tests made on the candidate results service, each with the records it
// started from and ended with, the project secrets, the tracker capabilities it read, and what it answered and
// audited: the recorded TypeScript behavior, testdata/typescript-candidate-results.json.gz.
var candidateCalls = sync.OnceValue(func() *jsjson.Object {
	file, err := os.Open("testdata/typescript-candidate-results.json.gz")
	if err != nil {
		panic(err)
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		panic(err)
	}
	raw, err := io.ReadAll(reader)
	if err != nil {
		panic(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
})

// candidateKinds are the kinds a recorded call reads or writes, in testdata/typescript-candidate-results.json.gz.
var candidateKinds = []string{"users", "memberships", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "operations", "reviews", "evolutions", "screens", "ticketReviews", "ticketStatuses",
	"eventConnections", "benchmarks", "factoryDefinitions", "factoryDrafts", "factoryLoopDefinitions", "evaluationCases"}

// recordText is a recorded record or snapshot by its index, as its JSON text.
func recordText(index any) string {
	return items(at(candidateCalls(), "records"))[int(index.(float64))].(string)
}

// recordedState is a recorded record set by kind, each record as its JSON text.
func recordedState(index any) map[string][]string {
	set := map[string][]string{}
	object := items(at(candidateCalls(), "states"))[int(index.(float64))].(*jsjson.Object)
	for _, kind := range object.Keys() {
		for _, item := range items(at(object, kind)) {
			set[kind] = append(set[kind], recordText(item))
		}
	}
	return set
}

// seedRecords writes every record of a set at its recorded revision, as its current revision.
func seedRecords(t *testing.T, db *apitest.Database, set map[string][]string) {
	t.Helper()
	state := storetest.State{}
	for kind, texts := range set {
		for _, body := range texts {
			value, err := jsjson.Parse(body)
			if err != nil {
				t.Fatal(err)
			}
			object := value.(*jsjson.Object)
			id, _ := object.String("id")
			projectID, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			state.Documents = append(state.Documents, storetest.Document{Kind: kind, ID: id, ProjectID: projectID, Revision: int64(revision), Body: body})
		}
	}
	db.Seed(state)
}

// trackerCapabilities answers what each tracker can do as the TypeScript connectors answered it; the service
// calls nothing else of the trackers.
type trackerCapabilities struct {
	platform.EventPort
	declared map[string]events.Capabilities
}

func (t *trackerCapabilities) Capabilities(provider string) events.Capabilities {
	return t.declared[provider]
}

func declaredCapabilities(t *testing.T, value any) map[string]events.Capabilities {
	t.Helper()
	declared := map[string]events.Capabilities{}
	object, _ := value.(*jsjson.Object)
	if object == nil {
		return declared
	}
	for _, provider := range object.Keys() {
		var flags struct {
			Creatable, Intake, Poll, Tickets, Reread bool
			WriteBack                                bool `json:"writeBack"`
			LabelProgress                            bool `json:"labelProgress"`
			TicketReviewSection                      bool `json:"ticketReviewSection"`
			TicketReviewLabel                        bool `json:"ticketReviewLabel"`
		}
		if err := json.Unmarshal(jsjson.MustStringify(at(object, provider)), &flags); err != nil {
			t.Fatal(err)
		}
		declared[provider] = events.Capabilities{Creatable: flags.Creatable, Intake: flags.Intake, Poll: flags.Poll,
			Tickets: flags.Tickets, Reread: flags.Reread, WriteBack: flags.WriteBack, LabelProgress: flags.LabelProgress,
			TicketReviewSection: flags.TicketReviewSection, TicketReviewLabel: flags.TicketReviewLabel}
	}
	return declared
}

// candidateReplay is a store of the test's own holding the records a recorded call started from and the
// project secrets, the candidate results over it with the recorded tracker capabilities, and a clock that stands
// at the call's time.
type candidateReplay struct {
	db      *apitest.Database
	store   *store.Store
	ctx     *platform.Context
	results *CandidateResults
}

// newCandidateReplay is the replay of a recorded call, with each record it started from changed by edit first
// (nil for none).
func newCandidateReplay(t *testing.T, item *jsjson.Object, edit func(kind string, record *jsjson.Object)) *candidateReplay {
	t.Helper()
	db := apitest.NewDatabase(t)
	set := recordedState(at(item, "before"))
	if edit != nil {
		for kind, texts := range set {
			for i, body := range texts {
				value, _ := jsjson.Parse(body)
				edit(kind, value.(*jsjson.Object))
				texts[i] = asJSON(value)
			}
		}
	}
	seedRecords(t, db, set)
	s := db.Store()
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, secret := range items(at(item, "secrets")) {
			var credential store.Credential
			if err := json.Unmarshal(jsjson.MustStringify(at(secret, "credential")), &credential); err != nil {
				return err
			}
			if err := s.SaveSecret(ctx, text(secret, "projectId"), text(secret, "id"), credential); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	r := &candidateReplay{db: db, store: s}
	r.ctx, r.results = replayServer(t, item, s)
	return r
}

// replayServer is a context over the state store with the recorded call's tracker capabilities and clock, and
// the candidate results over it, as a server process holds them.
func replayServer(t *testing.T, item *jsjson.Object, s platform.StateStore) (*platform.Context, *CandidateResults) {
	t.Helper()
	clock, _ := item.Number("now")
	c, err := platform.NewContext(platform.Dependencies{Store: s, DecisionBasis: requestshandler.RelevantDecisionBasis,
		Events: &trackerCapabilities{declared: declaredCapabilities(t, at(item, "capabilities"))},
		Now:    func() int64 { return int64(clock) }})
	if err != nil {
		t.Fatal(err)
	}
	return c, NewCandidateResults(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), reviewhandler.AcceptReview)
}

// call makes the recorded call on the Go service.
func (r *candidateReplay) call(t *testing.T, item *jsjson.Object) error {
	args := at(item, "args").(*jsjson.Object)
	id := text(args, "id")
	result, _ := at(args, "result").(*jsjson.Object)
	snapshot := func() rt.RuntimeSnapshot {
		var value rt.RuntimeSnapshot
		if err := json.Unmarshal([]byte(recordText(at(args, "snapshot"))), &value); err != nil {
			t.Fatal(err)
		}
		return value
	}
	switch text(item, "call") {
	case "accept":
		candidate, _ := at(args, "candidate").(*jsjson.Object)
		return r.results.Accept(t.Context(), id, candidate, result, snapshot(), at(args, "partial") == true)
	case "acceptPlan":
		return r.results.AcceptPlan(t.Context(), id, result)
	case "acceptEvaluation":
		return r.results.AcceptEvaluation(t.Context(), id, result, snapshot())
	}
	t.Fatalf("an unknown call %s", text(item, "call"))
	return nil
}

// records are the store's records by kind and id, each as its JSON text.
func (r *candidateReplay) records(t *testing.T) map[string]map[string]string {
	t.Helper()
	all := map[string]map[string]string{}
	for _, kind := range candidateKinds {
		raws, err := r.store.List(t.Context(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
		}
		for _, raw := range raws {
			value, _ := jsjson.ParseBytes(raw)
			if all[kind] == nil {
				all[kind] = map[string]string{}
			}
			all[kind][text(value, "id")] = string(raw)
		}
	}
	return all
}

// byKindAndID is a recorded record set by kind and id.
func byKindAndID(set map[string][]string) map[string]map[string]string {
	all := map[string]map[string]string{}
	for kind, texts := range set {
		for _, body := range texts {
			value, _ := jsjson.Parse(body)
			if all[kind] == nil {
				all[kind] = map[string]string{}
			}
			all[kind][text(value, "id")] = body
		}
	}
	return all
}

// createdIDs maps the ids the Go call gave the records it created to the ids the TypeScript call gave the same
// records, in id order: new baselines, ontologies and decisions get fresh UUIDs.
func createdIDs(before, goAfter, tsAfter map[string]map[string]string) map[string]string {
	mapped := map[string]string{}
	for kind := range goAfter {
		fresh := func(after map[string]map[string]string) []string {
			var ids []string
			for id := range after[kind] {
				if _, ok := before[kind][id]; !ok {
					ids = append(ids, id)
				}
			}
			sort.Strings(ids)
			return ids
		}
		goIDs, tsIDs := fresh(goAfter), fresh(tsAfter)
		for i := range min(len(goIDs), len(tsIDs)) {
			if goIDs[i] != tsIDs[i] {
				mapped[goIDs[i]] = tsIDs[i]
			}
		}
	}
	return mapped
}

func renamedText(text string, ids map[string]string) string {
	for from, to := range ids {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

// failureCode is a call's failure as the recording names it: the refusal of a malformed ticket review answer,
// a public failure's category, or thrown.
func failureCode(err error) any {
	if err == nil {
		return nil
	}
	var rejected *domain.ModelOutputRejected
	if errors.As(err, &rejected) {
		return "model_output_rejected"
	}
	if code := codeOf(err); code != "" {
		return string(code)
	}
	return "thrown"
}

// outsideContract reports whether a recorded call started from a record the canonical-record contract refuses (a
// partial fixture value a TypeScript test stored): the Go store's readers refuse it, so the call says nothing of
// the service.
func outsideContract(item *jsjson.Object) string {
	for kind, texts := range recordedState(at(item, "before")) {
		for _, body := range texts {
			if err := cstore.Validate(kind, []byte(body)); err != nil {
				return kind
			}
		}
	}
	return ""
}

// Every call the TypeScript tests made on the candidate results service — baseline, ontology, analysis, decision,
// review and change results, plans and evaluations, complete, partial and refused — is made again on the Go service
// from the same records, project secrets, tracker capabilities and clock: it answers the same failure, writes the
// same records byte for byte (new records' ids aside) and records the same audit entries. The test files are those
// testdata/typescript-candidate-results.json.gz records.
func TestCandidateResultsAsTypeScript(t *testing.T) {
	cases := items(at(candidateCalls(), "cases"))
	if len(cases) == 0 {
		t.Fatal("no recorded calls")
	}
	for i, value := range cases {
		item := value.(*jsjson.Object)
		t.Run(fmt.Sprintf("%s#%d %s", text(item, "test"), i, text(item, "call")), func(t *testing.T) {
			t.Parallel()
			if kind := outsideContract(item); kind != "" {
				t.Skipf("the TypeScript test stored a %s record outside the contract", kind)
			}
			r := newCandidateReplay(t, item, nil)
			err := r.call(t, item)
			if got, want := failureCode(err), at(item, "failure"); asJSON(got) != asJSON(want) {
				t.Fatalf("failure %v (%v), want %v", got, err, want)
			}
			compareCandidateRecords(t, r, item)
		})
	}
}

// keptStalledUsage is the records the TypeScript call left, with the contract change made since it was recorded
// (docs/adr/execution/change/0001-change.md, 2026-12-09): a plan or evaluation stopped for a stall that reported
// no usage leaves the run's recorded usage as it was, where the TypeScript service cleared it and so dropped
// every earlier phase's tokens.
func keptStalledUsage(item *jsjson.Object, before, after map[string]map[string]string) map[string]map[string]string {
	args, _ := at(item, "args").(*jsjson.Object)
	result, _ := at(args, "result").(*jsjson.Object)
	if call := text(item, "call"); (call != "acceptPlan" && call != "acceptEvaluation") || result == nil ||
		!jsjson.Truthy(member(result, "stalled")) || reportedUsage(member(result, "usage")) != nil {
		return after
	}
	id := text(args, "id")
	was, recorded := before["runs"][id], after["runs"][id]
	if was == "" || recorded == "" {
		return after
	}
	parsedEarlier, _ := jsjson.Parse(was)
	parsedWritten, _ := jsjson.Parse(recorded)
	earlier, _ := parsedEarlier.(*jsjson.Object)
	written, _ := parsedWritten.(*jsjson.Object)
	if written == nil || earlier == nil || member(written, "usage") != nil {
		return after
	}
	kept := map[string]map[string]string{}
	for kind, records := range after {
		kept[kind] = records
	}
	runs := map[string]string{}
	for runID, body := range after["runs"] {
		runs[runID] = body
	}
	runs[id] = asJSON(written.Set("usage", member(earlier, "usage")))
	kept["runs"] = runs
	return kept
}

// compareCandidateRecords compares the records and audit entries the Go call left with those the TypeScript
// call left.
func compareCandidateRecords(t *testing.T, r *candidateReplay, item *jsjson.Object) {
	t.Helper()
	before := byKindAndID(recordedState(at(item, "before")))
	goAfter := r.records(t)
	tsAfter := keptStalledUsage(item, before, byKindAndID(recordedState(at(item, "after"))))
	ids := createdIDs(before, goAfter, tsAfter)
	mapped := map[string]bool{}
	for _, id := range ids {
		mapped[id] = true
	}
	for _, kind := range candidateKinds {
		for id := range tsAfter[kind] {
			if _, ok := goAfter[kind][id]; !ok && !mapped[id] {
				t.Errorf("%s %s: written by TypeScript, not by Go", kind, id)
			}
		}
		var keys []string
		for id := range goAfter[kind] {
			keys = append(keys, id)
		}
		sort.Strings(keys)
		for _, id := range keys {
			want, ok := tsAfter[kind][renamedText(id, ids)]
			if !ok {
				t.Errorf("%s %s: written by Go, not by TypeScript:\n%s", kind, id, goAfter[kind][id])
				continue
			}
			if got := renamedText(goAfter[kind][id], ids); got != want {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got, want)
			}
		}
	}
	audits := items(at(item, "audits"))
	var order []string
	for _, audit := range audits {
		if id := text(audit, "projectId"); !slices.Contains(order, id) {
			order = append(order, id)
		}
	}
	for id := range goAfter["projects"] {
		if !slices.Contains(order, id) {
			order = append(order, id)
		}
	}
	var got []any
	for _, project := range order {
		entries, err := r.store.History(t.Context(), project, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			got = append(got, jsjson.Obj("projectId", project, "actorId", entry.ActorID, "action", entry.Action,
				"targetId", renamedText(entry.TargetID, ids), "at", entry.At))
		}
	}
	if asJSON(got) != asJSON(audits) && !(len(got) == 0 && len(audits) == 0) {
		t.Errorf("audits %s\nwant %s", asJSON(got), asJSON(audits))
	}
}

// The calls that failed changed nothing: every record the TypeScript call left is the one it started from, and
// so is every record the Go call left (TestCandidateResultsAsTypeScript compares them byte for byte).
func TestRefusedCandidatesChangeNothing(t *testing.T) {
	refused := 0
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		if at(item, "failure") == nil {
			continue
		}
		refused++
		before, after := recordedState(at(item, "before")), recordedState(at(item, "after"))
		if asJSON(jsonValue(before)) != asJSON(jsonValue(after)) || len(items(at(item, "audits"))) > 0 {
			t.Errorf("%s %s: the refused call changed records", text(item, "test"), text(item, "call"))
		}
	}
	if refused == 0 {
		t.Fatal("no refused calls recorded")
	}
}

// The runtime binds each observation to the digests of what the step received, produced and checked. The
// recorded calls predate those bindings, so they are added here: the run keeps them as its evidence.
func TestARunKeepsTheArtifactBindingsOfItsObservations(t *testing.T) {
	t.Parallel()
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		args, _ := at(item, "args").(*jsjson.Object)
		result, _ := at(args, "result").(*jsjson.Object)
		if text(item, "call") != "accept" || at(item, "failure") != nil || outsideContract(item) != "" || result == nil ||
			len(items(member(result, "workflowObservations"))) == 0 {
			continue
		}
		digest := strings.Repeat("d", 64)
		bind := func(ids any) []any {
			bound := []any{}
			for _, id := range items(ids) {
				bound = append(bound, jsjson.Obj("id", id, "digest", digest))
			}
			return bound
		}
		observations := []any{}
		for _, observation := range items(member(result, "workflowObservations")) {
			object := observation.(*jsjson.Object)
			observations = append(observations, object.Clone().Set("inputArtifacts", bind(member(object, "inputs"))).
				Set("outputArtifacts", bind(member(object, "outputs"))).Set("sourceDigest", digest))
		}
		bound := item.Clone().Set("args", args.Clone().Set("result", result.Clone().Set("workflowObservations", observations)))
		r := newCandidateReplay(t, bound, nil)
		if err := r.call(t, bound); err != nil {
			t.Fatalf("%s: %v", text(item, "test"), err)
		}
		stored, _ := jsjson.Parse(r.records(t)["runs"][text(args, "id")])
		run, _ := stored.(*jsjson.Object)
		if run == nil || asJSON(member(run, "workflowObservations")) != asJSON(observations) {
			t.Fatalf("%s: the run keeps %s", text(item, "test"), asJSON(member(run, "workflowObservations")))
		}
		return
	}
	t.Fatal("no recorded result with observations")
}
