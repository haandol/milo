package factoryloophandler

import (
	"cmp"
	"context"
	"encoding/json"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// stored is a record of the kind decoded into its contract type, nil when there is none.
func stored[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return decoded[T](kind, raw)
}

// required is a record of the kind decoded into its contract type; a missing one is not_found.
func required[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return decoded[T](kind, raw)
}

func decoded[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

// listed are the records of the kind in the project (every project for nil), decoded.
func listed[T any](ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]*T, error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	values := make([]*T, 0, len(raws))
	for _, raw := range raws {
		value, err := decoded[T](kind, raw)
		if err != nil {
			return nil, err
		}
		values = append(values, value)
	}
	return values, nil
}

// entry is a stored record both as its contract type and as its JSON object in stored key order.
type entry[T any] struct {
	Value  *T
	Object *jsjson.Object
}

func entryOf[T any](kind store.Kind, raw json.RawMessage) (entry[T], error) {
	value, err := decoded[T](kind, raw)
	if err != nil {
		return entry[T]{}, err
	}
	object, err := record(raw)
	if err != nil {
		return entry[T]{}, err
	}
	return entry[T]{Value: value, Object: object}, nil
}

func entries[T any](ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]entry[T], error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	values := make([]entry[T], 0, len(raws))
	for _, raw := range raws {
		value, err := entryOf[T](kind, raw)
		if err != nil {
			return nil, err
		}
		values = append(values, value)
	}
	return values, nil
}

func values[T any](items []*T) []T {
	out := make([]T, len(items))
	for i, item := range items {
		out[i] = *item
	}
	return out
}

