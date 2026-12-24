package runshandler

import (
	"context"
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/baseline"
	factorysettings "github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// maxTextLength bounds a free text a record keeps, as every text of the core schemas is bounded.
const maxTextLength = 100_000

// The conflicts and uncertainties a baseline or ontology candidate records.
const (
	repeatedChangeConflict  = "하네스 후보가 같은 파일을 여러 번 변경합니다: "
	missingHarnessConflict  = "하네스 후보에 필요한 산출물이 없습니다: "
	undocumentedConflict    = "AGENTS.md나 개발 안내에 등록된 개발 검사 명령이 없습니다: "
	acceptedDeletedConflict = "승인된 결정 문서의 삭제는 별도 결정이 필요합니다: "
	acceptedChangedConflict = "승인된 결정 문서의 변경은 별도 결정이 필요합니다: "
	partialBaselineConflict = "중단된 분석의 부분 결과입니다. 남은 범위를 확인해야 합니다."
	partialOntology         = "중단된 분석의 부분 결과입니다."
)

// acceptBaseline records a baseline candidate for administrator review and answers its id. Every tracked
// source file must be listed once (invalid_input). Proposed changes may touch only harness files (forbidden);
// changes that keep a file as it is are dropped, and each remaining change is marked as the `/init`
// instructions or an additional preparation output. A file the source excludes is excluded unless the model
// left it unknown, and both reasons are kept. The candidate is complete only when the resulting harness has
// AGENTS.md, DESIGN.md and the decision index, the resulting AGENTS.md or development guide states every
// registered check command, no file is unknown, no Accepted decision document is edited or deleted, and no file
// is changed more than once, since a repeated path would be judged by one entry and published from another;
// anything missing is recorded as a conflict.
//
// The factory definition is the verification's alone (see profilehandler.AcceptedFactoryVerification): the
// import may not propose MILO.md, a verified draft adds its definition candidate to the changes, with the
// factory loop's default definition beside it unless the branch has one, and the checks that candidate
// registers count among the registered checks the guidance must state. A candidate recorded again replaces the
// run's earlier one and keeps no verification its run no longer establishes. The write is the caller's
// transaction's.
func (r *CandidateResults) acceptBaseline(ctx context.Context, id string, run *entry[cstore.RunsClass], candidate, result *jsjson.Object,
	snapshot rt.RuntimeSnapshot, partial bool) (string, error) {
	c := r.ctx
	coverage := items(member(candidate, "coverage"))
	paths := map[string]bool{}
	for _, item := range coverage {
		paths[textOf(field(item, "path"))] = true
	}
	sourceFiles := workscope.SnapshotFilesByPath(snapshot)
	if err := check(len(coverage) == len(snapshot.Files) && len(paths) == len(snapshot.Files), domain.InvalidInput); err != nil {
		return "", err
	}
	for _, file := range snapshot.Files {
		if err := check(paths[file.Path], domain.InvalidInput); err != nil {
			return "", err
		}
	}
	proposed := items(member(candidate, "changes"))
	for _, change := range proposed {
		if err := check(runsdomain.IsHarnessPath(textOf(field(change, "path"))), domain.Forbidden); err != nil {
			return "", err
		}
	}
	output, _ := typed[*rt.FactoryVerificationOutput](member(result, "factoryVerification"))
	keep := func(ctx context.Context, projectID string, hook *rt.HookResult) (*cstore.HookResult, error) {
		return StoredHook(ctx, c.Store, projectID, hook)
	}
	verified, err := profilehandler.AcceptedFactoryVerification(ctx, c.Store, run.value, snapshot, output, keep)
	if err != nil {
		return "", err
	}
	changes := []any{}
	for _, change := range proposed {
		path := textOf(field(change, "path"))
		value, _ := typed[cstore.FileChange](change)
		file, found := sourceFiles[path]
		var prior *rt.RuntimeSnapshotFile
		if found {
			prior = &file
		}
		if !baseline.ChangeKeepsSource(value, prior) {
			changes = append(changes, change.(*jsjson.Object).Clone().Set("artifact", string(baseline.HarnessArtifact(path))))
		}
	}
	if verified.Change != nil {
		changes = append(changes, verified.Change)
		if _, ok := sourceFiles[factorysettings.FactoryLoopPath]; !ok {
			changes = append(changes, jsjson.Obj("path", factorysettings.FactoryLoopPath, "content", factoryloopdomain.DefaultFactoryLoopDefinition,
				"encoding", "utf8", "artifact", string(cstore.Preparation)))
		}
	}
	changeValues, _ := typed[[]cstore.FileChange](changes)
	resulting := map[string]bool{}
	for path := range sourceFiles {
		resulting[path] = true
	}
	for _, change := range changes {
		if path := textOf(field(change, "path")); field(change, "content") == nil {
			delete(resulting, path)
		} else {
			resulting[path] = true
		}
	}
	accepted := baseline.AcceptedDecisionPaths(snapshot)
	conflicts := slices.Clone(items(member(candidate, "conflicts")))
	var proposedPaths []string
	for _, change := range proposed {
		proposedPaths = append(proposedPaths, textOf(field(change, "path")))
	}
	var repeated []string
	for i, path := range proposedPaths {
		if slices.Index(proposedPaths, path) != i {
			repeated = append(repeated, path)
		}
	}
	for _, path := range unique(repeated) {
		conflicts = append(conflicts, repeatedChangeConflict+path)
	}
	for _, path := range runsdomain.HarnessFiles {
		if !resulting[path] {
			conflicts = append(conflicts, missingHarnessConflict+path)
		}
	}
	for _, conflict := range verified.Conflicts {
		conflicts = append(conflicts, conflict)
	}
	registered := slices.Clone(run.value.Profile.Checks)
	for _, check := range verified.Registered {
		if !slices.ContainsFunc(run.value.Profile.Checks, func(item cstore.DevelopmentCheck) bool {
			return domain.CheckIdentity(item.Name, item.Command) == domain.CheckIdentity(check.Name, check.Command)
		}) {
			registered = append(registered, check)
		}
	}
	guidance := make([]*string, len(runsdomain.GuidanceFiles))
	for i, path := range runsdomain.GuidanceFiles {
		guidance[i] = baseline.ResultingText(snapshot, changeValues, path)
	}
	for _, check := range baseline.UndocumentedChecks(registered, guidance) {
		conflicts = append(conflicts, undocumentedConflict+strings.Join(check.Command, " "))
	}
	for _, change := range changes {
		path := textOf(field(change, "path"))
		if !accepted[path] {
			continue
		}
		if field(change, "content") == nil {
			conflicts = append(conflicts, acceptedDeletedConflict+path)
		} else {
			conflicts = append(conflicts, acceptedChangedConflict+path)
		}
	}
	if partial {
		conflicts = append(conflicts, partialBaselineConflict)
	}
	complete := !partial && len(conflicts) == 0 && !slices.ContainsFunc(coverage, func(item any) bool {
		return field(item, "status") == string(rt.ECoverageStatusUnknown)
	})
	var existing *entry[cstore.Baseline]
	if run.value.ResultID != nil && *run.value.ResultID != "" {
		if existing, err = getEntry[cstore.Baseline](ctx, c, "baselines", *run.value.ResultID); err != nil {
			return "", err
		}
	}
	var start *jsjson.Object
	expected := 0.0
	if existing != nil {
		start, expected = existing.object.Clone(), existing.value.Revision
	} else {
		entity, err := c.Entity(run.value.ProjectID, "")
		if err != nil {
			return "", err
		}
		start = entity.Object()
	}
	status := cstore.BaselineStatusCandidate
	if !complete {
		status = cstore.BaselineStatusIncomplete
	}
	covered := make([]any, len(coverage))
	for i, item := range coverage {
		object := item.(*jsjson.Object).Clone()
		file := sourceFiles[textOf(member(object, "path"))]
		if file.Reason == nil || *file.Reason == "" {
			covered[i] = object.Set("digest", file.Digest)
			continue
		}
		// The source exclusion wins over an analysed claim; a model's unknown verdict stays visible.
		status := member(object, "status")
		if status == string(rt.Analyzed) {
			status = string(rt.ECoverageStatusExcluded)
		}
		reasons := []string{*file.Reason}
		if reason := member(object, "reason"); reason != *file.Reason {
			reasons = append(reasons, joined(reason))
		}
		covered[i] = object.Set("status", status).Set("reason", js.PrefixUTF16(strings.Join(reasons, " · "), maxTextLength)).
			Set("digest", file.Digest)
	}
	var verification any = jsjson.Undefined{}
	if verified.Verification != nil {
		verification = verified.Verification
	}
	written, err := putEntry[cstore.Baseline](ctx, c, "baselines", start.Set("sourceSha", run.value.SourceSHA).Set("adoptedSha", nil).
		Set("status", string(status)).Set("coverage", covered).Set("changes", changes).Set("conflicts", conflicts).
		Set("summary", member(candidate, "summary")).Set("toolVersion", member(candidate, "toolVersion")).Set("runId", id).
		Set("ontologyId", nil).Set("pullId", nil).Set("adoptedBy", nil).Set("factoryVerification", verification), expected)
	if err != nil {
		return "", err
	}
	return written.value.ID, nil
}

// joined is a value as Array.prototype.join writes an element: null and undefined as nothing, a string as it
// is.
func joined(value any) string {
	if nullish(value) {
		return ""
	}
	if text, ok := value.(string); ok {
		return text
	}
	return string(jsjson.MustStringify(value))
}

// acceptOntology records a business-model candidate on its run's baseline (not_ready without one) and answers
// its id; it never adopts itself (adoptedBy is null) and its status is computed here, not taken from the
// generator. The candidate is reviewable (candidate) only when the run finished, it names at least one
// concept, no concept or relation is conflicting or unconfirmed, it states no uncertainty, and the
// concept-evidence and business-model checks find no problem. Anything else is incomplete, with each problem
// recorded as an uncertainty. A partial result is still stored, as incomplete with an added uncertainty naming
// it partial. previousId is the project's most recent adoption on any baseline, and changeKind compares the
// candidate with it: initial without one, relocation when the meaning and every cited byte and quotation are
// the same and only file locations differ, and meaning otherwise. The write is the caller's transaction's.
func (r *CandidateResults) acceptOntology(ctx context.Context, run *entry[cstore.RunsClass], candidate *jsjson.Object,
	snapshot rt.RuntimeSnapshot, partial bool) (string, error) {
	c := r.ctx
	if err := check(run.value.BaselineID != nil && *run.value.BaselineID != "", domain.NotReady); err != nil {
		return "", err
	}
	proposal, _ := typed[cstore.Ontology](candidate)
	problems := append(workscope.ConceptEvidenceProblems(proposal, snapshot), workscope.BusinessModelProblems(proposal, snapshot)...)
	settled := func(list any) bool {
		return !slices.ContainsFunc(items(list), func(item any) bool {
			verdict := field(item, "sourceVerdict")
			return verdict == "conflicting" || verdict == "unconfirmed"
		})
	}
	uncertainties := slices.Clone(items(member(candidate, "uncertainties")))
	complete := !partial && len(items(member(candidate, "concepts"))) > 0 && settled(member(candidate, "concepts")) &&
		settled(member(candidate, "relations")) && len(uncertainties) == 0 && len(problems) == 0
	previous, err := requestshandler.LatestAdoption(ctx, c.Store, run.value.ProjectID)
	if err != nil {
		return "", err
	}
	entity, err := c.Entity(run.value.ProjectID, "")
	if err != nil {
		return "", err
	}
	status := cstore.OntologyStatusCandidate
	if !complete {
		status = cstore.OntologyStatusIncomplete
	}
	object := entity.Object().Set("baselineId", *run.value.BaselineID).Set("turtle", member(candidate, "turtle")).
		Set("sourceSha", run.value.SourceSHA).Set("status", string(status)).Set("concepts", member(candidate, "concepts")).
		Set("relations", member(candidate, "relations"))
	if model := member(candidate, "businessModel"); jsjson.Truthy(model) {
		object.Set("businessModel", model)
	}
	var previousID any
	changeKind := cstore.Initial
	if previous != nil {
		previousID, changeKind = previous.Value.ID, cstore.Meaning
		if workscope.OntologyMeaning(*previous.Value) == workscope.OntologyMeaning(proposal) &&
			workscope.SameOntologyEvidence(*previous.Value, proposal) {
			changeKind = cstore.Relocation
		}
	}
	for _, problem := range problems {
		uncertainties = append(uncertainties, problem)
	}
	if partial {
		uncertainties = append(uncertainties, partialOntology)
	}
	written, err := putEntry[cstore.Ontology](ctx, c, "ontologies", object.Set("previousId", previousID).Set("changeKind", string(changeKind)).
		Set("uncertainties", uncertainties).Set("toolVersion", member(candidate, "toolVersion")).Set("adoptedBy", nil), 0)
	if err != nil {
		return "", err
	}
	return written.value.ID, nil
}
