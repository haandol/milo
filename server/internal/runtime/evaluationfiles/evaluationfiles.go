// Package evaluationfiles holds the files of an independent evaluation: the plan file that is the evaluator's
// whole workspace, the probe files and UI test files the evaluator writes under its evaluation directory, and
// the judgement of whether the probe writer stayed inside that directory.
//
// Probe files and UI test files are model output: they are read back only from inside the evaluation
// directory, within a size limit, and probe files are placed only inside the workspace a probe runs in. A UI
// test file never makes an evaluation invalid; what the runner cannot take is reported as refused.
package evaluationfiles

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/prompts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// ProbeTimeout is the longest a probe runs; a probe that runs longer proves nothing.
const ProbeTimeout = 120 * time.Second

// ProbeOutputChars is how much of the end of a probe's output its receipt keeps, in UTF-16 code units as a
// JavaScript string slice counts them.
const ProbeOutputChars = 2_000

// probeBytes is the most UTF-8 bytes the probe files of one evaluation hold together.
const probeBytes = 200_000

// planFile is the only file an evaluator's workspace starts with.
const planFile = "PLAN.json"

// Error is an evaluation input or probe the runtime refused, with the runtime contract's error code. Its
// message is the code alone, so it never carries file content or paths.
type Error struct {
	Code runtime.RuntimeError
}

func (e *Error) Error() string { return string(e.Code) }

func invalidInput() error { return &Error{Code: runtime.InvalidInput} }

// ErrMalformedProbe is a probe that does not have the contract's shape: a scenario identity, one to ten files
// under the evaluation directory and a command of one to fifty arguments, each within its length limit.
var ErrMalformedProbe = errors.New("the probe does not match the contract")

// ReadProbes reads the declared probe files from the evaluator's workspace. A probe of a scenario outside
// scenarios, or of a scenario that already has one, is skipped; a probe's repeated paths are read once. A file
// that does not resolve inside the evaluation directory, or files over the evaluation's size limit together,
// are invalid_input; a probe of another shape is ErrMalformedProbe.
func ReadProbes(
	workspacePath string,
	declared []runtime.EvaluationProbesOutputProbe,
	scenarios []string,
) ([]runtime.EvaluationProbe, error) {
	probes := []runtime.EvaluationProbe{}
	absolute, err := filepath.Abs(workspacePath)
	if err != nil {
		return nil, fmt.Errorf("resolve the evaluation workspace: %w", err)
	}
	base, err := filepath.EvalSymlinks(absolute)
	if err != nil {
		return nil, fmt.Errorf("resolve the evaluation workspace: %w", err)
	}
	total := 0
	for _, item := range declared {
		if !contains(scenarios, item.ScenarioID) || hasProbe(probes, item.ScenarioID) {
			continue
		}
		files := []runtime.EvaluationProbeFile{}
		seen := map[string]bool{}
		for _, path := range item.Paths {
			if seen[path] {
				continue
			}
			seen[path] = true
			target, err := filepath.EvalSymlinks(filepath.Join(base, path))
			if err != nil {
				return nil, invalidInput()
			}
			relative, err := filepath.Rel(base, target)
			if err != nil || strings.HasPrefix(relative, "..") || !strings.HasPrefix(relative, ".milo-evaluation") {
				return nil, invalidInput()
			}
			raw, err := os.ReadFile(target)
			if err != nil {
				return nil, fmt.Errorf("read a probe file: %w", err)
			}
			content := jsjson.DecodeUTF8(raw)
			total += len(content)
			if total > probeBytes {
				return nil, invalidInput()
			}
			files = append(files, runtime.EvaluationProbeFile{Path: path, Content: content})
		}
		probe := runtime.EvaluationProbe{ScenarioID: item.ScenarioID, Files: files, Command: item.Command}
		if err := ValidateProbe(probe); err != nil {
			return nil, err
		}
		probes = append(probes, probe)
	}
	return probes, nil
}

func contains(items []string, item string) bool {
	for _, candidate := range items {
		if candidate == item {
			return true
		}
	}
	return false
}

func hasProbe(probes []runtime.EvaluationProbe, scenarioID string) bool {
	for _, probe := range probes {
		if probe.ScenarioID == scenarioID {
			return true
		}
	}
	return false
}

// ValidateProbe checks a probe against the contract, including the rules its schema states only in code: each
// file is a repository path under the evaluation directory, and every length counts UTF-16 code units. A probe
// that does not match is ErrMalformedProbe.
func ValidateProbe(probe runtime.EvaluationProbe) error {
	// The validation's own message may quote the probe, so only the category is returned.
	raw, err := json.Marshal(probe)
	if err != nil || runtime.Validate("evaluationProbe", raw) != nil {
		return ErrMalformedProbe
	}
	if length := jsjson.DecodedLength(probe.ScenarioID); length < 1 || length > 200 {
		return ErrMalformedProbe
	}
	for _, file := range probe.Files {
		if !probePath(file.Path) || jsjson.DecodedLength(file.Content) > probeBytes {
			return ErrMalformedProbe
		}
	}
	for _, argument := range probe.Command {
		if length := jsjson.DecodedLength(argument); length < 1 || length > 1000 {
			return ErrMalformedProbe
		}
	}
	return nil
}