func textOf(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

// UnsettledPublications are the publications of the batch run that may have reached the provider without a
// confirmed outcome yet: sent, or unknown.
func UnsettledPublications(ctx context.Context, c *platform.Context, run *cstore.RunsClass) ([]*cstore.Operation, error) {
	operations, err := listed[cstore.Operation](ctx, c.Store, "operations", &run.ProjectID)
	if err != nil {
		return nil, err
	}
	unsettled := []*cstore.Operation{}
	for _, operation := range operations {
		if operation.Kind == cstore.Publish && operation.TargetID == run.ID &&
			(operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown) {
			unsettled = append(unsettled, operation)
		}
	}
	return unsettled, nil
}

// KeptCaseSet is the kept evaluation cases a batch's comparison uses, and the active ones beyond its limit.
type KeptCaseSet struct {
	CaseIDs      []string
	CasesLeftOut []string
}

// KeptCases are the kept evaluation cases a batch's comparison uses: every case an administrator keeps active
// (archiving a case is how an administrator leaves it out), oldest first and then by id in the Unicode root
// collation, up to the comparison's limit; those beyond it are named as left out.
func KeptCases(ctx context.Context, c *platform.Context, projectID string) (KeptCaseSet, error) {
	cases, err := listed[cstore.EvaluationCase](ctx, c.Store, "evaluationCases", &projectID)
	if err != nil {
		return KeptCaseSet{}, err
	}
	active := []*cstore.EvaluationCase{}
	for _, item := range cases {
		if item.Status == cstore.EvaluationCaseStatusActive {
			active = append(active, item)
		}
	}
	slices.SortStableFunc(active, func(a, b *cstore.EvaluationCase) int {
		if order := cmp.Compare(a.CreatedAt, b.CreatedAt); order != 0 {
			return order
		}
		return js.LocaleCompare(a.ID, b.ID)
	})
	ids := make([]string, len(active))
	for i, item := range active {
		ids[i] = item.ID
	}
	limit := min(len(ids), factoryloopdomain.KeptCasesMax)
	return KeptCaseSet{CaseIDs: ids[:limit], CasesLeftOut: append([]string{}, ids[limit:]...)}, nil
}

// improvementBatches are the project's improvement runs.
func improvementBatches(runs []*cstore.RunsClass) []*cstore.RunsClass {
	batches := []*cstore.RunsClass{}
	for _, run := range runs {
		if factoryloopdomain.IsImprovementRun(run) {
			batches = append(batches, run)
		}
	}
	return batches
}

func bundlesByID(bundles []*cstore.Evolution) map[string]cstore.Evolution {
	byID := map[string]cstore.Evolution{}
	for _, bundle := range bundles {
		byID[bundle.ID] = *bundle
	}
	return byID
}

// BatchDefinitionHold is why a profile holding the factory definition whose MILO.md digest is definition.Digest
// may not become the active profile outside an improvement batch's bundle (BatchDefinitionHeldReason), or ""
// when it may. A definition an improvement batch changed activates only through that batch's bundle, which needs
// the comparison of exactly that definition against the profile active then, without regression or weakening;
// no other candidate of it, built over whichever profile, stands in for that.
//
// So a batch whose commits change MILO.md, together with the other batches of its pattern review, holds what it
// changed, whatever became of it and whether or not Milo has recorded its merge yet: every MILO.md its commits
// wrote, compared or not; every definition a bundle of its review compared; and what the default branch holds
// (definition.BranchDigest) while its pull request is merged and its decision still waits, since that is the
// merged definition, compared again before its bundle activates. The observation keeps what it recorded held
// among the record's heldDigests, held after the decision too. A batch holds nothing the project had before it
// started: a definition a profile stored then held, or the one its work started from (baseDefinition), stays
// selectable, also when the batch wrote it again or a person restored it. Nor is a person's definition from
// before its merge the merged definition when a person restores it while the decision waits: a candidate Milo
// stored of it from a commit whose history, as contains answers, lacks the merge commit the provider named for
// every such merged pull request keeps it selectable, unless the batch's commits wrote it or a bundle of its
// review compared it. A candidate whose commit holds a merge commit is held; so is every candidate while the
// provider names no merge commit or cannot answer the history (nil). A failed contains read fails the
// judgement. The exact profile a bundle activated (definition.ProfileID) is selected again like any profile
// that was active before.
func BatchDefinitionHold(ctx context.Context, c *platform.Context, projectID string, definition profilehandler.HeldDefinition,
	contains factoryloopdomain.CommitAncestry) (string, error) {
	same := func(digest *string) bool {
		return digest != nil && *digest != "" &&
			(*digest == definition.Digest || (definition.ContentDigest != nil && *digest == *definition.ContentDigest))
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return "", err
	}
	batches := improvementBatches(runs)
	changing := []*cstore.RunsClass{}
	for _, run := range batches {
		if factoryloopdomain.ChangesDefinition(run) {
			changing = append(changing, run)
		}
	}
	if len(changing) == 0 {
		return "", nil
	}
	bundles, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return "", err
	}
	if definition.ProfileID != nil && *definition.ProfileID != "" {
		for _, bundle := range bundles {
			if bundle.Status != cstore.EvolutionStatusAdopted {
				continue
			}
			for _, target := range bundle.Targets {
				if target.Kind == cstore.EvolutionTargetKindProfile && target.ID == *definition.ProfileID {
					return "", nil
				}
			}
		}
	}
	observed, err := stored[cstore.FactoryDefinitionRecord](ctx, c.Store, "factoryDefinitions", profilehandler.FactoryDefinitionRecordID(projectID))
	if err != nil {
		return "", err
	}
	if observed != nil && slices.Contains(observed.HeldDigests, definition.Digest) {
		return factoryloopdomain.BatchDefinitionHeldReason, nil
	}
	profiles, err := listed[cstore.Profile](ctx, c.Store, "profiles", &projectID)
	if err != nil {
		return "", err
	}
	pulls, err := listed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID)
	if err != nil {
		return "", err
	}
	byID := bundlesByID(bundles)
	named := map[string]*cstore.RunsClass{}
	for _, run := range batches {
		if id := textOf(run.Improvement.EvolutionID); id != "" {
			named[id] = run
		}
	}
	// A first batch and its redos without some points answer for one pattern review's definitions together.
	var reviews []string
	groups := map[string][]*cstore.RunsClass{}
	for _, run := range changing {
		id := run.Improvement.ReviewID
		if _, ok := groups[id]; !ok {
			reviews = append(reviews, id)
		}
		groups[id] = append(groups[id], run)
	}
	holds := func(profile *cstore.Profile) bool {
		if profile == nil {
			return false
		}
		source, ok := profile.Source.Get()
		return ok && source.Path == domain.FactoryPath && (same(&source.Digest) || same(source.ContentDigest))
	}
	for _, reviewID := range reviews {
		group := groups[reviewID]
		started := group[0].CreatedAt
		for _, run := range group {
			started = min(started, run.CreatedAt)
		}
		before := slices.ContainsFunc(group, func(run *cstore.RunsClass) bool {
			base, ok := run.Improvement.BaseDefinition.Get()
			return ok && base == definition.Digest
		}) || slices.ContainsFunc(profiles, func(profile *cstore.Profile) bool { return holds(profile) && profile.CreatedAt < started })
		if before {
			continue
		}
		for _, run := range group {
			for _, digest := range factoryloopdomain.WrittenDefinitions(run) {
				if same(&digest) {
					return factoryloopdomain.BatchDefinitionHeldReason, nil
				}
			}
		}
		for _, bundle := range bundles {
			// A bundle a batch names now is that batch's; one it replaced is counted with its pattern review's.
			if owner, ok := named[bundle.ID]; ok {
				if !slices.Contains(group, owner) {
					continue
				}
			} else if bundle.ReviewID != reviewID {
				continue
			}
			for _, target := range bundle.Targets {
				if target.Kind != cstore.EvolutionTargetKindProfile {
					continue
				}
				for _, profile := range profiles {
					if profile.ID == target.ID {
						if holds(profile) {
							return factoryloopdomain.BatchDefinitionHeldReason, nil
						}
						break
					}
				}
				break
			}
		}
		// What the merge left, unless Milo stored a candidate of it from a commit without the merge: a person's
		// definition from before the merge, restored. A candidate of the merge itself, read before the provider
		// showed it merged, holds the merge commit.
		if definition.BranchDigest == nil || *definition.BranchDigest != definition.Digest {
			continue
		}
		var merges []*string
		for _, run := range group {
			if factoryloopdomain.StateOfBatch(run, values(pulls), byID) != factoryloopdomain.BatchOpen {
				continue
			}
			if pull := factoryloopdomain.BatchPull(run, values(pulls)); pull != nil && pull.Remote.State == cstore.RemotePullStateMerged {
				merges = append(merges, pull.Remote.MergeCommitSHA)
			}
		}
		if len(merges) == 0 {
			continue
		}
		premerge := false
		for _, profile := range profiles {
			if !holds(profile) {
				continue
			}
			source, _ := profile.Source.Get()
			if premerge, err = factoryloopdomain.LacksMerges(source.Commit, merges, contains); err != nil {
				return "", err
			}
			if premerge {
				break
			}
		}
		if !premerge {
			return factoryloopdomain.BatchDefinitionHeldReason, nil
		}
	}
	return "", nil
}

