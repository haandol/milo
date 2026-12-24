package factoryloophandler

import (
	"context"
	"encoding/json"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Evolutions are the session, workflow and pattern reviews and the evolutions (bundles) they propose: review
// execution, exact owner confirmations and compatible adoption are separate durable actions.
type Evolutions struct {
	ctx   *platform.Context
	ports EvolutionPorts
}

// NewEvolutions returns the evolutions of the context, working with the ports given.
func NewEvolutions(c *platform.Context, ports EvolutionPorts) *Evolutions {
	return &Evolutions{ctx: c, ports: ports}
}

// newID is a fresh UUID for a record or claim the evolutions or improvement requests create.
func (e *Evolutions) newID() (string, error) {
	if e.ports.NewID != nil {
		return e.ports.NewID()
	}
	return platform.RandomUUID()
}

// entity is a new record's identity in the project with a fresh id, created and updated now.
func (e *Evolutions) entity(projectID string) (platform.Entity, error) {
	id, err := e.newID()
	if err != nil {
		return platform.Entity{}, err
	}
	return e.ctx.Entity(projectID, id)
}

// targetKinds are the store kinds of the records a bundle target names.
var targetKinds = map[cstore.EvolutionTargetKind]store.Kind{
	cstore.EvolutionTargetKindBaseline: "baselines", cstore.EvolutionTargetKindOntology: "ontologies",
	cstore.EvolutionTargetKindProfile: "profiles", cstore.EvolutionTargetKindDecision: "decisions",
}

// Basis is the combination a bundle is prepared on: the project's current baseline and model, its profile,
// the adopted version, and the digest of all of them with the ontology setting.
type Basis struct {
	BaselineID *string
	OntologyID *string
	ProfileID  string
	SourceSHA  string
	Digest     string
}

// Object is the basis as a bundle records it: baselineId, ontologyId, profileId, sourceSha, digest.
func (b Basis) Object() *jsjson.Object {
	return jsjson.Obj("baselineId", orNil(b.BaselineID), "ontologyId", orNil(b.OntologyID), "profileId", b.ProfileID,
		"sourceSha", b.SourceSHA, "digest", b.Digest)
}

// Basis is the combination the project's bundles are prepared on now.
func (e *Evolutions) Basis(ctx context.Context, projectID string) (Basis, error) {
	c := e.ctx
	project, err := required[cstore.Project](ctx, c.Store, "projects", projectID)
	if err != nil {
		return Basis{}, err
	}
	model, err := c.CurrentModel(ctx, project)
	if err != nil {
		return Basis{}, err
	}
	profileRaw, err := c.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return Basis{}, err
	}
	profile, err := record(profileRaw)
	if err != nil {
		return Basis{}, err
	}
	basis := Basis{ProfileID: project.ProfileID, Digest: platform.Hash(jsjson.Obj("baseline", objectOrNull(model.Baseline),
		"ontology", objectOrNull(model.Ontology), "profile", profile, "ontologyEnabled", project.OntologyEnabled))}
	basis.ProfileID, _ = profile.String("id")
	if model.Baseline != nil {
		id, _ := model.Baseline.String("id")
		basis.BaselineID = &id
		if sha, ok := model.Baseline.String("adoptedSha"); ok {
			basis.SourceSHA = sha
		}
	}
	if model.Ontology != nil {
		id, _ := model.Ontology.String("id")
		basis.OntologyID = &id
	}
	return basis, nil
}

func objectOrNull(object *jsjson.Object) any {
	if object == nil {
		return nil
	}
	return object
}

