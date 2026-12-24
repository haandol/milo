package factoryloophandler

import (
	"context"
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
)

// sameContent reports whether a recorded compared content (absent, null or a text) is the built text (nil for
// none); an absent one is never the same.
func sameContent(recorded cstore.Nullable[string], built *string) bool {
	if !recorded.Present {
		return false
	}
	value, ok := recorded.Get()
	if !ok {
		return built == nil
	}
	return built != nil && *built == value
}

// Evaluate is the evaluation of an improvement request's latest build: the benchmark comparison of the
// definition that build wrote, against the active profile, on the cases the request fixed. A build whose
// MILO.md is the one the last comparison already judged is judged by that comparison again, without replaying
// anything; otherwise the definition's bundle is prepared, a comparison of a build before it ends with that
// reason, and the comparison starts, replaying the active profile's arm only where an earlier comparison of the
// request has no result of it yet. The run then waits for the comparison without holding a worker or active
// time, as for external CI. A run that is no improvement request evaluating is invalid_input; a project without
// an administrator is forbidden.
func (m *Improvements) Evaluate(ctx context.Context, runID string) error {
	c := m.ctx
	run, err := required[cstore.RunsClass](ctx, c.Store, "runs", runID)
	if err != nil {
		return err
	}
	if err := invariant(factoryloopdomain.IsImprovementRun(run) && run.Phase != nil && *run.Phase == cstore.RunPhaseEvaluating, domain.InvalidInput); err != nil {
		return err
	}
	improvement := run.Improvement
	admin, err := c.Administrator(ctx, run.ProjectID)
	if err != nil {
		return err
	}
	if err := invariant(admin != nil, domain.Forbidden); err != nil {
		return err
	}
	// A build that left MILO.md as it was is compared on the base's definition, which is what a merge leaves.
	built := factoryloopdomain.BuiltDefinition(run)
	if built == nil {
		if built, err = m.BaseDefinition(ctx, run); err != nil {
			return err
		}
	}
	var previous *cstore.Benchmark
	if textOf(improvement.BenchmarkID) != "" {
		if previous, err = stored[cstore.Benchmark](ctx, c.Store, "benchmarks", *improvement.BenchmarkID); err != nil {
			return err
		}
	}
	if improvement.ComparedRound == nil || *improvement.ComparedRound != run.Rounds {
		if previous != nil && previous.Status != cstore.BenchmarkStatusRunning && sameContent(improvement.ComparedContent, built) {
			if err := m.link(ctx, run.ID, field{"comparedRound", run.Rounds}); err != nil {
				return err
			}
			if err := m.Park(ctx, run.ID); err != nil {
				return err
			}
			return m.Compared(ctx, previous, true)
		}
		project, err := required[cstore.Project](ctx, c.Store, "projects", run.ProjectID)
		if err != nil {
			return err
		}
		review, err := required[cstore.Review](ctx, c.Store, "reviews", improvement.ReviewID)
		if err != nil {
			return err
		}
		active, err := requiredRaw[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
		if err != nil {
			return err
		}
		candidate, problem, err := m.BuiltCandidate(active, run, built)
		if err != nil {
			return err
		}
		if problem != "" {
			if err := m.link(ctx, run.ID, field{"comparedRound", run.Rounds}); err != nil {
				return err
			}
			if err := m.Park(ctx, run.ID); err != nil {
				return err
			}
			return m.Judge(ctx, run.ID, []string{problem}, nil, false)
		}
		raw, err := m.evolutions.PrepareBatch(ctx, admin, run.ProjectID, review.ID, jsjson.Obj("revision", review.Revision,
			"targets", []any{}, "proposalIds", proposalIDs(review), "profile", candidate))
		if err != nil {
			return err
		}
		evolution, err := decoded[cstore.Evolution]("evolutions", raw)
		if err != nil {
			return err
		}
		if previousID := textOf(improvement.EvolutionID); previousID != "" && previousID != evolution.ID {
			if err := m.EndBundle(ctx, run.ProjectID, previousID, rebuiltDefinition); err != nil {
				return err
			}
		}
		if err := m.link(ctx, run.ID, field{"evolutionId", evolution.ID}, field{"benchmarkId", jsjson.Undefined{}},
			field{"comparedRound", run.Rounds}, field{"comparedContent", orNil(built)}); err != nil {
			return err
		}
		// The comparison spends what the request has left of its one allowance, its earlier comparisons included.
		latest, err := required[cstore.RunsClass](ctx, c.Store, "runs", run.ID)
		if err != nil {
			return err
		}
		spent, err := m.ComparisonSpend(ctx, latest)
		if err != nil {
			return err
		}
		remaining := budget.RunBudget(latest).Limits.ActiveMS - budget.EndedActiveMS(latest, float64(c.Now())) - spent
		if remaining <= 0 {
			if err := m.Park(ctx, run.ID); err != nil {
				return err
			}
			return m.Judge(ctx, run.ID, []string{allowanceSpent}, nil, true)
		}
		options := StartOptions{RemainingMS: &remaining}
		if previous != nil {
			options.Reuse = &previous.ID
		}
		benchmarkRaw, err := m.benchmarks.Start(ctx, admin, run.ProjectID, evolution.ID, options)
		if err != nil {
			return err
		}
		benchmark, err := decoded[cstore.Benchmark]("benchmarks", benchmarkRaw)
		if err != nil {
			return err
		}
		ids := []string{}
		if latest.Improvement != nil {
			ids = append(ids, latest.Improvement.ComparisonIDS...)
		}
		if !slices.Contains(ids, benchmark.ID) {
			ids = append(ids, benchmark.ID)
		}
		if err := m.link(ctx, run.ID, field{"benchmarkId", benchmark.ID}, field{"comparisonIds", stringList(ids)}); err != nil {
			return err
		}
	}
	if err := m.Park(ctx, run.ID); err != nil {
		return err
	}
	projectID := run.ProjectID
	return m.benchmarks.Advance(ctx, &projectID)
}

// Park makes the improvement request wait for its comparison: no worker, no active time.
func (m *Improvements) Park(ctx context.Context, runID string) error {
	c := m.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil || current.Value.Status != cstore.RunStatusRunning {
			return err
		}
		object := budget.EndedActiveTime(current.Object.Clone(), current.Value, float64(c.Now())).
			Set("status", "awaiting_external").Set("stage", "benchmark").Set("reason", nil).Set("updatedAt", c.Now())
		_, err = c.Store.Put(ctx, "runs", jsjson.MustStringify(object), int64(current.Value.Revision))
		return err
	})
}