// BatchPullsToRead are the pull requests Milo records open of the undecided improvement batches whose commits
// change the factory definition, once each in the order their batches come. A person may have merged one since
// Milo last read it, so the observation of the default branch reads them before it judges a definition there
// (see BatchDefinitionHold).
func BatchPullsToRead(ctx context.Context, c *platform.Context, projectID string) ([]*cstore.PullsClass, error) {
	pulls, err := listed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID)
	if err != nil {
		return nil, err
	}
	bundles, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	byID := bundlesByID(bundles)
	open := []*cstore.PullsClass{}
	for _, run := range runs {
		if !factoryloopdomain.IsImprovementRun(run) || !factoryloopdomain.ChangesDefinition(run) ||
			factoryloopdomain.StateOfBatch(run, values(pulls), byID) != factoryloopdomain.BatchOpen {
			continue
		}
		pull := factoryloopdomain.BatchPull(run, values(pulls))
		if pull != nil && pull.Remote.State == cstore.Open &&
			!slices.ContainsFunc(open, func(item *cstore.PullsClass) bool { return item.ID == pull.ID }) {
			open = append(open, pull)
		}
	}
	return open, nil
}

// BatchesDeactivated records, inside the caller's transaction that moves the project's active profile from
// `from` to `to`, that every activated batch whose definition `from` is no longer is in effect: a rollback when
// `to` is the profile its bundle replaced, superseded otherwise. A batch's adopted state ends this way once;
// selecting its profile again later does not adopt it again.
func BatchesDeactivated(ctx context.Context, c *platform.Context, projectID, from, to, actorID string) error {
	if from == to {
		return nil
	}
	bundles, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return err
	}
	byID := bundlesByID(bundles)
	runs, err := entries[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return err
	}
	for _, run := range runs {
		if !factoryloopdomain.IsImprovementRun(run.Value) {
			continue
		}
		improvement := run.Value.Improvement
		bundle, ok := byID[textOf(improvement.EvolutionID)]
		if improvement.Deactivated != nil || !ok || bundle.Status != cstore.EvolutionStatusAdopted {
			continue
		}
		if bundle.Activation == nil || bundle.Activation.ProfileID != from {
			continue
		}
		deactivated := jsjson.Obj("at", c.Now(), "actorId", actorID, "profileId", to, "rollback", to == bundle.Before.ProfileID)
		object, _ := run.Object.Object("improvement")
		updated := run.Object.Clone().Set("improvement", object.Clone().Set("deactivated", deactivated)).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(updated), int64(run.Value.Revision)); err != nil {
			return err
		}
	}
	return nil
}

