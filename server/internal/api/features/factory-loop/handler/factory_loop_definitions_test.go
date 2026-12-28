package factoryloophandler

import (
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// What a check declares of itself reaches the candidate of the factory loop, as it does the product's.
func TestALoopCandidateKeepsWhatEachCheckDeclares(t *testing.T) {
	t.Parallel()
	parsed, problems := profiledomain.ParseFactoryDefinition(`---
checks:
  - { name: guide, command: [npm, run, lint], kind: lint, timeoutMs: 300000 }
  - { name: plain, command: [node, check.mjs] }
---
`, cstore.Factory)
	if problems != nil {
		t.Fatal(problems)
	}
	candidate := loopCandidate(defaultSettings(), parsed.Definition, parsed.Body, jsjson.Obj("commit", "0123456789"), nil)
	const want = `[{"name":"guide","command":["npm","run","lint"],"kind":"lint","timeoutMs":300000},{"name":"plain","command":["node","check.mjs"]}]`
	if got := string(jsjson.MustStringify(member(candidate, "checks"))); got != want {
		t.Fatalf("checks %s", got)
	}
}
