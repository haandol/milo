package factoryloophandler

import (
	"context"
	"encoding/json"
	"slices"
	"strings"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// rejectedByPerson is why a bundle a person rejected ended.
const rejectedByPerson = "검토한 사람이 거절했습니다."

// Activator is the project of whoever may activate the bundle: a business-model owner for a bundle limited to
// business meaning and request decisions, an administrator for anything else.
func (e *Evolutions) Activator(ctx context.Context, actor *cstore.User, bundle *cstore.Evolution) (*cstore.Project, error) {
	meaning := true
	for _, target := range bundle.Targets {
		meaning = meaning && (target.Kind == cstore.EvolutionTargetKindOntology || target.Kind == cstore.EvolutionTargetKindDecision)
	}
	if meaning {
		return e.ctx.BusinessModelOwner(ctx, actor.ID, bundle.ProjectID)
	}
	return e.ctx.Project(ctx, actor.ID, bundle.ProjectID, cstore.Admin)
}

// reviewOwner is the project of the owner of the bundle's review work (see ReviewRules.ReviewOwner).
func (e *Evolutions) reviewOwner(ctx context.Context, actor *cstore.User, bundle *cstore.Evolution) (*cstore.Project, error) {
	return e.ports.Review.ReviewOwner(ctx, e.ctx, actor.ID, &cstore.Review{ProjectID: bundle.ProjectID, RequestID: bundle.RequestID})
}

// Confirm records the actor's confirmation of the bundle targets named (targetIds), bound to the displayed
// bundle revision and each target's exact content; it grants no independent adoption. Each target needs its
// own owner on an active project, and the bundle's basis must still hold.
func (e *Evolutions) Confirm(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := strictInput(raw, "revision", "targetIds")
	if err != nil {
		return nil, err
	}
	revision, err := positiveInteger(input, "revision", 0, false)
	if err != nil {
		return nil, err
	}
	items, ok := member(input, "targetIds").([]any)
	if !ok || len(items) == 0 {
		return nil, invalid()
	}
	targetIDs := make([]string, len(items))
	for i, item := range items {
		if targetIDs[i], ok = item.(string); !ok {
			return nil, invalid()
		}
	}
	var answer json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "evolution.confirmed", id, func(ctx context.Context) error {
		bundle, err := requireOwned[cstore.Evolution](ctx, c.Store, "evolutions", id, projectID)
		if err != nil {
			return err
		}
		if err := invariant(bundle.Value.Revision == *revision && bundle.Value.Status == cstore.EvolutionStatusProposed, domain.Conflict); err != nil {
			return err
		}
		unique := map[string]bool{}
		for _, targetID := range targetIDs {
			unique[targetID] = true
		}
		if err := invariant(len(unique) == len(targetIDs), domain.InvalidInput); err != nil {
			return err
		}
		if err := e.AssertBundleHolds(ctx, projectID, bundle.Value, nil); err != nil {
			return err
		}
		digests := map[string]string{}
		for _, targetID := range targetIDs {
			index := slices.IndexFunc(bundle.Value.Targets, func(item cstore.EvolutionTarget) bool { return item.ID == targetID })
			if err := invariant(index >= 0, domain.InvalidInput); err != nil {
				return err
			}
			target := bundle.Value.Targets[index]
			digests[targetID] = target.Digest
			owner, err := e.Owner(ctx, actor, bundle.Value, target)
			if err != nil {
				return err
			}
			if err := c.Active(owner); err != nil {
				return err
			}
			if _, err := e.ports.Review.ExactTarget(ctx, c, projectID, target); err != nil {
				return err
			}
		}
		approvals := []any{}
		for _, approval := range objects(member(bundle.Object, "approvals")) {
			if targetID, _ := approval.String("targetId"); !slices.Contains(targetIDs, targetID) {
				approvals = append(approvals, approval)
			}
		}
		for _, targetID := range targetIDs {
			approvals = append(approvals, jsjson.Obj("targetId", targetID, "digest", digests[targetID], "actorId", actor.ID, "at", c.Now()))
		}
		object := bundle.Object.Clone().Set("approvals", approvals).Set("updatedAt", c.Now())
		answer, err = c.Store.Put(ctx, "evolutions", jsjson.MustStringify(object), int64(bundle.Value.Revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

// Reject ends a proposed bundle at the revision the review's owner saw, with the reason that a person rejected
// it.
func (e *Evolutions) Reject(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (json.RawMessage, error) {
	c := e.ctx
	var answer json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "evolution.rejected", id, func(ctx context.Context) error {
		bundle, err := requireOwned[cstore.Evolution](ctx, c.Store, "evolutions", id, projectID)
		if err != nil {
			return err
		}
		if _, err := e.reviewOwner(ctx, actor, bundle.Value); err != nil {
			return err
		}
		if err := invariant(bundle.Value.Revision == revision && bundle.Value.Status == cstore.EvolutionStatusProposed, domain.Conflict); err != nil {
			return err
		}
		object := bundle.Object.Clone().Set("status", "rejected").
			Set("rejection", jsjson.Obj("actorId", actor.ID, "reason", rejectedByPerson, "at", c.Now())).Set("updatedAt", c.Now())
		answer, err = c.Store.Put(ctx, "evolutions", jsjson.MustStringify(object), int64(revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

// activationInput is what an activation states: the bundle and project revisions the activator saw, and whether
// the administrator saw that the comparison did not confirm an effect and activates anyway.
type activationInput struct {
	revision, projectRevision float64
	acknowledgeUnconfirmed    bool
}

func readActivation(raw any) (activationInput, error) {
	object, err := strictInput(raw, "revision", "projectRevision", "acknowledgeUnconfirmed")
	if err != nil {
		return activationInput{}, err
	}
	revision, err := positiveInteger(object, "revision", 0, false)
	if err != nil {
		return activationInput{}, err
	}
	projectRevision, err := positiveInteger(object, "projectRevision", 0, false)
	if err != nil {
		return activationInput{}, err
	}
	input := activationInput{revision: *revision, projectRevision: *projectRevision}
	if value := member(object, "acknowledgeUnconfirmed"); !isUndefined(value) {
		flag, ok := value.(bool)
		if !ok {
			return activationInput{}, invalid()
		}
		input.acknowledgeUnconfirmed = flag
	}
	return input, nil
}

// snapshotText is a snapshot file's content decoded from its encoding as UTF-8 text.
func snapshotText(file rt.RuntimeSnapshotFile) string {
	if file.Encoding == rt.Base64 {
		return jsjson.DecodeUTF8(js.DecodeBase64(*file.Content))
	}
	return *file.Content
}

func decodeObject[T any](kind string, object *jsjson.Object) (*T, error) {
	var value T
	if err := cstore.Decode(kind, jsjson.MustStringify(object), &value); err != nil {
		return nil, err
	}
	return &value, nil
}

// Activate adopts every target of the bundle at once, at the bundle and project revisions the activator saw.
// Provider reads precede the transaction: the current branch version and its complete snapshot, read twice to
// see it did not move. In the transaction every target must still be exactly what each owner confirmed, the
// baseline the adopted one at that version, a model target free of problems on it, the request's analysis
// preview valid on it, and the profile and decisions activated in dependency order (a profile keeps the active
// checks, external CI and limits, and changed instructions must be in the repository at that version). A
// pattern review's candidate activates only after its comparison without regression or weakening (not_ready),
// recording that comparison and who acknowledged an unconfirmed effect. Failure rolls back every member and
// preserves frozen in-flight inputs. An adopted bundle answers as it is.
func (e *Evolutions) Activate(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := readActivation(raw)
	if err != nil {
		return nil, err
	}
	initialEntry, err := requireOwned[cstore.Evolution](ctx, c.Store, "evolutions", id, projectID)
	if err != nil {
		return nil, err
	}
	initial := initialEntry.Value
	observed, err := e.Activator(ctx, actor, initial)
	if err != nil {
		return nil, err
	}
	if err := c.Active(observed); err != nil {
		return nil, err
	}
	if initial.Status == cstore.EvolutionStatusAdopted {
		return jsjson.MustStringify(initialEntry.Object), nil
	}
	if err := invariant(initial.Revision == input.revision && observed.Revision == input.projectRevision, domain.Conflict); err != nil {
		return nil, err
	}
	// A pattern review's profile candidate activates only after a comparison without regression or weakening.
	problems, err := e.ports.Benchmarks.ActivationProblems(ctx, id, input.acknowledgeUnconfirmed)
	if err != nil {
		return nil, err
	}
	if err := invariant(len(problems) == 0, domain.NotReady); err != nil {
		return nil, err
	}
	review, err := required[cstore.Review](ctx, c.Store, "reviews", initial.ReviewID)
	if err != nil {
		return nil, err
	}
	var comparison *cstore.Benchmark
	if review.Kind == cstore.Pattern {
		if comparison, err = e.ports.Benchmarks.ComparisonOf(ctx, id); err != nil {
			return nil, err
		}
	}
	if requestID := textOf(initial.RequestID); requestID != "" {
		request, err := required[cstore.WorkRequest](ctx, c.Store, "requests", requestID)
		if err != nil {
			return nil, err
		}
		if err := invariant(request.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return nil, err
		}
	}
	source, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	credential, err := c.Store.Secret(ctx, projectID, observed.Connection.CredentialID)
	if err != nil {
		return nil, err
	}
	if c.Source == nil {
		return nil, fail(domain.NotReady)
	}
	snapshot, err := c.Source.Snapshot(ctx, observed.Connection, platform.SourceCredential(credential), source.BranchSHA)
	if err != nil {
		return nil, err
	}
	if err := invariant(snapshot.Complete && snapshot.SHA == source.BranchSHA, domain.NotReady); err != nil {
		return nil, err
	}
	again, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	if err := invariant(again.BranchSHA == source.BranchSHA, domain.Conflict); err != nil {
		return nil, err
	}
	var answer json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "evolution.adopted", id, func(ctx context.Context) error {
		answer, err = e.adopt(ctx, actor, projectID, id, input, comparison, source.BranchSHA, *snapshot)
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

func (e *Evolutions) adopt(ctx context.Context, actor *cstore.User, projectID, id string, input activationInput,
	comparison *cstore.Benchmark, branchSHA string, snapshot rt.RuntimeSnapshot) (json.RawMessage, error) {
	c := e.ctx
	bundleEntry, err := requiredRaw[cstore.Evolution](ctx, c.Store, "evolutions", id)
	if err != nil {
		return nil, err
	}
	bundle := bundleEntry.Value
	project, err := e.Activator(ctx, actor, bundle)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	if err := invariant(project.Revision == input.projectRevision && bundle.Revision == input.revision &&
		bundle.Status == cstore.EvolutionStatusProposed, domain.Conflict); err != nil {
		return nil, err
	}
	projectRaw, err := c.Store.Require(ctx, "projects", projectID)
	if err != nil {
		return nil, err
	}
	projectObject, err := record(projectRaw)
	if err != nil {
		return nil, err
	}
	if err := e.AssertBundleHolds(ctx, projectID, bundle, func(ctx context.Context) error {
		review, err := required[cstore.Review](ctx, c.Store, "reviews", bundle.ReviewID)
		if err != nil {
			return err
		}
		return invariant(review.Revision == bundle.ReviewRevision && review.EvidenceDigest == bundle.EvidenceDigest &&
			review.Assessment != nil, domain.Conflict)
	}); err != nil {
		return nil, err
	}
	records := map[string]*jsjson.Object{}
	for _, target := range bundle.Targets {
		exact, err := e.ports.Review.ExactTarget(ctx, c, projectID, target)
		if err != nil {
			return nil, err
		}
		records[target.ID] = exact
		index := slices.IndexFunc(bundle.Approvals, func(approval cstore.EvolutionApproval) bool {
			return approval.TargetID == target.ID && approval.Digest == target.Digest
		})
		if err := invariant(index >= 0, domain.NotReady); err != nil {
			return nil, err
		}
		confirmer, err := c.User(ctx, bundle.Approvals[index].ActorID)
		if err != nil {
			return nil, err
		}
		if _, err := e.Owner(ctx, confirmer, bundle, target); err != nil {
			return nil, err
		}
	}
	if err := invariant(textOf(project.BaselineID) != "", domain.NotReady); err != nil {
		return nil, err
	}
	baseline, err := requiredRaw[cstore.Baseline](ctx, c.Store, "baselines", *project.BaselineID)
	if err != nil {
		return nil, err
	}
	// Repository document changes complete the existing manual-PR/actual-merge adoption path first.
	if err := invariant(baseline.Value.Status == cstore.BaselineStatusAdopted && textOf(baseline.Value.AdoptedBy) != "" &&
		textOf(baseline.Value.AdoptedSHA) == branchSHA, domain.NotReady); err != nil {
		return nil, err
	}
	find := func(kind cstore.EvolutionTargetKind) *cstore.EvolutionTarget {
		for i := range bundle.Targets {
			if bundle.Targets[i].Kind == kind {
				return &bundle.Targets[i]
			}
		}
		return nil
	}
	if target := find(cstore.EvolutionTargetKindBaseline); target != nil {
		if err := invariant(target.ID == baseline.Value.ID, domain.NotReady); err != nil {
			return nil, err
		}
	}
	ontologyTarget := find(cstore.EvolutionTargetKindOntology)
	if ontologyTarget != nil {
		if err := invariant(project.OntologyEnabled, domain.NotReady); err != nil {
			return nil, err
		}
		object := records[ontologyTarget.ID]
		candidate, err := decodeObject[cstore.Ontology]("ontologies", object)
		if err != nil {
			return nil, err
		}
		if err := invariant(candidate.BaselineID == baseline.Value.ID && candidate.SourceSHA == branchSHA &&
			candidate.Status == cstore.OntologyStatusCandidate && len(candidate.Uncertainties) == 0 &&
			len(workscope.BusinessModelProblems(*candidate, snapshot)) == 0, domain.NotReady); err != nil {
			return nil, err
		}
		if _, err := c.Store.Put(ctx, "ontologies", jsjson.MustStringify(object.Clone().Set("status", "adopted").
			Set("adoptedBy", actor.ID).Set("updatedAt", c.Now())), int64(candidate.Revision)); err != nil {
			return nil, err
		}
		if baseline, err = put[cstore.Baseline](ctx, c.Store, "baselines", baseline.Object.Clone().Set("ontologyId", candidate.ID).
			Set("updatedAt", c.Now()), baseline.Value.Revision); err != nil {
			return nil, err
		}
	}
	profileTarget := find(cstore.EvolutionTargetKindProfile)
	if preview, ok := bundleEntry.Object.Object("analysisPreview"); ok && textOf(bundle.RequestID) != "" {
		request, err := requiredRaw[cstore.WorkRequest](ctx, c.Store, "requests", *bundle.RequestID)
		if err != nil {
			return nil, err
		}
		var model *cstore.Ontology
		if project.OntologyEnabled && textOf(baseline.Value.OntologyID) != "" {
			if model, err = required[cstore.Ontology](ctx, c.Store, "ontologies", *baseline.Value.OntologyID); err != nil {
				return nil, err
			}
		}
		var profile *cstore.Profile
		if profileTarget != nil {
			profile, err = decodeObject[cstore.Profile]("profiles", records[profileTarget.ID])
		} else {
			profile, err = required[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
		}
		if err != nil {
			return nil, err
		}
		var modelRevision any
		if model != nil {
			modelRevision = model.Revision
		}
		next := preview.Clone().Set("baselineRevision", baseline.Value.Revision).Set("ontologyRevision", modelRevision)
		var analysis cstore.Analysis
		if err := json.Unmarshal(jsjson.MustStringify(next), &analysis); err != nil {
			return nil, err
		}
		problems := workscope.Problems(analysis.WorkScope, workscope.Context{Snapshot: snapshot, BaselineID: baseline.Value.ID,
			OntologyEnabled: project.OntologyEnabled, Ontology: model, AffectedPaths: analysis.AffectedPaths,
			Importance: analysis.Importance, Checks: profile.Checks})
		bug := analysis.Kind == cstore.Bug && len(workscope.BugDiscrepancyProblems(analysis, snapshot)) > 0
		if err := invariant(len(problems) == 0 && !bug, domain.NotReady); err != nil {
			return nil, err
		}
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(request.Object.Clone().Set("analysis", next).
			Set("updatedAt", c.Now())), int64(request.Value.Revision)); err != nil {
			return nil, err
		}
	}
	afterProfileID := project.ProfileID
	if profileTarget != nil {
		afterProfileID = profileTarget.ID
	}
	afterObject := projectObject.Clone().Set("profileId", afterProfileID).Set("evolutionId", bundle.ID).
		Set("authorityEpoch", project.AuthorityEpoch+1).Set("updatedAt", c.Now())
	after, err := decodeObject[cstore.Project]("projects", afterObject)
	if err != nil {
		return nil, err
	}
	oldProfile, err := requiredRaw[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	var pending []cstore.EvolutionTarget
	for _, target := range bundle.Targets {
		if target.Kind == cstore.EvolutionTargetKindProfile || target.Kind == cstore.EvolutionTargetKindDecision {
			pending = append(pending, target)
		}
	}
	isPending := func(id string) bool {
		return slices.ContainsFunc(pending, func(item cstore.EvolutionTarget) bool { return item.ID == id })
	}
	done := map[string]bool{}
	for len(done) < len(pending) {
		var next *cstore.EvolutionTarget
		for i := range pending {
			target := pending[i]
			if done[target.ID] {
				continue
			}
			var dependencies []string
			if target.Kind == cstore.EvolutionTargetKindProfile {
				for _, ref := range objects(member(memberObject(memberObject(records[target.ID], "workflow"), "references"), "decisions")) {
					id, _ := ref.String("id")
					dependencies = append(dependencies, id)
				}
			} else {
				dependencies = append(dependencies, stringsOf(member(records[target.ID], "prerequisites"))...)
				for _, ref := range objects(member(records[target.ID], "adoptionPrerequisites")) {
					id, _ := ref.String("id")
					dependencies = append(dependencies, id)
				}
			}
			ready := true
			for _, dependency := range dependencies {
				ready = ready && (!isPending(dependency) || done[dependency])
			}
			if ready {
				next = &pending[i]
				break
			}
		}
		if err := invariant(next != nil, domain.NotReady); err != nil {
			return nil, err
		}
		if next.Kind == cstore.EvolutionTargetKindProfile {
			if err := e.activateProfile(ctx, projectID, bundle, records[next.ID], oldProfile, baseline, branchSHA, snapshot); err != nil {
				return nil, err
			}
		} else if err := e.approveDecision(ctx, projectID, bundle, records[next.ID], after); err != nil {
			return nil, err
		}
		done[next.ID] = true
	}
	if _, err := c.Store.Put(ctx, "projects", jsjson.MustStringify(afterObject), int64(project.Revision)); err != nil {
		return nil, err
	}
	// An activated improvement batch whose definition this bundle's profile replaces is superseded.
	if err := BatchesDeactivated(ctx, c, projectID, project.ProfileID, afterProfileID, actor.ID); err != nil {
		return nil, err
	}
	selected, err := c.Store.Require(ctx, "profiles", afterProfileID)
	if err != nil {
		return nil, err
	}
	selectedObject, err := record(selected)
	if err != nil {
		return nil, err
	}
	if requestID := textOf(bundle.RequestID); requestID != "" {
		request, err := requiredRaw[cstore.WorkRequest](ctx, c.Store, "requests", requestID)
		if err != nil {
			return nil, err
		}
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(request.Object.Clone().Set("state", "received").
			Set("updatedAt", c.Now())), int64(request.Value.Revision)); err != nil {
			return nil, err
		}
	}
	// Other requests relying on meaning the activated model states differently move to confirmation.
	if ontologyTarget != nil {
		if err := e.ports.MeaningReconfirmation(ctx, projectID, actor.ID); err != nil {
			return nil, err
		}
	}
	var ontologyID any
	if project.OntologyEnabled {
		ontologyID = orNil(baseline.Value.OntologyID)
	}
	activation := jsjson.Obj("baselineId", baseline.Value.ID, "ontologyId", ontologyID, "profileId", afterProfileID, "sourceSha", branchSHA)
	// The comparison it rests on, and who acknowledged an unconfirmed effect.
	if comparison != nil && comparison.Effect != nil {
		var by, at any
		if *comparison.Effect == cstore.BenchmarkEffectUnconfirmed {
			by, at = actor.ID, c.Now()
		}
		activation.Set("comparison", jsjson.Obj("benchmarkId", comparison.ID, "effect", string(*comparison.Effect),
			"acknowledgedBy", by, "acknowledgedAt", at))
	}
	adopted, err := c.Store.Put(ctx, "evolutions", jsjson.MustStringify(bundleEntry.Object.Clone().Set("status", "adopted").
		Set("adoptedBy", actor.ID).Set("adoptedAt", c.Now()).Set("activation", activation).Set("updatedAt", c.Now())), int64(bundle.Revision))
	if err != nil {
		return nil, err
	}
	workflow, err := profilehandler.ValidatedWorkflow(selectedObject)
	if err != nil {
		return nil, err
	}
	if err := profilehandler.AssertWorkflowCompatible(ctx, c, e.ports.Approvals, after, &workflow, &snapshot); err != nil {
		return nil, err
	}
	if requestID := textOf(bundle.RequestID); requestID != "" {
		request, err := requiredRaw[cstore.WorkRequest](ctx, c.Store, "requests", requestID)
		if err != nil {
			return nil, err
		}
		analysis := request.Value.Analysis
		if len(request.Value.DecisionIDS) > 0 || (analysis != nil && (jsjson.Truthy(member(memberObject(request.Object, "analysis"), "contractChanges")) ||
			analysis.Kind == cstore.Feature || analysis.Kind == cstore.ContractChange)) {
			ready, err := e.ports.Approvals.RequestDecisionsReady(ctx, request.Value, request.Object)
			if err != nil {
				return nil, err
			}
			if err := invariant(ready, domain.NotReady); err != nil {
				return nil, err
			}
		}
	}
	return adopted, nil
}

// memberObject is an object's member that is an object, nil otherwise.
func memberObject(object *jsjson.Object, key string) *jsjson.Object {
	value, _ := object.Object(key)
	return value
}

// activateProfile activates the bundle's profile candidate: it keeps the active profile's checks, external CI and
// limits, references no extension, holds changed instructions in the repository at the activated version (in
// AGENTS.md through the baseline, or as the prompt template of exactly the MILO.md it was made from), and its
// workflow's references are rebound to the adopted baseline, model and approved decisions.
func (e *Evolutions) activateProfile(ctx context.Context, projectID string, bundle *cstore.Evolution, object *jsjson.Object,
	oldProfile entry[cstore.Profile], baseline entry[cstore.Baseline], branchSHA string, snapshot rt.RuntimeSnapshot) error {
	c := e.ctx
	candidate, err := decodeObject[cstore.Profile]("profiles", object)
	if err != nil {
		return err
	}
	kept := true
	newChecks := objects(member(object, "checks"))
	for _, check := range objects(member(oldProfile.Object, "checks")) {
		digest := platform.Hash(check)
		kept = kept && slices.ContainsFunc(newChecks, func(next *jsjson.Object) bool { return platform.Hash(next) == digest })
	}
	for _, name := range oldProfile.Value.RequiredCi {
		kept = kept && slices.Contains(candidate.RequiredCi, name)
	}
	kept = kept && hashOf(oldProfile.Object, "limits") == hashOf(object, "limits")
	if err := invariant(kept, domain.NotReady); err != nil {
		return err
	}
	if err := profilehandler.AssertNoExtensions(candidate.Extensions); err != nil {
		return err
	}
	// Changed instructions must be in the repository at the activated version: in AGENTS.md through the
	// baseline, or as the prompt template of exactly the MILO.md the candidate was made from.
	if candidate.HarnessInstructions != oldProfile.Value.HarnessInstructions {
		held := false
		if source, ok := candidate.Source.Get(); ok && source.Path == domain.FactoryPath {
			held = slices.ContainsFunc(snapshot.Files, func(file rt.RuntimeSnapshotFile) bool {
				return file.Path == domain.FactoryPath && (file.Digest == source.Digest ||
					(textOf(source.ContentDigest) != "" && file.Content != nil && profiledomain.ContentDigest(snapshotText(file)) == *source.ContentDigest))
			})
		}
		if !held && len(baseline.Value.Changes) > 0 {
			held = slices.ContainsFunc(snapshot.Files, func(file rt.RuntimeSnapshotFile) bool {
				return file.Path == "AGENTS.md" && file.Content != nil && strings.Contains(*file.Content, candidate.HarnessInstructions)
			})
		}
		if err := invariant(held, domain.NotReady); err != nil {
			return err
		}
	}
	workflow, err := profilehandler.ValidatedWorkflow(object)
	if err != nil {
		return err
	}
	if references := workflow.References; references != nil {
		if err := invariant(references.Baseline.ID == baseline.Value.ID && references.Baseline.SourceSHA == branchSHA, domain.Conflict); err != nil {
			return err
		}
		references.Baseline.Revision = int64(baseline.Value.Revision)
		if references.Ontology != nil {
			if err := invariant(references.Ontology.ID == textOf(baseline.Value.OntologyID), domain.Conflict); err != nil {
				return err
			}
			model, err := required[cstore.Ontology](ctx, c.Store, "ontologies", references.Ontology.ID)
			if err != nil {
				return err
			}
			references.Ontology.Revision = int64(model.Revision)
		}
		ids := make([]string, len(references.Decisions))
		for i, ref := range references.Decisions {
			ids[i] = ref.ID
		}
		approved, err := e.ports.Approvals.ApprovedDecisions(ctx, projectID, ids, false)
		if err != nil {
			return err
		}
		for i, ref := range references.Decisions {
			for _, actual := range approved {
				if actual.ID == ref.ID {
					references.Decisions[i] = rt.WorkflowReferencesDecision{ID: actual.ID, Revision: int64(actual.Revision), Digest: actual.Digest}
				}
			}
		}
	}
	_, err = c.Store.Put(ctx, "profiles", jsjson.MustStringify(object.Clone().Set("evolutionId", bundle.ID).
		Set("workflow", workflowObject(workflow)).Set("validated", true).Set("compatible", true).Set("updatedAt", c.Now())),
		int64(candidate.Revision))
	return err
}

// approveDecision approves the bundle's decision candidate as its owner confirmed it, on the project as it is
// once the bundle activates (after): its basis and adoptions are fixed again, its prerequisites frozen, and
// its scope must still stand. The approval is recorded as the confirming owner's.
func (e *Evolutions) approveDecision(ctx context.Context, projectID string, bundle *cstore.Evolution, object *jsjson.Object, after *cstore.Project) error {
	c := e.ctx
	candidate, err := decodeObject[cstore.Decision]("decisions", object)
	if err != nil {
		return err
	}
	requestRaw, err := c.Store.Require(ctx, "requests", candidate.RequestID)
	if err != nil {
		return err
	}
	request, err := record(requestRaw)
	if err != nil {
		return err
	}
	index := slices.IndexFunc(bundle.Approvals, func(item cstore.EvolutionApproval) bool { return item.TargetID == candidate.ID })
	confirmation := bundle.Approvals[index]
	refs := make([]requestshandler.AdoptionReference, len(candidate.AdoptionPrerequisites))
	for i, ref := range candidate.AdoptionPrerequisites {
		refs[i] = requestshandler.AdoptionReference{Kind: ref.Kind, ID: ref.ID, Revision: ref.Revision, Impact: ref.Impact}
		if slices.ContainsFunc(bundle.Targets, func(target cstore.EvolutionTarget) bool { return target.ID == ref.ID }) {
			kind := targetKinds[cstore.EvolutionTargetKindProfile]
			if ref.Kind == cstore.DecisionAdoptionPrerequisiteKindOntology {
				kind = targetKinds[cstore.EvolutionTargetKindOntology]
			}
			adopted, err := c.Store.Require(ctx, kind, ref.ID)
			if err != nil {
				return err
			}
			adoptedObject, err := record(adopted)
			if err != nil {
				return err
			}
			refs[i].Revision, _ = adoptedObject.Number("revision")
		}
	}
	basis, err := c.Basis(ctx, after, request)
	if err != nil {
		return err
	}
	adoptions, err := requestshandler.DecisionAdoptions(ctx, c, projectID, refs)
	if err != nil {
		return err
	}
	adoptionRecords := make([]any, len(adoptions))
	for i, adoption := range adoptions {
		adoptionRecords[i] = requestshandler.AdoptionPrerequisiteObject(adoption)
	}
	approved, err := e.ports.Approvals.ApprovedDecisions(ctx, projectID, candidate.Prerequisites, false)
	if err != nil {
		return err
	}
	decision := object.Clone().Set("basis", basis).Set("adoptionPrerequisites", adoptionRecords).Set("status", "approved").
		Set("approvedBy", confirmation.ActorID).Set("approvedPrerequisites", frozenRecords(approved)).Set("updatedAt", c.Now())
	value, err := decodeObject[cstore.Decision]("decisions", decision)
	if err != nil {
		return err
	}
	if err := requestshandler.AssertDecisionScope(ctx, c, after, requestshandler.Decision{Value: value, Object: decision}); err != nil {
		return err
	}
	if _, err := c.Store.Put(ctx, "decisions", jsjson.MustStringify(decision), int64(candidate.Revision)); err != nil {
		return err
	}
	return c.Store.Audit(ctx, projectID, confirmation.ActorID, "decision.reviewed_in_evolution", candidate.ID, c.Now())
}

// frozenRecords are frozen decisions as records keep them: id, revision, digest.
func frozenRecords(frozen []cstore.FrozenDecision) []any {
	records := make([]any, len(frozen))
	for i, item := range frozen {
		records[i] = jsjson.Obj("id", item.ID, "revision", item.Revision, "digest", item.Digest)
	}
	return records
}

// Rework records the human rework the review's owner observed on a run of the bundle or of its review's
// sessions: an explicit observation, never inferred as zero from absent feedback. The description (1 to 4,000
// characters) is kept with the project's secrets redacted.
func (e *Evolutions) Rework(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := strictInput(raw, "revision", "runId", "description")
	if err != nil {
		return nil, err
	}
	revision, err := positiveInteger(input, "revision", 0, false)
	if err != nil {
		return nil, err
	}
	runID, okRun := member(input, "runId").(string)
	description, okDescription := member(input, "description").(string)
	if length := jsjson.CodePoints(description); !okRun || !okDescription || length < 1 || length > 4000 {
		return nil, invalid()
	}
	var answer json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "evolution.rework_recorded", id, func(ctx context.Context) error {
		bundle, err := requireOwned[cstore.Evolution](ctx, c.Store, "evolutions", id, projectID)
		if err != nil {
			return err
		}
		if _, err := e.reviewOwner(ctx, actor, bundle.Value); err != nil {
			return err
		}
		if err := invariant(bundle.Value.Revision == *revision, domain.Conflict); err != nil {
			return err
		}
		run, err := required[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil {
			return err
		}
		own := run.ProjectID == projectID && textOf(run.EvolutionID) == id
		if run.ProjectID == projectID && !own {
			review, err := required[cstore.Review](ctx, c.Store, "reviews", bundle.Value.ReviewID)
			if err != nil {
				return err
			}
			own = slices.ContainsFunc(review.Evidence.Sessions, func(session cstore.ReviewSession) bool { return session.RunID == run.ID })
		}
		if err := invariant(own, domain.NotFound); err != nil {
			return err
		}
		redacted, err := c.Store.Redact(ctx, projectID, description)
		if err != nil {
			return err
		}
		rework := append(slices.Clone(elements(bundle.Object, "humanRework")),
			jsjson.Obj("actorId", actor.ID, "runId", run.ID, "description", redacted, "at", c.Now()))
		answer, err = c.Store.Put(ctx, "evolutions", jsjson.MustStringify(bundle.Object.Clone().Set("humanRework", rework).
			Set("updatedAt", c.Now())), int64(bundle.Value.Revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}
