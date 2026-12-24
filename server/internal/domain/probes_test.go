package domain

import (
	"encoding/json"
	"os"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// probesRecorded is what the TypeScript probe and repair evidence rules answered: testdata/typescript-probes.json,
// the recorded TypeScript behavior.
func probesRecorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-probes.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

// recorded is the member at the path of a recorded value; the test fails without one.
func recorded(t *testing.T, value any, path ...string) any {
	t.Helper()
	got := valueAt(value, path...)
	if _, absent := got.(jsjson.Undefined); absent {
		t.Fatalf("the fixture has no %v", path)
	}
	return got
}

// decoded is a recorded JSON value read into a contract type.
func decoded[T any](t *testing.T, value any) T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func asText(value any) string { return string(jsjson.MustStringify(value)) }

func TestProbeTextWithheldIsTheTypeScriptMarker(t *testing.T) {
	if want := recorded(t, probesRecorded(t), "marker"); ProbeTextWithheld != want {
		t.Fatalf("got %q, want %q", ProbeTextWithheld, want)
	}
}

// tests/change-phases.test.ts "leaves feedback that quotes nothing of the probe as it is, short program names
// included, and never lengthens it", the probe output and feedback of its quoting cases, and edge cases of
// JavaScript's UTF-16 positions and white space.
func TestWithoutProbeText(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "texts")) {
		t.Run(stringOf(valueAt(item, "name")), func(t *testing.T) {
			input := stringOf(recorded(t, item, "text"))
			got := WithoutProbeText(input, decoded[[]cstore.EvaluationProbe](t, recorded(t, item, "probes")))
			if want := stringOf(recorded(t, item, "result")); got != want {
				t.Fatalf("got %q, want %q", got, want)
			}
			if jsjson.Length(got) > jsjson.Length(input) {
				t.Fatalf("lengthened %q", got)
			}
		})
	}
}

// A stall time reads in whole minutes when it is one and otherwise in seconds rounded as Math.round does.
func TestStallSpan(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "spans")) {
		ms := recorded(t, item, "ms").(float64)
		language := stringOf(recorded(t, item, "language"))
		if got, want := StallSpan(ms, language == "ko"), stringOf(recorded(t, item, "result")); got != want {
			t.Errorf("StallSpan(%v, %s) = %q, want %q", ms, language, got, want)
		}
	}
}

// tests/execution-limits.test.ts: a stalled round's reason names the process that stalled and the stall time;
// an evaluation that stalled never says the modifying process wrote nothing.
func TestStallReason(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "stalls")) {
		process := stringOf(recorded(t, item, "stalledProcess"))
		ms := recorded(t, item, "stallMs").(float64)
		language := stringOf(recorded(t, item, "language"))
		if got, want := StallReason(process, ms, language == "ko"), stringOf(recorded(t, item, "result")); got != want {
			t.Errorf("StallReason(%q, %v, %s) = %q, want %q", process, ms, language, got, want)
		}
	}
}

// tests/ci-repair.test.ts: each failing required CI is a failed check whose summary marks the provider's text
// as untrusted data, not instructions.
func TestCIRepairEvidence(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "ciRepairs")) {
		t.Run(stringOf(valueAt(item, "name")), func(t *testing.T) {
			got := asText(CIRepairEvidence(decoded[[]cstore.CiFailure](t, recorded(t, item, "failures"))))
			if want := asText(recorded(t, item, "result")); got != want {
				t.Fatalf("got\n%s\nwant\n%s", got, want)
			}
		})
	}
}

// tests/change-phases.test.ts, tests/business-verification.test.ts and tests/execution-limits.test.ts: a
// repair round receives the checks that did not pass, the scenarios not met with the probe output stripped of
// the probe's text, and the stall and verification reasons, in the TypeScript key order.
func TestRepairEvidence(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "attempts")) {
		t.Run(stringOf(valueAt(item, "name")), func(t *testing.T) {
			attempt := recorded(t, item, "attempt")
			before := asText(attempt)
			for _, evidence := range arrayOf(recorded(t, item, "evidence")) {
				ms := recorded(t, evidence, "stallMs").(float64)
				if got, want := asText(RepairEvidence(attempt, ms)), asText(recorded(t, evidence, "result")); got != want {
					t.Errorf("stall %v: got\n%s\nwant\n%s", ms, got, want)
				}
			}
			if asText(attempt) != before {
				t.Fatal("the attempt changed")
			}
		})
	}
}

// Two rounds that failed the same way share a signature, whatever their output or the stall time; a round
// where nothing failed has none.
func TestFailureSignature(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "attempts")) {
		t.Run(stringOf(valueAt(item, "name")), func(t *testing.T) {
			want := stringOf(recorded(t, item, "signature"))
			if got := FailureSignature(recorded(t, item, "attempt")); got != want {
				t.Fatalf("got %s, want %s", got, want)
			}
		})
	}
}

// The latest round repeats a failure only when it ends RepeatedFailureRounds consecutive rounds of one
// signature.
func TestRepeatsFailure(t *testing.T) {
	for _, item := range arrayOf(recorded(t, probesRecorded(t), "sequences")) {
		t.Run(stringOf(valueAt(item, "name")), func(t *testing.T) {
			if got, want := RepeatsFailure(arrayOf(recorded(t, item, "attempts"))), recorded(t, item, "result"); got != want {
				t.Fatalf("got %v, want %v", got, want)
			}
		})
	}
}

// tests/business-verification.test.ts "asks no test of a change of documentation alone" and "takes a new test
// file outside the reviewed paths as in scope, and an edited existing test as no new test": what a change adds
// as tests, whether it changes code, and whether a scope of changed behavior still requires a new test.
func TestNewTestRules(t *testing.T) {
	fixture := probesRecorded(t)
	snapshot := decoded[runtime.RuntimeSnapshot](t, recorded(t, fixture, "snapshot"))
	scopes := map[string]*cstore.WorkScope{}
	for _, item := range arrayOf(recorded(t, fixture, "scopes")) {
		scope := recorded(t, item, "scope")
		if scope == nil {
			scopes[stringOf(valueAt(item, "name"))] = nil
			continue
		}
		value := decoded[cstore.WorkScope](t, scope)
		scopes[stringOf(valueAt(item, "name"))] = &value
	}
	for _, item := range arrayOf(recorded(t, fixture, "changes")) {
		t.Run(stringOf(valueAt(item, "name")), func(t *testing.T) {
			changes := decoded[[]cstore.FileChange](t, recorded(t, item, "changes"))
			if got, want := ChangesCode(changes), recorded(t, item, "changesCode"); got != want {
				t.Errorf("ChangesCode = %v, want %v", got, want)
			}
			added := []string{}
			for path := range AddedTestPaths(&snapshot, changes) {
				added = append(added, path)
			}
			slices.Sort(added)
			if got, want := asText(added), asText(recorded(t, item, "addedTestPaths")); got != want {
				t.Errorf("AddedTestPaths = %s, want %s", got, want)
			}
			for _, judged := range arrayOf(recorded(t, item, "requiresNewTest")) {
				name := stringOf(recorded(t, judged, "scope"))
				scope, ok := scopes[name]
				if !ok {
					t.Fatalf("no scope %q", name)
				}
				if got, want := RequiresNewTest(scope, &snapshot, changes), recorded(t, judged, "result"); got != want {
					t.Errorf("RequiresNewTest(%s) = %v, want %v", name, got, want)
				}
			}
		})
	}
}
