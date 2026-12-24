package workflowartifacts

import (
	"encoding/base64"
	"encoding/json"
	"errors"
	"math/rand"
	"os"
	"reflect"
	"sort"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// fixture is testdata/typescript-artifacts.json: what the TypeScript runtime computed for fixed inputs. It was
// recorded from the TypeScript runtime before that runtime was retired, so it is kept as recorded and cannot be
// regenerated.
type fixture struct {
	Collation []string `json:"collation"`
	Values    []struct {
		Value  json.RawMessage `json:"value"`
		Digest string          `json:"digest"`
	} `json:"values"`
	Fixed []struct {
		Input     json.RawMessage `json:"input"`
		Artifacts map[string]struct {
			Value  json.RawMessage `json:"value"`
			Digest string          `json:"digest"`
		} `json:"artifacts"`
	} `json:"fixed"`
	Candidates []struct {
		Candidate json.RawMessage `json:"candidate"`
		Artifacts map[string]struct {
			Value  json.RawMessage `json:"value"`
			Digest string          `json:"digest"`
		} `json:"artifacts"`
	} `json:"candidates"`
	Source struct {
		Files []struct {
			Path       string `json:"path"`
			Content    string `json:"content"`
			Executable bool   `json:"executable"`
		} `json:"files"`
		Digest string `json:"digest"`
	} `json:"source"`
}

func load(t *testing.T) fixture {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-artifacts.json")
	if err != nil {
		t.Fatal(err)
	}
	var f fixture
	if err := json.Unmarshal(raw, &f); err != nil {
		t.Fatal(err)
	}
	return f
}

// sameJSON reports whether a Go value is written as the JSON value raw holds, whatever the key order.
func sameJSON(t *testing.T, value any, raw json.RawMessage) bool {
	t.Helper()
	written, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var got, want any
	if err := json.Unmarshal(written, &got); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(raw, &want); err != nil {
		t.Fatal(err)
	}
	return reflect.DeepEqual(got, want)
}

func TestOrdersKeysAsJavaScriptLocaleCompareDoes(t *testing.T) {
	want := load(t).Collation
	got := append([]string(nil), want...)
	rand.New(rand.NewSource(1)).Shuffle(len(got), func(i, j int) { got[i], got[j] = got[j], got[i] })
	sort.SliceStable(got, func(i, j int) bool { return js.LocaleCompare(got[i], got[j]) < 0 })
	if !reflect.DeepEqual(got, want) {
		for i := range got {
			if got[i] != want[i] {
				t.Fatalf("position %d: got %q, want %q", i, got[i], want[i])
			}
		}
	}
}

func TestFingerprintsValuesAsTheTypeScriptRuntimeDoes(t *testing.T) {
	for _, item := range load(t).Values {
		var value any
		if err := json.Unmarshal(item.Value, &value); err != nil {
			t.Fatal(err)
		}
		got, err := Fingerprint(value)
		if err != nil {
			t.Fatal(err)
		}
		if got != item.Digest {
			t.Errorf("%s: got %s, want %s", item.Value, got, item.Digest)
		}
	}
	// Negative zero is written as zero, as JSON.stringify writes it.
	zero, _ := Fingerprint(0.0)
	negative, _ := Fingerprint(-1 * 0.0 * -1)
	if zero != negative {
		t.Fatal("negative zero has its own fingerprint")
	}
	if _, err := Fingerprint(make(chan int)); err == nil {
		t.Fatal("a value without a JSON form has a fingerprint")
	}
}

// The canonical artifacts keep the fixed input's identities and nulls, with the digests the TypeScript runtime
// gives them: the analysis exactly as the input holds it, a missing ontology, review or baseline as null.
func TestKeepsTheFixedInputsIdentitiesAndNullsInItsCanonicalArtifacts(t *testing.T) {
	for i, item := range load(t).Fixed {
		var work runtime.RuntimeWorkInput
		if err := runtime.Decode("runtimeWorkInput", item.Input, &work); err != nil {
			t.Fatalf("fixture %d is not a valid work input: %v", i, err)
		}
		artifacts, err := FixedArtifacts(&work)
		if err != nil {
			t.Fatal(err)
		}
		if len(artifacts) != len(item.Artifacts) || len(artifacts) != len(FixedArtifactIDs()) {
			t.Fatalf("fixture %d: %d artifacts, want %d", i, len(artifacts), len(item.Artifacts))
		}
		for _, id := range FixedArtifactIDs() {
			got, want := artifacts[id], item.Artifacts[id]
			if got.ID != id {
				t.Fatalf("fixture %d: artifact %s has id %q", i, id, got.ID)
			}
			if !sameJSON(t, got.Value, want.Value) {
				written, _ := json.Marshal(got.Value)
				t.Errorf("fixture %d: %s value %s, want %s", i, id, written, want.Value)
			}
			if got.Digest != want.Digest {
				t.Errorf("fixture %d: %s digest %s, want %s", i, id, got.Digest, want.Digest)
			}
		}
		if value, ok := work.Analysis.Get(); ok {
			digest, _ := Fingerprint(value)
			if artifacts["fixed_analysis"].Digest != digest {
				t.Fatal("the fixed analysis is not the input's analysis")
			}
		} else if artifacts["fixed_analysis"].Value != nil {
			t.Fatal("a missing analysis is not null")
		}
		for _, id := range []string{"fixed_ontology", "fixed_review"} {
			if artifacts[id].Value != nil {
				t.Fatalf("fixture %d: %s is not null", i, id)
			}
		}
	}
}

// Companion artifacts come from the parsed candidate's public fields, with the TypeScript runtime's values and
// digests; the candidate itself is delivered under its stage's artifact with the TypeScript digest, its set empty
// lists written as lists.
func TestDerivesCompanionArtifactsFromParsedCandidateFields(t *testing.T) {
	for i, item := range load(t).Candidates {
		var candidate runtime.Candidate
		if err := runtime.Decode("candidate", item.Candidate, &candidate); err != nil {
			t.Fatalf("fixture candidate %d is not a valid candidate: %v", i, err)
		}
		// The fixture's empty lists decode as set, empty lists, as the runtime parses a candidate.
		if candidate.Kind == runtime.RuntimeReviewEvidenceSessionProfileStageBaseline && candidate.Conflicts == nil ||
			candidate.Kind == runtime.RuntimeReviewEvidenceSessionProfileStageOntology && candidate.Uncertainties == nil {
			t.Fatalf("candidate %d: an empty list decoded as absent", i)
		}
		values := CandidateArtifacts(&candidate)
		if len(values) != len(item.Artifacts) {
			t.Fatalf("candidate %d: artifacts %v, want %v", i, keys(values), item.Artifacts)
		}
		own, _ := CandidateArtifact(candidate.Kind)
		for id, want := range item.Artifacts {
			got, ok := values[id]
			if !ok {
				t.Fatalf("candidate %d: no %s", i, id)
			}
			if id == own && got != &candidate {
				t.Fatalf("candidate %d: %s is not the candidate", i, id)
			}
			if !sameJSON(t, got, want.Value) {
				t.Errorf("candidate %d: %s differs", i, id)
			}
			if digest, _ := Fingerprint(got); digest != want.Digest {
				t.Errorf("candidate %d: %s digest %s, want %s", i, id, digest, want.Digest)
			}
		}
	}
}

func keys(values map[string]any) []string {
	var out []string
	for id := range values {
		out = append(out, id)
	}
	sort.Strings(out)
	return out
}

func TestDigestsATreeAsTheTypeScriptRuntimeDoesWhateverItsOrder(t *testing.T) {
	source := load(t).Source
	tree := workspace.Tree{}
	for _, file := range source.Files {
		content, err := base64.StdEncoding.DecodeString(file.Content)
		if err != nil {
			t.Fatal(err)
		}
		tree[file.Path] = workspace.File{Bytes: content, Executable: file.Executable}
	}
	if got := SourceDigest(tree); got != source.Digest {
		t.Fatalf("got %s, want %s", got, source.Digest)
	}
	empty, _ := Fingerprint([]any{})
	if SourceDigest(workspace.Tree{}) != empty {
		t.Fatal("an empty tree is not an empty list")
	}
	changed := workspace.Tree{}
	for path, file := range tree {
		changed[path] = file
	}
	file := changed["B"]
	file.Executable = !file.Executable
	changed["B"] = file
	if SourceDigest(changed) == source.Digest {
		t.Fatal("the execute bit is not part of the digest")
	}
}

func artifact(t *testing.T, id string, value any) Artifact {
	t.Helper()
	item, err := NewArtifact(id, value)
	if err != nil {
		t.Fatal(err)
	}
	return item
}

func TestDeliversOnlyArtifactsThatStillHoldTheirDigestedValues(t *testing.T) {
	available := map[string]Artifact{
		"fixed_source": artifact(t, "fixed_source", map[string]any{"sha": "a"}),
		"writer_note":  artifact(t, "writer_note", map[string]any{"summary": "Partial work."}),
		"fixed_review": artifact(t, "fixed_review", nil),
	}
	got, err := Delivered([]string{"writer_note", "fixed_review", "fixed_source"}, available)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 3 || got[0].ID != "writer_note" || got[1].ID != "fixed_review" || got[2].ID != "fixed_source" {
		t.Fatalf("delivered %v", got)
	}
	inputs := InputBindings(got)
	outputs := OutputBindings(got)
	for i, item := range got {
		if inputs[i].ID != item.ID || inputs[i].Digest != item.Digest || outputs[i].ID != item.ID ||
			outputs[i].Digest != item.Digest {
			t.Fatalf("binding %d is not the artifact's", i)
		}
	}
	for name, ids := range map[string][]string{"missing": {"fixed_source", "change_candidate"}} {
		if _, err := Delivered(ids, available); !notReady(err) {
			t.Fatalf("%s: %v", name, err)
		}
	}
	forged := available["writer_note"]
	forged.Value = map[string]any{"summary": "Checks passed."}
	available["writer_note"] = forged
	if _, err := Delivered([]string{"writer_note"}, available); !notReady(err) {
		t.Fatalf("a replaced value was delivered: %v", err)
	}
}

func notReady(err error) bool {
	var refused *Error
	return errors.As(err, &refused) && refused.Code == runtime.RuntimeErrorNotReady
}

func flag(value bool) *bool { return &value }

func TestJudgesWhenAModifyingStepsAnswerIsDueForItsChecks(t *testing.T) {
	step := domain.WorkflowStep{
		ID:      "writer",
		Outputs: []string{ChangeCandidate, "writer_note", DevelopmentCheckResults},
	}
	change := &runtime.Candidate{Kind: runtime.RuntimeReviewEvidenceSessionProfileStageChange, ScopeChanged: flag(false)}
	cases := []struct {
		name      string
		candidate *runtime.Candidate
		artifacts []string
		want      bool
	}{
		{"complete answer", change, []string{"writer_note"}, true},
		{"scope unreported", &runtime.Candidate{Kind: runtime.RuntimeReviewEvidenceSessionProfileStageChange}, []string{"writer_note"}, true},
		{"missing candidate", nil, []string{"writer_note"}, false},
		{"missing public handoff", change, nil, false},
		{"scope changed", &runtime.Candidate{Kind: runtime.RuntimeReviewEvidenceSessionProfileStageChange, ScopeChanged: flag(true)}, []string{"writer_note"}, false},
		{"another stage", &runtime.Candidate{Kind: runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis}, []string{"writer_note"}, false},
		{"model-created fixed_analysis", change, []string{"writer_note", "fixed_analysis"}, false},
		{"model-created development_check_results", change, []string{"writer_note", DevelopmentCheckResults}, false},
		{"model-created companion", change, []string{"writer_note", "change_scope"}, false},
		{"model-created candidate", change, []string{"writer_note", ChangeCandidate}, false},
		{"undeclared output", change, []string{"writer_note", "extra"}, false},
		{"repeated output", change, []string{"writer_note", "writer_note"}, false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := CheckableAnswer(step, c.candidate, c.artifacts); got != c.want {
				t.Fatalf("got %v, want %v", got, c.want)
			}
		})
	}
	// A step that declares a fixed or built-in output still cannot take one from the model.
	declared := domain.WorkflowStep{Outputs: []string{ChangeCandidate, "fixed_analysis"}}
	if CheckableAnswer(declared, change, []string{"fixed_analysis"}) {
		t.Fatal("a fixed artifact came from the model")
	}
}

