package projectshandler

import (
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

func projectInputWith(t *testing.T, checks string) (ProjectInput, error) {
	t.Helper()
	raw, err := jsjson.Parse(`{"name":"orders","provider":"github","origin":"https://api.github.com","repository":"team/orders",` +
		`"branch":"main","token":"fixture-source-secret","requiredCi":[],"checks":` + checks + `}`)
	if err != nil {
		t.Fatal(err)
	}
	return ParseProjectInput(raw)
}

func TestAProjectsChecksMayDeclareATimeLimitWithinItsBounds(t *testing.T) {
	t.Parallel()
	for _, limit := range []string{`1000`, `3600000`} {
		checks := `[{"name":"unit","command":["npm","test"],"kind":"test","timeoutMs":` + limit + `}]`
		input, err := projectInputWith(t, checks)
		if err != nil {
			t.Fatalf("%s: %v", limit, err)
		}
		if got := jsjson.MustStringify(checkObjects(input.Checks)); string(got) != checks {
			t.Errorf("stored %s", got)
		}
	}
	for _, limit := range []string{`999`, `3600001`, `1500.5`, `"5000"`, `null`} {
		if _, err := projectInputWith(t, `[{"name":"unit","command":["npm","test"],"timeoutMs":`+limit+`}]`); err == nil {
			t.Errorf("a time limit of %s was taken", limit)
		}
	}
}

func TestAProjectsChecksMayDeclareAKnownKind(t *testing.T) {
	input, err := projectInputWith(t, `[{"name":"unit","command":["npm","test"],"kind":"test"},{"name":"other","command":["x"]}]`)
	if err != nil {
		t.Fatal(err)
	}
	if len(input.Checks) != 2 || input.Checks[0].Kind != "test" || input.Checks[1].Kind != "" {
		t.Fatalf("checks %+v", input.Checks)
	}
	stored := checkObjects(input.Checks)
	if got := jsjson.MustStringify(stored); string(got) != `[{"name":"unit","command":["npm","test"],"kind":"test"},{"name":"other","command":["x"]}]` {
		t.Errorf("stored %s", got)
	}
	for _, kind := range []string{`"unit"`, `3`, `null`} {
		if _, err := projectInputWith(t, `[{"name":"unit","command":["npm","test"],"kind":`+kind+`}]`); err == nil {
			t.Errorf("a kind of %s was taken", kind)
		}
	}
}
