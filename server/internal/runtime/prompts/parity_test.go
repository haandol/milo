package prompts

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

// parityCase is a prompt the TypeScript runtime built for a fixed input: testdata/typescript-prompts.json
// holds the TypeScript prompts of contract-valid inputs, so the Go prompts are compared with them. The fixture
// was recorded from the TypeScript runtime before that runtime was retired, so it is kept as recorded and cannot
// be regenerated.
type parityCase struct {
	Name    string          `json:"name"`
	Call    string          `json:"call"`
	Input   json.RawMessage `json:"input"`
	Options struct {
		Workflow       *WorkflowContext          `json:"workflow"`
		VerifiedChecks []domain.DevelopmentCheck `json:"verifiedChecks"`
	} `json:"options"`
	Prompt string `json:"prompt"`
}

func (c parityCase) build(t *testing.T) (string, error) {
	t.Helper()
	switch c.Call {
	case "work", "plan":
		var input runtime.RuntimeWorkInput
		if err := runtime.Decode("runtimeWorkInput", c.Input, &input); err != nil {
			t.Fatalf("the fixture is not a valid work input: %v", err)
		}
		if c.Call == "plan" {
			return PlanPrompt(&input)
		}
		return WorkPrompt(&input, WorkOptions{
			Workflow:       c.Options.Workflow,
			ChecksVerified: c.Options.VerifiedChecks != nil,
			VerifiedChecks: c.Options.VerifiedChecks,
		})
	case "probeWriter", "judge":
		var input struct {
			Plan          EvaluationDocument      `json:"plan"`
			LanguageTools runtime.Record[string]  `json:"languageTools"`
			Observations  []EvaluationObservation `json:"observations"`
		}
		decode(t, c.Input, &input)
		if c.Call == "judge" {
			return JudgePrompt(input.Plan, input.Observations)
		}
		return ProbeWriterPrompt(input.Plan, input.LanguageTools, nil)
	case "continuation":
		var input struct {
			Turn   int                  `json:"turn"`
			Checks []domain.CheckResult `json:"checks"`
		}
		decode(t, c.Input, &input)
		return ContinuationPrompt(input.Turn, input.Checks, nil)
	case "review":
		var input runtime.RuntimeInput
		if err := runtime.Decode("runtimeInput", c.Input, &input); err != nil {
			t.Fatalf("the fixture is not a valid runtime input: %v", err)
		}
		return ReviewPrompt(&input)
	}
	t.Fatalf("unknown call %q", c.Call)
	return "", nil
}

func decode(t *testing.T, raw []byte, out any) {
	t.Helper()
	if err := json.Unmarshal(raw, out); err != nil {
		t.Fatal(err)
	}
}

// recordedDefects is the review prompt's recorded defect sentence and reviewedDefects the one that replaced it:
// since the review marks each defect pre-existing or not and titles it (docs/adr/automation/classification,
// 2026-12-09), the recorded review prompts expect the new sentence in its place.
const (
	recordedDefects = "Report every defect that needs fixing. "
	reviewedDefects = "Report every defect that needs fixing, each with a short title. Set preExisting true only for a defect " +
		"that is already at the fixed base commit and that the change does not add, worsen or newly reach, and quote its code " +
		"as the head holds it, unchanged from the base; every other defect, one in a behavior marked unexecuted included, " +
		"has preExisting false. "
)

