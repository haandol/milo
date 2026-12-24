package workscope

import (
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The citation rules every claim of a candidate uses. No TypeScript test calls them directly; the API tests
// reach them through each candidate. These cases pin the edges the candidates can reach, and the fixture
// records the TypeScript answer for each.

func TestEvidenceBindsClaimsToExactBytes(t *testing.T) {
	for _, c := range []struct {
		name  string
		valid bool
	}{
		{"none", false},
		{"one exact", true},
		{"empty quote", false},
		{"absent quote", false},
		{"other digest", false},
		{"missing file", false},
		{"several exact", true},
		{"one of several stale", false},
		{"repeated path keeps the first", true},
		{"repeated path ignores the second", false},
		{"repeated path among several", false},
		{"unreadable file", false},
	} {
		if got := result[bool](t, "evidence/"+c.name, "validEvidence"); got != c.valid {
			t.Errorf("%s: valid %v", c.name, got)
		}
	}
}

func TestOnlyAcceptedIndexedDecisionsAreContracts(t *testing.T) {
	for _, c := range []struct {
		name     string
		accepted bool
	}{
		{"one exact", true},
		{"undated accepted", true},
		{"code among contracts", true},
		{"draft", false},
		{"index disagrees with document", false},
		{"other digest", false},
		{"index malformed date", false},
		{"index trailing space", false},
		{"index lowercase", false},
		{"unreadable index", false},
		{"index without categories", false},
		{"category without decisions", false},
		{"null decisions", false},
		{"null record first", false},
		{"empty index", false},
		{"decisions as one record", true},
		{"accepted record beside a proposed one", true},
	} {
		if got := result[bool](t, "evidence/"+c.name, "hasAcceptedContractEvidence"); got != c.accepted {
			t.Errorf("%s: accepted %v", c.name, got)
		}
	}
}

func TestCitationsOfEitherContract(t *testing.T) {
	content := "Only authorized users may read orders."
	snapshot := runtime.RuntimeSnapshot{SHA: "s", Complete: true, Files: []runtime.RuntimeSnapshotFile{
		{Path: "a.md", Content: &content, Digest: "d", Encoding: "utf8", Kind: runtime.RuntimeSnapshotFileKindText},
	}}
	if !ValidEvidence([]runtime.Evidence{{Path: "a.md", Digest: "d", Quote: "authorized"}}, snapshot) ||
		!ValidEvidence([]cstore.Evidence{{Path: "a.md", Digest: "d", Quote: "authorized"}}, snapshot) {
		t.Error("a citation of either contract does not bind the same bytes")
	}
	if files := SnapshotFilesByPath(snapshot); len(files) != 1 || files["a.md"].Digest != "d" {
		t.Errorf("%v", files)
	}
}
