package requestshandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// FinishedRun reports whether a project task can no longer change its outcome: completed, failed, cancelled
// or unknown.
func FinishedRun(run *cstore.RunsClass) bool {
	switch run.Status {
	case cstore.RunStatusCompleted, cstore.RunStatusFailed, cstore.RunStatusCancelled, cstore.RunStatusUnknown:
		return true
	}
	return false
}

// LatestAdoption is the project's most recently adopted business model, on any baseline: the latest updated,
// then the latest created, of the models an owner adopted. A new candidate is compared with it, generation
// receives it as historical evidence, and an automatic location renewal may only inherit it. Nil when the
// project adopted none.
func LatestAdoption(ctx context.Context, s platform.StateStore, projectID string) (*Ontology, error) {
	records, err := listRecords[cstore.Ontology](ctx, s, "ontologies", inProject(projectID))
	if err != nil {
		return nil, err
	}
	var adopted []Ontology
	for _, item := range records {
		if item.Value.Status == cstore.OntologyStatusAdopted && text(item.Value.AdoptedBy) != "" {
			adopted = append(adopted, item)
		}
	}
	slices.SortStableFunc(adopted, func(a, b Ontology) int {
		if order := compareNumbers(b.Value.UpdatedAt, a.Value.UpdatedAt); order != 0 {
			return order
		}
		return compareNumbers(b.Value.CreatedAt, a.Value.CreatedAt)
	})
	if len(adopted) == 0 {
		return nil, nil
	}
	return &adopted[0], nil
}

// Reevaluation is the model re-evaluation a baseline needs: the project's earlier adoption it starts from and
// the newest project generation for the baseline and source, nil before one is queued.
type Reevaluation struct {
	Previous Ontology
	Run      *Run
}

// ModelReevaluation is the re-evaluation a baseline needs before analysis can use project understanding: the
// ontology is on, the baseline has no adopted model for the current source (sourceSHA) and the project adopted
// a model earlier. Nil when no re-evaluation is needed; a first model always waits for its owners instead.
func ModelReevaluation(ctx context.Context, s platform.StateStore, project *cstore.Project, baseline *cstore.Baseline, sourceSHA string) (*Reevaluation, error) {
	if !project.OntologyEnabled {
		return nil, nil
	}
	if id := text(baseline.OntologyID); id != "" {
		model, err := getRecord[cstore.Ontology](ctx, s, "ontologies", id)
		if err != nil {
			return nil, err
		}
		if model != nil && model.Value.Status == cstore.OntologyStatusAdopted && model.Value.SourceSHA == sourceSHA {
			return nil, nil
		}
	}
	previous, err := LatestAdoption(ctx, s, project.ID)
	if err != nil || previous == nil {
		return nil, err
	}
	runs, err := listRecords[cstore.RunsClass](ctx, s, "runs", inProject(project.ID))
	if err != nil {
		return nil, err
	}
	var generations []Run
	for _, item := range runs {
		run := item.Value
		if run.Kind == cstore.RunKindOntology && run.RequestID == nil && run.SourceSHA == sourceSHA &&
			run.BaselineID != nil && *run.BaselineID == baseline.ID {
			generations = append(generations, item)
		}
	}
	slices.SortStableFunc(generations, func(a, b Run) int { return compareNumbers(b.Value.CreatedAt, a.Value.CreatedAt) })
	reevaluation := &Reevaluation{Previous: *previous}
	if len(generations) > 0 {
		reevaluation.Run = &generations[0]
	}
	return reevaluation, nil
}

// RenewableRelocation is the result of a finished re-evaluation that renews the earlier adoption
// automatically: a reviewable candidate recorded as a relocation of exactly that adoption, without
// uncertainties. Nil for any other outcome, which waits for its owners' adoption.
func RenewableRelocation(ctx context.Context, s platform.StateStore, reevaluation *Reevaluation) (*Ontology, error) {
	run := reevaluation.Run
	if run == nil || !FinishedRun(run.Value) || text(run.Value.ResultID) == "" {
		return nil, nil
	}
	candidate, err := getRecord[cstore.Ontology](ctx, s, "ontologies", *run.Value.ResultID)
	if err != nil || candidate == nil {
		return nil, err
	}
	previous, isPrevious := candidate.Value.PreviousID.Get()
	if candidate.Value.Status != cstore.OntologyStatusCandidate || candidate.Value.ChangeKind == nil ||
		*candidate.Value.ChangeKind != cstore.Relocation || !isPrevious || previous != reevaluation.Previous.Value.ID ||
		len(candidate.Value.Uncertainties) > 0 {
		return nil, nil
	}
	return candidate, nil
}

// What analysis on a baseline waits for (see AnalysisHold).
const (
	// HoldPending: the model re-evaluation the baseline needs for the source is queued or still executing.
	HoldPending = "pending"
	// HoldNeeded: a re-evaluation is needed but none was queued yet.
	HoldNeeded = "needed"
)

// AnalysisHold is what analysis on the baseline must wait for: HoldPending or HoldNeeded, or "" when nothing
// holds analysis, because no re-evaluation is needed or the latest one finished and leaves any remaining gap
// for the analysis to show as needing confirmation.
func AnalysisHold(ctx context.Context, s platform.StateStore, project *cstore.Project, baseline *cstore.Baseline, sourceSHA string) (string, error) {
	reevaluation, err := ModelReevaluation(ctx, s, project, baseline, sourceSHA)
	if err != nil || reevaluation == nil {
		return "", err
	}
	if reevaluation.Run == nil {
		return HoldNeeded, nil
	}
	if FinishedRun(reevaluation.Run.Value) {
		return "", nil
	}
	return HoldPending, nil
}

// ModelReady reports whether the project's setup gives the analysis of a ticket request the business model it
// needs on the baseline at the source version sourceSHA: the ontology is off, or the baseline's model is the one
// an owner adopted for that baseline and source, with its business model. A ticket request's review waits until
// it is; a first model is never adopted automatically, so its owners adopt one or an administrator turns the
// ontology off.
func ModelReady(ctx context.Context, s platform.StateStore, project *cstore.Project, baseline *cstore.Baseline, sourceSHA string) (bool, error) {
	if !project.OntologyEnabled {
		return true, nil
	}
	if baseline == nil || text(baseline.OntologyID) == "" {
		return false, nil
	}
	model, err := getRecord[cstore.Ontology](ctx, s, "ontologies", *baseline.OntologyID)
	if err != nil || model == nil {
		return false, err
	}
	adopted := model.Value
	return adopted.Status == cstore.OntologyStatusAdopted && text(adopted.AdoptedBy) != "" && adopted.BaselineID == baseline.ID &&
		adopted.SourceSHA == sourceSHA && adopted.BusinessModel != nil, nil
}
