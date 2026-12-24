package baseline

import (
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// testdata/typescript-cases.json holds what the TypeScript rules answer for the inputs the TypeScript tests
// use and for the JavaScript edges they reach: the recorded TypeScript behavior. Each case is a rule call with
// its arguments as JSON and the TypeScript result.
type fixtureCase struct {
	Name   string          `json:"name"`
	Call   string          `json:"call"`
	Args   json.RawMessage `json:"args"`
	Result json.RawMessage `json:"result"`
}

// guidanceResult is what the baseline candidate rules answer for a candidate's changes: the guidance texts after
// them, the checks they leave undocumented and each change's artifact kind.
type guidanceResult struct {
	Texts        []*string                       `json:"texts"`
	Undocumented []cstore.DevelopmentCheck       `json:"undocumented"`
	Artifacts    []cstore.BaselineChangeArtifact `json:"artifacts"`
}

var guidanceFiles = []string{"AGENTS.md", "docs/development.md"}

func decode(t *testing.T, raw json.RawMessage, out any) {
	t.Helper()
	if err := json.Unmarshal(raw, out); err != nil {
		t.Fatalf("the fixture does not decode: %v", err)
	}
}

func run(t *testing.T, c fixtureCase) any {
	t.Helper()
	switch c.Call {
	case "sameSourceFile":
		var args struct{ Prior, Next *runtime.RuntimeSnapshotFile }
		decode(t, c.Args, &args)
		return SameSourceFile(args.Prior, args.Next)
	case "changesBetween":
		var args struct {
			Base, Head runtime.RuntimeSnapshot
			Leave      []string
		}
		decode(t, c.Args, &args)
		leave := map[string]bool{}
		for _, path := range args.Leave {
			leave[path] = true
		}
		changes, ok := ChangesBetween(args.Base, args.Head, leave)
		if !ok {
			return nil
		}
		return changes
	case "treeIsSourcePlusChanges":
		var args struct {
			Source, Tree runtime.RuntimeSnapshot
			Changes      []cstore.FileChange
		}
		decode(t, c.Args, &args)
		return TreeIsSourcePlusChanges(args.Source, args.Changes, args.Tree)
	case "changeKeepsSource":
		var args struct {
			Change cstore.FileChange
			File   *runtime.RuntimeSnapshotFile
		}
		decode(t, c.Args, &args)
		return ChangeKeepsSource(args.Change, args.File)
	case "resultingText":
		var args struct {
			Source  runtime.RuntimeSnapshot
			Changes []cstore.FileChange
			Path    string
		}
		decode(t, c.Args, &args)
		return ResultingText(args.Source, args.Changes, args.Path)
	case "undocumentedChecks":
		var args struct {
			Checks   []cstore.DevelopmentCheck
			Guidance []*string
		}
		decode(t, c.Args, &args)
		return UndocumentedChecks(args.Checks, args.Guidance)
	case "guidance":
		var args struct {
			Snapshot runtime.RuntimeSnapshot
			Changes  []cstore.FileChange
			Checks   []cstore.DevelopmentCheck
		}
		decode(t, c.Args, &args)
		result := guidanceResult{Artifacts: []cstore.BaselineChangeArtifact{}}
		for _, path := range guidanceFiles {
			result.Texts = append(result.Texts, ResultingText(args.Snapshot, args.Changes, path))
		}
		result.Undocumented = UndocumentedChecks(args.Checks, result.Texts)
		for _, change := range args.Changes {
			result.Artifacts = append(result.Artifacts, HarnessArtifact(change.Path))
		}
		return result
	case "acceptedDecisionPaths":
		var args struct{ Snapshot runtime.RuntimeSnapshot }
		decode(t, c.Args, &args)
		return AcceptedDecisionPaths(args.Snapshot)
	}
	t.Fatalf("the fixture calls an unknown rule %q", c.Call)
	return nil
}

var (
	loaded     []fixtureCase
	loadedOnce sync.Once
	loadErr    error
)

func cases(t *testing.T) []fixtureCase {
	t.Helper()
	loadedOnce.Do(func() {
		var f struct{ Cases []fixtureCase }
		data, err := os.ReadFile("testdata/typescript-cases.json")
		if err == nil {
			err = json.Unmarshal(data, &f)
		}
		loaded, loadErr = f.Cases, err
	})
	if loadErr != nil {
		t.Fatal(loadErr)
	}
	return loaded
}

// sameAsTypeScript compares a Go answer with the TypeScript one. The accepted decision paths are a set, which
// the TypeScript rule lists in its insertion order.
func sameAsTypeScript(t *testing.T, c fixtureCase, got any) {
	t.Helper()
	if paths, ok := got.(map[string]bool); ok {
		var want []string
		decode(t, c.Result, &want)
		var have []string
		for path := range paths {
			have = append(have, path)
		}
		slices.Sort(have)
		slices.Sort(want)
		if !slices.Equal(have, want) {
			t.Errorf("%s %s:\n Go answers         %q\n TypeScript answers %q", c.Call, c.Name, have, want)
		}
		return
	}
	data, err := json.Marshal(got)
	if err != nil {
		t.Fatal(err)
	}
	var have, want any
	decode(t, data, &have)
	decode(t, c.Result, &want)
	if !reflect.DeepEqual(have, want) {
		t.Errorf("%s %s:\n Go answers         %s\n TypeScript answers %s", c.Call, c.Name, data, c.Result)
	}
}

// result answers the named fixture case with the Go rules and checks that it equals the TypeScript result.
func result[T any](t *testing.T, name, call string) T {
	t.Helper()
	for _, c := range cases(t) {
		if c.Name == name && c.Call == call {
			got := run(t, c)
			sameAsTypeScript(t, c, got)
			value, _ := got.(T)
			return value
		}
	}
	t.Fatalf("the fixture has no %s case %q", call, name)
	var zero T
	return zero
}

func TestEveryRuleAnswersAsTypeScript(t *testing.T) {
	all := cases(t)
	if len(all) == 0 {
		t.Fatal("the fixture has no cases")
	}
	for _, c := range all {
		sameAsTypeScript(t, c, run(t, c))
	}
}
