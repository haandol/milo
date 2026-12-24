package factoryloopdomain

import (
	"encoding/json"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// typescriptLoop is testdata/typescript-loop.json: what the TypeScript factory loop rules answered and how the
// TypeScript definition parser read every definition text the Go tests parse: the recorded TypeScript behavior.
type typescriptLoop struct {
	BaseFiles           map[string]string `json:"baseFiles"`
	DefaultInstructions string            `json:"defaultInstructions"`
	DefaultDefinition   string            `json:"defaultDefinition"`
	DefaultSettings     json.RawMessage   `json:"defaultSettings"`
	Parses              []struct {
		Text       string             `json:"text"`
		Goal       cstore.FactoryGoal `json:"goal"`
		Valid      bool               `json:"valid"`
		Definition json.RawMessage    `json:"definition"`
		Body       string             `json:"body"`
	} `json:"parses"`
	Candidates struct {
		First          json.RawMessage `json:"first"`
		Active         json.RawMessage `json:"active"`
		Second         json.RawMessage `json:"second"`
		Settings       json.RawMessage `json:"settings"`
		SettingsActive json.RawMessage `json:"settingsActive"`
		Clearing       struct {
			Definition json.RawMessage `json:"definition"`
			Body       string          `json:"body"`
		} `json:"clearing"`
		Cleared json.RawMessage `json:"cleared"`
	} `json:"candidates"`
	Profiles []struct {
		Name     string          `json:"name"`
		Product  json.RawMessage `json:"product"`
		Settings json.RawMessage `json:"settings"`
		Profile  json.RawMessage `json:"profile"`
	} `json:"profiles"`
	Same []struct {
		Name string          `json:"name"`
		A    json.RawMessage `json:"a"`
		B    json.RawMessage `json:"b"`
		Same bool            `json:"same"`
	} `json:"same"`
	Parts struct {
		Text      string          `json:"text"`
		Inherited json.RawMessage `json:"inherited"`
		Over      struct {
			Operations json.RawMessage `json:"operations"`
			Settings   json.RawMessage `json:"settings"`
		} `json:"over"`
		Alone struct {
			Settings json.RawMessage `json:"settings"`
		} `json:"alone"`
	} `json:"parts"`
	Request      struct{ Title, Body string } `json:"request"`
	EmptyRequest struct{ Title, Body string } `json:"emptyRequest"`
	Analysis     struct {
		Input struct {
			Points     []cstore.ImprovementPoint `json:"points"`
			Kept       []cstore.EvaluationCase   `json:"kept"`
			BaselineID string                    `json:"baselineId"`
			SourceSHA  string                    `json:"sourceSha"`
			OntologyID *string                   `json:"ontologyId"`
		} `json:"input"`
		Output json.RawMessage `json:"output"`
	} `json:"analysis"`
}

var (
	loopOnce    sync.Once
	loopFixture typescriptLoop
	loopErr     error
)

func recordedLoop(t *testing.T) *typescriptLoop {
	t.Helper()
	loopOnce.Do(func() {
		raw, err := os.ReadFile("testdata/typescript-loop.json")
		if err != nil {
			loopErr = err
			return
		}
		loopErr = json.Unmarshal(raw, &loopFixture)
	})
	if loopErr != nil {
		t.Fatal(loopErr)
	}
	return &loopFixture
}

// recordedParser reads a definition text as the TypeScript parser did; a text the fixture lacks fails the
// test, so every text a test parses is one the TypeScript parser read.
func recordedParser(t *testing.T) DefinitionParser {
	fixture := recordedLoop(t)
	return func(text string, goal cstore.FactoryGoal) (runtime.FactoryDefinition, string, bool) {
		t.Helper()
		for _, parsed := range fixture.Parses {
			if parsed.Text != text || parsed.Goal != goal {
				continue
			}
			if !parsed.Valid {
				return runtime.FactoryDefinition{}, "", false
			}
			var definition runtime.FactoryDefinition
			if err := json.Unmarshal(parsed.Definition, &definition); err != nil {
				t.Fatal(err)
			}
			return definition, parsed.Body, true
		}
		t.Fatalf("the fixture has no %s parse of %q; add it to testdata/generate-loop.ts", goal, text)
		return runtime.FactoryDefinition{}, "", false
	}
}

// tokenLine is the default definition's line of the token limit, which the recorded TypeScript definition predates:
// a definition Milo writes fills every key it takes with its default, and the token limit became one of them.
var tokenLine = "  tokens: " + itoa(domain.DefaultTokenLimit) + "\n"

// recordedDefault is the default definition without its token limit line: the text the TypeScript server wrote.
func recordedDefault() string { return strings.Replace(DefaultFactoryLoopDefinition, tokenLine, "", 1) }

// parsedDefault is the default definition as the recorded parser read its recorded text, with the token limit its
// line adds, and its body.
func parsedDefault(t *testing.T) (runtime.FactoryDefinition, string) {
	t.Helper()
	definition, body, ok := recordedParser(t)(recordedDefault(), cstore.Factory)
	if !ok {
		t.Fatal("the recorded default definition is invalid")
	}
	limits := definition.Limits.Value
	limits.Tokens = schemaset.Of[int64](domain.DefaultTokenLimit)
	definition.Limits = schemaset.Of(limits)
	return definition, body
}

func decodeAs[T any](t *testing.T, raw json.RawMessage) T {
	t.Helper()
	var value T
	if err := json.Unmarshal(raw, &value); err != nil {
		t.Fatal(err)
	}
	return value
}

// canonical is the JSON of a Go value or of recorded JSON with every object's keys sorted.
func canonical(t *testing.T, value any) string {
	t.Helper()
	raw, ok := value.(json.RawMessage)
	if !ok {
		var err error
		if raw, err = json.Marshal(value); err != nil {
			t.Fatal(err)
		}
	}
	tree, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return profiledomain.Canonical(tree)
}

func sameJSON(t *testing.T, got any, want json.RawMessage) {
	t.Helper()
	if g, w := canonical(t, got), canonical(t, want); g != w {
		t.Fatalf("got  %s\nwant %s", g, w)
	}
}

// snapshotOf is the complete snapshot of files, each held as UTF-8 text.
func snapshotOf(files map[string]string) runtime.RuntimeSnapshot {
	paths := make([]string, 0, len(files))
	for path := range files {
		paths = append(paths, path)
	}
	slices.Sort(paths)
	snapshot := runtime.RuntimeSnapshot{SHA: strings.Repeat("b", 40), Complete: true}
	for _, path := range paths {
		content := files[path]
		snapshot.Files = append(snapshot.Files, runtime.RuntimeSnapshotFile{
			Path: path, Content: &content, Encoding: runtime.Utf8, Kind: runtime.RuntimeSnapshotFileKindText,
		})
	}
	return snapshot
}

// withBase are the base files of the API test fixtures with files over them.
func withBase(t *testing.T, files map[string]string) map[string]string {
	merged := map[string]string{}
	for path, content := range recordedLoop(t).BaseFiles {
		merged[path] = content
	}
	for path, content := range files {
		merged[path] = content
	}
	return merged
}

// change writes content to path; nil deletes it.
func fileChange(path string, content *string) cstore.FileChange {
	return cstore.FileChange{Path: path, Content: content, Encoding: cstore.Utf8}
}

func str(value string) *string { return &value }

// definition is a factory definition file of front matter and a body.
func definition(front string, body ...string) string {
	text := "Work carefully."
	if len(body) > 0 {
		text = body[0]
	}
	return "---\n" + front + "\n---\n" + text + "\n"
}

func checks(pairs ...[]string) []cstore.DevelopmentCheck {
	result := []cstore.DevelopmentCheck{}
	for _, pair := range pairs {
		result = append(result, cstore.DevelopmentCheck{Name: pair[0], Command: pair[1:]})
	}
	return result
}

type runtimeDefinition = runtime.FactoryDefinition

func mustJSON(t *testing.T, value any) json.RawMessage {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}
