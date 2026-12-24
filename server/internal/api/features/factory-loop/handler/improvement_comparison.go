package factoryloophandler

import (
	"context"
	"encoding/json"
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// CompareDefinition compares the definition the batch's pull request holds now: its head while open, the
// default branch once merged, and answers the comparison as stored. The definition's MILO.md yields the
// candidate; without one the candidate keeps the active profile's settings. A definition whose MILO.md is the
// one the batch already compared, whatever commit holds it and whichever profile is active now, is never
// compared again: that comparison stands and nil answers that nothing started. A different definition's bundle
// replaces the batch's earlier one, which ends with that reason.
//
// The comparison and an administrator's end exclude each other: the comparison first claims the batch in one
// transaction that sees it not ended, and records the bundle, its link to the batch and the comparison together
// in one transaction that sees the batch still not ended and still claimed by it. A read that took longer than
// ComparisonReadMS records nothing (nil), and a record that would end past the claim's lifetime is undone
// (not_ready). The claim is let go however the attempt ends.
func (m *Improvements) CompareDefinition(ctx context.Context, admin *cstore.User, run *cstore.RunsClass, pull *cstore.PullsClass) (json.RawMessage, error) {
	claim, err := m.ClaimComparison(ctx, run.ID)
	if err != nil || claim == nil {
		return nil, err
	}
	answer, err := m.compareClaimed(ctx, admin, run.ID, claim, pull)
	if release := m.ReleaseComparison(ctx, run.ID, claim.ID); release != nil {
		return nil, release
	}
	return answer, err
}

func (m *Improvements) compareClaimed(ctx context.Context, admin *cstore.User, runID string, claim *Claim, pull *cstore.PullsClass) (json.RawMessage, error) {
	c := m.ctx
	held, err := m.HeldDefinition(ctx, admin, claim.Run.Value, pull)
	if err != nil {
		return nil, err
	}
	fresh, err := m.NewDefinition(ctx, claim.Run.Value, held.File)
	if err != nil || !fresh {
		return nil, err
	}
	profile, err := m.DefinitionCandidate(ctx, held)
	if err != nil {
		return nil, err
	}
	var answer json.RawMessage
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil {
			return err
		}
		improvement := latest.Value.Improvement
		// Ended first, taken over or let go, or read past its limit: this attempt records nothing.
		if improvement.Ended != nil || improvement.Comparing == nil || improvement.Comparing.ID != claim.ID ||
			float64(c.Now())-claim.At >= factoryloopdomain.ComparisonReadMS {
			return nil
		}
		benchmark, err := m.RecordComparison(ctx, admin, latest, profile)
		if err != nil {
			return err
		}
		// Past the claim's lifetime an end may take the claim as no one's, so the record is undone.
		if err := invariant(float64(c.Now())-claim.At < factoryloopdomain.ComparisonClaimMS, domain.NotReady); err != nil {
			return err
		}
		answer = benchmark
		return nil
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

// proposalIDs are the ids of a review's proposals.
func proposalIDs(review *cstore.Review) []any {
	ids := []any{}
	if review.Assessment != nil {
		for _, proposal := range review.Assessment.Proposals {
			ids = append(ids, proposal.ID)
		}
	}
	return ids
}

// RecordComparison records, inside the comparison's transaction, the bundle of the definition candidate
// profile for the batch run, its link to the batch and its comparison, and lets the claim go; answers the
// comparison, the batch's own when the bundle is the one it already compared. A bundle it replaces ends with
// why: another definition was compared.
func (m *Improvements) RecordComparison(ctx context.Context, admin *cstore.User, run entry[cstore.RunsClass], profile *jsjson.Object) (json.RawMessage, error) {
	c := m.ctx
	improvement := run.Value.Improvement
	review, err := required[cstore.Review](ctx, c.Store, "reviews", improvement.ReviewID)
	if err != nil {
		return nil, err
	}
	raw, err := m.evolutions.PrepareBatch(ctx, admin, run.Value.ProjectID, review.ID, jsjson.Obj("revision", review.Revision,
		"targets", []any{}, "proposalIds", proposalIDs(review), "profile", profile))
	if err != nil {
		return nil, err
	}
	evolution, err := decoded[cstore.Evolution]("evolutions", raw)
	if err != nil {
		return nil, err
	}
	previous := textOf(improvement.EvolutionID)
	if previous == evolution.ID && textOf(improvement.BenchmarkID) != "" {
		if err := m.link(ctx, run.Value.ID, field{"comparing", jsjson.Undefined{}}); err != nil {
			return nil, err
		}
		return c.Store.Require(ctx, "benchmarks", *improvement.BenchmarkID)
	}
	if previous != "" && previous != evolution.ID {
		if err := m.EndBundle(ctx, run.Value.ProjectID, previous, replacedByDefinition); err != nil {
			return nil, err
		}
	}
	// The batch names its bundle first: only a batch's bundle may start a comparison.
	if err := m.link(ctx, run.Value.ID, field{"evolutionId", evolution.ID}, field{"benchmarkId", jsjson.Undefined{}},
		field{"draftReason", comparisonPending}); err != nil {
		return nil, err
	}
	// The cases are the grouped requests' fixed probes and the kept cases fixed when the batch started, and the
	// allowance is the batch's; the comparison takes both from the batch itself.
	benchmarkRaw, err := m.benchmarks.Start(ctx, admin, run.Value.ProjectID, evolution.ID, StartOptions{})
	if err != nil {
		return nil, err
	}
	benchmark, err := record(benchmarkRaw)
	if err != nil {
		return nil, err
	}
	if err := m.link(ctx, run.Value.ID, field{"benchmarkId", member(benchmark, "id")}, field{"comparing", jsjson.Undefined{}}); err != nil {
		return nil, err
	}
	return benchmarkRaw, nil
}

// Claim is a comparison's claim on its batch: its id, since when, and the batch as the claim recorded it.
type Claim struct {
	ID  string
	At  float64
	Run entry[cstore.RunsClass]
}

// ClaimComparison claims the batch for a comparison that is starting, in one transaction that sees it not
// ended, and answers the claim; nil when the batch ended first. While a claim lives an administrator's end is
// refused. A later attempt takes the claim over, live or outlived.
func (m *Improvements) ClaimComparison(ctx context.Context, runID string) (*Claim, error) {
	c := m.ctx
	id, err := m.evolutions.newID()
	if err != nil {
		return nil, err
	}
	var claim *Claim
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil || latest.Value.Improvement == nil || latest.Value.Improvement.Ended != nil {
			return err
		}
		at := float64(c.Now())
		improvement := memberObject(latest.Object, "improvement").Clone().Set("comparing", jsjson.Obj("id", id, "at", at))
		run, err := put[cstore.RunsClass](ctx, c.Store, "runs", latest.Object.Clone().Set("improvement", improvement), latest.Value.Revision)
		if err != nil {
			return err
		}
		claim = &Claim{ID: id, At: at, Run: run}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return claim, nil
}

// ReleaseOutlivedClaims lets go of every comparison claim on the project's batches that outlived its lifetime
// (ComparisonClaimMS): the attempt that made it can record nothing any more. The control pass does this for
// every project, a paused or disconnected one too. A live claim, or one replaced meanwhile, stays; letting go
// ends and records nothing else.
func (m *Improvements) ReleaseOutlivedClaims(ctx context.Context, projectID string) error {
	c := m.ctx
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return err
	}
	for _, run := range runs {
		if !factoryloopdomain.IsImprovementRun(run) || run.Improvement == nil || run.Improvement.Comparing == nil ||
			factoryloopdomain.ComparisonClaimed(run.Improvement, float64(c.Now())) {
			continue
		}
		claim := run.Improvement.Comparing.ID
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			latest, err := required[cstore.RunsClass](ctx, c.Store, "runs", run.ID)
			if err != nil {
				return err
			}
			if latest.Improvement != nil && latest.Improvement.Comparing != nil && latest.Improvement.Comparing.ID == claim &&
				!factoryloopdomain.ComparisonClaimed(latest.Improvement, float64(c.Now())) {
				return m.link(ctx, run.ID, field{"comparing", jsjson.Undefined{}})
			}
			return nil
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// ReleaseComparison releases the comparison claim id while the batch still holds it; a claim taken over stays.
func (m *Improvements) ReleaseComparison(ctx context.Context, runID, id string) error {
	c := m.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := required[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil {
			return err
		}
		if latest.Improvement != nil && latest.Improvement.Comparing != nil && latest.Improvement.Comparing.ID == id {
			return m.link(ctx, runID, field{"comparing", jsjson.Undefined{}})
		}
		return nil
	})
}

// Held is the definition a batch's pull request holds now: the project, the snapshot read, and its MILO.md
// (nil when it has none).
type Held struct {
	Project *cstore.Project
	Head    rt.RuntimeSnapshot
	File    *rt.RuntimeSnapshotFile
}

// HeldDefinition is the definition the batch's pull request holds now, read from the provider: its head while
// open, the default branch once merged. An incomplete read is not_ready.
func (m *Improvements) HeldDefinition(ctx context.Context, admin *cstore.User, run *cstore.RunsClass, pull *cstore.PullsClass) (Held, error) {
	c := m.ctx
	project, err := required[cstore.Project](ctx, c.Store, "projects", run.ProjectID)
	if err != nil {
		return Held{}, err
	}
	sha := pull.Remote.HeadSHA
	if pull.Remote.State == cstore.RemotePullStateMerged {
		source, err := c.CurrentSource(ctx, admin.ID, project.ID)
		if err != nil {
			return Held{}, err
		}
		sha = source.BranchSHA
	}
	head, err := m.snapshot(ctx, project, sha)
	if err != nil {
		return Held{}, err
	}
	held := Held{Project: project, Head: *head}
	for i := range head.Files {
		if head.Files[i].Path == domain.FactoryPath {
			held.File = &head.Files[i]
			break
		}
	}
	return held, nil
}

// snapshot is the project's complete snapshot of the commit; an incomplete or other one is not_ready.
func (m *Improvements) snapshot(ctx context.Context, project *cstore.Project, sha string) (*rt.RuntimeSnapshot, error) {
	c := m.ctx
	credential, err := c.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return nil, err
	}
	if c.Source == nil {
		return nil, fail(domain.NotReady)
	}
	head, err := c.Source.Snapshot(ctx, project.Connection, platform.SourceCredential(credential), sha)
	if err != nil {
		return nil, err
	}
	if err := invariant(head.Complete && head.SHA == sha, domain.NotReady); err != nil {
		return nil, err
	}
	return head, nil
}

// suffixedCandidate is the active profile's settings (as stored) as a candidate named with the suffix, without
// a source.
func suffixedCandidate(active entry[cstore.Profile], suffix string) (*jsjson.Object, error) {
	candidate, issues := profilehandler.ParseCandidate(profilehandler.ProfileContent(active.Object).
		Set("name", js.PrefixUTF16(active.Value.Name, 185)+suffix).Set("parentId", active.Value.ID).Set("source", nil))
	if issues != nil {
		return nil, invalid()
	}
	return candidate, nil
}

// definitionCandidateOf is the candidate a definition text yields over the active profile from the source
// given, schema-normalized, or the parse problems.
func definitionCandidateOf(active entry[cstore.Profile], text string, source cstore.FactorySource) (*jsjson.Object, []string, error) {
	parsed, problems := profiledomain.ParseFactoryDefinition(text, cstore.Product)
	if problems != nil {
		return nil, problems, nil
	}
	candidate, err := profiledomain.FactoryCandidate(*active.Value, parsed.Definition, parsed.Body, source)
	if err != nil {
		return nil, nil, err
	}
	object, ok := jsonOf(candidate).(*jsjson.Object)
	if !ok {
		return nil, nil, fail(domain.InternalError)
	}
	normalized, issues := profilehandler.ParseCandidate(object)
	if issues != nil {
		return nil, nil, invalid()
	}
	return normalized, nil, nil
}

// DefinitionCandidate is the profile candidate a held definition yields: its MILO.md over the active profile,
// or the active profile's settings when it has none. Refused (not_ready) while its content cannot be read and
// (invalid_input) when it is not a valid definition.
func (m *Improvements) DefinitionCandidate(ctx context.Context, held Held) (*jsjson.Object, error) {
	active, err := requiredRaw[cstore.Profile](ctx, m.ctx.Store, "profiles", held.Project.ProfileID)
	if err != nil {
		return nil, err
	}
	if held.File == nil {
		return suffixedCandidate(active, " · 개선 묶음")
	}
	if err := invariant(held.File.Content != nil, domain.NotReady); err != nil {
		return nil, err
	}
	digest := profiledomain.ContentDigest(*held.File.Content)
	candidate, problems, err := definitionCandidateOf(active, *held.File.Content, cstore.FactorySource{Path: domain.FactoryPath,
		Commit: held.Head.SHA, Digest: held.File.Digest, ContentDigest: &digest})
	if err != nil {
		return nil, err
	}
	if problems != nil {
		return nil, invalid()
	}
	return candidate, nil
}

// NewDefinition reports whether comparing the definition whose MILO.md is file (nil: none) would start a
// comparison: the batch compared nothing yet, or a MILO.md other than this one.
func (m *Improvements) NewDefinition(ctx context.Context, run *cstore.RunsClass, file *rt.RuntimeSnapshotFile) (bool, error) {
	compared, any, err := m.ComparedDefinition(ctx, run)
	if err != nil || !any {
		return true, err
	}
	var current *string
	switch {
	case file != nil && file.Content != nil:
		digest := profiledomain.ContentDigest(*file.Content)
		current = &digest
	case file != nil:
		current = &file.Digest
	}
	return !sameText(compared, current), nil
}

// ComparedDefinition is the MILO.md digest of the definition the batch's comparison compared (nil: it had
// none), and false while the batch has no comparison yet. It is the text's own digest, which the provider's
// digest of the same file is not.
func (m *Improvements) ComparedDefinition(ctx context.Context, run *cstore.RunsClass) (*string, bool, error) {
	c := m.ctx
	if run.Improvement == nil || textOf(run.Improvement.BenchmarkID) == "" {
		return nil, false, nil
	}
	benchmark, err := stored[cstore.Benchmark](ctx, c.Store, "benchmarks", *run.Improvement.BenchmarkID)
	if err != nil || benchmark == nil {
		return nil, false, err
	}
	profile, err := required[cstore.Profile](ctx, c.Store, "profiles", benchmark.Candidate.ProfileID)
	if err != nil {
		return nil, false, err
	}
	source, ok := profile.Source.Get()
	if !ok {
		return nil, true, nil
	}
	if source.ContentDigest != nil {
		return source.ContentDigest, true, nil
	}
	return &source.Digest, true, nil
}

// Recompare is an administrator comparing an improvement request again, and answers the run that compares it.
// Without points to leave out (without), a merged request is compared on the definition its merge left on the
// default branch, and only when that MILO.md differs from the one it compared (not_ready otherwise, changing
// nothing). With points to leave out, a request whose pull request is still open is revised without them: a new
// improvement request of the remaining points starts from the base commit under the administrator's new
// allowance (activeMinutes), and its result updates the same pull request. At least one point must remain and
// every point named must be the request's (invalid_input otherwise, changing nothing). Either way the earlier
// bundle ends and the new comparison follows the same conditions, on the cases the request fixed. A decided
// request is compared no more.
func (m *Improvements) Recompare(ctx context.Context, actor *cstore.User, projectID, runID string, raw any) (json.RawMessage, error) {
	c := m.ctx
	input, err := strictInput(raw, "without", "activeMinutes")
	if err != nil {
		return nil, err
	}
	var named []string
	if value := member(input, "without"); !isUndefined(value) {
		items, ok := value.([]any)
		if !ok || len(items) > 40 {
			return nil, invalid()
		}
		for _, item := range items {
			text, ok := item.(string)
			if !ok || jsjson.CodePoints(text) < 1 {
				return nil, invalid()
			}
			named = append(named, text)
		}
	}
	minutes, err := positiveInteger(input, "activeMinutes", patternMinutesMax, true)
	if err != nil {
		return nil, err
	}
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	runEntry, err := requireOwned[cstore.RunsClass](ctx, c.Store, "runs", runID, projectID)
	if err != nil {
		return nil, err
	}
	run := runEntry.Value
	if err := invariant(factoryloopdomain.IsImprovementRun(run), domain.NotFound); err != nil {
		return nil, err
	}
	bundle, err := m.WaitingBundle(ctx, run)
	if err != nil {
		return nil, err
	}
	if err := invariant(bundle.Value != nil, domain.NotReady); err != nil {
		return nil, err
	}
	pull, err := m.pullOf(ctx, run)
	if err != nil {
		return nil, err
	}
	if len(named) == 0 {
		if err := invariant(pull != nil && pull.Remote.State == cstore.RemotePullStateMerged, domain.NotReady); err != nil {
			return nil, err
		}
		benchmark, err := m.CompareDefinition(ctx, actor, run, pull)
		if err != nil {
			return nil, err
		}
		if err := invariant(benchmark != nil, domain.NotReady); err != nil {
			return nil, err
		}
		return c.Store.Require(ctx, "runs", run.ID)
	}
	if err := invariant(pull != nil && pull.Remote.State == cstore.Open, domain.NotReady); err != nil {
		return nil, err
	}
	var without []string
	for _, id := range named {
		if !slices.Contains(without, id) {
			without = append(without, id)
		}
	}
	js.SortUTF16(without)
	improvement := memberObject(runEntry.Object, "improvement")
	points := []any{}
	for _, point := range objects(member(improvement, "points")) {
		if id, _ := point.String("id"); !slices.Contains(without, id) {
			points = append(points, point)
		}
	}
	all := factoryloopdomain.LeavableOut(run)
	known := true
	for _, id := range without {
		known = known && slices.Contains(all, id)
	}
	// A revision works under a new finite allowance the administrator names; the request's use stays recorded.
	if err := invariant(minutes != nil && known && len(points) > 0, domain.InvalidInput); err != nil {
		return nil, err
	}
	reviewID := run.Improvement.ReviewID
	id := platform.Hash(jsjson.Obj("improvementBatch", reviewID, "without", stringList(without)))[:36]
	// Leaving points out after seeing results never changes the cases: the redo keeps the batch's set.
	fixed := jsjson.Obj("reviewId", reviewID, "points", points, "caseIds", member(improvement, "caseIds"),
		"casesLeftOut", member(improvement, "casesLeftOut"))
	if origin := member(improvement, "originRunIds"); jsjson.Truthy(origin) {
		fixed.Set("originRunIds", origin)
	}
	activeMS := *minutes * 60_000
	predecessor := run.ID
	redo, err := m.batchRun(ctx, batchInput{project: project, id: id, actor: actor, improvement: fixed, caseIDs: run.Improvement.CaseIDS,
		reviewID: reviewID, budgetID: platform.Hash(jsjson.Obj("improvement", reviewID, "without", stringList(without))),
		activeMS: &activeMS, predecessor: &predecessor})
	if err != nil {
		return nil, err
	}
	queued, err := m.queue(ctx, actor, projectID, id, redo)
	if err != nil {
		return nil, err
	}
	if err := m.EndBundle(ctx, projectID, bundle.Value.ID, "개선점 "+strings.Join(without, ", ")+"을 뺀 묶음으로 다시 비교합니다."); err != nil {
		return nil, err
	}
	return queued, nil
}

// ComparisonSpend is the active time the replays of the request's comparisons spent, which its allowance
// includes.
func (m *Improvements) ComparisonSpend(ctx context.Context, run *cstore.RunsClass) (float64, error) {
	if run.Improvement == nil || len(run.Improvement.ComparisonIDS) == 0 {
		return 0, nil
	}
	runs, err := listed[cstore.RunsClass](ctx, m.ctx.Store, "runs", &run.ProjectID)
	if err != nil {
		return 0, err
	}
	spent := 0.0
	for _, item := range runs {
		if item.Benchmark != nil && slices.Contains(run.Improvement.ComparisonIDS, item.Benchmark.ID) {
			spent += item.ActiveMS
		}
	}
	return spent, nil
}

// BaseDefinition is the MILO.md text of the commit the request works from, nil when it has none.
func (m *Improvements) BaseDefinition(ctx context.Context, run *cstore.RunsClass) (*string, error) {
	project, err := required[cstore.Project](ctx, m.ctx.Store, "projects", run.ProjectID)
	if err != nil {
		return nil, err
	}
	base, err := m.snapshot(ctx, project, run.SourceSHA)
	if err != nil {
		return nil, err
	}
	for _, file := range base.Files {
		if file.Path == domain.FactoryPath {
			if file.Content == nil {
				return nil, nil
			}
			text := snapshotText(file)
			return &text, nil
		}
	}
	return nil, nil
}

// Compared judges a finished comparison of an improvement request's build (see Judge): its incompleteness,
// regressions and weakening, the latest build's own weakening included, are the failures. again judges a
// comparison that already judged an earlier, identical build.
func (m *Improvements) Compared(ctx context.Context, benchmark *cstore.Benchmark, again bool) error {
	runs, err := listed[cstore.RunsClass](ctx, m.ctx.Store, "runs", &benchmark.ProjectID)
	if err != nil {
		return err
	}
	index := slices.IndexFunc(runs, func(item *cstore.RunsClass) bool {
		return factoryloopdomain.IsImprovementRun(item) && item.Improvement != nil && textOf(item.Improvement.BenchmarkID) == benchmark.ID
	})
	if index < 0 {
		return nil
	}
	run := runs[index]
	if run.Status != cstore.AwaitingExternal || run.Stage != "benchmark" {
		return nil
	}
	if !again && (run.Improvement.ComparedRound == nil || *run.Improvement.ComparedRound != run.Rounds) {
		return nil
	}
	failures := []string{}
	if benchmark.Status == cstore.BenchmarkStatusIncomplete {
		reason := comparisonUnfinished
		if benchmark.Reason != nil {
			reason = *benchmark.Reason
		}
		failures = append(failures, reason)
	}
	if len(benchmark.Regressions) > 0 {
		failures = append(failures, regressionsFailure+strings.Join(benchmark.Regressions, ", "))
	}
	// The definition's weakening the comparison judged, and what the latest build's repository changes weaken.
	weak := append(slices.Clone(benchmark.Weakening), run.Improvement.Weakening...)
	if len(weak) > 0 {
		failures = append(failures, weakeningFailure+strings.Join(weak, ", "))
	}
	return m.Judge(ctx, run.ID, failures, benchmark, false)
}
