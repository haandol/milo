package baseline

import (
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

func TestReviewedDocumentsAreTheHarnessDecisionAndFactoryDefinitionFiles(t *testing.T) {
	for _, path := range []string{
		"AGENTS.md", "DESIGN.md", "docs/development.md", ".codex/config.toml", "docs/adr/.mapping.json",
		"docs/adr/orders/0001-order.md", "docs/adr/orders/decision-log.md", "MILO.md", ".milo/factory/MILO.md",
		"sub/AGENTS.md", "AGENTS.override.md", "services/api/AGENTS.override.md", ".codex/prompts/review.md",
		".agents/skills/release/SKILL.md",
	} {
		if !ReviewedDocument(path) {
			t.Errorf("%s is not a reviewed document", path)
		}
	}
	for _, path := range []string{
		"src/order.ts", "docs/guide.md", "README.md", "docs/adr", "sub/MILO.md", "package.json", ".milo", ".codex",
		"docs/AGENTS.md.bak", "MY_AGENTS.md",
	} {
		if ReviewedDocument(path) {
			t.Errorf("%s is a reviewed document", path)
		}
	}
}

func TestChangedPathsListsAddedRemovedAndChangedFilesInOrder(t *testing.T) {
	base := tree(file("b.md", ptr("B\n")), file("a.md", ptr("A\n")), file("gone.md", ptr("G\n")), file("same.md", ptr("S\n")))
	head := tree(file("same.md", ptr("S\n")), file("a.md", ptr("A\n"), mode(runtime.The100755)), file("b.md", ptr("B2\n")),
		file("new.md", ptr("N\n")))
	paths, ok := ChangedPaths(base, head)
	if !ok || !reflect.DeepEqual(paths, []string{"a.md", "b.md", "gone.md", "new.md"}) {
		t.Fatalf("%v %v", paths, ok)
	}
	if paths, ok := ChangedPaths(base, base); !ok || paths == nil || len(paths) != 0 {
		t.Fatalf("an unchanged tree: %v %v", paths, ok)
	}
}

func TestChangedPathsCannotBeStatedForAnUnclearTree(t *testing.T) {
	base := tree(file("a.md", ptr("A\n")))
	if _, ok := ChangedPaths(incomplete(base), base); ok {
		t.Error("an incomplete tree was compared")
	}
	if _, ok := ChangedPaths(base, tree(file("a.md", ptr("A\n")), file("a.md", ptr("B\n")))); ok {
		t.Error("a tree repeating a path was compared")
	}
}