// probePath reports whether path is a relative repository path inside the evaluation directory: at most 2000
// UTF-16 code units, not absolute, without a backslash, an empty, `.` or `..` segment or a control character,
// and longer than the directory's own name.
func probePath(path string) bool {
	if length := jsjson.DecodedLength(path); length < 1 || length > 2000 {
		return false
	}
	if strings.HasPrefix(path, "/") || strings.Contains(path, `\`) {
		return false
	}
	for _, part := range strings.Split(path, "/") {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	for _, r := range path {
		if r < 32 {
			return false
		}
	}
	return strings.HasPrefix(path, domain.EvaluationDirectory) && len(path) > len(domain.EvaluationDirectory)
}

// PlaceProbe writes a probe's files into the workspace at workspacePath, creating their directories; a file
// whose path leaves the workspace is invalid_input. Directories are created private to the runtime and new
// files readable only by it.
func PlaceProbe(workspacePath string, probe runtime.EvaluationProbe) error {
	for _, file := range probe.Files {
		target := filepath.Join(workspacePath, file.Path)
		relative, err := filepath.Rel(workspacePath, target)
		if err != nil || strings.HasPrefix(relative, "..") {
			return invalidInput()
		}
		if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
			return fmt.Errorf("place a probe file: %w", err)
		}
		if err := os.WriteFile(target, []byte(file.Content), 0o600); err != nil {
			return fmt.Errorf("place a probe file: %w", err)
		}
	}
	return nil
}

// EvaluationDocument is the evaluator's whole input: every scenario of the adopted plan, in the plan's order,
// with its approved wording from the frozen scope, its interface and its test method. The plan's free-text
// notes and re-plan feedback, written by a planner that read the code and, on a re-plan, the candidate, stay
// out, as does everything else of the request, the repository and the candidate. A plan that names a scenario
// twice or names one the scope does not approve is invalid_input.
func EvaluationDocument(
	plan runtime.EvaluationPlan,
	approved []runtime.BusinessScenario,
) (prompts.EvaluationDocument, error) {
	seen := map[string]bool{}
	for _, planned := range plan.Scenarios {
		if seen[planned.ScenarioID] {
			return prompts.EvaluationDocument{}, invalidInput()
		}
		seen[planned.ScenarioID] = true
	}
	scenarios := make([]prompts.EvaluatedScenario, 0, len(plan.Scenarios))
	for _, planned := range plan.Scenarios {
		scenario, ok := approvedScenario(approved, planned.ScenarioID)
		if !ok {
			return prompts.EvaluationDocument{}, invalidInput()
		}
		scenarios = append(scenarios, prompts.EvaluatedScenario{
			ScenarioID:      scenario.ID,
			Criterion:       scenario.Criterion,
			Input:           scenario.Input,
			ExpectedOutcome: scenario.ExpectedOutcome,
			Behavior:        scenario.Behavior,
			Interface:       planned.Interface,
			TestMethod:      planned.TestMethod,
		})
	}
	return prompts.EvaluationDocument{Scenarios: scenarios}, nil
}

func approvedScenario(approved []runtime.BusinessScenario, id string) (runtime.BusinessScenario, bool) {
	for _, scenario := range approved {
		if scenario.ID == id {
			return scenario, true
		}
	}
	return runtime.BusinessScenario{}, false
}

// PlanSnapshot is a start point that holds only the plan file, so the evaluator's workspace has nothing of the
// repository. The file is the document's JSON as the TypeScript runtime writes it, indented by two spaces with
// a final newline, under the all-zero commit.
func PlanSnapshot(document prompts.EvaluationDocument) (runtime.RuntimeSnapshot, error) {
	content, err := stringifyIndented(document)
	if err != nil {
		return runtime.RuntimeSnapshot{}, err
	}
	sum := sha256.Sum256([]byte(content))
	mode := runtime.The100644
	return runtime.RuntimeSnapshot{
		SHA:      strings.Repeat("0", 40),
		Complete: true,
		Files: []runtime.RuntimeSnapshotFile{{
			Path:     planFile,
			Content:  &content,
			Digest:   hex.EncodeToString(sum[:]),
			Encoding: runtime.Utf8,
			Kind:     runtime.RuntimeSnapshotFileKindText,
			Reason:   nil,
			Mode:     &mode,
		}},
	}, nil
}

// stringifyIndented writes value as JSON.stringify(value, null, 2) followed by a newline: no HTML escaping,
// and U+2028 and U+2029 written as they are.
func stringifyIndented(value any) (string, error) {
	var b bytes.Buffer
	encoder := json.NewEncoder(&b)
	encoder.SetEscapeHTML(false)
	encoder.SetIndent("", "  ")
	if err := encoder.Encode(value); err != nil {
		return "", fmt.Errorf("write the plan file: %w", err)
	}
	raw := b.String()
	var out strings.Builder
	out.Grow(len(raw))
	for i := 0; i < len(raw); i++ {
		if raw[i] == '\\' && i+1 < len(raw) {
			switch raw[i+1 : min(i+6, len(raw))] {
			case "u2028":
				out.WriteString("\u2028")
				i += 5
				continue
			case "u2029":
				out.WriteString("\u2029")
				i += 5
				continue
			}
			out.WriteString(raw[i : i+2])
			i++
			continue
		}
		out.WriteByte(raw[i])
	}
	return out.String(), nil
}

// Confined reports whether the probe writer changed nothing but its evaluation directory: every file it started
// with is as it was, and every new file is under the directory. A tree that can no longer be read was not
// confined either.
func Confined(w *workspace.Workspace, before workspace.Tree) bool {
	after, err := w.Tree()
	if err != nil || !workspace.UnchangedSource(before, after) {
		return false
	}
	for path := range after {
		if _, ok := before[path]; !ok && !strings.HasPrefix(path, domain.EvaluationDirectory) {
			return false
		}
	}
	return true
}
