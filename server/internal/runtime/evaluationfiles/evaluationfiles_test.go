package evaluationfiles

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// planFixture is testdata/typescript-plan.json: the TypeScript runtime's evaluation document and plan snapshot
// for a fixed plan and scope. It was recorded from the TypeScript runtime before that runtime was retired, so
// it is kept as recorded and cannot be regenerated.
type planFixture struct {
	Plan     json.RawMessage   `json:"plan"`
	Approved []json.RawMessage `json:"approved"`
	Document json.RawMessage   `json:"document"`
	Snapshot json.RawMessage   `json:"snapshot"`
}

func loadPlan(t *testing.T) (runtime.EvaluationPlan, []runtime.BusinessScenario, planFixture) {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-plan.json")
	if err != nil {
		t.Fatal(err)
	}
	var f planFixture
	if err := json.Unmarshal(raw, &f); err != nil {
		t.Fatal(err)
	}
	var plan runtime.EvaluationPlan
	if err := runtime.Decode("evaluationPlan", f.Plan, &plan); err != nil {
		t.Fatalf("the fixture plan is not valid: %v", err)
	}
	approved := make([]runtime.BusinessScenario, len(f.Approved))
	for i, item := range f.Approved {
		if err := runtime.Decode("businessScenario", item, &approved[i]); err != nil {
			t.Fatalf("fixture scenario %d is not valid: %v", i, err)
		}
	}
	return plan, approved, f
}

func refusedAs(err error, code runtime.RuntimeError) bool {
	var refused *Error
	return errors.As(err, &refused) && refused.Code == code
}

// The writer's workspace holds the plan and nothing of the repository or the candidate: the plan file is the
// TypeScript runtime's byte for byte, with the approved wording of every planned scenario and without the
// plan's notes, its re-plan feedback or an unplanned scenario.
func TestGivesTheEvaluatorOnlyThePlanFile(t *testing.T) {
	plan, approved, f := loadPlan(t)
	document, err := EvaluationDocument(plan, approved)
	if err != nil {
		t.Fatal(err)
	}
	written, _ := json.Marshal(document)
	var got, want any
	_ = json.Unmarshal(written, &got)
	_ = json.Unmarshal(f.Document, &want)
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("document %s, want %s", written, f.Document)
	}
	snapshot, err := PlanSnapshot(document)
	if err != nil {
		t.Fatal(err)
	}
	var expected runtime.RuntimeSnapshot
	if err := json.Unmarshal(f.Snapshot, &expected); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(snapshot, expected) {
		t.Fatalf("snapshot %+v, want %+v", snapshot, expected)
	}
	content := *snapshot.Files[0].Content
	for _, hidden := range []string{"PLANNER-NOTES-MARKER", "REPLAN-FEEDBACK-MARKER", "ledger/extra.md", "unplanned", "ruleIds", "evidence"} {
		if strings.Contains(content, hidden) {
			t.Fatalf("the plan file holds %q", hidden)
		}
	}
	for _, kept := range []string{"\u2028", "<b>&amp;</b>", `\"as they are\"`, `\u0001`, `"behavior": null`} {
		if !strings.Contains(content, kept) {
			t.Fatalf("the plan file lost %q", kept)
		}
	}
	raw, _ := json.Marshal(snapshot)
	if err := runtime.Validate("runtimeSnapshot", raw); err != nil {
		t.Fatalf("the plan snapshot is not a contract snapshot: %v", err)
	}
}

func TestRefusesAPlanScenarioWithoutApprovedWording(t *testing.T) {
	plan, approved, _ := loadPlan(t)
	unknown := plan
	unknown.Scenarios = append(append([]runtime.PlannedScenario(nil), plan.Scenarios...),
		runtime.PlannedScenario{ScenarioID: "unknown", Interface: "None.", TestMethod: "None."})
	if _, err := EvaluationDocument(unknown, approved); !refusedAs(err, runtime.InvalidInput) {
		t.Fatalf("got %v", err)
	}
	twice := plan
	twice.Scenarios = append(append([]runtime.PlannedScenario(nil), plan.Scenarios...), plan.Scenarios[0])
	if _, err := EvaluationDocument(twice, approved); !refusedAs(err, runtime.InvalidInput) {
		t.Fatalf("got %v", err)
	}
	if document, err := EvaluationDocument(runtime.EvaluationPlan{}, approved); err != nil || document.Scenarios == nil {
		t.Fatalf("an empty plan: %v", err)
	}
}

