package requestshandler

import (
	"context"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// A ticket request's review waits while the ontology is on and no business model is adopted for the baseline and
// source version, and proceeds once an owner adopts one or the ontology is turned off, without a ticket edit.
func TestATicketReviewWaitsForTheAdoptedModelOfTheBaseline(t *testing.T) {
	const adoptedState = 7
	f := load(t)
	h := newHarness(t, f, fixtureCase{Before: adoptedState})
	ctx := t.Context()
	var baseline *cstore.Baseline
	var project *cstore.Project
	for _, item := range parse(t, f.States[adoptedState]["baselines"]).([]any) {
		record := stored[cstore.Baseline](t, "baselines", jsjson.MustStringify(item))
		if text(record.Value.OntologyID) != "" {
			baseline = record.Value
		}
	}
	if baseline == nil || baseline.AdoptedSHA == nil {
		t.Fatal("no baseline with an adopted model recorded")
	}
	loaded, err := requireRecord[cstore.Project](ctx, h.store, "projects", baseline.ProjectID)
	if err != nil {
		t.Fatal(err)
	}
	project = loaded.Value
	sha := *baseline.AdoptedSHA
	ready := func(project *cstore.Project, baseline *cstore.Baseline, sha string) bool {
		t.Helper()
		got, err := ModelReady(ctx, h.store, project, baseline, sha)
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	if !project.OntologyEnabled || !ready(project, baseline, sha) {
		t.Fatal("the adopted model of the baseline is not ready")
	}
	if ready(project, baseline, "another-source-version") {
		t.Fatal("a model adopted for another source version is ready")
	}
	withoutModel := *baseline
	withoutModel.OntologyID = nil
	if ready(project, &withoutModel, sha) || ready(project, nil, sha) {
		t.Fatal("a baseline without an adopted model is ready")
	}
	off := *project
	off.OntologyEnabled = false
	if !ready(&off, &withoutModel, sha) {
		t.Fatal("a project with the ontology off waits for a model")
	}
	model, err := requireRecord[cstore.Ontology](ctx, h.store, "ontologies", *baseline.OntologyID)
	if err != nil {
		t.Fatal(err)
	}
	put := func(record *jsjson.Object) {
		t.Helper()
		current, err := requireRecord[cstore.Ontology](ctx, h.store, "ontologies", *baseline.OntologyID)
		if err != nil {
			t.Fatal(err)
		}
		if err := h.store.Atomic(ctx, func(ctx context.Context) error {
			_, err := h.store.Put(ctx, "ontologies", jsjson.MustStringify(record.Clone().Set("revision", current.Value.Revision)),
				int64(current.Value.Revision))
			return err
		}); err != nil {
			t.Fatal(err)
		}
	}
	put(model.Object.Clone().Set("status", string(cstore.OntologyStatusCandidate)).Set("adoptedBy", nil))
	if ready(project, baseline, sha) {
		t.Fatal("a model candidate no owner adopted is ready")
	}
	put(model.Object)
	if !ready(project, baseline, sha) {
		t.Fatal("the review does not proceed once the model is adopted")
	}
}

// A review that recorded no verdict because only Milo's own causes remained is tried again within the request's
// limits, like any other failed review.
func TestAReviewWithOnlyMiloCausesIsRetried(t *testing.T) {
	run := &cstore.RunsClass{Kind: cstore.RunKindAnalysis, Status: cstore.RunStatusFailed, Stage: domain.ReviewUnverifiedStage,
		CreatedAt: 1, UpdatedAt: 6}
	if !RetriedReview(run) {
		t.Fatal("not retried")
	}
	if due := ReviewRetryDue([]*cstore.RunsClass{run}); due == nil || *due != 6+10_000 {
		t.Fatalf("due = %v", due)
	}
}
