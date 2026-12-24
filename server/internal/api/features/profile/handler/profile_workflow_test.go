package profilehandler

import (
	"strings"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// activeProfile is the project's stored active profile in its key order.
func activeProfile(t *testing.T, w *world) *jsjson.Object {
	t.Helper()
	profile, err := storedObject(w.raw(t, "profiles", w.projectRecord(t).ProfileID))
	if err != nil {
		t.Fatal(err)
	}
	return profile
}

func TestProfileContentLeavesTheRecordFieldsOut(t *testing.T) {
	w := newWorld(t, observation(t, "absent"))
	profile := activeProfile(t, w)
	content := ProfileContent(profile)
	for _, key := range recordFields {
		if content.Has(key) {
			t.Fatalf("content keeps %s", key)
		}
	}
	if !content.Has("checks") || !content.Has("harnessInstructions") || content.Keys()[0] != "name" || !profile.Has("id") {
		t.Fatalf("content: %s", asJSON(content))
	}
}

func TestRefusesExtensionsWithTheReason(t *testing.T) {
	err := AssertNoExtensions([]string{"fixture-extension"})
	if code(err) != domain.NotReady || err.Error() != ExtensionsRefusedReason || AssertNoExtensions(nil) != nil {
		t.Fatalf("refusal: %v", err)
	}
}

// The content checks of tests/workflow-profile.test.ts and tests/factory-definition-adoption.test.ts that
// judge a candidate itself: secret-shaped text, the project's stored secret, and template instructions that
// do not parse. (Their HTTP answers move with the profile routes.)
func TestChecksACandidatesContent(t *testing.T) {
	w := newWorld(t, observation(t, "absent"))
	candidate := ProfileContent(activeProfile(t, w))
	if err := AssertCandidateContent(t.Context(), w.ctx, w.project, candidate); err != nil {
		t.Fatal(err)
	}
	refused := map[string]*jsjson.Object{
		"a secret shape":          candidate.Clone().Set("harnessInstructions", "Use -----BEGIN RSA PRIVATE KEY----- here."),
		"a key prefix":            candidate.Clone().Set("name", "Uses SK-live"),
		"the project's secret":    candidate.Clone().Set("name", "fixture-source-secret"),
		"an invalid template":     candidate.Clone().Set("harnessInstructions", "Work on {{ secret_thing }}.").Set("instructionsTemplate", true),
		"a secret in a check key": candidate.Clone().Set("checks", []any{jsjson.Obj("name", "x", "command", []any{"ghp_x"})}),
	}
	for label, value := range refused {
		if err := AssertCandidateContent(t.Context(), w.ctx, w.project, value); code(err) != domain.InvalidInput {
			t.Errorf("%s: %v", label, err)
		}
	}
	plain := candidate.Clone().Set("harnessInstructions", "Work on {{ secret_thing }}.").Set("instructionsTemplate", false)
	if err := AssertCandidateContent(t.Context(), w.ctx, w.project, plain); err != nil {
		t.Fatalf("plain instructions: %v", err)
	}
}

func step(stage domain.Stage, contexts ...string) rt.WorkflowStep {
	return rt.WorkflowStep{Stage: stage, ContextIDS: contexts}
}

func TestNamesTheBoundariesNoStepOfTheStageIsResponsibleFor(t *testing.T) {
	workflow := &rt.Workflow{Steps: []rt.WorkflowStep{step("change", "orders"), step("analysis", "billing"), step("change")}}
	scope := &cstore.WorkScope{Contexts: []cstore.BoundedContext{{ID: "orders"}, {ID: "billing"}, {ID: "shipping"}}}
	if got := strings.Join(UnassignedBoundaries(workflow, "change", scope), ","); got != "billing,shipping" {
		t.Fatalf("change: %s", got)
	}
	if got := UnassignedBoundaries(workflow, "decision", scope); got == nil || len(got) != 0 {
		t.Fatalf("a stage without declared boundaries: %v", got)
	}
	if got := UnassignedBoundaries(workflow, "change", nil); len(got) != 0 {
		t.Fatalf("no scope: %v", got)
	}
}

func referenced(baseline string, sha string) *rt.Workflow {
	return &rt.Workflow{References: &rt.WorkflowReferences{Baseline: rt.WorkflowReferencesBaseline{ID: baseline, Revision: 1, SourceSHA: sha},
		Adrs: []rt.Evidence{}, ContextIDS: []string{}, RuleIDS: []string{}, Decisions: []rt.WorkflowReferencesDecision{}}}
}

// tests/workflow-profile.test.ts: references that no longer hold (another baseline than the project's, or a
// branch moved past its source) last until a revision with current references is made; a workflow without
// references needs no source evidence.
func TestJudgesWorkflowReferencesAgainstTheProjectAsItStands(t *testing.T) {
	w := newWorld(t, observation(t, "absent"))
	project := w.projectRecord(t)
	if stale, err := StaleWorkflowReferences(t.Context(), w.ctx, project, &rt.Workflow{}, "x"); stale || err != nil {
		t.Fatalf("no references: %v %v", stale, err)
	}
	if stale, err := StaleWorkflowReferences(t.Context(), w.ctx, project, referenced("baseline-gone", "x"), "x"); !stale || err != nil {
		t.Fatalf("another baseline: %v %v", stale, err)
	}
	if snapshot, err := WorkflowSource(t.Context(), w.ctx, "admin", project, &rt.Workflow{}); snapshot != nil || err != nil {
		t.Fatalf("source without references: %v %v", snapshot, err)
	}
	if err := AssertWorkflowCompatible(t.Context(), w.ctx, nil, project, &rt.Workflow{}, nil); err != nil {
		t.Fatalf("compatible without references: %v", err)
	}
	if _, err := WorkflowSource(t.Context(), w.ctx, "admin", project, referenced("baseline-gone", "x")); code(err) != domain.Conflict {
		t.Fatalf("source of another baseline: %v", err)
	}
	if err := AssertWorkflowCompatible(t.Context(), w.ctx, nil, project, referenced("baseline-gone", "x"), nil); code(err) != domain.Conflict {
		t.Fatalf("compatible with another baseline: %v", err)
	}
}

// tests/workflow-profile.test.ts: "does not probe a historical GitLab connection to validate a new workflow
// reference".
func TestDoesNotProbeAHistoricalGitLabConnection(t *testing.T) {
	w := newWorld(t, observation(t, "absent"))
	project := w.projectRecord(t)
	project.Connection.Provider = cstore.Gitlab
	probed := false
	w.source.beforeProbe = func() { probed = true }
	if _, err := WorkflowSource(t.Context(), w.ctx, "admin", project, referenced("baseline-gone", "x")); code(err) != domain.NotReady || probed {
		t.Fatalf("gitlab: %v, probed %v", err, probed)
	}
}
