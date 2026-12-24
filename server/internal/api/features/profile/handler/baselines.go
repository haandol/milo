package profilehandler

import (
	"context"
	"encoding/json"
	"slices"
	"strconv"
	"strings"
	"sync"

	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/baseline"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// reviewedInitializationReason is the coverage reason of a file the merged initialization added.
const reviewedInitializationReason = "관리자가 검토한 초기화 변경에 포함된 파일입니다."

// OntologyAdoptionMode is how a business-model candidate is activated: Adopted is the adoption of its meaning
// by an owner of that meaning, Relocation the renewal of the latest adoption at new file locations.
type OntologyAdoptionMode string

// The adoption modes.
const (
	OntologyAdopted    OntologyAdoptionMode = "adopted"
	OntologyRelocation OntologyAdoptionMode = "relocation"
)

// BaselinePorts are the other features' rules the baseline services call.
type BaselinePorts struct {
	// ReconfirmMeaning is the requests feature's RequireMeaningReconfirmation for every request of the project,
	// run inside the caller's transaction as the actor's.
	ReconfirmMeaning func(ctx context.Context, projectID, actorID string) error
	// LatestAdoption is the requests feature's LatestAdoption: the project's most recently adopted business
	// model as stored, nil for none.
	LatestAdoption func(ctx context.Context, projectID string) (*jsjson.Object, error)
}

// Baselines adopts a project's reviewed baseline candidates and business models, by an administrator or, for
// a baseline the branch moved on without changing a reviewed document outside merged Milo changes,
// automatically.
type Baselines struct {
	ctx   *platform.Context
	ports BaselinePorts
	mu    sync.Mutex
	// waiting is the last not-renewable judgement per project, keyed by candidate revision and inherited
	// adoption.
	waiting map[string]string
}

// NewBaselines makes the baseline services over the context.
func NewBaselines(c *platform.Context, ports BaselinePorts) *Baselines {
	return &Baselines{ctx: c, ports: ports, waiting: map[string]string{}}
}

// AssertIndependentAdoption refuses (not_ready) adopting a record a proposed evolution bundle targets: separate
// adoption entry points cannot activate one member of a pending coordinated change. It is the review feature's rule
// (reviewhandler.AssertIndependentAdoption), defined here as well because the review feature imports this one.
func AssertIndependentAdoption(ctx context.Context, c *platform.Context, projectID, id string) error {
	bundles, err := c.Store.List(ctx, "evolutions", &projectID)
	if err != nil {
		return err
	}
	for _, raw := range bundles {
		bundle, err := decoded[cstore.Evolution]("evolutions", raw)
		if err != nil {
			return err
		}
		if bundle.Status != cstore.EvolutionStatusProposed {
			continue
		}
		for _, target := range bundle.Targets {
			if target.ID == id {
				return fail(domain.NotReady)
			}
		}
	}
	return nil
}

// baselineRecord is a stored record decoded and as stored, in its key order.
type baselineRecord[T any] struct {
	Value  *T
	Object *jsjson.Object
}

func baselineRequire[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (baselineRecord[T], error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return baselineRecord[T]{}, err
	}
	return baselineDecode[T](kind, raw)
}

func baselineDecode[T any](kind store.Kind, raw json.RawMessage) (baselineRecord[T], error) {
	value, err := decoded[T](kind, raw)
	if err != nil {
		return baselineRecord[T]{}, err
	}
	object, err := storedObject(raw)
	if err != nil {
		return baselineRecord[T]{}, err
	}
	return baselineRecord[T]{Value: value, Object: object}, nil
}

// inheritable reports whether an automatic renewal to a candidate at candidateSHA may inherit previous: an
// administrator adopted it at another version, and only the branch moving on aged it. An adoption a harness
// change or a reconnect invalidated waits for an administrator's review.
func inheritable(previous *cstore.Baseline, candidateSHA string) bool {
	return previous != nil && textOf(previous.AdoptedSHA) != "" && textOf(previous.AdoptedBy) != "" &&
		previous.InvalidatedBy == nil && *previous.AdoptedSHA != candidateSHA
}

func coverageUnknown(coverage []cstore.Coverage) bool {
	return slices.ContainsFunc(coverage, func(item cstore.Coverage) bool { return item.Status == cstore.CoverageStatusUnknown })
}

func (b *Baselines) credential(ctx context.Context, project *cstore.Project) (sourceport.Credential, error) {
	credential, err := b.ctx.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return sourceport.Credential{}, err
	}
	return platform.SourceCredential(credential), nil
}

