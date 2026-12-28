package requestshandler

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// fixture is testdata/typescript-requests.json: what the TypeScript request services answered and wrote for records
// the TypeScript fixture application made: the recorded TypeScript behavior.
type fixture struct {
	Now    int64                        `json:"now"`
	States []map[string]json.RawMessage `json:"states"`
	Cases  []fixtureCase                `json:"cases"`
}

type fixtureCase struct {
	Name      string          `json:"name"`
	Call      string          `json:"call"`
	Args      json.RawMessage `json:"args"`
	BranchSHA string          `json:"branchSha"`
	Secrets   []struct {
		ProjectID  string           `json:"projectId"`
		ID         string           `json:"id"`
		Credential store.Credential `json:"credential"`
	} `json:"secrets"`
	Before  int             `json:"before"`
	Result  json.RawMessage `json:"result"`
	Failure *string         `json:"failure"`
	After   *int            `json:"after"`
	Audits  []struct {
		ProjectID string `json:"projectId"`
		ActorID   string `json:"actorId"`
		Action    string `json:"action"`
		TargetID  string `json:"targetId"`
		At        int64  `json:"at"`
	} `json:"audits"`
}

var loaded = sync.OnceValues(func() (*fixture, error) {
	data, err := os.ReadFile("testdata/typescript-requests.json")
	if err != nil {
		return nil, err
	}
	var f fixture
	return &f, json.Unmarshal(data, &f)
})

func load(t *testing.T) *fixture {
	t.Helper()
	f, err := loaded()
	if err != nil {
		t.Fatal(err)
	}
	return f
}

// parse reads JSON as a JavaScript value.
func parse(t *testing.T, raw []byte) any {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value
}

func object(t *testing.T, raw []byte) *jsjson.Object {
	t.Helper()
	value, _ := parse(t, raw).(*jsjson.Object)
	return value
}

// stored reads a record value of the fixture as the store would keep it.
func stored[T any](t *testing.T, kind string, raw json.RawMessage) Stored[T] {
	t.Helper()
	record, err := parseRecord[T](store.Kind(kind), jsjson.MustStringify(parse(t, raw)))
	if err != nil {
		t.Fatalf("%s record: %v", kind, err)
	}
	return record
}

// fixtureSource answers a probe as the TypeScript fixture's source does, with the case's branch version.
type fixtureSource struct {
	sourceport.Port
	branch string
}

func (s fixtureSource) Probe(_ context.Context, connection sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	yes := true
	strategy := cstore.ProtectedHead
	repository := strings.ToLower(connection.Repository)
	return &sourceport.ProbeResult{
		RepositoryID: string(connection.Provider) + ":fixture:" + repository,
		Repository:   repository,
		BranchSHA:    s.branch,
		CloneURL:     "https://example.test/repository.git",
		Capabilities: cstore.Capabilities{Read: &yes, Publish: &yes, Checks: &yes, Review: cstore.Of(true), Merge: &yes,
			MergeStrategy: &strategy, Reasons: []string{}},
		EnforcedChecks: []string{"test"},
	}, nil
}

// directTickets are the ticket review rules for the fixture's requests, none of which a tracker took in.
type directTickets struct{}

func (directTickets) NeedsTicketReview(request *cstore.WorkRequest) bool {
	return !truthyString(request.Origin) && request.Source.Provider != cstore.Direct
}

func (directTickets) PassedTicketReview(context.Context, *cstore.WorkRequest) (bool, error) {
	return false, nil
}

func (directTickets) MiloCausedReview(context.Context, *cstore.WorkRequest) (bool, error) {
	return false, nil
}

func (directTickets) ReopenMiloCausedReview(context.Context, *cstore.WorkRequest) (bool, error) {
	return false, nil
}

// harness is one case's store and context.
type harness struct {
	t     *testing.T
	db    *apitest.Database
	store *store.Store
	ctx   *platform.Context
}