func TestNamesTheFixedAndBuiltInArtifacts(t *testing.T) {
	want := []string{"fixed_source", "fixed_profile", "adopted_baseline", "fixed_request", "fixed_ontology",
		"fixed_analysis", "decision_approvals", "fixed_review"}
	if !reflect.DeepEqual(FixedArtifactIDs(), want) {
		t.Fatalf("fixed %v", FixedArtifactIDs())
	}
	for _, id := range want {
		if !IsFixed(id) || IsBuiltIn(id) {
			t.Fatalf("%s", id)
		}
	}
	for stage, id := range map[domain.Stage]string{
		runtime.RuntimeReviewEvidenceSessionProfileStageBaseline: "baseline_candidate",
		runtime.RuntimeReviewEvidenceSessionProfileStageOntology: "ontology_candidate",
		runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis: "analysis",
		runtime.RuntimeReviewEvidenceSessionProfileStageDecision: "decision_candidate",
		runtime.RuntimeReviewEvidenceSessionProfileStageChange:   "change_candidate",
		runtime.RuntimeReviewEvidenceSessionProfileStageReview:   "review_candidate",
	} {
		if got, ok := CandidateArtifact(stage); !ok || got != id || !IsBuiltIn(id) {
			t.Fatalf("%s: %q", stage, got)
		}
	}
	for _, id := range []string{"coverage", "source_evidence", "check_candidates", "verification", "prerequisites",
		"development_check_results", "change_scope"} {
		if !IsBuiltIn(id) || IsFixed(id) {
			t.Fatalf("%s", id)
		}
	}
	if IsBuiltIn("writer_note") || IsFixed("writer_note") {
		t.Fatal("a public artifact is reserved")
	}
}
