package reviewdomain

import (
	"encoding/json"
	"os"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// checkChanges is testdata/check-changes.json: what the TypeScript test-change, check-change and business-boundary
// rules answered for fixed inputs, and the parses they made: the recorded TypeScript behavior.
type checkChanges struct {
	Assertions []struct {
		Patch        string `json:"patch"`
		Added        int    `json:"added"`
		Deleted      int    `json:"deleted"`
		DeletedLines int    `json:"deletedLines"`
	} `json:"assertions"`
	Scripts []struct {
		Content *string  `json:"content"`
		Text    *string  `json:"text"`
		Names   []string `json:"names"`
	} `json:"scripts"`
	Jobs []struct {
		Path    string   `json:"path"`
		Content string   `json:"content"`
		Jobs    []string `json:"jobs"`
	} `json:"jobs"`
	Named []struct {
		Value string `json:"value"`
		Name  string `json:"name"`
		Names bool   `json:"names"`
	} `json:"named"`
	Declared []struct {
		Jobs     []string `json:"jobs"`
		Name     string   `json:"name"`
		Declares bool     `json:"declares"`
	} `json:"declared"`
	Removed []struct {
		File     cstore.DiffFile `json:"file"`
		Before   *string         `json:"before"`
		After    *string         `json:"after"`
		Required []string        `json:"required"`
		Removed  []string        `json:"removed"`
	} `json:"removed"`
	Gates []struct {
		Text  string   `json:"text"`
		Gates []string `json:"gates"`
	} `json:"gates"`
	DefinitionRemovals []struct {
		Before  *string  `json:"before"`
		After   *string  `json:"after"`
		Kept    bool     `json:"kept"`
		Removed []string `json:"removed"`
	} `json:"definitionRemovals"`
	Boundaries []struct {
		Ontology *cstore.Ontology `json:"ontology"`
		Paths    []string         `json:"paths"`
		Contexts []string         `json:"contexts"`
		Unmapped []string         `json:"unmapped"`
	} `json:"boundaries"`
	recordedFacts
}

func loadCheckChanges(t *testing.T) (*checkChanges, Readers) {
	t.Helper()
	raw, err := os.ReadFile("testdata/check-changes.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture checkChanges
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	return &fixture, recordedReaders(t, &fixture.recordedFacts)
}

func TestCountsAssertionAndDeletedLinesAsTypeScript(t *testing.T) {
	fixture, _ := loadCheckChanges(t)
	for _, item := range fixture.Assertions {
		got := [3]int{AssertionLines(item.Patch, '+'), AssertionLines(item.Patch, '-'), DeletedLines(item.Patch)}
		if want := [3]int{item.Added, item.Deleted, item.DeletedLines}; got != want {
			t.Errorf("%q: %v, want %v", item.Patch, got, want)
		}
	}
}

func TestReadsPackageScriptsAsTypeScript(t *testing.T) {
	fixture, _ := loadCheckChanges(t)
	for _, item := range fixture.Scripts {
		text, read := ScriptsText(item.Content)
		if read != (item.Text != nil) || read && text != *item.Text {
			t.Errorf("scripts text of %v: %q %v, want %v", item.Content, text, read, item.Text)
		}
		names, read := PackageScripts(item.Content)
		if read != (item.Names != nil) || !slices.Equal(names, item.Names) {
			t.Errorf("scripts of %v: %q %v, want %q", item.Content, names, read, item.Names)
		}
	}
}

func TestReadsPipelineJobsAsTypeScript(t *testing.T) {
	fixture, read := loadCheckChanges(t)
	for _, item := range fixture.Jobs {
		jobs, ok := PipelineJobs(item.Path, item.Content, read.YAML)
		if ok != (item.Jobs != nil) || len(jobs) != len(item.Jobs) {
			t.Errorf("%s %q: %v %v, want %q", item.Path, item.Content, jobs, ok, item.Jobs)
			continue
		}
		for _, job := range item.Jobs {
			if !jobs[job] {
				t.Errorf("%s %q lacks job %q", item.Path, item.Content, job)
			}
		}
	}
}

func TestNamesAndDeclaresRequiredChecksAsTypeScript(t *testing.T) {
	fixture, _ := loadCheckChanges(t)
	for _, item := range fixture.Named {
		if got := Names(item.Value, item.Name); got != item.Names {
			t.Errorf("names(%q, %q) = %v", item.Value, item.Name, got)
		}
	}
	for _, item := range fixture.Declared {
		jobs := map[string]bool{}
		for _, job := range item.Jobs {
			jobs[job] = true
		}
		if got := Declares(jobs, item.Name); got != item.Declares {
			t.Errorf("declares(%q, %q) = %v", item.Jobs, item.Name, got)
		}
	}
}

func TestFindsRemovedRequiredCiAsTypeScript(t *testing.T) {
	fixture, read := loadCheckChanges(t)
	for _, item := range fixture.Removed {
		if got := RemovedRequiredCi(&item.File, item.Before, item.After, item.Required, read.YAML); !slices.Equal(got, item.Removed) {
			t.Errorf("%s %v → %v: %q, want %q", item.File.Path, item.Before, item.After, got, item.Removed)
		}
	}
}

func TestFindsRemovedDefinitionGatesAsTypeScript(t *testing.T) {
	fixture, read := loadCheckChanges(t)
	for _, item := range fixture.Gates {
		gates, ok := DefinitionGates(item.Text, read.Definition)
		if ok != (item.Gates != nil) || !slices.Equal(gates, item.Gates) {
			t.Errorf("gates of %q: %q %v, want %q", item.Text, gates, ok, item.Gates)
		}
	}
	for _, item := range fixture.DefinitionRemovals {
		if got := RemovedDefinitionGates(item.Before, item.After, item.Kept, read.Definition); !slices.Equal(got, item.Removed) {
			t.Errorf("%v → %v (kept %v): %q, want %q", item.Before, item.After, item.Kept, got, item.Removed)
		}
	}
}

func TestMapsPathsToBusinessBoundariesAsTypeScript(t *testing.T) {
	fixture, _ := loadCheckChanges(t)
	for _, item := range fixture.Boundaries {
		got := BusinessBoundaries(item.Paths, item.Ontology)
		if !slices.Equal(got.Contexts, item.Contexts) || !slices.Equal(got.Unmapped, item.Unmapped) {
			t.Errorf("%q: %#v, want %q %q", item.Paths, got, item.Contexts, item.Unmapped)
		}
	}
}