func (b *Baselines) snapshot(ctx context.Context, project *cstore.Project, sha string) (*rt.RuntimeSnapshot, error) {
	credential, err := b.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	return b.ctx.Source.Snapshot(ctx, project.Connection, credential, sha)
}

// RenewAfterMerge renews the project baseline without an administrator only when the fresh candidate proposes
// no harness change, conflict or unknown area and its version either is exactly the previously
// administrator-adopted version plus the changes of Milo change PRs the provider confirms merged after that
// version on disjoint paths, or differs from that version, whoever committed it, in no reviewed document
// (baseline.ReviewedDocument): a harness, decision or factory definition file changed outside Milo's merged
// changes waits for an administrator's review. An adoption a harness change or a reconnect invalidated is never
// inherited. The renewed record names the inherited baseline and the merged PRs, audited as baseline.renewed,
// or, over other commits, every changed path, audited as baseline.renewed_branch. Anything else waits for an
// administrator (nil); that judgement is remembered for the same candidate revision and inherited adoption so
// waiting does not read the source again.
func (b *Baselines) RenewAfterMerge(ctx context.Context, actor *cstore.User, projectID, id string) (json.RawMessage, error) {
	project, err := b.ctx.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	candidate, err := required[cstore.Baseline](ctx, b.ctx.Store, "baselines", id)
	if err != nil {
		return nil, err
	}
	if candidate.ProjectID != projectID {
		return nil, fail(domain.NotFound)
	}
	if candidate.Status != cstore.BaselineStatusCandidate || len(candidate.Changes) > 0 || len(candidate.Conflicts) > 0 ||
		coverageUnknown(candidate.Coverage) {
		return nil, nil
	}
	var previous *cstore.Baseline
	if textOf(project.BaselineID) != "" {
		if previous, err = stored[cstore.Baseline](ctx, b.ctx.Store, "baselines", *project.BaselineID); err != nil {
			return nil, err
		}
	}
	if !inheritable(previous, candidate.SourceSHA) {
		return nil, nil
	}
	judgment := strings.Join([]string{candidate.ID, strconv.FormatFloat(candidate.Revision, 'f', -1, 64), previous.ID,
		*previous.AdoptedSHA}, ":")
	b.mu.Lock()
	waited := b.waiting[projectID] == judgment
	b.mu.Unlock()
	if waited {
		return nil, nil
	}
	credential, err := b.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	before, err := b.ctx.Source.Snapshot(ctx, project.Connection, credential, *previous.AdoptedSHA)
	if err != nil {
		return nil, err
	}
	after, err := b.ctx.Source.Snapshot(ctx, project.Connection, credential, candidate.SourceSHA)
	if err != nil {
		return nil, err
	}
	pullIDs, err := b.mergedMiloChanges(ctx, project, credential, *previous.AdoptedSHA, candidate.SourceSHA, before, after)
	if err != nil {
		return nil, err
	}
	var renewed *renewal
	if pullIDs != nil {
		renewed = &renewal{previousBaselineID: previous.ID, pullIDs: pullIDs, adoptedSHA: *previous.AdoptedSHA}
	} else if changed, stated := baseline.ChangedPaths(*before, *after); stated && !slices.ContainsFunc(changed, baseline.ReviewedDocument) {
		// Other commits leave every reviewed document as it was adopted: the fresh analysis carries the rest.
		renewed = &renewal{previousBaselineID: previous.ID, pullIDs: []string{}, changedPaths: changed, adoptedSHA: *previous.AdoptedSHA}
	}
	b.mu.Lock()
	if renewed == nil {
		b.waiting[projectID] = judgment
	} else {
		delete(b.waiting, projectID)
	}
	b.mu.Unlock()
	if renewed == nil {
		return nil, nil
	}
	return b.adoptReviewed(ctx, actor, projectID, id, int64(candidate.Revision), renewed)
}

