package runner

import (
	"encoding/json"
	"strings"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

func fixedFiles(paths ...string) []contract.RuntimeSnapshotFile {
	files := make([]contract.RuntimeSnapshotFile, len(paths))
	for i, path := range paths {
		files[i] = contract.RuntimeSnapshotFile{Path: path, Digest: digest(path)}
	}
	return files
}

func TestEveryFixedFileGetsTheClosestCoverageEntry(t *testing.T) {
	t.Parallel()
	entry := func(path string, status contract.ECoverageStatus, reason string) contract.CandidateCoverage {
		return contract.CandidateCoverage{Path: path, Status: status, Reason: reason}
	}
	const analyzed, excluded, unknown = contract.Analyzed, contract.ECoverageStatusExcluded, contract.ECoverageStatusUnknown
	files := fixedFiles("README.md", "web/a.ts", "web/gen/b.ts", "web/gen/c.ts", "webapp/d.ts")
	equal(t, "coverage", coverFixedFiles([]contract.CandidateCoverage{
		entry("web/**", analyzed, "Read."),
		entry("web/gen/**", excluded, "Generated."),
		entry("web/gen/c.ts", unknown, "Unclear."),
		// It accounts for no file, so it changes nothing.
		entry("gone/**", analyzed, "Read."),
	}, files), []contract.CandidateCoverage{
		entry("README.md", unknown, uncoveredReason),
		entry("web/a.ts", analyzed, "Read."),
		entry("web/gen/b.ts", excluded, "Generated."),
		entry("web/gen/c.ts", unknown, "Unclear."),
		entry("webapp/d.ts", unknown, uncoveredReason),
	})
	// A repeated path and a file the source does not have reach the control service, which refuses them.
	for _, wrong := range [][]contract.CandidateCoverage{
		{entry("README.md", analyzed, "Read."), entry("README.md", excluded, "Generated.")},
		{entry("README.md", analyzed, "Read."), entry("missing.md", analyzed, "Read.")},
	} {
		if got := coverFixedFiles(wrong, fixedFiles("README.md")); len(got) != 2 {
			t.Errorf("coverage = %v, want the unaccountable entry kept", got)
		}
	}
}

func TestEvidenceOfAFixedFileGetsTheFilesOwnDigest(t *testing.T) {
	t.Parallel()
	answer := `{"list":[{"path":"a.md","digest":"fixed","quote":"<q> & 1.50"},{"path":"@request","digest":"kept","quote":"q"}],` +
		`"nested":{"evidence":[{"path":"a.md","digest":"wrong","quote":"q"},{"path":"b.md","digest":"fixed","quote":"q"}]},` +
		`"other":{"path":"a.md","digest":"not evidence"},"number":1.50}`
	var got, want any
	if err := json.Unmarshal([]byte(citeFixedFiles(answer, fixedFiles("a.md"))), &got); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal([]byte(strings.NewReplacer(`"digest":"fixed","quote":"<q>`, `"digest":"`+digest("a.md")+`","quote":"<q>`,
		`"wrong"`, `"`+digest("a.md")+`"`).Replace(answer)), &want); err != nil {
		t.Fatal(err)
	}
	equal(t, "answer", got, want)
	if text := citeFixedFiles("not json", fixedFiles("a.md")); text != "not json" {
		t.Errorf("text = %q", text)
	}
}
