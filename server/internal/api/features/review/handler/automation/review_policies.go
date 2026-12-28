package automation

import (
	"context"
	"regexp"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The rules of the inputs people send, as the TypeScript server's zod schemas judge them: an object accepts
// exactly its fields (strict), and a string's length counts code points.

// inputObject is raw as an object holding no key outside allowed; false otherwise.
func inputObject(raw any, allowed ...string) (*jsjson.Object, bool) {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return nil, false
	}
	for _, key := range object.Keys() {
		if !slices.Contains(allowed, key) {
			return nil, false
		}
	}
	return object, true
}

// inputText is the object's string member key of least to most code points.
func inputText(object *jsjson.Object, key string, least, most int) (string, bool) {
	value, ok := object.Get(key)
	text, isText := value.(string)
	if !ok || !isText {
		return "", false
	}
	n := jsjson.CodePoints(text)
	return text, n >= least && n <= most
}

// inputChoice is the object's string member key when it is one of choices.
func inputChoice(object *jsjson.Object, key string, choices ...string) (string, bool) {
	value, _ := object.Get(key)
	text, ok := value.(string)
	return text, ok && slices.Contains(choices, text)
}

// tierChoice is the object's tier member (core's tierSchema).
func tierChoice(object *jsjson.Object, key string) (cstore.PullTierLabel, bool) {
	tier, ok := inputChoice(object, key, "low", "medium", "high")
	return cstore.PullTierLabel(tier), ok
}

// remoteIDPattern is a provider pull request number: ASCII digits, as `/^\d+$/` reads them.
var remoteIDPattern = regexp.MustCompile(`^[0-9]+$`)

func invalid() error { return fail(domain.InvalidInput) }

// Mark records the tier a person judged for an accessible pull request of the connected repository: the pull
// request as the provider shows it now, the tier, whether it trains or validates a rubric, and the person's
// explanation (redacted of the project's secrets).
func (a *Automation) Mark(ctx context.Context, actor *cstore.User, projectID string, raw any) (*Example, error) {
	input, ok := inputObject(raw, "remoteId", "tier", "purpose", "explanation")
	if !ok {
		return nil, invalid()
	}
	remoteID, ok := inputText(input, "remoteId", 0, 1<<31)
	if !ok || !remoteIDPattern.MatchString(remoteID) {
		return nil, invalid()
	}
	tier, ok := tierChoice(input, "tier")
	if !ok {
		return nil, invalid()
	}
	purpose, ok := inputChoice(input, "purpose", "training", "validation")
	if !ok {
		return nil, invalid()
	}
	explanation, ok := inputText(input, "explanation", 1, 4000)
	if !ok {
		return nil, invalid()
	}
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	remote, err := c.Source.Pull(ctx, target(project), credential, remoteID)
	if err != nil {
		return nil, err
	}
	var marked *Example
	err = c.Write(ctx, actor.ID, projectID, "example.marked", remoteID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
			return err
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		redacted, err := c.Store.Redact(ctx, projectID, explanation)
		if err != nil {
			return err
		}
		object := entity.Object().Set("remote", deliveryrecords.JSONValue(remote)).Set("tier", string(tier)).Set("purpose", purpose).
			Set("explanation", redacted).Set("markedBy", actor.ID)
		marked, err = deliveryrecords.Put[cstore.Example](ctx, c, "examples", object, 0)
		return err
	})
	return marked, err
}

