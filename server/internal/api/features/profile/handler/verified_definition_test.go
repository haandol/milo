package profilehandler

import (
	"encoding/json"
	"os"
	"strings"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// verifiedCase is one draft and the definition the TypeScript server proposed from it (the recorded TypeScript
// behavior, testdata/typescript-verified.json): fixed drafts first, then seeded generated ones.
type verifiedCase struct {
	Name     string                    `json:"name"`
	Text     string                    `json:"text"`
	Passed   []cstore.DevelopmentCheck `json:"passed"`
	Excluded []verifiedExcluded        `json:"excluded"`
	Want     *string                   `json:"definition"`
}

type verifiedExcluded struct {
	Name   string                                 `json:"name"`
	Reason *cstore.FactoryCheckVerificationReason `json:"reason"`
}

// unprintedConstructs are fixed drafts the TypeScript server proposes from but whose front matter holds YAML
// the Go document model does not print (see VerifiedDefinition): Go proposes nothing for them, so the
// baseline candidate waits for its draft to be verified again instead of proposing different text.
var unprintedConstructs = map[string]bool{
	"a document end marker":                  true,
	"an anchor and an alias of an empty map": true,
	"a tag":                                  true,
	"an explicit key":                        true,
}

func loadVerifiedCases(t *testing.T) []verifiedCase {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-verified.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []verifiedCase
	if err := json.Unmarshal(raw, &cases); err != nil {
		t.Fatal(err)
	}
	return cases
}

func (c verifiedCase) excluded() []cstore.FactoryCheckVerification {
	excluded := make([]cstore.FactoryCheckVerification, len(c.Excluded))
	for i, check := range c.Excluded {
		excluded[i] = cstore.FactoryCheckVerification{Name: check.Name, Reason: check.Reason, Status: cstore.FactoryCheckVerificationStatusExcluded}
	}
	return excluded
}

func (c verifiedCase) run() (string, bool) { return VerifiedDefinition(c.Text, c.Passed, c.excluded()) }

func TestVerifiedDefinitionIsTheTypeScriptText(t *testing.T) {
	cases := loadVerifiedCases(t)
	if len(cases) < 600 {
		t.Fatalf("only %d cases", len(cases))
	}
	for _, c := range cases {
		got, ok := c.run()
		switch {
		case unprintedConstructs[c.Name]:
			if c.Want == nil || ok {
				t.Errorf("%s: TypeScript proposed %v, Go proposed %v; the known difference changed", c.Name, c.Want != nil, ok)
			}
		case c.Want == nil:
			if ok {
				t.Errorf("%s: TypeScript proposed nothing, Go proposed\n%s", c.Name, got)
			}
		case !ok:
			t.Errorf("%s: Go proposed nothing, TypeScript proposed\n%s\nfrom\n%s", c.Name, *c.Want, c.Text)
		case got != *c.Want:
			t.Errorf("%s:\n got  %q\n want %q\nfrom %q", c.Name, got, *c.Want, c.Text)
		}
	}
}

func TestVerifiedDefinitionRegistersOnlyThePassedChecks(t *testing.T) {
	for _, c := range loadVerifiedCases(t)[:3] {
		got, ok := c.run()
		if !ok {
			t.Fatalf("%s: nothing proposed", c.Name)
		}
		parsed, problems := profiledomain.ParseFactoryDefinition(got, cstore.Product)
		if problems != nil {
			t.Fatalf("%s: %v", c.Name, problems)
		}
		checks, set := parsed.Definition.Checks.Get()
		if len(c.Passed) == 0 {
			// No unverified check is registered, not even one the active profile has.
			if set || !parsed.Definition.Checks.Present {
				t.Errorf("%s: checks %v, want cleared", c.Name, checks)
			}
			continue
		}
		if len(checks) != len(c.Passed) {
			t.Fatalf("%s: checks %v", c.Name, checks)
		}
		for i, check := range checks {
			if check.Name != c.Passed[i].Name || strings.Join(check.Command, " ") != strings.Join(c.Passed[i].Command, " ") {
				t.Errorf("%s: check %d is %v", c.Name, i, check)
			}
		}
		if parsed.Body != "Work on {{ issue.title }} within the approved contracts." {
			t.Errorf("%s: body %q", c.Name, parsed.Body)
		}
	}
}

func TestVerifiedDefinitionRefusesAnInvalidDraft(t *testing.T) {
	for _, text := range []string{"---\nlimits:\n  rounds: many\n---\n", "---\nchecks: [\n---\n", "---\nunclosed: 1\n"} {
		if got, ok := VerifiedDefinition(text, []cstore.DevelopmentCheck{{Name: "test", Command: []string{"node"}}}, nil); ok {
			t.Errorf("%q proposed %q", text, got)
		}
	}
}

func TestVerifiedDefinitionCommentNamesCleanedAndBounded(t *testing.T) {
	if got := commentText(" tab\there\abell \n x "); got != "tab here bell   x" {
		t.Errorf("cleaned: %q", got)
	}
	if got := commentText(strings.Repeat("😀", 150)); got != strings.Repeat("😀", 100) {
		t.Errorf("bounded: %d bytes", len(got))
	}
}

func TestVerifiedDefinitionKeepsTheKindEachPassedCheckDeclared(t *testing.T) {
	draft := "---\nchecks:\n  - name: unit\n    command: [npm, test]\n    kind: test\n  - name: db\n    command: [npm, run, db]\n" +
		"  - name: lint\n    command: [npm, run, lint]\n    kind: lint\n---\nWork.\n"
	test, lint := cstore.CheckKind("test"), cstore.Lint
	passed := []cstore.DevelopmentCheck{{Name: "unit", Command: []string{"npm", "test"}, Kind: &test},
		{Name: "lint", Command: []string{"npm", "run", "lint"}, Kind: &lint}}
	reason := cstore.Network
	got, ok := VerifiedDefinition(draft, passed, []cstore.FactoryCheckVerification{{Name: "db", Reason: &reason,
		Status: cstore.FactoryCheckVerificationStatusExcluded}})
	if !ok {
		t.Fatal("nothing proposed")
	}
	parsed, problems := profiledomain.ParseFactoryDefinition(got, cstore.Product)
	if problems != nil {
		t.Fatal(problems)
	}
	checks, _ := parsed.Definition.Checks.Get()
	if len(checks) != 2 || checks[0].Kind == nil || string(*checks[0].Kind) != "test" || checks[1].Kind == nil ||
		string(*checks[1].Kind) != "lint" {
		t.Errorf("checks %+v from\n%s", checks, got)
	}
	// A passed check that declared no kind is registered without one.
	plain, ok := VerifiedDefinition(draft, []cstore.DevelopmentCheck{{Name: "db", Command: []string{"npm", "run", "db"}}}, nil)
	if !ok || strings.Contains(plain, "kind:") {
		t.Errorf("proposed %v\n%s", ok, plain)
	}
}

func TestVerifiedDefinitionKeepsTheTimeLimitEachPassedCheckDeclared(t *testing.T) {
	draft := "---\nchecks:\n  - name: e2e\n    command: [npm, run, e2e]\n    timeoutMs: 300000\n  - name: unit\n    command: [npm, test]\n---\nWork.\n"
	limit := float64(300_000)
	passed := []cstore.DevelopmentCheck{{Name: "e2e", Command: []string{"npm", "run", "e2e"}, TimeoutMS: &limit},
		{Name: "unit", Command: []string{"npm", "test"}}}
	got, ok := VerifiedDefinition(draft, passed, nil)
	if !ok || !strings.Contains(got, "timeoutMs: 300000\n") || strings.Count(got, "timeoutMs") != 1 {
		t.Fatalf("proposed %v\n%s", ok, got)
	}
	parsed, problems := profiledomain.ParseFactoryDefinition(got, cstore.Product)
	if problems != nil {
		t.Fatal(problems)
	}
	checks, _ := parsed.Definition.Checks.Get()
	if len(checks) != 2 || checks[0].TimeoutMS == nil || *checks[0].TimeoutMS != 300_000 || checks[1].TimeoutMS != nil {
		t.Errorf("checks %+v from\n%s", checks, got)
	}
}
