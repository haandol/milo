package factoryloopdomain

import (
	"slices"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// EnforcementLabels are the words people read for each enforcement kind.
var EnforcementLabels = map[cstore.ImprovementPointEnforcement]string{
	cstore.Registered:   "등록 검사",
	cstore.HarnessCheck: "하네스 검사",
	cstore.Guidance:     "지침 문장",
}

// ProposedEnforcement is the enforcement a proposal plans: a registered check when it describes one it adds,
// guidance otherwise.
func ProposedEnforcement(registeredCheck *string) cstore.ImprovementPointEnforcement {
	if registeredCheck != nil && jsjson.Trim(*registeredCheck) != "" {
		return cstore.Registered
	}
	return cstore.Guidance
}

// EnforcementOf is how a point is enforced: the kind it records, or, for a point recorded before it had one,
// the kind its proposal plans.
func EnforcementOf(point cstore.ImprovementPoint) cstore.ImprovementPointEnforcement {
	if point.Enforcement != nil {
		return *point.Enforcement
	}
	return ProposedEnforcement(point.Proposal.RegisteredCheck)
}

// GuidanceOnly is how many of the points are enforced only by guidance.
func GuidanceOnly(points []cstore.ImprovementPoint) int {
	count := 0
	for _, point := range points {
		if EnforcementOf(point) == cstore.Guidance {
			count++
		}
	}
	return count
}

// ChangeEnforcement is what a batch's changes enforce mechanically, by the names of registered checks: Added
// are the checks the changed `MILO.md` registers that neither the active profile nor the base definition has,
// Harness the checks the profile or the base already had whose mechanical check files the changes alter.
type ChangeEnforcement struct {
	Added   []string
	Harness []string
}

// Checks are the names of every check the changes enforce: Added, then Harness.
func (e ChangeEnforcement) Checks() []string {
	return append(slices.Clone(e.Added), e.Harness...)
}

// namedChecks are the registered checks a definition text names, with their names; none when it is absent or
// not a valid definition.
func namedChecks(parse func(string) (runtime.FactoryDefinition, string, bool), text *string) []cstore.DevelopmentCheck {
	if text == nil {
		return nil
	}
	definition, _, ok := parse(*text)
	if !ok {
		return nil
	}
	out := make([]cstore.DevelopmentCheck, len(definition.Checks.Value))
	for i, check := range definition.Checks.Value {
		out[i] = cstore.DevelopmentCheck{Name: check.Name, Command: check.Command}
	}
	return out
}

// ImprovementChanges are a batch's changes judged against its base, reading each definition text once with
// parse: what they alter that an improvement must not (improvementViolations) and what they enforce
// mechanically (enforcedBy).
func ImprovementChanges(base runtime.RuntimeSnapshot, changes []cstore.FileChange, checks []cstore.DevelopmentCheck,
	parse DefinitionParser) ([]string, ChangeEnforcement) {
	read := onceEach(parse)
	mechanical := mechanicalCheckFiles(read, &base, changes, checks)
	return improvementViolations(read, mechanical, base, changes), enforcedBy(read, mechanical, base, changes, checks)
}

// enforcedBy is what a batch's changes enforce mechanically against its base, judged only from the files they
// change: the checks the changed definition registers anew, and the existing checks (of the active profile,
// checks, or of the base definition) whose files the changes alter within the scope an improvement may
// change. A file a check names that the changes remove enforces nothing. read reads definition texts,
// mechanical are the mechanical check files.
func enforcedBy(read func(string) (runtime.FactoryDefinition, string, bool), mechanical map[string]bool,
	base runtime.RuntimeSnapshot, changes []cstore.FileChange, checks []cstore.DevelopmentCheck) ChangeEnforcement {
	result := ChangeEnforcement{Added: []string{}, Harness: []string{}}
	existing := append(slices.Clone(checks), namedChecks(read, baseContent(&base, domain.FactoryPath))...)
	if after, changed := changedContent(changes, domain.FactoryPath); changed {
		for _, check := range namedChecks(read, after) {
			if !slices.ContainsFunc(existing, func(other cstore.DevelopmentCheck) bool { return other.Name == check.Name }) &&
				!slices.Contains(result.Added, check.Name) {
				result.Added = append(result.Added, check.Name)
			}
		}
	}
	for _, check := range existing {
		if slices.Contains(result.Harness, check.Name) || slices.Contains(result.Added, check.Name) {
			continue
		}
		files := checkFiles([][]string{check.Command})
		if slices.ContainsFunc(changes, func(change cstore.FileChange) bool {
			return change.Content != nil && files[change.Path] && mechanical[change.Path] &&
				change.Path != domain.FactoryPath && !harnessInstructions.Test(change.Path)
		}) {
			result.Harness = append(result.Harness, check.Name)
		}
	}
	return result
}

// EnforcedPoint is how a point is enforced once a build's changes are known: a point that plans a check is a
// registered check when the changes register a new one, a harness check when they change one that exists, and
// guidance when they do neither, whatever its proposal says; a point that plans guidance stays guidance.
func EnforcedPoint(point cstore.ImprovementPoint, changes ChangeEnforcement) cstore.ImprovementPointEnforcement {
	if ProposedEnforcement(point.Proposal.RegisteredCheck) == cstore.Guidance && !NeedsCheck(point) {
		return cstore.Guidance
	}
	switch {
	case len(changes.Added) > 0:
		return cstore.Registered
	case len(changes.Harness) > 0:
		return cstore.HarnessCheck
	}
	return cstore.Guidance
}

// UnenforcedPoints are the problems of a build that enforces a point needing a check only by guidance, one per
// such point in order: such a build is built again.
func UnenforcedPoints(points []cstore.ImprovementPoint, changes ChangeEnforcement) []string {
	problems := []string{}
	for _, point := range points {
		if NeedsCheck(point) && EnforcedPoint(point, changes) == cstore.Guidance {
			problems = append(problems, "개선점 "+point.ID+"의 원인은 지침 문장으로 고친 뒤 다시 나와 등록 검사나 하네스 검사로 막아야 합니다.")
		}
	}
	return problems
}

// EnforcementLines are the lines a pull request body shows for the points: each with its cause, evidence
// requests and enforcement, then how many are enforced only by guidance.
func EnforcementLines(points []cstore.ImprovementPoint) []string {
	lines := make([]string, 0, len(points)+1)
	for _, point := range points {
		lines = append(lines, "- "+point.ID+" ("+string(point.Cause)+"): 근거 요청 "+strings.Join(point.RequestIDS, ", ")+
			" · 강제 방식: "+EnforcementLabels[EnforcementOf(point)])
	}
	return append(lines, "지침 문장만으로 고친 개선점: "+strconv.Itoa(GuidanceOnly(points))+"개")
}

// EnforcementMeasure is how the factory loop's improvements were enforced over a window, an observation that
// gates nothing: the points of the batches activated in it, how many of them only guidance enforces (and that
// share, nil without points), and the product change runs that failed in it on a check an activated batch
// answers for, after that batch's activation, which shows checks that block work needlessly.
type EnforcementMeasure struct {
	Points        int
	Guidance      int
	GuidanceShare *float64
	CheckFailures int
}

// ActivatedAt is when an adopted bundle was activated: its adoption time, or for a bundle recorded without one,
// its last update.
func ActivatedAt(evolution *cstore.Evolution) float64 {
	if evolution.AdoptedAt != nil {
		return *evolution.AdoptedAt
	}
	return evolution.UpdatedAt
}

// EnforcementMeasureOf is the measure of [from, to) from the records and the project's bundles: a batch is
// activated when its bundle was adopted, at its adoption time; a run failed in the window when its latest record
// there is a failure.
func EnforcementMeasureOf(records LoopRecords, evolutions []cstore.Evolution, from, to float64) EnforcementMeasure {
	activated := map[string]float64{}
	for _, evolution := range evolutions {
		if evolution.Status == cstore.EvolutionStatusAdopted {
			activated[evolution.ID] = ActivatedAt(&evolution)
		}
	}
	type answering struct {
		since  float64
		checks []string
	}
	var batches []answering
	measure := EnforcementMeasure{}
	for i := range records.Runs {
		run := &records.Runs[i]
		if !IsImprovementRun(run) || run.Improvement.EvolutionID == nil {
			continue
		}
		at, ok := activated[*run.Improvement.EvolutionID]
		if !ok {
			continue
		}
		if at >= from && at < to {
			measure.Points += len(run.Improvement.Points)
			measure.Guidance += GuidanceOnly(run.Improvement.Points)
		}
		batches = append(batches, answering{since: at, checks: run.Improvement.EnforcingChecks})
	}
	if measure.Points > 0 {
		share := float64(measure.Guidance) / float64(measure.Points)
		measure.GuidanceShare = &share
	}
	for i := range records.Runs {
		run := &records.Runs[i]
		if !productRun(run) || run.Kind != cstore.RunKindChange || run.Status != cstore.RunStatusFailed || run.UpdatedAt < from || run.UpdatedAt >= to {
			continue
		}
		if slices.ContainsFunc(batches, func(batch answering) bool {
			return run.CreatedAt >= batch.since && slices.ContainsFunc(run.Checks, func(check cstore.CheckResult) bool {
				return check.Status == cstore.BenchmarkArmResultStatusFailed && slices.Contains(batch.checks, check.Name)
			})
		}) {
			measure.CheckFailures++
		}
	}
	return measure
}