// proposal is a Milo change PR that may explain a difference between two versions.
type proposal struct {
	pull   *cstore.PullsClass
	run    *cstore.RunsClass
	pushed bool
}

// mergedProposal is a proposal the provider confirmed merged in the interval, with the changes it brought.
type mergedProposal struct {
	pull        *cstore.PullsClass
	changes     []cstore.FileChange
	mergeCommit string
	base        string
}

func lookupFile(files map[string]rt.RuntimeSnapshotFile, path string) *rt.RuntimeSnapshotFile {
	if file, ok := files[path]; ok {
		return &file
	}
	return nil
}

// mergedMiloChanges are the pull ids of the Milo change PRs that explain every difference between two
// versions, or nil when the difference also contains anything else or cannot be attributed. A PR's Milo
// changes are its delivered run's changes or, once Milo itself pushed CI repair or target-integration commits
// to it, the content of the last head Milo published there against the target it last integrated. A PR is
// considered when it touches a path that differs between the versions (for a delivered run, with a change not
// already in the earlier version). A considered PR takes part only when the provider reports it merged in this
// interval: its provider merge commit is in the later version's history and not in the earlier one's. A PR
// merged before the earlier version takes no part, so a later commit restoring its content is not its merge.
// Each PR merged in the interval contributes only when every one of its changes is in the later version;
// otherwise it was overwritten in part, as when two PRs merged in the interval change the same path. A PR with
// Milo's own commits also needs its merged head to be Milo's last published head, so a person's later commit
// is never Milo's, and a target Milo integrated after the earlier version must itself be the earlier version
// plus the other Milo PRs merged into it, so a person's change Milo merged in is never Milo's. That, a merged
// PR without a merge commit, and history the provider cannot answer all wait for an administrator. before and
// after are the two versions as the caller read them.
func (b *Baselines) mergedMiloChanges(ctx context.Context, project *cstore.Project, credential sourceport.Credential, fromSHA, toSHA string,
	before, after *rt.RuntimeSnapshot) ([]string, error) {
	projectID := project.ID
	operations, err := b.ctx.Store.List(ctx, "operations", &projectID)
	if err != nil {
		return nil, err
	}
	confirmed := map[string]bool{}
	for _, raw := range operations {
		operation, err := decoded[cstore.Operation]("operations", raw)
		if err != nil {
			return nil, err
		}
		if (operation.Kind == cstore.CiRepair || operation.Kind == cstore.Integrate) && operation.State == cstore.OperationStateConfirmed {
			confirmed[operation.TargetID] = true
		}
	}
	pulls, err := b.ctx.Store.List(ctx, "pulls", &projectID)
	if err != nil {
		return nil, err
	}
	var proposals []proposal
	for _, raw := range pulls {
		pull, err := decoded[cstore.PullsClass]("pulls", raw)
		if err != nil {
			return nil, err
		}
		run, err := stored[cstore.RunsClass](ctx, b.ctx.Store, "runs", pull.RunID)
		if err != nil {
			return nil, err
		}
		// Milo's own changes: delivered request work and factory-improvement batches.
		if run != nil && run.Kind == cstore.RunKindChange && run.ProjectID == projectID && len(run.Changes) > 0 {
			// Commits Milo itself pushed to the PR after delivering it: CI repairs and target integrations.
			proposals = append(proposals, proposal{pull: pull, run: run, pushed: confirmed[pull.ID]})
		}
	}
	if len(proposals) == 0 {
		return nil, nil
	}
	read := func(sha string) (*rt.RuntimeSnapshot, error) {
		return b.ctx.Source.Snapshot(ctx, project.Connection, credential, sha)
	}
	if !before.Complete || !after.Complete {
		return nil, nil
	}
	earlier := workscope.SnapshotFilesByPath(*before)
	later := workscope.SnapshotFilesByPath(*after)
	differs := func(path string) bool {
		return !baseline.SameSourceFile(lookupFile(earlier, path), lookupFile(later, path))
	}
	contains := func(version, commit string) (*bool, error) {
		return b.ctx.Source.ContainsCommit(ctx, project.Connection, credential, version, commit)
	}
	var merged []*mergedProposal
	for _, item := range proposals {
		considered := false
		if item.pushed {
			for _, change := range item.run.Changes {
				considered = considered || differs(change.Path)
			}
			for _, file := range item.pull.Remote.Files {
				considered = considered || differs(file.Path)
			}
		} else {
			for _, change := range item.run.Changes {
				considered = considered || (differs(change.Path) && !baseline.ChangeKeepsSource(change, lookupFile(earlier, change.Path)))
			}
		}
		if !considered {
			continue
		}
		// The merge itself is confirmed with the provider, not inferred from the stored pull state.
		remote, err := b.ctx.Source.Pull(ctx, sourceport.Target{SourceConnection: project.Connection}, credential, item.pull.Remote.RemoteID)
		if err != nil {
			return nil, err
		}
		if remote.State != cstore.RemotePullStateMerged {
			continue
		}
		mergeCommit := textOf(remote.MergeCommitSHA)
		if mergeCommit == "" {
			return nil, nil
		}
		landed, err := contains(toSHA, mergeCommit)
		if err != nil || landed == nil {
			return nil, err
		}
		if !*landed {
			continue
		}
		landedEarlier, err := contains(fromSHA, mergeCommit)
		if err != nil || landedEarlier == nil {
			return nil, err
		}
		if *landedEarlier {
			continue
		}
		changes := item.run.Changes
		base := ""
		if item.pushed {
			// A commit after Milo's last publication is a person's: the PR's content is then not Milo's alone.
			published := textOf(item.pull.PublishedHeadSHA)
			if published == "" || remote.HeadSHA != published {
				return nil, nil
			}
			integrated := item.run.SourceSHA
			if value, ok := item.pull.IntegratedBase.Get(); ok {
				integrated = value
			}
			from, err := read(integrated)
			if err != nil {
				return nil, err
			}
			to, err := read(published)
			if err != nil {
				return nil, err
			}
			between, ok := baseline.ChangesBetween(*from, *to, nil)
			if !ok {
				return nil, nil
			}
			changes = between
			// The delivered run's own version was adopted when its work was admitted; a later target is checked.
			if integrated != item.run.SourceSHA && integrated != fromSHA {
				base = integrated
			}
		}
		for _, change := range changes {
			if !baseline.ChangeKeepsSource(change, lookupFile(later, change.Path)) {
				return nil, nil
			}
		}
		merged = append(merged, &mergedProposal{pull: item.pull, changes: changes, mergeCommit: mergeCommit, base: base})
	}
	for _, item := range merged {
		if item.base == "" {
			continue
		}
		reviewed, err := contains(fromSHA, item.base)
		if err != nil || reviewed == nil {
			return nil, err
		}
		if *reviewed {
			continue
		}
		// A target integrated after the earlier version holds exactly the other Milo PRs merged into it.
		var inTarget []cstore.FileChange
		for _, other := range merged {
			if other == item {
				continue
			}
			included, err := contains(item.base, other.mergeCommit)
			if err != nil || included == nil {
				return nil, err
			}
			if *included {
				inTarget = append(inTarget, other.changes...)
			}
		}
		target, err := read(item.base)
		if err != nil {
			return nil, err
		}
		if !target.Complete || !baseline.TreeIsSourcePlusChanges(*before, inTarget, *target) {
			return nil, nil
		}
	}
	// PRs that change the same path repeat it, which the tree comparison never accepts.
	var changes []cstore.FileChange
	ids := []string{}
	for _, item := range merged {
		changes = append(changes, item.changes...)
		ids = append(ids, item.pull.ID)
	}
	if len(merged) == 0 || !baseline.TreeIsSourcePlusChanges(*before, changes, *after) {
		return nil, nil
	}
	return ids, nil
}