// evaluator is a workspace whose evaluation directory holds the files given.
func evaluator(t *testing.T, files map[string]string) string {
	t.Helper()
	root := t.TempDir()
	for path, content := range files {
		target := filepath.Join(root, path)
		if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(target, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func declare(scenario string, paths ...string) runtime.EvaluationProbesOutputProbe {
	return runtime.EvaluationProbesOutputProbe{
		ScenarioID: scenario,
		Paths:      paths,
		Command:    []string{"node", paths[0]},
	}
}

func TestReadsTheDeclaredProbesFromTheEvaluationDirectory(t *testing.T) {
	root := evaluator(t, map[string]string{
		".milo-evaluation/balance.cjs":     "balance",
		".milo-evaluation/lib/shared.cjs":  "shared",
		".milo-evaluation/notes.cjs":       "notes",
		".milo-evaluation/unplanned.cjs":   "unplanned",
		".milo-evaluation/second-take.cjs": "second",
	})
	// The workspace is read through its resolved path.
	link := filepath.Join(t.TempDir(), "link")
	if err := os.Symlink(root, link); err != nil {
		t.Fatal(err)
	}
	probes, err := ReadProbes(link, []runtime.EvaluationProbesOutputProbe{
		declare("balance-after", ".milo-evaluation/balance.cjs", ".milo-evaluation/lib/shared.cjs", ".milo-evaluation/balance.cjs"),
		declare("unplanned", ".milo-evaluation/unplanned.cjs"),
		declare("balance-after", ".milo-evaluation/second-take.cjs"),
		declare("notes-kept", ".milo-evaluation/notes.cjs"),
	}, []string{"balance-after", "notes-kept"})
	if err != nil {
		t.Fatal(err)
	}
	want := []runtime.EvaluationProbe{
		{ScenarioID: "balance-after", Command: []string{"node", ".milo-evaluation/balance.cjs"}, Files: []runtime.EvaluationProbeFile{
			{Path: ".milo-evaluation/balance.cjs", Content: "balance"},
			{Path: ".milo-evaluation/lib/shared.cjs", Content: "shared"},
		}},
		{ScenarioID: "notes-kept", Command: []string{"node", ".milo-evaluation/notes.cjs"}, Files: []runtime.EvaluationProbeFile{
			{Path: ".milo-evaluation/notes.cjs", Content: "notes"},
		}},
	}
	if !reflect.DeepEqual(probes, want) {
		t.Fatalf("got %+v", probes)
	}
	none, err := ReadProbes(root, nil, []string{"balance-after"})
	if err != nil || none == nil || len(none) != 0 {
		t.Fatalf("no probes: %v %v", none, err)
	}
}

func TestRefusesProbeFilesOutsideTheEvaluationDirectory(t *testing.T) {
	outside := filepath.Join(t.TempDir(), "secret.txt")
	if err := os.WriteFile(outside, []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}
	root := evaluator(t, map[string]string{"ledger.txt": "ledger", "PLAN.json": "{}", ".milo-evaluation/ok.cjs": "ok"})
	if err := os.Symlink(outside, filepath.Join(root, ".milo-evaluation/escape.cjs")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(root, "ledger.txt"), filepath.Join(root, ".milo-evaluation/ledger.cjs")); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{
		"ledger.txt",
		"PLAN.json",
		".milo-evaluation/escape.cjs",
		".milo-evaluation/ledger.cjs",
		".milo-evaluation/missing.cjs",
		".milo-evaluation/../ledger.txt",
		"../" + filepath.Base(filepath.Dir(outside)) + "/secret.txt",
	} {
		_, err := ReadProbes(root, []runtime.EvaluationProbesOutputProbe{declare("s", ".milo-evaluation/ok.cjs", path)}, []string{"s"})
		if !refusedAs(err, runtime.InvalidInput) {
			t.Errorf("%s: got %v", path, err)
		}
	}
}

// A file that resolves inside a sibling of the evaluation directory is not under it: the contract's probe path
// refuses it even though it resolves beside the directory's name.
func TestRefusesAProbeOfAnotherShape(t *testing.T) {
	root := evaluator(t, map[string]string{".milo-evaluationX/near.cjs": "near", ".milo-evaluation/ok.cjs": "ok"})
	cases := map[string]runtime.EvaluationProbesOutputProbe{
		"sibling directory": declare("s", ".milo-evaluationX/near.cjs"),
		"no files":          {ScenarioID: "s", Paths: nil, Command: []string{"node"}},
		"no command":        {ScenarioID: "s", Paths: []string{".milo-evaluation/ok.cjs"}, Command: nil},
		"empty argument":    {ScenarioID: "s", Paths: []string{".milo-evaluation/ok.cjs"}, Command: []string{""}},
		"long argument":     {ScenarioID: "s", Paths: []string{".milo-evaluation/ok.cjs"}, Command: []string{strings.Repeat("😀", 501)}},
	}
	for name, probe := range cases {
		probe := probe
		if _, err := ReadProbes(root, []runtime.EvaluationProbesOutputProbe{probe}, []string{"s"}); !errors.Is(err, ErrMalformedProbe) {
			t.Errorf("%s: got %v", name, err)
		}
	}
	long := runtime.EvaluationProbe{ScenarioID: strings.Repeat("s", 201), Command: []string{"node"},
		Files: []runtime.EvaluationProbeFile{{Path: ".milo-evaluation/ok.cjs", Content: "ok"}}}
	if !errors.Is(ValidateProbe(long), ErrMalformedProbe) {
		t.Fatal("a long scenario identity was accepted")
	}
	for _, path := range []string{".milo-evaluation/", ".milo-evaluation//x", ".milo-evaluation/./x", "/.milo-evaluation/x", ".milo-evaluation\\x", ".milo-evaluation/\u0001"} {
		probe := runtime.EvaluationProbe{ScenarioID: "s", Command: []string{"node"}, Files: []runtime.EvaluationProbeFile{{Path: path, Content: ""}}}
		if !errors.Is(ValidateProbe(probe), ErrMalformedProbe) {
			t.Errorf("%q was accepted", path)
		}
	}
	files := make([]runtime.EvaluationProbeFile, 11)
	for i := range files {
		files[i] = runtime.EvaluationProbeFile{Path: ".milo-evaluation/ok.cjs", Content: ""}
	}
	if !errors.Is(ValidateProbe(runtime.EvaluationProbe{ScenarioID: "s", Command: []string{"node"}, Files: files}), ErrMalformedProbe) {
		t.Fatal("eleven files were accepted")
	}
}

// The probe files of one evaluation hold at most 200,000 UTF-8 bytes together, counted after decoding as a
// JavaScript runtime decodes them, so each invalid byte counts as a replacement character's three bytes.
func TestRefusesProbeFilesOverTheSizeLimitTogether(t *testing.T) {
	root := evaluator(t, map[string]string{
		".milo-evaluation/a.cjs":      strings.Repeat("a", 100_000),
		".milo-evaluation/b.cjs":      strings.Repeat("b", 100_000),
		".milo-evaluation/c.cjs":      "c",
		".milo-evaluation/broken.bin": strings.Repeat("\xff", 70_000),
	})
	scenarios := []string{"a", "b", "c", "broken"}
	probes, err := ReadProbes(root, []runtime.EvaluationProbesOutputProbe{declare("a", ".milo-evaluation/a.cjs"), declare("b", ".milo-evaluation/b.cjs")}, scenarios)
	if err != nil || len(probes) != 2 {
		t.Fatalf("exactly the limit: %v", err)
	}
	_, err = ReadProbes(root, []runtime.EvaluationProbesOutputProbe{declare("a", ".milo-evaluation/a.cjs"), declare("b", ".milo-evaluation/b.cjs"), declare("c", ".milo-evaluation/c.cjs")}, scenarios)
	if !refusedAs(err, runtime.InvalidInput) {
		t.Fatalf("over the limit: %v", err)
	}
	_, err = ReadProbes(root, []runtime.EvaluationProbesOutputProbe{declare("broken", ".milo-evaluation/broken.bin")}, scenarios)
	if !refusedAs(err, runtime.InvalidInput) {
		t.Fatalf("decoded over the limit: %v", err)
	}
	// A skipped probe's files are never read or counted.
	if _, err := ReadProbes(root, []runtime.EvaluationProbesOutputProbe{declare("broken", ".milo-evaluation/broken.bin"), declare("c", ".milo-evaluation/c.cjs")}, []string{"c"}); err != nil {
		t.Fatal(err)
	}
}

func TestPlacesAProbeOnlyUnderItsWorkspace(t *testing.T) {
	root := t.TempDir()
	probe := runtime.EvaluationProbe{ScenarioID: "s", Command: []string{"node"}, Files: []runtime.EvaluationProbeFile{
		{Path: ".milo-evaluation/deep/probe.cjs", Content: "probe 😀"},
		{Path: ".milo-evaluation/other.cjs", Content: ""},
	}}
	if err := PlaceProbe(root, probe); err != nil {
		t.Fatal(err)
	}
	content, err := os.ReadFile(filepath.Join(root, ".milo-evaluation/deep/probe.cjs"))
	if err != nil || string(content) != "probe 😀" {
		t.Fatalf("got %q %v", content, err)
	}
	info, _ := os.Stat(filepath.Join(root, ".milo-evaluation/deep/probe.cjs"))
	if info.Mode().Perm()&0o077 != 0 {
		t.Fatalf("file mode %v", info.Mode())
	}
	dir, _ := os.Stat(filepath.Join(root, ".milo-evaluation/deep"))
	if dir.Mode().Perm()&0o077 != 0 {
		t.Fatalf("directory mode %v", dir.Mode())
	}
	workspacePath := filepath.Join(t.TempDir(), "workspace")
	escaping := runtime.EvaluationProbe{ScenarioID: "s", Command: []string{"node"}, Files: []runtime.EvaluationProbeFile{{Path: "../outside.cjs", Content: "x"}}}
	if err := PlaceProbe(workspacePath, escaping); !refusedAs(err, runtime.InvalidInput) {
		t.Fatalf("got %v", err)
	}
	if _, err := os.Stat(filepath.Join(filepath.Dir(workspacePath), "outside.cjs")); !os.IsNotExist(err) {
		t.Fatal("a probe file was written outside the workspace")
	}
}

func prepared(t *testing.T) (*workspace.Workspace, workspace.Tree) {
	t.Helper()
	plan, approved, _ := loadPlan(t)
	document, err := EvaluationDocument(plan, approved)
	if err != nil {
		t.Fatal(err)
	}
	snapshot, err := PlanSnapshot(document)
	if err != nil {
		t.Fatal(err)
	}
	w, err := workspace.Prepare(context.Background(), t.TempDir(), snapshot, nil)
	if err != nil {
		t.Fatal(err)
	}
	before, err := w.Tree()
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := before[planFile]; !ok || len(before) != 1 {
		t.Fatalf("the evaluator's workspace holds %v", before)
	}
	return w, before
}

// Only the evaluation directory is the writer's: a file beside the plan or a changed plan file crossed its
// isolation, as does a tree that can no longer be read.
func TestConfinesTheProbeWriterToItsEvaluationDirectory(t *testing.T) {
	write := func(w *workspace.Workspace, path, content string) {
		target := filepath.Join(w.Path, path)
		if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(target, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	w, before := prepared(t)
	write(w, ".milo-evaluation/balance.cjs", "probe")
	if !Confined(w, before) {
		t.Fatal("a probe file crossed the isolation")
	}
	for name, change := range map[string]func(w *workspace.Workspace){
		"a file beside the plan": func(w *workspace.Workspace) { write(w, "ledger.txt", "written outside the evaluation directory") },
		"the plan file":          func(w *workspace.Workspace) { write(w, planFile, "written outside the evaluation directory") },
		"a removed plan file": func(w *workspace.Workspace) {
			if err := os.Remove(filepath.Join(w.Path, planFile)); err != nil {
				t.Fatal(err)
			}
		},
		"a sibling directory": func(w *workspace.Workspace) { write(w, ".milo-evaluationX/near.cjs", "near") },
		"a symbolic link": func(w *workspace.Workspace) {
			write(w, ".milo-evaluation/a.cjs", "a")
			if err := os.Symlink("a.cjs", filepath.Join(w.Path, ".milo-evaluation/link.cjs")); err != nil {
				t.Fatal(err)
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			w, before := prepared(t)
			change(w)
			if Confined(w, before) {
				t.Fatal("the change was confined")
			}
		})
	}
}

func TestBoundsAProbesRunAndItsKeptOutput(t *testing.T) {
	if ProbeTimeout != 2*time.Minute || ProbeOutputChars != 2_000 || probeBytes != 200_000 {
		t.Fatalf("limits %v %d %d", ProbeTimeout, ProbeOutputChars, probeBytes)
	}
}