// BuiltCandidate is the profile candidate the build's MILO.md text yields over the active profile, or the active
// profile's settings when the build left MILO.md as the base has it (text nil); a MILO.md that is no valid
// definition is the build's failure, answered as the problem.
func (m *Improvements) BuiltCandidate(active entry[cstore.Profile], run *cstore.RunsClass, text *string) (*jsjson.Object, string, error) {
	if text == nil {
		candidate, err := suffixedCandidate(active, " · 개선 요청")
		return candidate, "", err
	}
	digest := profiledomain.ContentDigest(*text)
	candidate, problems, err := definitionCandidateOf(active, *text, cstore.FactorySource{Path: domain.FactoryPath,
		Commit: run.SourceSHA, Digest: digest, ContentDigest: &digest})
	if err != nil {
		return nil, "", err
	}
	if problems != nil {
		return nil, "빌드한 " + domain.FactoryPath + "가 올바른 정의가 아닙니다: " + strings.Join(problems, " "), nil
	}
	return candidate, "", nil
}

// Judge decides an improvement request waiting for its comparison, as a product evaluation is judged by its
// receipts: no failure passes; a failure builds again with the failures as the feedback while rounds and active
// time are left and the same failure did not end the last rounds; otherwise the request ends. Either end
// presents the build as one pull request, a draft unless it passed with nothing only a person can judge; a
// publication that fails is continued by the next control pass. exhausted marks that the allowance ran out.
func (m *Improvements) Judge(ctx context.Context, runID string, failures []string, benchmark *cstore.Benchmark, exhausted bool) error {
	c := m.ctx
	before, err := required[cstore.RunsClass](ctx, c.Store, "runs", runID)
	if err != nil {
		return err
	}
	spent, err := m.ComparisonSpend(ctx, before)
	if err != nil {
		return err
	}
	var decided *cstore.RunsClass
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil {
			return err
		}
		run := current.Value
		if run.Status != cstore.AwaitingExternal || run.Stage != "benchmark" {
			return nil
		}
		improvementObject := memberObject(current.Object, "improvement")
		unconfirmed := run.Improvement.Unconfirmed
		limits := budget.RunBudget(run).Limits
		// An incomplete comparison spent the allowance or could not compare: building again cannot change that.
		spentAll := exhausted || (benchmark != nil && benchmark.Status == cstore.BenchmarkStatusIncomplete)
		// The allowance is the request's one: its builds and every comparison's replays together.
		roundsLeft := run.Rounds < limits.Rounds && run.ActiveMS+spent < limits.ActiveMS
		history := append(slices.Clone(elements(improvementObject, "evaluations")),
			jsjson.Obj("round", run.Rounds, "failures", stringList(failures)))
		repeated := false
		if len(failures) > 0 && len(history) >= domain.RepeatedFailureRounds {
			repeated = true
			want := string(jsjson.MustStringify(stringList(failures)))
			for _, item := range history[len(history)-domain.RepeatedFailureRounds:] {
				repeated = repeated && string(jsjson.MustStringify(orNull(member(item.(*jsjson.Object), "failures")))) == want
			}
		}
		passed := len(failures) == 0
		rebuilding := !passed && !spentAll && roundsLeft && !repeated
		var draftReason any
		switch {
		case !passed:
			draftReason = strings.Join(failures, " ")
		case len(unconfirmed) > 0:
			draftReason = unconfirmedDraft + strings.Join(unconfirmed, ", ")
		}
		improvement := improvementObject.Clone().Set("evaluations", history)
		if !rebuilding {
			improvement.Set("commit", member(current.Object, "changes")).Set("draftReason", draftReason)
		}
		object := current.Object.Clone().Set("improvement", improvement)
		if passed {
			object.Set("evaluation", nil)
		} else {
			planRevision := 1.0
			if len(run.Plans) > 0 {
				planRevision = run.Plans[len(run.Plans)-1].Revision
			}
			followed := "stop"
			if rebuilding {
				followed = "rebuild"
			}
			object.Set("evaluation", jsjson.Obj("round", run.Rounds, "planRevision", planRevision,
				"verdict", jsjson.Obj("next", "rebuild", "feedback", strings.Join(failures, " ")), "followed", followed))
		}
		object.Set("phase", "building")
		if rebuilding {
			object.Set("status", "queued").Set("stage", "queued").Set("reason", nil).Set("conductor", nil).Set("retry", nil).Set("workId", nil)
		} else {
			status, stage := "failed", "checks_failed"
			var reason any
			switch {
			case passed:
				status, stage = "completed", "checks_passed"
			case repeated:
				reason = runsdomain.RepeatedFailureReason
			case spentAll:
				reason = strings.Join(failures, " ")
			default:
				reason = evaluationNotPassed
			}
			object.Set("status", status).Set("stage", stage).Set("reason", reason)
		}
		object.Set("updatedAt", c.Now())
		saved, err := put[cstore.RunsClass](ctx, c.Store, "runs", object, run.Revision)
		decided = saved.Value
		return err
	})
	if err != nil {
		return err
	}
	if decided == nil || decided.Status == cstore.RunStatusQueued || len(decided.Changes) == 0 {
		return nil
	}
	// The decided request is presented now; a publication that fails is continued by the next control pass.
	admin, err := c.Administrator(ctx, decided.ProjectID)
	if err != nil || admin == nil {
		return err
	}
	_ = m.delivery.PublishImprovement(ctx, admin, decided.ProjectID, decided.ID)
	return nil
}