// Adopt is an administrator's adoption of a reviewed baseline revision. An unchanged candidate is adopted at
// its own version, which must still be the branch head. A candidate with harness changes is adopted only after
// its initialization PR is merged according to the provider, at the merged branch head, and only when that
// whole tree is the frozen source plus exactly the reviewed changes and every source file was reviewed.
// Adoption replaces any earlier adoption, which becomes stale.
func (b *Baselines) Adopt(ctx context.Context, actor *cstore.User, projectID, id string, revision int64) (json.RawMessage, error) {
	return b.adoptReviewed(ctx, actor, projectID, id, revision, nil)
}

// renewal is the automatic renewal of an inherited adoption at adoptedSHA: by the merged Milo PRs pullIDs, or,
// with changedPaths (nil otherwise), over other commits that changed those paths.
type renewal struct {
	previousBaselineID string
	pullIDs            []string
	changedPaths       []string
	adoptedSHA         string
}

func fileChanges(changes []cstore.BaselineChange) []cstore.FileChange {
	result := make([]cstore.FileChange, len(changes))
	for i, change := range changes {
		result[i] = cstore.FileChange{Content: change.Content, Encoding: change.Encoding, Executable: change.Executable, Path: change.Path}
	}
	return result
}

// adoptReviewed adopts a reviewed candidate. A renewal is the automatic renewal judged against the inherited
// adoption at its adoptedSHA; its write transaction inherits that adoption only while it is still the project's
// baseline, still at that version and still inheritable, so a harness change or a reconnect committed while the
// provider was read ends it as a conflict and the next pass leaves the candidate for an administrator.
func (b *Baselines) adoptReviewed(ctx context.Context, actor *cstore.User, projectID, id string, revision int64,
	renewed *renewal) (json.RawMessage, error) {
	c := b.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	if err := AssertIndependentAdoption(ctx, c, projectID, id); err != nil {
		return nil, err
	}
	candidate, err := baselineRequire[cstore.Baseline](ctx, c.Store, "baselines", id)
	if err != nil {
		return nil, err
	}
	if candidate.Value.ProjectID != projectID {
		return nil, fail(domain.NotFound)
	}
	source, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	adoptedSHA := candidate.Value.SourceSHA
	coverage, _ := candidate.Object.Get("coverage")
	if len(candidate.Value.Changes) > 0 {
		project, err := b.mergedInitialization(ctx, actor, projectID, candidate.Value)
		if err != nil {
			return nil, err
		}
		adoptedSHA = source.BranchSHA
		snapshot, err := b.snapshot(ctx, project, adoptedSHA)
		if err != nil {
			return nil, err
		}
		original, err := b.snapshot(ctx, project, candidate.Value.SourceSHA)
		if err != nil {
			return nil, err
		}
		if err := invariant(snapshot.Complete && original.Complete, domain.NotReady); err != nil {
			return nil, err
		}
		entries := map[string]int{}
		for i := len(candidate.Value.Coverage) - 1; i >= 0; i-- {
			entries[candidate.Value.Coverage[i].Path] = i
		}
		for _, file := range original.Files {
			i, ok := entries[file.Path]
			if !ok || candidate.Value.Coverage[i].Digest == nil || *candidate.Value.Coverage[i].Digest != file.Digest ||
				candidate.Value.Coverage[i].Status == cstore.CoverageStatusUnknown {
				return nil, fail(domain.Conflict)
			}
		}
		// The entire adopted tree must be the frozen source plus reviewed changes, including unchanged files.
		if !baseline.TreeIsSourcePlusChanges(*original, fileChanges(candidate.Value.Changes), *snapshot) {
			return nil, fail(domain.Conflict)
		}
		stored, _ := coverage.([]any)
		adopted := make([]any, len(snapshot.Files))
		for n, file := range snapshot.Files {
			entry := jsjson.Obj("path", file.Path, "status", string(cstore.Analyzed), "reason", reviewedInitializationReason)
			if i, ok := entries[file.Path]; ok {
				entry = stored[i].(*jsjson.Object).Clone()
			}
			adopted[n] = entry.Set("digest", file.Digest)
		}
		coverage = adopted
		latest, err := c.CurrentSource(ctx, actor.ID, projectID)
		if err != nil {
			return nil, err
		}
		if latest.BranchSHA != adoptedSHA {
			return nil, fail(domain.Conflict)
		}
	} else if source.BranchSHA != candidate.Value.SourceSHA {
		return nil, fail(domain.Conflict)
	}
	action := "baseline.adopted"
	if renewed != nil {
		action = "baseline.renewed"
		if renewed.changedPaths != nil {
			action = "baseline.renewed_branch"
		}
	}
	var result json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, action, id, func(ctx context.Context) error {
		project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
		if err != nil {
			return err
		}
		current, err := baselineRequire[cstore.Baseline](ctx, c.Store, "baselines", id)
		if err != nil {
			return err
		}
		if err := AssertIndependentAdoption(ctx, c, projectID, id); err != nil {
			return err
		}
		if err := invariant(int64(current.Value.Revision) == revision, domain.Conflict); err != nil {
			return err
		}
		// A renewal inherits exactly the adoption it was judged against, and only while it is still inheritable.
		if renewed != nil {
			if err := invariant(textOf(project.BaselineID) == renewed.previousBaselineID, domain.Conflict); err != nil {
				return err
			}
			previous, err := stored[cstore.Baseline](ctx, c.Store, "baselines", renewed.previousBaselineID)
			if err != nil {
				return err
			}
			if err := invariant(inheritable(previous, current.Value.SourceSHA) && *previous.AdoptedSHA == renewed.adoptedSHA,
				domain.Conflict); err != nil {
				return err
			}
		}
		status := current.Value.Status
		if err := invariant((status == cstore.BaselineStatusCandidate || status == cstore.AwaitingMerge) &&
			len(current.Value.Conflicts) == 0 && !coverageUnknown(current.Value.Coverage), domain.NotReady); err != nil {
			return err
		}
		baselines, err := c.Store.List(ctx, "baselines", &projectID)
		if err != nil {
			return err
		}
		for _, raw := range baselines {
			earlier, err := baselineDecode[cstore.Baseline]("baselines", raw)
			if err != nil {
				return err
			}
			if earlier.Value.ID == id || earlier.Value.Status != cstore.BaselineStatusAdopted {
				continue
			}
			value := earlier.Object.Clone().Set("status", string(cstore.BaselineStatusStale)).Set("updatedAt", c.Now())
			if _, err := c.Store.Put(ctx, "baselines", jsjson.MustStringify(value), int64(earlier.Value.Revision)); err != nil {
				return err
			}
		}
		value := current.Object.Clone().Set("status", string(cstore.BaselineStatusAdopted)).Set("adoptedSha", adoptedSHA).
			Set("coverage", coverage).Set("adoptedBy", actor.ID)
		if renewed != nil {
			record := jsjson.Obj("previousBaselineId", renewed.previousBaselineID, "pullIds", stringValues(renewed.pullIDs))
			if renewed.changedPaths != nil {
				record.Set("changedPaths", stringValues(renewed.changedPaths))
			}
			value.Set("renewal", record)
		}
		value.Set("updatedAt", c.Now())
		if result, err = c.Store.Put(ctx, "baselines", jsjson.MustStringify(value), revision); err != nil {
			return err
		}
		stored, err := baselineRequire[cstore.Project](ctx, c.Store, "projects", projectID)
		if err != nil {
			return err
		}
		next := stored.Object.Clone().Set("baselineId", id).Set("authorityEpoch", stored.Value.AuthorityEpoch+1).
			Set("updatedAt", c.Now())
		_, err = c.Store.Put(ctx, "projects", jsjson.MustStringify(next), int64(stored.Value.Revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return result, nil
}

// mergedInitialization is the project of a changed candidate whose initialization PR the provider reports
// merged; before that it is not_ready, and a pull request of another project or run is not_found.
func (b *Baselines) mergedInitialization(ctx context.Context, actor *cstore.User, projectID string, candidate *cstore.Baseline) (*cstore.Project, error) {
	if textOf(candidate.PullID) == "" {
		return nil, fail(domain.NotReady)
	}
	pull, err := required[cstore.PullsClass](ctx, b.ctx.Store, "pulls", *candidate.PullID)
	if err != nil {
		return nil, err
	}
	if pull.ProjectID != projectID || pull.RunID != candidate.RunID {
		return nil, fail(domain.NotFound)
	}
	project, err := b.ctx.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	credential, err := b.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	remote, err := b.ctx.Source.Pull(ctx, sourceport.Target{SourceConnection: project.Connection}, credential, pull.Remote.RemoteID)
	if err != nil {
		return nil, err
	}
	return project, invariant(remote.State == cstore.RemotePullStateMerged, domain.NotReady)
}

func stringValues(values []string) []any {
	result := make([]any, len(values))
	for i, value := range values {
		result[i] = value
	}
	return result
}

// AdoptOntology activates a reviewed business-model candidate for its baseline. OntologyAdopted is the adoption
// of business meaning by an administrator or a designated domain expert. OntologyRelocation runs under
// administrator authority without a new meaning review: it renews the project's latest adoption only for a
// candidate recorded as a relocation of exactly that adoption, and only while the candidate's baseline still
// has no model, that adoption is still the latest one and the meaning and every element's cited bytes are
// still equal; otherwise it is a conflict and nothing changes. Requests whose analysis or decisions rest on
// meaning the activated model states differently move to confirmation in the same transaction.
func (b *Baselines) AdoptOntology(ctx context.Context, actor *cstore.User, projectID, id string, revision int64,
	mode OntologyAdoptionMode) (json.RawMessage, error) {
	c := b.ctx
	// Renewal of an unchanged meaning runs under administrator authority; meaning adoption belongs to its owners.
	owner := func(ctx context.Context) (*cstore.Project, error) {
		if mode == OntologyRelocation {
			return c.Project(ctx, actor.ID, projectID, cstore.Admin)
		}
		return c.BusinessModelOwner(ctx, actor.ID, projectID)
	}
	project, err := owner(ctx)
	if err != nil {
		return nil, err
	}
	if err := invariant(project.OntologyEnabled, domain.NotReady); err != nil {
		return nil, err
	}
	ontology, err := required[cstore.Ontology](ctx, c.Store, "ontologies", id)
	if err != nil {
		return nil, err
	}
	if err := AssertIndependentAdoption(ctx, c, projectID, id); err != nil {
		return nil, err
	}
	if err := invariant(ontology.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	source, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	if err := invariant(source.BranchSHA == ontology.SourceSHA, domain.Conflict); err != nil {
		return nil, err
	}
	snapshot, err := b.snapshot(ctx, project, ontology.SourceSHA)
	if err != nil {
		return nil, err
	}
	valid := len(workscope.BusinessModelProblems(*ontology, *snapshot)) == 0
	for _, concept := range ontology.Concepts {
		valid = valid && workscope.ValidEvidence(concept.Evidence, *snapshot)
	}
	for _, relation := range ontology.Relations {
		valid = valid && workscope.ValidEvidence(relation.Evidence, *snapshot)
	}
	if err := invariant(valid, domain.NotReady); err != nil {
		return nil, err
	}
	var result json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "ontology."+string(mode), id, func(ctx context.Context) error {
		currentProject, err := owner(ctx)
		if err != nil {
			return err
		}
		current, err := baselineRequire[cstore.Ontology](ctx, c.Store, "ontologies", id)
		if err != nil {
			return err
		}
		if err := AssertIndependentAdoption(ctx, c, projectID, id); err != nil {
			return err
		}
		if err := invariant(int64(current.Value.Revision) == revision && currentProject.BaselineID != nil &&
			current.Value.BaselineID == *currentProject.BaselineID, domain.Conflict); err != nil {
			return err
		}
		if mode == OntologyRelocation {
			if err := b.assertRelocation(ctx, projectID, current.Value); err != nil {
				return err
			}
		}
		if err := invariant(current.Value.Status == cstore.OntologyStatusCandidate && len(current.Value.Uncertainties) == 0,
			domain.NotReady); err != nil {
			return err
		}
		if err := invariant(currentProject.OntologyEnabled && currentProject.Status != cstore.Disconnected, domain.NotReady); err != nil {
			return err
		}
		adopted := current.Object.Clone().Set("status", string(cstore.OntologyStatusAdopted)).Set("adoptedBy", actor.ID).
			Set("updatedAt", c.Now())
		if result, err = c.Store.Put(ctx, "ontologies", jsjson.MustStringify(adopted), revision); err != nil {
			return err
		}
		model, err := baselineRequire[cstore.Baseline](ctx, c.Store, "baselines", current.Value.BaselineID)
		if err != nil {
			return err
		}
		next := model.Object.Clone().Set("ontologyId", id).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "baselines", jsjson.MustStringify(next), int64(model.Value.Revision)); err != nil {
			return err
		}
		if b.ports.ReconfirmMeaning == nil {
			return fail(domain.InternalError)
		}
		return b.ports.ReconfirmMeaning(ctx, projectID, actor.ID)
	})
	if err != nil {
		return nil, err
	}
	return result, nil
}

// assertRelocation refuses renewing anything but the latest adoption (not_ready for a candidate that is no
// recorded relocation), and only while its baseline has no model and meaning and cited bytes are identical
// (conflict otherwise).
func (b *Baselines) assertRelocation(ctx context.Context, projectID string, current *cstore.Ontology) error {
	previousID, recorded := current.PreviousID.Get()
	if current.ChangeKind == nil || *current.ChangeKind != cstore.Relocation || !recorded || previousID == "" {
		return fail(domain.NotReady)
	}
	if b.ports.LatestAdoption == nil {
		return fail(domain.InternalError)
	}
	latest, err := b.ports.LatestAdoption(ctx, projectID)
	if err != nil {
		return err
	}
	model, err := required[cstore.Baseline](ctx, b.ctx.Store, "baselines", current.BaselineID)
	if err != nil {
		return err
	}
	if model.OntologyID != nil || latest == nil {
		return fail(domain.Conflict)
	}
	previous, err := decoded[cstore.Ontology]("ontologies", jsjson.MustStringify(latest))
	if err != nil {
		return err
	}
	return invariant(previous.ID == previousID && workscope.OntologyMeaning(*previous) == workscope.OntologyMeaning(*current) &&
		workscope.SameOntologyEvidence(*previous, *current), domain.Conflict)
}
