package runsdomain

import (
	"testing"

	"github.com/haandol/milo/server/internal/domain/baseline"
)

// Every file a baseline candidate may propose is one the administrator reviews in the baseline, so no
// proposed harness change goes unreviewed.
func TestEveryHarnessPathIsAReviewedDocument(t *testing.T) {
	paths := append([]string{"docs/development.md", ".codex/config.toml", "docs/adr/0001-store.md",
		"docs/adr/.mapping.json", "docs/adr/billing/0002-invoices.md", "docs/adr/"}, HarnessFiles...)
	for _, path := range paths {
		if !IsHarnessPath(path) {
			t.Fatalf("%q is not a harness path", path)
		}
		if !baseline.ReviewedDocument(path) {
			t.Errorf("harness path %q is not a reviewed document", path)
		}
	}
	for _, path := range []string{"src/main.go", "README.md", ".github/workflows/ci.yml", "docs/adr/a\nb"} {
		if IsHarnessPath(path) {
			t.Errorf("%q is a harness path", path)
		}
	}
}