// Presented presents an improvement request a build ended without an evaluation verdict — its checks failed the
// same way three rounds in a row, or its allowance ran out — as a draft of its last accepted change, with why.
func (m *Improvements) Presented(ctx context.Context, runID string) error {
	c := m.ctx
	var decided *cstore.RunsClass
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil {
			return err
		}
		run := current.Value
		if !factoryloopdomain.IsImprovementRun(run) || (run.Status != cstore.RunStatusCompleted && run.Status != cstore.RunStatusFailed) ||
			len(run.Changes) == 0 {
			return nil
		}
		if run.Improvement.Commit != nil {
			decided = run
			return nil
		}
		reason := evaluationUnfinished
		if run.Reason != nil {
			reason = *run.Reason
		}
		improvement := memberObject(current.Object, "improvement").Clone().Set("commit", member(current.Object, "changes")).
			Set("draftReason", reason)
		saved, err := put[cstore.RunsClass](ctx, c.Store, "runs", current.Object.Clone().Set("improvement", improvement).
			Set("updatedAt", c.Now()), run.Revision)
		decided = saved.Value
		return err
	})
	if err != nil || decided == nil {
		return err
	}
	admin, err := c.Administrator(ctx, decided.ProjectID)
	if err != nil || admin == nil {
		return err
	}
	return m.delivery.PublishImprovement(ctx, admin, decided.ProjectID, decided.ID)
}