// Counterexample keeps operating feedback that contradicts a Milo pull request's judged tier as a validation
// case linked to that judgment: a tier objection while the judgment stands, or a revert or defect after the
// merge. The case fixes the judged diff and the tier the person confirmed; it changes no rubric and no mode.
func (a *Automation) Counterexample(ctx context.Context, actor *cstore.User, projectID, pullID string, raw any) (*Example, error) {
	input, ok := inputObject(raw, "kind", "tier", "explanation")
	if !ok {
		return nil, invalid()
	}
	kind, ok := inputChoice(input, "kind", "objection", "revert", "defect")
	if !ok {
		return nil, invalid()
	}
	tier, ok := tierChoice(input, "tier")
	if !ok {
		return nil, invalid()
	}
	explanation, ok := inputText(input, "explanation", 1, 4000)
	if !ok {
		return nil, invalid()
	}
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
	if err != nil {
		return nil, err
	}
	if err := check(pull.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	judgment, judged := pull.Value.TierJudgment.Get()
	if err := check(judged, domain.NotReady); err != nil {
		return nil, err
	}
	stored, _ := deliveryrecords.Member(pull.Object, "tierJudgment").(*jsjson.Object)
	// A revert or a defect follows a merge; an objection answers the judgment that stands.
	if err := check(kind == "objection" || pull.Value.Remote.State == cstore.RemotePullStateMerged, domain.InvalidInput); err != nil {
		return nil, err
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	remote, err := c.Source.Pull(ctx, target(project), credential, pull.Value.Remote.RemoteID)
	if err != nil {
		return nil, err
	}
	if err := check(remote.HeadSHA == judgment.HeadSHA && remote.BaseSHA == pull.Value.Remote.BaseSHA, domain.Conflict); err != nil {
		return nil, err
	}
	var kept *Example
	err = c.Write(ctx, actor.ID, projectID, "example.counterexample", pullID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
			return err
		}
		current, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", pullID)
		if err != nil {
			return err
		}
		standing, ok := current.TierJudgment.Get()
		if err := check(ok && standing.Fingerprint == judgment.Fingerprint, domain.Conflict); err != nil {
			return err
		}
		copied := jsjson.NewObject()
		for _, key := range []string{"tier", "judged", "requiredApprovals", "headSha", "fingerprint", "at", "rubric", "review", "reasons"} {
			copied.Set(key, deliveryrecords.Member(stored, key))
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		redacted, err := c.Store.Redact(ctx, projectID, explanation)
		if err != nil {
			return err
		}
		object := entity.Object().Set("remote", deliveryrecords.JSONValue(remote)).Set("tier", string(tier)).Set("purpose", "validation").
			Set("explanation", redacted).Set("markedBy", actor.ID).
			Set("counterexample", jsjson.Obj("kind", kind, "pullId", pullID, "judgment", copied))
		kept, err = deliveryrecords.Put[cstore.Example](ctx, c, "examples", object, 0)
		return err
	})
	return kept, err
}

// Draft proposes a rubric revision from at least one tier-marked training example, or records a supplied one.
// A revision whose name or rubric holds one of the project's secrets is refused with invalid_input.
func (a *Automation) Draft(ctx context.Context, actor *cstore.User, projectID string, raw any) (*Policy, error) {
	input, ok := inputObject(raw, "name", "trainingIds", "rubric", "parentId")
	if !ok {
		return nil, invalid()
	}
	name, ok := inputText(input, "name", 1, 200)
	if !ok {
		return nil, invalid()
	}
	ids, _ := deliveryrecords.Member(input, "trainingIds").([]any)
	if len(ids) == 0 {
		return nil, invalid()
	}
	trainingIDs := make([]string, len(ids))
	for i, id := range ids {
		text, isText := id.(string)
		if !isText {
			return nil, invalid()
		}
		trainingIDs[i] = text
	}
	var supplied *cstore.TierRubric
	if value, has := input.Get("rubric"); has {
		if _, undefined := value.(jsjson.Undefined); !undefined {
			rubric, err := reviewtier.ParseTierRubric(jsjson.MustStringify(value))
			if err != nil {
				return nil, invalid()
			}
			supplied = &rubric
		}
	}
	var parentID *string
	if value, has := input.Get("parentId"); has && value != nil {
		text, isText := value.(string)
		if !isText {
			return nil, invalid()
		}
		parentID = &text
	}
	c := a.ctx
	var drafted *Policy
	err := c.Write(ctx, actor.ID, projectID, "policy.drafted", projectID, func(ctx context.Context) error {
		project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
		if err != nil {
			return err
		}
		distinct := deliveryrecords.Unique(trainingIDs)
		examples := make([]cstore.Example, 0, len(distinct))
		for _, id := range distinct {
			example, err := deliveryrecords.RequireValue[cstore.Example](ctx, c, "examples", id)
			if err != nil {
				return err
			}
			examples = append(examples, *example)
		}
		for _, example := range examples {
			if example.ProjectID != projectID || example.Purpose != cstore.Training || example.Tier == nil || *example.Tier == "" {
				return invalid()
			}
		}
		if parentID != nil && *parentID != "" {
			parent, err := deliveryrecords.RequireValue[cstore.Policy](ctx, c, "policies", *parentID)
			if err != nil {
				return err
			}
			if err := check(parent.ProjectID == projectID, domain.NotFound); err != nil {
				return err
			}
		}
		model, err := a.adoptedModel(ctx, project)
		if err != nil {
			return err
		}
		derived, rationale, err := reviewdomain.DeriveRubric(examples, project.OntologyEnabled, func(example *cstore.Example) reviewdomain.Boundaries {
			paths := make([]string, len(example.Remote.Files))
			for i, file := range example.Remote.Files {
				paths[i] = file.Path
			}
			return reviewdomain.BusinessBoundaries(paths, model)
		})
		if err != nil {
			return err
		}
		rubric := rubricObject(&derived)
		if supplied != nil {
			rubric = rubricObject(supplied)
			rationale = "사용자가 기준을 직접 입력했습니다. 도출 예시의 실제 수치: " + rationale
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		policy := entity.Object().Set("name", name).Set("status", "draft").Set("activatedBy", nil).Set("rubric", rubric).
			Set("validatedReview", nil).Set("trainingIds", deliveryrecords.StringValues(distinct)).Set("validation", []any{}).
			Set("validatedRulesDigest", nil).Set("validatedContext", nil).Set("underTier", false).Set("underCases", []any{}).
			Set("unknownCases", nil).Set("rationale", rationale).Set("parentId", nullText(parentID))
		// The name and the rubric's category names, purposes, change types and globs reach every member, the
		// review model and the tier comment on pull requests; a redaction would change what they mean, so a
		// revision holding a project secret is refused.
		if err := platform.AssertNoProjectSecret(ctx, c.Store, projectID, policy); err != nil {
			return err
		}
		drafted, err = deliveryrecords.Put[cstore.Policy](ctx, c, "policies", policy, 0)
		return err
	})
	return drafted, err
}

// Views are the revisions as a management screen shows them: each with the problems activation checks against the
// project's current under-tier record, and the cases its next validation must include.
func (a *Automation) Views(ctx context.Context, projectID string, policies []*Policy) ([]*jsjson.Object, error) {
	record, err := a.underTierRecord(ctx, projectID)
	if err != nil {
		return nil, err
	}
	views := make([]*jsjson.Object, len(policies))
	for i, policy := range policies {
		var earlier []string
		if cases, ok := policy.Value.UnknownCases.Get(); ok {
			earlier = cases
		}
		problems := reviewdomain.ActivationProblems(jsjson.MustStringify(policy.Object), record)
		views[i] = policy.Object.Clone().Set("activationProblems", deliveryrecords.StringValues(problems)).
			Set("requiredCases", deliveryrecords.StringValues(deliveryrecords.Unique(append(slices.Clone(earlier), record.Cases...))))
	}
	return views, nil
}

// pausable reports whether a revision in status may be activated.
func activatable(status cstore.PolicyStatus) bool {
	return status == cstore.PolicyStatusDraft || status == cstore.PolicyStatusPaused
}

// Activate activates a validated rubric revision. Validation needs a human-confirmed case for every tier the
// revision can judge, cases separate from the training examples, no under-tier and no unknown outcome, a
// confirmed low case judged low when the revision has a fast lane, every case that recorded an under-tier in
// the project, content no barred revision holds, and unchanged examples, inputs and rubric. The examples are
// the diffs their markings fixed, so no pull request is read again: one that moved or can no longer be read
// changes nothing, while a connection that can no longer read the repository refuses the activation. One
// rubric is active per project; the previous one is paused.
func (a *Automation) Activate(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (*Policy, error) {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	policy, err := deliveryrecords.RequireValue[cstore.Policy](ctx, c, "policies", id)
	if err != nil {
		return nil, err
	}
	if err := check(policy.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	if err := check(policy.Revision == revision && activatable(policy.Status), domain.Conflict); err != nil {
		return nil, err
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	access, err := c.Source.Probe(ctx, sourceport.Target{SourceConnection: project.Connection, RequiredCI: profile.RequiredCi}, credential)
	if err != nil {
		return nil, err
	}
	if err := check(access.RepositoryID == project.Connection.RepositoryID, domain.Conflict); err != nil {
		return nil, err
	}
	if err := check(access.Capabilities.Read != nil && *access.Capabilities.Read, domain.ProviderDenied); err != nil {
		return nil, err
	}
	var activated *Policy
	err = c.Write(ctx, actor.ID, projectID, "policy.activated", id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Policy](ctx, c, "policies", id)
		if err != nil {
			return err
		}
		if err := check(current.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		if err := check(current.Value.Revision == revision && activatable(current.Value.Status), domain.Conflict); err != nil {
			return err
		}
		record, err := a.underTierRecord(ctx, projectID)
		if err != nil {
			return err
		}
		if err := check(len(reviewdomain.ActivationProblems(jsjson.MustStringify(current.Object), record)) == 0, domain.NotReady); err != nil {
			return err
		}
		validation, err := a.validationContext(ctx, projectID, current, nil)
		if err != nil {
			return err
		}
		validated, ok := current.Value.ValidatedContext.Get()
		if err := check(ok && validated == validation, domain.NotReady); err != nil {
			return err
		}
		others, err := listRecords[cstore.Policy](ctx, c, "policies", projectID)
		if err != nil {
			return err
		}
		for _, other := range others {
			if other.Value.ID != id && other.Value.Status == cstore.PolicyStatusActive {
				next := other.Object.Clone().Set("status", "paused").Set("updatedAt", c.Now())
				if _, err := deliveryrecords.Put[cstore.Policy](ctx, c, "policies", next, other.Value.Revision); err != nil {
					return err
				}
			}
		}
		next := current.Object.Clone().Set("status", "active").Set("activatedBy", actor.ID).Set("updatedAt", c.Now())
		if activated, err = deliveryrecords.Put[cstore.Policy](ctx, c, "policies", next, revision); err != nil {
			return err
		}
		return a.invalidate(ctx, projectID)
	})
	return activated, err
}

// Pause pauses the active rubric revision an administrator reviewed. Only the active revision is paused: a
// draft, a paused or an archived revision is refused and stays as it is, so an archived revision never
// returns through a pause. Every open pull request is then judged again without a rubric, as high.
func (a *Automation) Pause(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (*Policy, error) {
	return a.retire(ctx, actor, projectID, id, revision, "policy.paused", "paused",
		func(status cstore.PolicyStatus) bool { return status == cstore.PolicyStatusActive })
}

// Archive retires the reviewed revision of an active or paused rubric, with the same role and revision checks
// as activation. An archived revision is never activated again. Archiving the active rubric leaves the project
// without one, so every open pull request is judged again, as high.
func (a *Automation) Archive(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (*Policy, error) {
	return a.retire(ctx, actor, projectID, id, revision, "policy.archived", "archived",
		func(status cstore.PolicyStatus) bool {
			return status == cstore.PolicyStatusActive || status == cstore.PolicyStatusPaused
		})
}

// retire moves the reviewed revision in a status from admits to status under the action; leaving the active
// status judges every open pull request again.
func (a *Automation) retire(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, action, status string,
	admits func(cstore.PolicyStatus) bool) (*Policy, error) {
	c := a.ctx
	var updated *Policy
	err := c.Write(ctx, actor.ID, projectID, action, id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		policy, err := deliveryrecords.Require[cstore.Policy](ctx, c, "policies", id)
		if err != nil {
			return err
		}
		if err := check(policy.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		if err := check(policy.Value.Revision == revision && admits(policy.Value.Status), domain.Conflict); err != nil {
			return err
		}
		next := policy.Object.Clone().Set("status", status).Set("updatedAt", c.Now())
		if updated, err = deliveryrecords.Put[cstore.Policy](ctx, c, "policies", next, revision); err != nil {
			return err
		}
		if policy.Value.Status == cstore.PolicyStatusActive {
			return a.invalidate(ctx, projectID)
		}
		return nil
	})
	return updated, err
}

// activeRubric is the project's active rubric revision; a paused, archived or rubric-less revision is none.
func (a *Automation) activeRubric(ctx context.Context, projectID string) (*ActiveRubric, error) {
	policies, err := listRecords[cstore.Policy](ctx, a.ctx, "policies", projectID)
	if err != nil {
		return nil, err
	}
	for _, policy := range policies {
		rubric := deliveryrecords.Member(policy.Object, "rubric")
		if policy.Value.Status == cstore.PolicyStatusActive && jsjson.Truthy(rubric) {
			return &ActiveRubric{ID: policy.Value.ID, Revision: policy.Value.Revision, Rubric: rubric,
				ValidatedReview: orNull(deliveryrecords.Member(policy.Object, "validatedReview"))}, nil
		}
	}
	return nil, nil
}

// diffFileKeys are a changed file's members in the order core's DiffFile states them and the source
// connectors build them.
var diffFileKeys = []string{"path", "previousPath", "additions", "deletions", "patch", "kind"}

// diffFiles are the stored remote's files as the TypeScript server hashes them: each file's members in
// DiffFile order whatever order they are stored in (a member the file lacks stays absent, one DiffFile does not
// name follows in stored order).
func diffFiles(remote *jsjson.Object) any {
	files, ok := deliveryrecords.Member(remote, "files").([]any)
	if !ok {
		return deliveryrecords.Member(remote, "files")
	}
	out := make([]any, len(files))
	for i, item := range files {
		file, isObject := item.(*jsjson.Object)
		if !isObject || file == nil {
			out[i] = item
			continue
		}
		ordered := jsjson.NewObject()
		for _, key := range diffFileKeys {
			if value, has := file.Get(key); has {
				ordered.Set(key, value)
			}
		}
		for _, key := range file.Keys() {
			if !slices.Contains(diffFileKeys, key) {
				value, _ := file.Get(key)
				ordered.Set(key, value)
			}
		}
		out[i] = ordered
	}
	return out
}

// fingerprint is everything a tier judgment depends on besides a human floor and the processing mode: the
// pull request's remote state as stored (head, base, target branch, draft, state, files, completeness), the
// project and its authority epoch, the profile revision, the baseline, the ontology and its setting, and the
// active rubric revision.
func (a *Automation) fingerprint(ctx context.Context, projectID string, remote *jsjson.Object) (string, error) {
	c := a.ctx
	stored, err := deliveryrecords.Require[cstore.Project](ctx, c, "projects", projectID)
	if err != nil {
		return "", err
	}
	project := stored.Value
	model, err := c.CurrentModel(ctx, project)
	if err != nil {
		return "", err
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return "", err
	}
	rubric, err := a.activeRubric(ctx, projectID)
	if err != nil {
		return "", err
	}
	var baseline, ontology, active any
	if model.Baseline != nil {
		baseline = jsjson.Obj("id", deliveryrecords.Member(model.Baseline, "id"), "revision", deliveryrecords.Member(model.Baseline, "revision"),
			"status", deliveryrecords.Member(model.Baseline, "status"), "sha", deliveryrecords.Member(model.Baseline, "adoptedSha"),
			"ontologyId", deliveryrecords.Member(model.Baseline, "ontologyId"))
	}
	if model.Ontology != nil {
		ontology = jsjson.Obj("id", deliveryrecords.Member(model.Ontology, "id"), "revision", deliveryrecords.Member(model.Ontology, "revision"),
			"status", deliveryrecords.Member(model.Ontology, "status"))
	}
	if rubric != nil {
		active = jsjson.Obj("id", rubric.ID, "revision", rubric.Revision)
	}
	return hash(jsjson.Obj(
		"head", deliveryrecords.Member(remote, "headSha"),
		"base", deliveryrecords.Member(remote, "baseSha"),
		"branch", deliveryrecords.Member(remote, "baseBranch"),
		"draft", deliveryrecords.Member(remote, "draft"),
		"state", deliveryrecords.Member(remote, "state"),
		"files", diffFiles(remote),
		"complete", deliveryrecords.Member(remote, "complete"),
		"project", deliveryrecords.Member(stored.Object, "id"),
		"epoch", deliveryrecords.Member(stored.Object, "authorityEpoch"),
		"profile", jsjson.Obj("id", profile.ID, "revision", profile.Revision),
		"baseline", baseline,
		"ontology", ontology,
		"ontologyEnabled", deliveryrecords.Member(stored.Object, "ontologyEnabled"),
		"rubric", active,
	)), nil
}

// checkFingerprint is what a re-check of the remote state depends on: its head and base and the project's
// profile.
func (a *Automation) checkFingerprint(project *cstore.Project, remote *cstore.RemotePull) string {
	return hash(jsjson.Obj("head", remote.HeadSHA, "base", remote.BaseSHA, "profile", project.ProfileID))
}