// replacedInstructions are the recorded work instructions that changed with the file list, and what replaced
// them: the runner sets a cited file's digest and expands a directory's coverage entry, a step's artifact that the
// fixed context holds is not repeated, an analysis is told the rules its work scope is judged by, a plan
// that a registered check runs with the project's dependencies, a build that the runner runs the checks, and a
// judge that no plan's probe has those dependencies.
var replacedInstructions = [][2]string{
	{"or unknown with reason. Preserve existing", "or unknown with reason. A coverage path is a file, or a directory followed by /** for every tracked file under it that no closer entry names: group the files that share a status and a reason, give a file its own entry only when it differs, and never call a group analyzed unless what you read supports it for all of its files. The runner writes the entry of each file and records a file no entry covers as unknown. Preserve existing"},
	{"(path/digest/quote)", "(path/digest/quote, with digest \"fixed\" for a fixed-source file, which the runner replaces with the file's own)"},
	{"Cite literal quotes with the supplied file digests,", "Cite literal quotes, with digest \"fixed\" for a fixed-source file, which the runner replaces with the file's own,"},
	{"with literal quotes and the supplied file digests,", "with literal quotes,"},
	{"to produce the declared outputs. Handoffs", "to produce the declared outputs. An artifact with contextFields instead of a value has those fields of the fixed context below as its value. Handoffs"},
	{"Every scenario has an observable expected outcome. Its source", scopeRules + "\n\nEvery scenario has an observable expected outcome. Its source"},
	{"or modify policy/credentials. If implementation needs", "or modify policy/credentials. Do not run builds, tests, type checks, linters, generators or package installation in /workspace yourself, even when the repository's own guidance asks for it: the runner runs the registered checks after your turn and gives you what failed to fix, and every file a command leaves in /workspace counts as your change, one Git ignores included, so build output or a rewritten cache gets the whole round refused. If implementation needs"},
	{"instead of reporting it in scenarioProblems. ", "instead of reporting it in scenarioProblems. The build's registered checks and the tests it adds run separately, in a workspace the hooks prepared with the project's dependencies, so a scenario verified by one of them is executable even when no test can run it without them. Then let testMethod drive what a program without installed dependencies can observe of the outcome, through a module of plain functions the interface provides where the outcome allows one; when nothing of it can be observed that way, say so in testMethod and name the check that covers it: the scenario goes on without this evidence and people review it. "},
	{"When an approved scenario cannot be executed as approved, or would have to change, report it", "When neither its fixed verification nor any test can execute an approved scenario as approved, or it would have to change, report it"},
	{"at least one scenario is not proven. ", "at least one scenario is not proven. Under every plan the probes run without network or installed dependencies, so no plan can execute a scenario that only a test needing the project's packages, such as a mounted component or page, can prove: it is one no plan could execute. The registered checks, which passed before this evaluation, run such tests apart from it and are not among the observations; never ask for their results. "},
}

// withListedFiles is a recorded fixed context with its file list as a prompt gives it now: the TypeScript
// runtime gave each file's digest, kind and reason. What it lists is still the recorded files, in their order.
func withListedFiles(t *testing.T, line string) string {
	t.Helper()
	const opening, next = `"files":`, `,"decisions":`
	start := strings.Index(line, opening)
	if start < 0 {
		t.Fatal("the recorded fixed context has no file list")
	}
	start += len(opening)
	var recorded []struct {
		Path   string  `json:"path"`
		Kind   string  `json:"kind"`
		Reason *string `json:"reason"`
	}
	decoder := json.NewDecoder(strings.NewReader(line[start:]))
	if err := decoder.Decode(&recorded); err != nil {
		t.Fatal(err)
	}
	rest := line[start+int(decoder.InputOffset()):]
	if len(recorded) == 0 || !strings.HasPrefix(rest, next) {
		t.Fatal("the recorded file list is not followed by the decisions")
	}
	paths, notes := []string{}, []object{}
	for _, f := range recorded {
		paths = append(paths, f.Path)
		if f.Kind != "text" || f.Reason != nil {
			notes = append(notes, object{{"path", f.Path}, {"kind", f.Kind}, {"reason", f.Reason}})
		}
	}
	listed, err := stringify(paths)
	if err != nil {
		t.Fatal(err)
	}
	noted, err := stringify(notes)
	if err != nil {
		t.Fatal(err)
	}
	return line[:start] + listed + `,"fileNotes":` + noted + rest
}