func newHarness(t *testing.T, f *fixture, c fixtureCase) *harness {
	t.Helper()
	db := apitest.NewDatabase(t)
	s := db.Store()
	ctx, err := platform.NewContext(platform.Dependencies{Store: s, Source: fixtureSource{branch: c.BranchSHA},
		Now: func() int64 { return f.Now }, DecisionBasis: RelevantDecisionBasis})
	if err != nil {
		t.Fatal(err)
	}
	h := &harness{t: t, db: db, store: s, ctx: ctx}
	h.seed(f.States[c.Before])
	for _, secret := range c.Secrets {
		if err := s.Atomic(t.Context(), func(ctx context.Context) error {
			return s.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential)
		}); err != nil {
			t.Fatal(err)
		}
	}
	return h
}

// seed stores each record of the state at its revision.
func (h *harness) seed(state map[string]json.RawMessage) {
	h.t.Helper()
	err := h.store.Atomic(h.t.Context(), func(ctx context.Context) error {
		for kind, raw := range state {
			for _, item := range parse(h.t, raw).([]any) {
				record := item.(*jsjson.Object)
				revision, _ := record.Number("revision")
				body := jsjson.MustStringify(record)
				for expected := int64(0); expected < int64(revision); expected++ {
					if _, err := h.store.Put(ctx, store.Kind(kind), body, expected); err != nil {
						return err
					}
				}
			}
		}
		return nil
	})
	if err != nil {
		h.t.Fatal(err)
	}
}

// records are the stored records of each kind by id, each as its JSON.
func (h *harness) records(kinds []string) map[string]map[string]string {
	h.t.Helper()
	out := map[string]map[string]string{}
	for _, kind := range kinds {
		raws, err := h.store.List(h.t.Context(), store.Kind(kind), nil)
		if err != nil {
			h.t.Fatal(err)
		}
		out[kind] = map[string]string{}
		for _, raw := range raws {
			record := object(h.t, raw)
			id, _ := record.String("id")
			out[kind][id] = string(jsjson.MustStringify(record))
		}
	}
	return out
}

// expected are the fixture state's records of each kind by id, each as its JSON.
func expected(t *testing.T, state map[string]json.RawMessage) map[string]map[string]string {
	out := map[string]map[string]string{}
	for kind, raw := range state {
		out[kind] = map[string]string{}
		for _, item := range parse(t, raw).([]any) {
			id, _ := item.(*jsjson.Object).String("id")
			out[kind][id] = string(jsjson.MustStringify(item))
		}
	}
	return out
}

func codeOf(err error) string {
	var public *domain.Error
	if errors.As(err, &public) {
		return string(public.Code)
	}
	return "thrown: " + err.Error()
}

// freshIDs maps the ids of records the Go call created to those the TypeScript call created, in creation order
// (both answer at most one new record per kind here), so records with random ids compare.
func freshIDs(before map[string]map[string]string, goAfter, tsAfter map[string]map[string]string) map[string]string {
	mapping := map[string]string{}
	for kind := range tsAfter {
		var goNew, tsNew []string
		for id := range goAfter[kind] {
			if _, ok := before[kind][id]; !ok {
				goNew = append(goNew, id)
			}
		}
		for id := range tsAfter[kind] {
			if _, ok := before[kind][id]; !ok {
				tsNew = append(tsNew, id)
			}
		}
		if len(goNew) == 1 && len(tsNew) == 1 && goNew[0] != tsNew[0] {
			mapping[goNew[0]] = tsNew[0]
		}
	}
	return mapping
}

