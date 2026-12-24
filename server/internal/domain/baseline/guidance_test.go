package baseline

import (
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// Ported from tests/baseline-adoption.test.ts. The API records a harness candidate's conflicts from these
// rules; recording, publication and adoption are the profile and delivery features'.

func TestCheckIsDocumentedByItsRegisteredOrFileName(t *testing.T) {
	// 'counts a check as documented when the guide spells its program as registered or by its file name'
	check := cstore.DevelopmentCheck{Name: "unit", Command: []string{"/opt/tools/vitest", "run", "tests/a b.test.ts"}}
	for _, guide := range []string{
		"Run `/opt/tools/vitest run tests/a b.test.ts` before review.",
		"Run `/opt/tools/vitest run 'tests/a b.test.ts'` before review.",
		"Run `vitest run tests/a b.test.ts` before review.",
		"Run `vitest run 'tests/a b.test.ts'` before review.",
	} {
		if got := UndocumentedChecks([]cstore.DevelopmentCheck{check}, []*string{&guide}); len(got) != 0 {
			t.Errorf("%q: %v", guide, got)
		}
	}
	// The arguments must still match, and a missing guide documents nothing.
	for _, guidance := range [][]*string{
		{ptr("Run `vitest run` before review.")},
		{ptr("Run `/usr/bin/vitest-run tests/a b.test.ts`.")},
		{nil},
	} {
		if got := UndocumentedChecks([]cstore.DevelopmentCheck{check}, guidance); !reflect.DeepEqual(got, []cstore.DevelopmentCheck{check}) {
			t.Errorf("%v", got)
		}
	}
	// A runtime contract check is judged the same way.
	if got := UndocumentedChecks([]runtime.Check{{Name: "unit", Command: check.Command}}, []*string{nil}); len(got) != 1 {
		t.Errorf("%v", got)
	}
}

func TestShellSpellingsAnswerAsTypeScript(t *testing.T) {
	// A quoted argument is written as a POSIX shell writes it; an empty command is documented by any guide.
	quoted := result[[]cstore.DevelopmentCheck](t, "checks/quoted shell", "undocumentedChecks")
	for _, check := range quoted {
		if check.Name == "quote" || check.Name == "empty" {
			t.Errorf("%s is undocumented", check.Name)
		}
	}
	if got := result[[]cstore.DevelopmentCheck](t, "checks/no document", "undocumentedChecks"); len(got) != 5 {
		t.Errorf("no document documents %v", got)
	}
}

func TestHarnessThatOmitsACheckCommandIsIncomplete(t *testing.T) {
	// 'rejects a harness whose AGENTS.md and development guide omit a registered check command'
	got := result[guidanceResult](t, "guidance/omitted check", "guidance")
	if want := []cstore.DevelopmentCheck{{Name: "test", Command: []string{"node", "--test"}}}; !reflect.DeepEqual(got.Undocumented, want) {
		t.Errorf("%v", got.Undocumented)
	}
	if got := result[guidanceResult](t, "guidance/fixture", "guidance"); len(got.Undocumented) != 0 {
		t.Errorf("the fixture guide documents no check: %v", got.Undocumented)
	}
}

func TestCheckGuidanceInTheDevelopmentGuide(t *testing.T) {
	// 'accepts check guidance proposed in the development guide and marks each change by artifact kind'
	got := result[guidanceResult](t, "guidance/development guide", "guidance")
	if len(got.Undocumented) != 0 {
		t.Errorf("%v", got.Undocumented)
	}
	if want := []cstore.BaselineChangeArtifact{cstore.InitInstructions, cstore.Preparation}; !reflect.DeepEqual(got.Artifacts, want) {
		t.Errorf("%v", got.Artifacts)
	}
}

func TestAcceptedDecisionsNeedTheirOwnDecision(t *testing.T) {
	// 'records a conflict instead of a complete candidate when the import would %s an Accepted decision'
	if paths := result[map[string]bool](t, "decisions/fixture", "acceptedDecisionPaths"); !paths["docs/adr/orders/0001-order.md"] {
		t.Errorf("%v", paths)
	}
	// 'allows a new decision and an edit of a Proposed decision as a complete candidate'
	paths := result[map[string]bool](t, "decisions/proposed", "acceptedDecisionPaths")
	if paths["docs/adr/orders/0002-refund.md"] || paths["docs/adr/orders/0003-export.md"] {
		t.Errorf("%v", paths)
	}
}

func TestStatusSectionAndIndexAnswerAsTypeScript(t *testing.T) {
	documents := result[map[string]bool](t, "decisions/documents", "acceptedDecisionPaths")
	for path, accepted := range map[string]bool{
		"docs/adr/a/crlf.md":       true,  // CRLF line endings
		"docs/adr/a/carriage.md":   true,  // a lone carriage return ends a line
		"docs/adr/a/bold.md":       true,  // emphasis marks before the status
		"docs/adr/a/encoded.md":    true,  // base64 content
		"docs/adr/a/word.md":       false, // "Acceptedly" is another word
		"docs/adr/a/later.md":      false, // the first Status section counts
		"docs/adr/a/heading.md":    false,
		"docs/adr/a/page.txt":      false,
		"docs/other.md":            false,
		"docs/adr/a/unreadable.md": false,
	} {
		if documents[path] != accepted {
			t.Errorf("%s: accepted %v", path, documents[path])
		}
	}
	// An index the loop stops reading keeps the records read before.
	if paths := result[map[string]bool](t, "decisions/index stops at a number", "acceptedDecisionPaths"); !paths["a.md"] || paths["c.md"] {
		t.Errorf("%v", paths)
	}
}

func TestResultingTextDecodesAsJavaScript(t *testing.T) {
	for name, want := range map[string]*string{
		"text/plain.md":   ptr("changed"),
		"text/gone.md":    nil,
		"text/new.md":     ptr("new ✓"),
		"text/bom.md":     ptr("bom"),
		"text/invalid.md": ptr("a��b"),
		"text/loose.md":   ptr("hi"),
		"text/bad.md":     ptr(""),
		"text/big.bin":    nil,
	} {
		got := result[*string](t, name, "resultingText")
		if (got == nil) != (want == nil) || (got != nil && *got != *want) {
			t.Errorf("%s: %v", name, got)
		}
	}
}