func sameText(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// BasisHolds reports whether the combination a bundle was prepared on still holds. An improvement batch
// changes only the execution definition and is compared on its cases' own sources, so a baseline its own merge
// moved does not affect it; its profile and business model must still be the ones it was prepared on.
func (e *Evolutions) BasisHolds(ctx context.Context, projectID string, bundle *cstore.Evolution) (bool, error) {
	basis, err := e.Basis(ctx, projectID)
	if err != nil {
		return false, err
	}
	batch, err := ImprovementBatchOf(ctx, e.ctx, projectID, bundle.ID)
	if err != nil {
		return false, err
	}
	if batch != nil {
		return bundle.Before.ProfileID == basis.ProfileID && sameText(bundle.Before.OntologyID, basis.OntologyID), nil
	}
	return bundle.Before.Digest == basis.Digest, nil
}

// AssertBundleHolds are the checks a bundle must pass in the transaction that confirms or adopts it: its basis
// still holds and its request's inputs are the ones it was prepared on (else conflict), then between (adoption
// checks its review there; nil for none), then its request is not cancelled (else cancelled).
func (e *Evolutions) AssertBundleHolds(ctx context.Context, projectID string, bundle *cstore.Evolution, between func(ctx context.Context) error) error {
	holds, err := e.BasisHolds(ctx, projectID, bundle)
	if err != nil {
		return err
	}
	if err := invariant(holds, domain.Conflict); err != nil {
		return err
	}
	requestID := textOf(bundle.RequestID)
	if requestID != "" {
		raw, err := e.ctx.Store.Require(ctx, "requests", requestID)
		if err != nil {
			return err
		}
		request, err := record(raw)
		if err != nil {
			return err
		}
		if err := invariant(bundle.RequestBasis != nil && *bundle.RequestBasis == factoryloopdomain.RequestBasis(request), domain.Conflict); err != nil {
			return err
		}
	}
	if between != nil {
		if err := between(ctx); err != nil {
			return err
		}
	}
	if requestID != "" {
		request, err := required[cstore.WorkRequest](ctx, e.ctx.Store, "requests", requestID)
		if err != nil {
			return err
		}
		return invariant(request.State != cstore.WorkRequestStateCancelled, domain.Cancelled)
	}
	return nil
}

// Prepare is a person preparing the bundle of a request's review (see PrepareBundle). A pattern review's
// execution-method change has one route only, its improvement batch's pull request, whose bundle PrepareBatch
// makes from the head's definition (not_ready here), so the repository's MILO.md stays the single source of the
// factory definition.
func (e *Evolutions) Prepare(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	owned, err := requireOwned[cstore.Review](ctx, e.ctx.Store, "reviews", id, projectID)
	if err != nil {
		return nil, err
	}
	review := owned.Value
	if err := invariant(review.Kind != cstore.Pattern, domain.NotReady); err != nil {
		return nil, err
	}
	return e.PrepareBundle(ctx, actor, projectID, id, raw)
}

// PrepareBatch is the bundle of an improvement batch: its pattern review with the candidate from the pull
// request head (see PrepareBundle). Another review is not_found.
func (e *Evolutions) PrepareBatch(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	review, err := requireOwned[cstore.Review](ctx, e.ctx.Store, "reviews", id, projectID)
	if err != nil {
		return nil, err
	}
	if err := invariant(review.Value.Kind == cstore.Pattern, domain.NotFound); err != nil {
		return nil, err
	}
	return e.PrepareBundle(ctx, actor, projectID, id, raw)
}

// bundleInput is what a bundle's preparation states, as its schema reads it: the review revision, the target
// references, the proposals, and optionally a profile candidate and an analysis.
type bundleInput struct {
	object      *jsjson.Object
	revision    float64
	targets     []factoryloopdomain.Ref
	targetsRaw  []any
	proposalIDs []string
	profile     *jsjson.Object
	analysis    *jsjson.Object
}

func readBundleInput(raw any) (bundleInput, error) {
	object, err := strictInput(raw, "revision", "targets", "proposalIds", "profile", "analysis")
	if err != nil {
		return bundleInput{}, err
	}
	revision, err := positiveInteger(object, "revision", 0, false)
	if err != nil {
		return bundleInput{}, err
	}
	input := bundleInput{revision: *revision}
	targets, ok := member(object, "targets").([]any)
	if !ok {
		return bundleInput{}, invalid()
	}
	for _, item := range targets {
		ref, ok := factoryloopdomain.ParseRef(item)
		if !ok {
			return bundleInput{}, invalid()
		}
		input.targets = append(input.targets, ref)
		input.targetsRaw = append(input.targetsRaw, jsjson.Obj("kind", ref.Kind, "id", ref.ID, "revision", ref.Revision))
	}
	proposals, ok := member(object, "proposalIds").([]any)
	if !ok || len(proposals) == 0 {
		return bundleInput{}, invalid()
	}
	for _, item := range proposals {
		id, ok := item.(string)
		if !ok || id == "" {
			return bundleInput{}, invalid()
		}
		input.proposalIDs = append(input.proposalIDs, id)
	}
	parsed := jsjson.Obj("revision", input.revision, "targets", input.targetsRaw, "proposalIds", stringList(input.proposalIDs))
	if profile := member(object, "profile"); !isUndefined(profile) {
		candidate, issues := profilehandler.ParseCandidate(profile)
		if issues != nil {
			return bundleInput{}, invalid()
		}
		input.profile = candidate
		parsed.Set("profile", candidate)
	}
	if analysis := member(object, "analysis"); !isUndefined(analysis) {
		value, ok := analysis.(*jsjson.Object)
		if !ok || rt.Validate("candidate", jsjson.MustStringify(jsjson.Obj("kind", "analysis", "analysis", value))) != nil {
			return bundleInput{}, invalid()
		}
		input.analysis = value
		parsed.Set("analysis", value)
	}
	input.object = parsed
	return input, nil
}

// clone is a deep copy of a JSON value.
func clone(value any) any {
	if isUndefined(value) {
		return value
	}
	copied, err := jsjson.ParseBytes(jsjson.MustStringify(value))
	if err != nil {
		panic(err)
	}
	return copied
}

func hashOf(object *jsjson.Object, key string) string {
	return platform.Hash(orNull(member(object, key)))
}

// PrepareBundle prepares the bundle of a review's revision: the targets named (each exactly at its revision,
// a baseline the adopted one, a model only while the project's ontology is on), a profile candidate given or the
// one a profile proposal's workflow yields, every proposal of the review, and the request's analysis as it will
// be once activated. Pending bundles lock their selected candidates; preparing one never changes the active
// combination. The same preparation of the same review answers the bundle it already made. An analysis the
// owner supplies is kept with the project's secrets redacted from its prose, and refused with invalid_input when
// one sits in its identifiers, paths, evidence or names.
func (e *Evolutions) PrepareBundle(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := readBundleInput(raw)
	if err != nil {
		return nil, err
	}
	var answer json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "evolution.proposed", id, func(ctx context.Context) error {
		answer, err = e.prepareBundle(ctx, actor, projectID, id, input)
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

func (e *Evolutions) prepareBundle(ctx context.Context, actor *cstore.User, projectID, id string, input bundleInput) (json.RawMessage, error) {
	c := e.ctx
	reviewEntry, err := requireOwned[cstore.Review](ctx, c.Store, "reviews", id, projectID)
	if err != nil {
		return nil, err
	}
	review := reviewEntry.Value
	project, err := e.ports.Review.ReviewOwner(ctx, c, actor.ID, review)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	if err := invariant(review.Revision == input.revision && review.Assessment != nil, domain.Conflict); err != nil {
		return nil, err
	}
	sortedTargets := slices.Clone(input.targetsRaw)
	slices.SortStableFunc(sortedTargets, func(a, b any) int {
		x, _ := a.(*jsjson.Object).String("id")
		y, _ := b.(*jsjson.Object).String("id")
		return js.LocaleCompare(x, y)
	})
	sortedProposals := slices.Clone(input.proposalIDs)
	js.SortUTF16(sortedProposals)
	preparationDigest := platform.Hash(input.object.Clone().Set("targets", sortedTargets).Set("proposalIds", stringList(sortedProposals)))
	bundles, err := entries[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	for _, bundle := range bundles {
		if bundle.Value.ReviewID == id && bundle.Value.PreparationDigest == preparationDigest {
			return jsjson.MustStringify(bundle.Object), nil
		}
	}
	unique := map[string]bool{}
	known := true
	for _, proposalID := range input.proposalIDs {
		unique[proposalID] = true
		known = known && slices.ContainsFunc(review.Assessment.Proposals, func(p cstore.ReviewProposal) bool { return p.ID == proposalID })
	}
	if err := invariant(len(unique) == len(input.proposalIDs) && known, domain.InvalidInput); err != nil {
		return nil, err
	}
	var proposals []cstore.ReviewProposal
	for _, proposal := range review.Assessment.Proposals {
		if slices.Contains(input.proposalIDs, proposal.ID) {
			proposals = append(proposals, proposal)
		}
	}
	// All related meaning changes from this review form one confirmation unit.
	if err := invariant(len(proposals) == len(review.Assessment.Proposals), domain.NotReady); err != nil {
		return nil, err
	}
	before, err := e.Basis(ctx, projectID)
	if err != nil {
		return nil, err
	}
	type target struct {
		kind   cstore.EvolutionTargetKind
		id     string
		object *jsjson.Object
	}
	var targets []target
	for i, ref := range input.targets {
		kind := cstore.EvolutionTargetKind(ref.Kind)
		raw, err := c.Store.Require(ctx, targetKinds[kind], ref.ID)
		if err != nil {
			return nil, err
		}
		candidate, err := record(raw)
		if err != nil {
			return nil, err
		}
		if err := invariant(member(candidate, "projectId") == projectID, domain.NotFound); err != nil {
			return nil, err
		}
		if err := invariant(member(candidate, "revision") == ref.Revision, domain.Conflict); err != nil {
			return nil, err
		}
		if kind == cstore.EvolutionTargetKindBaseline {
			adopted := ref.ID == textOf(project.BaselineID) && member(candidate, "status") == "adopted" && jsjson.Truthy(member(candidate, "adoptedBy"))
			if err := invariant(adopted, domain.NotReady); err != nil {
				return nil, err
			}
		}
		if kind == cstore.EvolutionTargetKindOntology {
			if err := invariant(project.OntologyEnabled, domain.NotReady); err != nil {
				return nil, err
			}
		}
		targets = append(targets, target{kind: kind, id: ref.ID,
			object: input.targetsRaw[i].(*jsjson.Object).Clone().Set("digest", platform.Hash(candidate))})
	}
	ids := map[string]bool{}
	counts := map[cstore.EvolutionTargetKind]int{}
	for _, item := range targets {
		ids[item.id] = true
		counts[item.kind]++
	}
	if err := invariant(len(ids) == len(targets) && counts[cstore.EvolutionTargetKindBaseline] <= 1 &&
		counts[cstore.EvolutionTargetKindOntology] <= 1 && counts[cstore.EvolutionTargetKindProfile] <= 1, domain.InvalidInput); err != nil {
		return nil, err
	}
	hasKind := func(kind cstore.EvolutionTargetKind) bool {
		return slices.ContainsFunc(targets, func(item target) bool { return item.kind == kind })
	}
	entity, err := e.entity(projectID)
	if err != nil {
		return nil, err
	}
	selectedRaw, err := c.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	selected, err := entryOf[cstore.Profile]("profiles", selectedRaw)
	if err != nil {
		return nil, err
	}
	profileInput := input.profile
	var proposedWorkflow *string
	for _, proposal := range proposals {
		if proposal.Target == cstore.EvolutionTargetKindProfile && textOf(proposal.WorkflowJSON) != "" {
			proposedWorkflow = proposal.WorkflowJSON
			break
		}
	}
	if profileInput == nil && proposedWorkflow != nil && !hasKind(cstore.EvolutionTargetKindProfile) {
		workflow, err := jsjson.Parse(*proposedWorkflow)
		if err != nil {
			return nil, invalid()
		}
		candidate, issues := profilehandler.ParseCandidate(profilehandler.ProfileContent(selected.Object).
			Set("name", js.PrefixUTF16(selected.Value.Name, 185)+" · 리뷰 개정").Set("parentId", selected.Value.ID).
			Set("workflow", workflow))
		if issues != nil {
			return nil, invalid()
		}
		profileInput = candidate
	}
	if profileInput != nil {
		if err := invariant(!hasKind(cstore.EvolutionTargetKindProfile), domain.InvalidInput); err != nil {
			return nil, err
		}
		if err := profilehandler.AssertNoExtensions(stringsOf(member(profileInput, "extensions"))); err != nil {
			return nil, err
		}
		// Outside a pattern review a profile change is only the workflow step a meaning change requires:
		// harness instructions, checks, external CI and limits stay those of the current profile.
		if review.Kind != cstore.Pattern {
			same := member(profileInput, "harnessInstructions") == member(selected.Object, "harnessInstructions") &&
				hashOf(profileInput, "checks") == hashOf(selected.Object, "checks") &&
				hashOf(profileInput, "requiredCi") == hashOf(selected.Object, "requiredCi") &&
				hashOf(profileInput, "limits") == hashOf(selected.Object, "limits")
			if err := invariant(same, domain.InvalidInput); err != nil {
				return nil, err
			}
		}
		workflow, err := profilehandler.ValidatedWorkflow(profileInput)
		if err != nil {
			return nil, err
		}
		if err := profilehandler.AssertCandidateContent(ctx, c, projectID, profileInput); err != nil {
			return nil, err
		}
		profileEntity, err := e.entity(projectID)
		if err != nil {
			return nil, err
		}
		object := profileEntity.Object()
		for _, key := range profileInput.Keys() {
			value, _ := profileInput.Get(key)
			object.Set(key, value)
		}
		object.Set("workflow", workflowObject(workflow)).Set("evolutionId", entity.ID).Set("validated", false).Set("compatible", false)
		storedRaw, err := c.Store.Put(ctx, "profiles", jsjson.MustStringify(object), 0)
		if err != nil {
			return nil, err
		}
		candidate, err := record(storedRaw)
		if err != nil {
			return nil, err
		}
		candidateID, _ := candidate.String("id")
		revision, _ := candidate.Number("revision")
		targets = append(targets, target{kind: cstore.EvolutionTargetKindProfile, id: candidateID,
			object: jsjson.Obj("kind", "profile", "id", candidateID, "revision", revision, "digest", platform.Hash(candidate))})
	}
	for _, proposal := range proposals {
		if err := invariant(hasKind(proposal.Target), domain.NotReady); err != nil {
			return nil, err
		}
	}
	for _, item := range targets {
		proposed := slices.ContainsFunc(proposals, func(p cstore.ReviewProposal) bool { return p.Target == item.kind })
		if err := invariant(proposed, domain.InvalidInput); err != nil {
			return nil, err
		}
	}
	targetObjects := make([]any, len(targets))
	for i, item := range targets {
		targetObjects[i] = item.object
	}
	targetsDigest := platform.Hash(targetObjects)
	for _, bundle := range bundles {
		if bundle.Value.Status == cstore.EvolutionStatusProposed && bundle.Value.ReviewID == id &&
			bundle.Value.ReviewRevision == review.Revision && platform.Hash(member(bundle.Object, "targets")) == targetsDigest {
			return jsjson.MustStringify(bundle.Object), nil
		}
	}
	var request *jsjson.Object
	if requestID := textOf(review.RequestID); requestID != "" {
		raw, err := c.Store.Require(ctx, "requests", requestID)
		if err != nil {
			return nil, err
		}
		if request, err = record(raw); err != nil {
			return nil, err
		}
	}
	var preview *jsjson.Object
	if request != nil && jsjson.Truthy(member(request, "analysis")) {
		preview, _ = clone(member(request, "analysis")).(*jsjson.Object)
	}
	if input.analysis != nil {
		if err := invariant(request != nil && preview != nil, domain.NotReady); err != nil {
			return nil, err
		}
		// The preview becomes the request's analysis once activated, and the input of the work after it.
		supplied, err := platform.RedactProse(ctx, c.Store, projectID, input.analysis, factoryloopdomain.AnalysisProse)
		if err != nil {
			return nil, err
		}
		for _, key := range supplied.(*jsjson.Object).Keys() {
			value, _ := supplied.(*jsjson.Object).Get(key)
			preview.Set(key, value)
		}
	}
	var modelRef *target
	for i := range targets {
		if targets[i].kind == cstore.EvolutionTargetKindOntology {
			modelRef = &targets[i]
			break
		}
	}
	if scope, ok := member(preview, "workScope").(*jsjson.Object); preview != nil && ok && modelRef != nil {
		modelRaw, err := c.Store.Require(ctx, "ontologies", modelRef.id)
		if err != nil {
			return nil, err
		}
		model, err := record(modelRaw)
		if err != nil {
			return nil, err
		}
		business, ok := member(model, "businessModel").(*jsjson.Object)
		if err := invariant(ok && business != nil, domain.NotReady); err != nil {
			return nil, err
		}
		if input.analysis == nil {
			missing := false
			pick := func(key string) {
				next, _ := member(business, key).([]any)
				prior, _ := member(scope, key).([]any)
				picked := make([]any, 0, len(prior))
				for _, item := range prior {
					id := member(item.(*jsjson.Object), "id")
					var found any
					for _, candidate := range next {
						if member(candidate.(*jsjson.Object), "id") == id {
							found = candidate
							break
						}
					}
					if found == nil {
						missing = true
						continue
					}
					picked = append(picked, clone(found))
				}
				scope.Set(key, picked)
			}
			for _, key := range []string{"contexts", "rules", "steps", "handoffs"} {
				pick(key)
			}
			if err := invariant(!missing, domain.NotReady); err != nil {
				return nil, err
			}
			contexts := objects(member(scope, "contexts"))
			concepts := []any{}
			for _, concept := range objects(member(model, "concepts")) {
				contextID := member(concept, "contextId")
				if slices.ContainsFunc(contexts, func(item *jsjson.Object) bool { return member(item, "id") == contextID }) {
					concepts = append(concepts, clone(concept))
				}
			}
			scope.Set("concepts", concepts)
			for _, unit := range objects(member(scope, "workUnits")) {
				for _, item := range contexts {
					if member(item, "id") == member(unit, "contextId") {
						unit.Set("responsibility", member(item, "responsibility"))
						break
					}
				}
			}
		}
		revision, _ := model.Number("revision")
		preview.Set("ontologyId", member(model, "id")).Set("ontologyRevision", revision+1)
	}
	if preview != nil {
		var actual []cstore.BusinessScenario
		if scope, ok := member(preview, "workScope").(*jsjson.Object); ok && scope != nil {
			if err := json.Unmarshal(jsjson.MustStringify(orNull(member(scope, "scenarios"))), &actual); err != nil {
				return nil, err
			}
		}
		if err := invariant(improvement.ScenariosPreserved(review.Evidence.Scenarios, actual), domain.NotReady); err != nil {
			return nil, err
		}
	}
	for _, item := range targets {
		for _, bundle := range bundles {
			locked := bundle.Value.Status == cstore.EvolutionStatusProposed &&
				slices.ContainsFunc(bundle.Value.Targets, func(other cstore.EvolutionTarget) bool { return other.ID == item.id })
			if err := invariant(!locked, domain.Conflict); err != nil {
				return nil, err
			}
		}
	}
	var requestBasis any
	if request != nil {
		requestBasis = factoryloopdomain.RequestBasis(request)
	}
	evidence, _ := reviewEntry.Object.Object("evidence")
	object := entity.Object().Set("preparationDigest", preparationDigest).Set("requestBasis", requestBasis).
		Set("analysisPreview", objectOrNull(preview)).Set("reviewId", id).Set("reviewRevision", review.Revision).
		Set("requestId", orNil(review.RequestID)).Set("evidenceDigest", review.EvidenceDigest).Set("before", before.Object()).
		Set("targets", targetObjects).Set("proposalIds", stringList(input.proposalIDs)).Set("scenarios", member(evidence, "scenarios")).
		Set("status", "proposed").Set("approvals", []any{}).Set("adoptedAt", nil).Set("adoptedBy", nil).Set("activation", nil).
		Set("reflections", []any{}).Set("humanRework", []any{})
	return c.Store.Put(ctx, "evolutions", jsjson.MustStringify(object), 0)
}

// Owner is the project of a bundle target's owner: the request owner for a decision, a business-model owner
// for a model, and an administrator for anything else.
func (e *Evolutions) Owner(ctx context.Context, actor *cstore.User, bundle *cstore.Evolution, target cstore.EvolutionTarget) (*cstore.Project, error) {
	c := e.ctx
	switch target.Kind {
	case cstore.EvolutionTargetKindDecision:
		decision, err := required[cstore.Decision](ctx, c.Store, "decisions", target.ID)
		if err != nil {
			return nil, err
		}
		return ownRequest(ctx, c, actor.ID, decision.RequestID)
	case cstore.EvolutionTargetKindOntology:
		return c.BusinessModelOwner(ctx, actor.ID, bundle.ProjectID)
	}
	return c.Project(ctx, actor.ID, bundle.ProjectID, cstore.Admin)
}

// stringsOf are the strings of a JSON array value.
func stringsOf(value any) []string {
	items, _ := value.([]any)
	out := []string{}
	for _, item := range items {
		if text, ok := item.(string); ok {
			out = append(out, text)
		}
	}
	return out
}