func replaceIDs(text string, mapping map[string]string) string {
	for from, to := range mapping {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

// returnsWithoutOpinion reports whether the case is an answered review that returns decisions without an opinion.
func returnsWithoutOpinion(t *testing.T, c fixtureCase) bool {
	if c.Failure != nil || !strings.HasPrefix(c.Call, "reviewDecision") {
		return false
	}
	body, _ := object(t, c.Args).Object("body")
	action, _ := body.String("action")
	return action != Approve && !body.Has("opinion")
}

// TestServicesAnswerAndWriteAsTypeScript runs every case of testdata/typescript-requests.json on the Go services
// against a store holding the same records, and compares the answer or failure, every record afterwards (its
// JSON, keys in order) and the audit entries the call recorded.
func TestServicesAnswerAndWriteAsTypeScript(t *testing.T) {
	f := load(t)
	for _, c := range f.Cases {
		t.Run(c.Name, func(t *testing.T) {
			t.Parallel()
			if returnsWithoutOpinion(t, c) {
				// Contract change (requests/decision: a person who returns a candidate states their opinion). The
				// TypeScript service took a return without one; Go refuses it and writes nothing.
				refusal := string(domain.InvalidInput)
				c.Failure, c.After, c.Audits = &refusal, &c.Before, nil
			}
			if c.Name == "create: unknown assignee" {
				// The TypeScript service answered as if the caller were not signed in; the assignee is what is missing.
				refusal := string(domain.NotFound)
				c.Failure = &refusal
			}
			h := newHarness(t, f, c)
			var result any
			err := h.store.Atomic(t.Context(), func(ctx context.Context) error {
				var err error
				result, err = h.call(ctx, c)
				return err
			})
			if c.Failure != nil {
				if err == nil || codeOf(err) != *c.Failure {
					t.Fatalf("failure = %v, want %s", err, *c.Failure)
				}
			} else if err != nil {
				t.Fatalf("failure = %s, want none", codeOf(err))
			}
			kinds := make([]string, 0, len(f.States[c.Before]))
			for kind := range f.States[c.Before] {
				kinds = append(kinds, kind)
			}
			sort.Strings(kinds)
			before := expected(t, f.States[c.Before])
			goAfter := h.records(kinds)
			want := before
			if c.After != nil {
				want = expected(t, f.States[*c.After])
			}
			mapping := freshIDs(before, goAfter, want)
			if c.Failure == nil {
				got := replaceIDs(string(jsjson.MustStringify(result)), mapping)
				if want := string(jsjson.MustStringify(parse(t, c.Result))); got != want {
					t.Errorf("answer:\n got %s\nwant %s", got, want)
				}
			}
			for _, kind := range kinds {
				for id := range want[kind] {
					found := false
					for goID, text := range goAfter[kind] {
						if goID == id || mapping[goID] == id {
							found = true
							if got := replaceIDs(text, mapping); got != want[kind][id] {
								t.Errorf("%s %s:\n got %s\nwant %s", kind, id, got, want[kind][id])
							}
						}
					}
					if !found {
						t.Errorf("%s %s was not written", kind, id)
					}
				}
				if len(goAfter[kind]) != len(want[kind]) {
					t.Errorf("%s: %d records, want %d", kind, len(goAfter[kind]), len(want[kind]))
				}
			}
			var audits []string
			projects := map[string]bool{}
			for _, raw := range parse(t, f.States[c.Before]["projects"]).([]any) {
				id, _ := raw.(*jsjson.Object).String("id")
				projects[id] = true
			}
			for id := range projects {
				entries, err := h.store.History(t.Context(), id, 0, store.PageSize)
				if err != nil {
					t.Fatal(err)
				}
				for _, entry := range entries {
					audits = append(audits, replaceIDs(strings.Join([]string{id, entry.ActorID, entry.Action, entry.TargetID,
						jsjson.FormatNumber(float64(entry.At))}, " "), mapping))
				}
			}
			var wantAudits []string
			for _, entry := range c.Audits {
				wantAudits = append(wantAudits, strings.Join([]string{entry.ProjectID, entry.ActorID, entry.Action, entry.TargetID,
					jsjson.FormatNumber(float64(entry.At))}, " "))
			}
			slices.Sort(audits)
			slices.Sort(wantAudits)
			if !slices.Equal(audits, wantAudits) {
				t.Errorf("audit entries:\n got %q\nwant %q", audits, wantAudits)
			}
		})
	}
}

// call runs the case's call on the Go services and answers what the TypeScript call answered, as a JSON value.
func (h *harness) call(ctx context.Context, c fixtureCase) (any, error) {
	t := h.t
	args := object(t, c.Args)
	raw := func(key string) []byte { return jsjson.MustStringify(orNull(member(args, key))) }
	value := func(key string) any { return member(args, key) }
	str := func(key string) string { s, _ := args.String(key); return s }
	actor := func() *cstore.User {
		user, err := h.ctx.User(ctx, "admin")
		if err != nil {
			t.Fatal(err)
		}
		return user
	}
	requests := NewRequests(h.ctx, directTickets{}, &approvals{ctx: h.ctx})
	decisionOf := func(key string) Decision { return stored[cstore.Decision](t, "decisions", raw(key)) }
	projectOf := func(key string) *cstore.Project { return stored[cstore.Project](t, "projects", raw(key)).Value }
	requestOf := func(key string) Request { return stored[cstore.WorkRequest](t, "requests", raw(key)) }
	decisionValue := func(d Decision) any { return d.Object }
	switch c.Call {
	case "relevantDecisionBasis":
		ontology, _ := value("ontology").(*jsjson.Object)
		return RelevantDecisionBasis(object(t, raw("request")), ontology), nil
	case "basis":
		return h.ctx.Basis(ctx, projectOf("project"), object(t, raw("request")))
	case "decisionContract":
		contract, err := DecisionContract(object(t, raw("request")), value("scope"))
		if err != nil {
			return nil, err
		}
		proposed := []any{}
		for _, item := range contract.ProposedContexts {
			proposed = append(proposed, jsjson.Obj("id", item.ID, "name", item.Name, "meaning", item.Meaning,
				"evidence", evidenceList(item.Evidence), "sourceVerdict", string(item.SourceVerdict), "responsibility", item.Responsibility))
		}
		return jsjson.Obj("recorded", contract.Recorded(), "proposedContexts", proposed), nil
	case "preserveDecisionCriteria":
		contract, err := DecisionContract(object(t, raw("request")), value("scope"))
		if err != nil {
			return nil, err
		}
		return PreserveDecisionCriteria(str("body"), contract)
	case "decisionCoverageComplete":
		var decisions []*cstore.Decision
		for _, item := range value("decisions").([]any) {
			decisions = append(decisions, stored[cstore.Decision](t, "decisions", jsjson.MustStringify(item)).Value)
		}
		return DecisionCoverageComplete(object(t, raw("request")), decisions)
	case "assertDecisionScope":
		return nil, AssertDecisionScope(ctx, h.ctx, projectOf("project"), decisionOf("decision"))
	case "decisionAdoptions":
		var refs []AdoptionReference
		for _, item := range value("refs").([]any) {
			ref := item.(*jsjson.Object)
			kind, _ := ref.String("kind")
			id, _ := ref.String("id")
			revision, _ := ref.Number("revision")
			impact, _ := ref.String("impact")
			refs = append(refs, AdoptionReference{cstore.DecisionAdoptionPrerequisiteKind(kind), id, revision, impact})
		}
		result, err := DecisionAdoptions(ctx, h.ctx, str("projectId"), refs)
		out := []any{}
		for _, item := range result {
			out = append(out, AdoptionPrerequisiteObject(item))
		}
		return out, err
	case "decisionAdoptionsReady":
		return DecisionAdoptionsReady(ctx, h.ctx, projectOf("project"), decisionOf("decision"))
	case "changedPremises":
		reasons, err := ChangedPremises(ctx, h.ctx, projectOf("project"), requestOf("request"), str("branchSha"))
		return stringValues(reasons), err
	case "requirePremiseConfirmation":
		return RequirePremiseConfirmation(ctx, h.ctx, directTickets{}, requestOf("request").Value, str("actorId"), str("branchSha"), nil)
	case "reviseDecision":
		decision, err := requests.ReviseDecision(ctx, actor(), h.projectID(), str("id"), value("body"))
		return decisionValue(decision), err
	case "reviewDecision":
		decision, err := requests.ReviewDecision(ctx, actor(), h.projectID(), str("id"), value("body"))
		return decisionValue(decision), err
	case "reviewDecisions":
		decisions, err := requests.ReviewDecisions(ctx, actor(), h.projectID(), value("body"))
		out := []any{}
		for _, decision := range decisions {
			out = append(out, decision.Object)
		}
		return out, err
	case "latestAdoption":
		model, err := LatestAdoption(ctx, h.ctx.Store, str("projectId"))
		if err != nil || model == nil {
			return nil, err
		}
		return model.Object, nil
	case "modelReevaluation":
		baseline := stored[cstore.Baseline](t, "baselines", raw("baseline")).Value
		reevaluation, err := ModelReevaluation(ctx, h.ctx.Store, projectOf("project"), baseline, str("sourceSha"))
		if err != nil || reevaluation == nil {
			return nil, err
		}
		var run any
		if reevaluation.Run != nil {
			run = reevaluation.Run.Object
		}
		return jsjson.Obj("previous", reevaluation.Previous.Object, "run", run), nil
	case "analysisHold":
		baseline := stored[cstore.Baseline](t, "baselines", raw("baseline")).Value
		hold, err := AnalysisHold(ctx, h.ctx.Store, projectOf("project"), baseline, str("sourceSha"))
		if hold == "" {
			return nil, err
		}
		return hold, err
	case "requireMeaningReconfirmation":
		var only []string
		if list, ok := value("only").([]any); ok {
			only = []string{}
			for _, item := range list {
				only = append(only, item.(string))
			}
		}
		moved, err := RequireMeaningReconfirmation(ctx, h.ctx, directTickets{}, &approvals{ctx: h.ctx}, str("projectId"), str("actorId"), only)
		return stringValues(moved), err
	case "create":
		var key *string
		if text, ok := value("idempotencyKey").(string); ok {
			key = &text
		}
		request, err := requests.Create(ctx, actor(), h.projectID(), value("body"), key)
		return request.Object, err
	case "answer":
		request, err := requests.Answer(ctx, actor(), h.projectID(), str("id"), value("body"))
		return request.Object, err
	case "decompose":
		var parent Request
		if id := str("parentId"); id == "a" {
			all, err := listRecords[cstore.WorkRequest](ctx, h.ctx.Store, "requests", nil)
			if err != nil {
				return nil, err
			}
			parent = all[slices.IndexFunc(all, func(item Request) bool { return isSubtask(item.Value) })]
		} else {
			var err error
			if parent, err = requireRecord[cstore.WorkRequest](ctx, h.ctx.Store, "requests", id); err != nil {
				return nil, err
			}
		}
		var analysis cstore.Analysis
		if err := json.Unmarshal(raw("analysis"), &analysis); err != nil {
			t.Fatal(err)
		}
		return Decompose(ctx, h.ctx, parent, &analysis)
	case "decompositionRefusal":
		request, err := requireRecord[cstore.WorkRequest](ctx, h.ctx.Store, "requests", str("requestId"))
		if err != nil {
			return nil, err
		}
		inProgress, _ := value("inProgress").(bool)
		code, err := DecompositionRefusal(ctx, h.ctx.Store, request.Value, str("kind"), inProgress)
		if code == "" {
			return nil, err
		}
		return string(code), err
	case "settleSplits":
		return nil, SettleSplits(ctx, h.ctx)
	case "endSplitFrom":
		var parents []*cstore.WorkRequest
		for _, id := range value("parentIds").([]any) {
			parent, err := requireRecord[cstore.WorkRequest](ctx, h.ctx.Store, "requests", id.(string))
			if err != nil {
				return nil, err
			}
			parents = append(parents, parent.Value)
		}
		ended, stopped, err := EndSplitFrom(ctx, h.ctx, str("projectId"), parents)
		list := []any{}
		for _, item := range ended {
			list = append(list, item.Object)
		}
		return jsjson.Obj("ended", list, "stopped", stringValues(stopped)), err
	}
	t.Fatalf("unknown call %s", c.Call)
	return nil, nil
}

// projectID is the case's project: the one project its records hold.
func (h *harness) projectID() string {
	raws, err := h.store.List(h.t.Context(), "projects", nil)
	if err != nil || len(raws) != 1 {
		h.t.Fatalf("projects: %d, %v", len(raws), err)
	}
	id, _ := object(h.t, raws[0]).String("id")
	return id
}