// TestPromptsMatchTheTypeScriptRuntime compares every line of each prompt with the TypeScript runtime's: text
// exactly, and a line of JSON data as the same value whose objects keep the TypeScript key order, except
// those the generated contract types write in their own declared order. A review prompt expects reviewedDefects
// where it recorded recordedDefects; a work prompt expects replacedInstructions and withListedFiles.
func TestPromptsMatchTheTypeScriptRuntime(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-prompts.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []parityCase
	decode(t, raw, &cases)
	if len(cases) == 0 {
		t.Fatal("no parity cases")
	}
	for _, c := range cases {
		t.Run(c.Name, func(t *testing.T) {
			got, err := c.build(t)
			if err != nil {
				t.Fatal(err)
			}
			prompt := c.Prompt
			if c.Call == "review" {
				if !strings.Contains(prompt, recordedDefects) {
					t.Fatal("the recorded review prompt lacks its defect sentence")
				}
				prompt = strings.Replace(prompt, recordedDefects, reviewedDefects, 1)
			}
			if c.Call == "work" || c.Call == "plan" || c.Call == "judge" {
				for _, replaced := range replacedInstructions {
					prompt = strings.Replace(prompt, replaced[0], replaced[1], 1)
				}
			}
			want := strings.Split(prompt, "\n")
			if c.Call == "work" {
				want[len(want)-1] = withListedFiles(t, want[len(want)-1])
			}
			lines := strings.Split(got, "\n")
			if len(lines) != len(want) {
				t.Fatalf("the prompt has %d lines, want %d:\n%s", len(lines), len(want), got)
			}
			for i, line := range lines {
				if strings.HasPrefix(want[i], "{") {
					if err := sameJSON(line, want[i]); err != nil {
						t.Errorf("line %d: %v\n got %s\nwant %s", i+1, err, line, want[i])
					}
				} else if line != want[i] {
					t.Errorf("line %d:\n got %q\nwant %q", i+1, line, want[i])
				}
			}
		})
	}
}

// ordered is a decoded JSON value whose objects keep their key order.
type ordered struct {
	keys   []string
	values map[string]ordered
	items  []ordered
	scalar any
	kind   byte
}

func parseOrdered(decoder *json.Decoder) (ordered, error) {
	token, err := decoder.Token()
	if err != nil {
		return ordered{}, err
	}
	switch token {
	case json.Delim('{'):
		value := ordered{kind: '{', values: map[string]ordered{}}
		for decoder.More() {
			key, err := decoder.Token()
			if err != nil {
				return ordered{}, err
			}
			item, err := parseOrdered(decoder)
			if err != nil {
				return ordered{}, err
			}
			value.keys = append(value.keys, key.(string))
			value.values[key.(string)] = item
		}
		_, err := decoder.Token()
		return value, err
	case json.Delim('['):
		value := ordered{kind: '['}
		for decoder.More() {
			item, err := parseOrdered(decoder)
			if err != nil {
				return ordered{}, err
			}
			value.items = append(value.items, item)
		}
		_, err := decoder.Token()
		return value, err
	}
	return ordered{kind: 's', scalar: token}, nil
}

func sameJSON(got, want string) error {
	parse := func(text string) (ordered, error) {
		decoder := json.NewDecoder(bytes.NewReader([]byte(text)))
		decoder.UseNumber()
		return parseOrdered(decoder)
	}
	g, err := parse(got)
	if err != nil {
		return fmt.Errorf("not JSON: %w", err)
	}
	w, err := parse(want)
	if err != nil {
		return fmt.Errorf("the TypeScript line is not JSON: %w", err)
	}
	return compare("$", g, w)
}

func compare(path string, got, want ordered) error {
	if got.kind != want.kind {
		return fmt.Errorf("%s: a different kind of value", path)
	}
	switch got.kind {
	case 's':
		if got.scalar != want.scalar {
			return fmt.Errorf("%s: %v, want %v", path, got.scalar, want.scalar)
		}
	case '[':
		if len(got.items) != len(want.items) {
			return fmt.Errorf("%s: %d items, want %d", path, len(got.items), len(want.items))
		}
		for i := range got.items {
			if err := compare(fmt.Sprintf("%s[%d]", path, i), got.items[i], want.items[i]); err != nil {
				return err
			}
		}
	case '{':
		if !slices.Equal(slices.Sorted(slices.Values(got.keys)), slices.Sorted(slices.Values(want.keys))) {
			return fmt.Errorf("%s: keys %v, want %v", path, got.keys, want.keys)
		}
		if !slices.Equal(got.keys, want.keys) && !slices.IsSorted(got.keys) {
			return fmt.Errorf("%s: key order %v, want %v", path, got.keys, want.keys)
		}
		for _, key := range got.keys {
			if err := compare(path+"."+key, got.values[key], want.values[key]); err != nil {
				return err
			}
		}
	}
	return nil
}
