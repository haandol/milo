package ticket

import (
	"reflect"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// passingReport is the fixture's passing report (PASSING_TICKET_REVIEW in tests/support/fixtures.ts).
func passingReport() runtime.TicketReviewOutput {
	return runtime.TicketReviewOutput{
		Intent:  runtime.TicketReviewOutputIntent{Present: true, Text: "Customers stop abandoning checkout."},
		Goal:    runtime.TicketReviewOutputGoal{Present: true, Text: "Checkout completes in one step."},
		Kpi:     runtime.TicketReviewOutputKpi{Source: runtime.TicketReviewOutputSourceSupplemented, Text: "Checkout completion rate rises by 5 points."},
		Tension: runtime.TicketReviewOutputTension{Source: runtime.TicketReviewOutputSourceSupplemented, Text: "Refund requests must not rise."},
	}
}

// ticket-review.test.ts: fails a verdict on a missing intent or goal or on clarification, and passes otherwise.
func TestVerdictFailsOnMissingItemsOrClarification(t *testing.T) {
	report := passingReport()
	report.Intent = runtime.TicketReviewOutputIntent{Present: false, Text: "made up"}
	items, missing := ReviewItems(&report)
	if items.Intent != nil || !slices.Equal(missing, []cstore.TicketReviewRequiredItem{cstore.Intent}) {
		t.Fatalf("items %+v, missing %q", items, missing)
	}
	for _, c := range []struct {
		missing       []cstore.TicketReviewRequiredItem
		kind          cstore.RequestKind
		uncertainties []string
		status        cstore.TicketTicketReviewStatus
		questions     []string
	}{
		{missing, cstore.Bug, []string{"q"}, cstore.TicketTicketReviewStatusFailed, []string{"q"}},
		{nil, cstore.Clarification, []string{"q", "q"}, cstore.TicketTicketReviewStatusFailed, []string{"q"}},
		{nil, cstore.ContractChange, nil, cstore.TicketTicketReviewStatusPassed, []string{}},
	} {
		status, questions := Verdict(c.missing, c.kind, c.uncertainties)
		if status != c.status || !reflect.DeepEqual(questions, c.questions) {
			t.Errorf("Verdict(%q, %q, %q) = %q, %q", c.missing, c.kind, c.uncertainties, status, questions)
		}
	}
}

// The items, missing items and readability of a report are what the TypeScript gives, trimmed as String#trim
// trims.
func TestReviewItemsAsJavaScript(t *testing.T) {
	for _, entry := range list(t, vectors(t), "items") {
		object := entry.(*jsjson.Object)
		output := reportOf(t, get(object, "output"))
		items, missing := ReviewItems(&output)
		want, ok := readItems(get(object, "items"))
		if !ok {
			t.Fatal("the expected items do not read")
		}
		if !reflect.DeepEqual(items, want) {
			t.Errorf("items %+v, want %+v", items, want)
		}
		if got, want := missingOf(missing), stringList(get(object, "missing")); !slices.Equal(got, want) {
			t.Errorf("missing %q, want %q", got, want)
		}
		if got := ReportReadable(&output); got != get(object, "readable").(bool) {
			t.Errorf("readable %v", got)
		}
	}
	if ReportReadable(nil) {
		t.Error("no report is readable")
	}
	if items, missing := ReviewItems(nil); items != (cstore.TicketReviewItems{}) || missing == nil || len(missing) != 0 {
		t.Errorf("no report gives %+v, %q", items, missing)
	}
}

// ticket-rereview.test.ts shows each question as `- 질문: ${ticketReviewText(question)}`; every text reads as one
// bounded line exactly as the TypeScript cuts it.
func TestReviewTextAsJavaScript(t *testing.T) {
	for _, entry := range list(t, vectors(t), "texts") {
		pair := entry.([]any)
		if got := ReviewText(pair[0].(string)); got != pair[1].(string) {
			t.Errorf("ReviewText(%q) = %q, want %q", pair[0], got, pair[1])
		}
	}
}

// analysis-premises.test.ts gives code work the ticket body followed by the review's items
// (requestWithTicketReview of the passing report's items); the text is the TypeScript's byte for byte.
func TestRequestWithReviewAsJavaScript(t *testing.T) {
	for _, entry := range list(t, vectors(t), "requests") {
		object := entry.(*jsjson.Object)
		var items *cstore.TicketReviewItems
		if raw := get(object, "items"); raw != nil {
			read, ok := readItems(raw)
			if !ok {
				t.Fatal("the items do not read")
			}
			items = &read
		}
		if got, want := RequestWithReview(get(object, "body").(string), items), get(object, "out").(string); got != want {
			t.Errorf("RequestWithReview = %q, want %q", got, want)
		}
	}
}

// A later analysis keeps a fixed review's scenarios only with the same ones, none added or changed.
func TestScenariosKept(t *testing.T) {
	changed := cstore.Changed
	scenario := cstore.TicketReviewScenario{
		ID: "s", Criterion: "c", Input: "in", ExpectedOutcome: "out", Behavior: &changed, Source: cstore.SourceRequest,
		Verification: cstore.TicketReviewScenarioVerification{Source: cstore.SourceRequest, Kind: cstore.NewTest, Detail: "d"},
	}
	unmarked, other := scenario, scenario
	unmarked.Behavior = nil
	other.Verification.Detail = "e"
	fixed := []cstore.TicketReviewScenario{scenario}
	if !ScenariosKept(fixed, []cstore.TicketReviewScenario{scenario}) {
		t.Error("the same scenarios are not kept")
	}
	for _, next := range [][]cstore.TicketReviewScenario{{unmarked}, {other}, {scenario, scenario}, {}} {
		if ScenariosKept(fixed, next) {
			t.Errorf("%+v keeps %+v", next, fixed)
		}
	}
	business := cstore.BusinessScenario{
		ID: "s", Criterion: "c", Input: "in", ExpectedOutcome: "out", Behavior: &changed, Source: cstore.SourceRequest,
		Verification: cstore.ScenarioVerification{Source: cstore.SourceRequest, Kind: cstore.NewTest, Detail: "d", Evidence: []cstore.Evidence{{Path: "p"}}},
	}
	if got := ReviewScenarios([]cstore.BusinessScenario{business}); !ScenariosKept(fixed, got) {
		t.Errorf("ReviewScenarios = %+v", got)
	}
}

func get(object *jsjson.Object, key string) any {
	value, _ := object.Get(key)
	return value
}

func missingOf(keys []cstore.TicketReviewRequiredItem) []string {
	out := []string{}
	for _, key := range keys {
		out = append(out, string(key))
	}
	return out
}

func reportOf(t *testing.T, value any) runtime.TicketReviewOutput {
	t.Helper()
	object := value.(*jsjson.Object)
	stated := func(key string) (bool, string) {
		item := get(object, key).(*jsjson.Object)
		return get(item, "present").(bool), get(item, "text").(string)
	}
	derived := func(key string) (runtime.TicketReviewOutputSource, string) {
		item := get(object, key).(*jsjson.Object)
		return runtime.TicketReviewOutputSource(get(item, "source").(string)), get(item, "text").(string)
	}
	var output runtime.TicketReviewOutput
	output.Intent.Present, output.Intent.Text = stated("intent")
	output.Goal.Present, output.Goal.Text = stated("goal")
	output.Kpi.Source, output.Kpi.Text = derived("kpi")
	output.Tension.Source, output.Tension.Text = derived("tension")
	return output
}
