package workscope

import (
	"encoding/json"
	"os"
	"reflect"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// testdata/typescript-cases.json holds what the TypeScript rules answer for the inputs the TypeScript tests
// use, the recorded TypeScript behavior: each case is a rule call with its arguments as JSON and the
// TypeScript result. Snapshots are written once and referenced by key.
type fixture struct {
	Snapshots map[string]runtime.RuntimeSnapshot `json:"snapshots"`
	Cases     []fixtureCase                      `json:"cases"`
}

type fixtureCase struct {
	Name   string          `json:"name"`
	Call   string          `json:"call"`
	Args   json.RawMessage `json:"args"`
	Result json.RawMessage `json:"result"`
}

// wireContext is a work scope context as the fixture writes it: sets as lists, the snapshot by key.
type wireContext struct {
	Snapshot        string                       `json:"snapshot"`
	BaselineID      string                       `json:"baselineId"`
	OntologyEnabled bool                         `json:"ontologyEnabled"`
	Ontology        *cstore.Ontology             `json:"ontology"`
	AffectedPaths   []string                     `json:"affectedPaths"`
	Importance      cstore.Importance            `json:"importance"`
	Checks          []cstore.DevelopmentCheck    `json:"checks"`
	Statement       *runtime.RuntimeSnapshotFile `json:"statement"`
	ApprovedScope   *struct {
		ContextIDs []string `json:"contextIds"`
		RuleIDs    []string `json:"ruleIds"`
		HandoffIDs []string `json:"handoffIds"`
	} `json:"approvedScope"`
}

func set(ids []string) map[string]bool {
	members := map[string]bool{}
	for _, id := range ids {
		members[id] = true
	}
	return members
}

func (f *fixture) context(t *testing.T, w wireContext) Context {
	t.Helper()
	c := Context{
		Snapshot: f.snapshot(t, w.Snapshot), BaselineID: w.BaselineID, OntologyEnabled: w.OntologyEnabled,
		Ontology: w.Ontology, AffectedPaths: w.AffectedPaths, Importance: w.Importance, Checks: w.Checks,
		Statement: w.Statement,
	}
	if a := w.ApprovedScope; a != nil {
		c.ApprovedScope = &ApprovedScope{ContextIDs: set(a.ContextIDs), RuleIDs: set(a.RuleIDs), HandoffIDs: set(a.HandoffIDs)}
	}
	return c
}

func (f *fixture) snapshot(t *testing.T, key string) runtime.RuntimeSnapshot {
	t.Helper()
	snapshot, ok := f.Snapshots[key]
	if !ok {
		t.Fatalf("the fixture has no snapshot %q", key)
	}
	return snapshot
}

// analysisArgs is an analysis candidate and the context it is judged in.
type analysisArgs struct {
	Analysis cstore.Analysis `json:"analysis"`
	Context  wireContext     `json:"context"`
}

// analysisResult is what the rules an analysis candidate passes answer for it.
type analysisResult struct {
	WorkScopeProblems       []string `json:"workScopeProblems"`
	BugDiscrepancyProblems  []string `json:"bugDiscrepancyProblems"`
	PreservedChangeProblems []string `json:"preservedChangeProblems"`
	StatedElementIDs        []string `json:"statedElementIds"`
	ProposedContextIDs      []string `json:"proposedContextIds"`
}

func (r analysisResult) all() []string {
	return append(append(append([]string{}, r.WorkScopeProblems...), r.BugDiscrepancyProblems...), r.PreservedChangeProblems...)
}

type ontologyResult struct {
	ConceptEvidenceProblems []string `json:"conceptEvidenceProblems"`
	BusinessModelProblems   []string `json:"businessModelProblems"`
}

func (r ontologyResult) all() []string {
	return append(append([]string{}, r.ConceptEvidenceProblems...), r.BusinessModelProblems...)
}

type relocationResult struct {
	Before               string `json:"before"`
	After                string `json:"after"`
	SameOntologyEvidence bool   `json:"sameOntologyEvidence"`
}

// relocation reports what an ontology record's change kind would be: only file locations moved.
func (r relocationResult) relocation() bool { return r.Before == r.After && r.SameOntologyEvidence }

func decode(t *testing.T, raw json.RawMessage, out any) {
	t.Helper()
	if err := json.Unmarshal(raw, out); err != nil {
		t.Fatalf("the fixture does not decode: %v", err)
	}
}

// run answers a fixture case with the Go rules.
func (f *fixture) run(t *testing.T, c fixtureCase) any {
	t.Helper()
	switch c.Call {
	case "analysis":
		var args analysisArgs
		decode(t, c.Args, &args)
		context := f.context(t, args.Context)
		return analysisResult{
			WorkScopeProblems:       Problems(args.Analysis.WorkScope, context),
			BugDiscrepancyProblems:  BugDiscrepancyProblems(args.Analysis, context.Snapshot),
			PreservedChangeProblems: PreservedChangeProblems(args.Analysis),
			StatedElementIDs:        StatedElementIDs(args.Analysis.WorkScope),
			ProposedContextIDs:      ProposedContextIDs(args.Analysis.WorkScope),
		}
	case "workScopeProblems":
		var args struct {
			Scope   *cstore.WorkScope `json:"scope"`
			Context wireContext       `json:"context"`
		}
		decode(t, c.Args, &args)
		return Problems(args.Scope, f.context(t, args.Context))
	case "ontology":
		var args struct {
			Ontology cstore.Ontology `json:"ontology"`
			Snapshot string          `json:"snapshot"`
		}
		decode(t, c.Args, &args)
		snapshot := f.snapshot(t, args.Snapshot)
		return ontologyResult{
			ConceptEvidenceProblems: ConceptEvidenceProblems(args.Ontology, snapshot),
			BusinessModelProblems:   BusinessModelProblems(args.Ontology, snapshot),
		}
	case "relocation":
		var args struct {
			Before cstore.Ontology `json:"before"`
			After  cstore.Ontology `json:"after"`
		}
		decode(t, c.Args, &args)
		return relocationResult{OntologyMeaning(args.Before), OntologyMeaning(args.After), SameOntologyEvidence(args.Before, args.After)}
	case "adoptedMeaningDifferences":
		var args struct {
			Scope    cstore.WorkScope `json:"scope"`
			Model    cstore.Ontology  `json:"model"`
			Proposed string           `json:"proposed"`
		}
		decode(t, c.Args, &args)
		var proposed func([]cstore.Evidence) bool
		if args.Proposed == "statement" {
			proposed = citesStatement
		}
		return AdoptedMeaningDifferences(args.Scope, args.Model, proposed)
	case "unresolvedBusinessContracts":
		var args struct {
			Model      cstore.BusinessModel `json:"model"`
			ContextIDs []string             `json:"contextIds"`
		}
		decode(t, c.Args, &args)
		return UnresolvedBusinessContracts(args.Model, args.ContextIDs)
	case "validEvidence", "hasAcceptedContractEvidence":
		var args struct {
			Evidence []cstore.Evidence `json:"evidence"`
			Snapshot string            `json:"snapshot"`
		}
		decode(t, c.Args, &args)
		if c.Call == "validEvidence" {
			return ValidEvidence(args.Evidence, f.snapshot(t, args.Snapshot))
		}
		return HasAcceptedContractEvidence(args.Evidence, f.snapshot(t, args.Snapshot))
	}
	t.Fatalf("the fixture calls an unknown rule %q", c.Call)
	return nil
}

var (
	loaded     fixture
	loadedOnce sync.Once
	loadErr    error
)

func cases(t *testing.T) *fixture {
	t.Helper()
	loadedOnce.Do(func() {
		data, err := os.ReadFile("testdata/typescript-cases.json")
		if err == nil {
			err = json.Unmarshal(data, &loaded)
		}
		loadErr = err
	})
	if loadErr != nil {
		t.Fatal(loadErr)
	}
	return &loaded
}

// result answers the named fixture case with the Go rules and checks that it equals the TypeScript result.
func result[T any](t *testing.T, name, call string) T {
	t.Helper()
	f := cases(t)
	for _, c := range f.Cases {
		if c.Name == name && c.Call == call {
			got := f.run(t, c)
			sameAsTypeScript(t, c, got)
			value, ok := got.(T)
			if !ok {
				t.Fatalf("%s %s answers %T", call, name, got)
			}
			return value
		}
	}
	t.Fatalf("the fixture has no %s case %q", call, name)
	var zero T
	return zero
}

func sameAsTypeScript(t *testing.T, c fixtureCase, got any) {
	t.Helper()
	data, err := json.Marshal(got)
	if err != nil {
		t.Fatal(err)
	}
	var have, want any
	if err := json.Unmarshal(data, &have); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(c.Result, &want); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(have, want) {
		t.Errorf("%s %s:\n Go answers         %s\n TypeScript answers %s", c.Call, c.Name, data, c.Result)
	}
}

func TestEveryRuleAnswersAsTypeScript(t *testing.T) {
	f := cases(t)
	if len(f.Cases) == 0 {
		t.Fatal("the fixture has no cases")
	}
	for _, c := range f.Cases {
		sameAsTypeScript(t, c, f.run(t, c))
	}
}

func contains(problems []string, text string) bool {
	return strings.Contains(strings.Join(problems, "\n"), text)
}

func hasProblem(problems []string, problem string) bool {
	for _, item := range problems {
		if item == problem {
			return true
		}
	}
	return false
}