// InProgress is the improvement in progress in a project: a batch, a pattern review, or none.
type InProgress string

// What can be in progress.
const (
	NoImprovement InProgress = ""
	BatchOpen     InProgress = "batch"
	PatternOpen   InProgress = "pattern"
	// AdministratorHeld holds a finding, never a project: the administrator is to confirm the proposal for its
	// cause that a pattern review left out of its batch (see factoryloopdomain.AwaitingAdministrator).
	AdministratorHeld InProgress = "administrator"
)

// TakenFinding is a request review finding that does not count toward a new pattern, and what holds it.
type TakenFinding struct {
	// Key is `reviewId:findingId`.
	Key    string
	Holder InProgress
}

// Progress is the improvement in progress in a project and the findings it holds, in the order they were
// first taken.
type Progress struct {
	Open  InProgress
	Taken []TakenFinding
}

// Holder is what holds the finding of the key, NoImprovement when none does.
func (p Progress) Holder(key string) InProgress {
	for _, taken := range p.Taken {
		if taken.Key == key {
			return taken.Holder
		}
	}
	return NoImprovement
}

// ImprovementProgress is the improvement in progress in a project and the request review findings it holds.
// Open is BatchOpen while a batch is open and PatternOpen while a pattern review runs or finished with
// execution-method proposals whose batch has not opened yet; a project has at most one improvement in
// progress, so no new pattern review or batch starts meanwhile. Taken holds the findings that do not count
// toward a new pattern, with what holds each: PatternOpen for every finding a pattern review groups while it is
// in progress or, once completed with execution-method proposals, until its batch opens; BatchOpen for the
// findings of the causes an improvement point of a batch of that review uses while that batch is open or once
// it was activated, also one rolled back or superseded since; AdministratorHeld for the findings of a cause whose
// proposal a completed pattern review left out of its batch for the administrator. Findings of a cause no point
// of such a batch uses count again, and so do those of a pattern review whose batch ended without activation.
func ImprovementProgress(ctx context.Context, c *platform.Context, projectID string) (Progress, error) {
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return Progress{}, err
	}
	batches := improvementBatches(runs)
	var pulls []*cstore.PullsClass
	byID := map[string]cstore.Evolution{}
	if len(batches) > 0 {
		if pulls, err = listed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID); err != nil {
			return Progress{}, err
		}
		bundles, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
		if err != nil {
			return Progress{}, err
		}
		byID = bundlesByID(bundles)
	}
	states := map[string]factoryloopdomain.BatchState{}
	progress := Progress{Taken: []TakenFinding{}}
	for _, run := range batches {
		states[run.ID] = factoryloopdomain.StateOfBatch(run, values(pulls), byID)
		if states[run.ID] == factoryloopdomain.BatchOpen {
			progress.Open = BatchOpen
		}
	}
	reviews, err := listed[cstore.Review](ctx, c.Store, "reviews", &projectID)
	if err != nil {
		return Progress{}, err
	}
	for _, review := range reviews {
		if review.Kind != cstore.Pattern || review.Evidence.Pattern == nil {
			continue
		}
		own := []*cstore.RunsClass{}
		for _, run := range batches {
			if run.Improvement.ReviewID == review.ID {
				own = append(own, run)
			}
		}
		running := slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool {
			return run.Kind == cstore.RunKindReview && textOf(run.ReviewID) == review.ID && slices.Contains(factoryloopdomain.Active, run.Status)
		})
		waiting := len(own) == 0 && review.Status == cstore.ReviewStatusCompleted && len(factoryloopdomain.ImprovementPoints(review)) > 0
		if (running || waiting) && progress.Open == NoImprovement {
			progress.Open = PatternOpen
		}
		// A batch holds only the causes its points answer, not every cause its pattern review grouped.
		used := map[cstore.Cause]bool{}
		for _, run := range own {
			if states[run.ID] == factoryloopdomain.BatchEnded {
				continue
			}
			for _, point := range run.Improvement.Points {
				used[point.Cause] = true
			}
		}
		// A cause whose proposal waits for the administrator is not reviewed again on the same findings.
		awaiting := map[cstore.Cause]bool{}
		if review.Status == cstore.ReviewStatusCompleted {
			for _, waiting := range factoryloopdomain.AwaitingAdministrator(review) {
				awaiting[waiting] = true
			}
		}
		for _, finding := range review.Evidence.Pattern.Findings {
			key := finding.ReviewID + ":" + finding.FindingID
			holder := NoImprovement
			switch {
			case running || waiting:
				holder = PatternOpen
			case used[finding.Cause]:
				holder = BatchOpen
			case awaiting[finding.Cause]:
				holder = AdministratorHeld
			}
			if holder != NoImprovement && progress.Holder(key) == NoImprovement {
				progress.Taken = append(progress.Taken, TakenFinding{Key: key, Holder: holder})
			}
		}
	}
	return progress, nil
}

// ImprovementInProgress is the improvement in progress in a project, if any; see ImprovementProgress.
func ImprovementInProgress(ctx context.Context, c *platform.Context, projectID string) (InProgress, error) {
	progress, err := ImprovementProgress(ctx, c, projectID)
	return progress.Open, err
}

// ImprovementBatchOf is the improvement batch whose pull request head the bundle evolutionID was prepared from,
// nil when there is none.
func ImprovementBatchOf(ctx context.Context, c *platform.Context, projectID, evolutionID string) (*cstore.RunsClass, error) {
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	for _, run := range runs {
		if factoryloopdomain.IsImprovementRun(run) && run.Improvement != nil && run.Improvement.EvolutionID != nil && *run.Improvement.EvolutionID == evolutionID {
			return run, nil
		}
	}
	return nil, nil
}
