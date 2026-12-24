package profilehandler

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"slices"
	"sync"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// observeMS is how often each project's definition is observed at most.
const observeMS = 60_000

// staleWorkflowProblem is why a candidate whose reviewed workflow is bound to evidence the branch moved past is
// recorded invalid.
const staleWorkflowProblem = "활성 워크플로우가 참조하는 기준선이 현재 기준 브랜치와 맞지 않아 워크플로우 호환을 확인할 수 없습니다. 참조를 갱신한 프로파일 개정이 필요합니다."

// FactoryDefinitionRecordID is the record of a project's product definition observation.
func FactoryDefinitionRecordID(projectID string) string {
	return platform.Hash(jsjson.Obj("factory", projectID))[:32]
}

// FactoryLoopRecordID is the record of a project's factory loop definition observation, which the product
// observation reads before the branch head on the factory loop's behalf (see FactoryDefinitions.ObserveAll).
func FactoryLoopRecordID(projectID string) string {
	return platform.Hash(jsjson.Obj("factory", projectID, "goal", "factory"))[:32]
}

// SharedReads are what the observations of one pass share: the source read the first one made, and the
// snapshots of commits. They are safe for concurrent use.
type SharedReads struct {
	mu        sync.Mutex
	source    *sourceport.ProbeResult
	snapshots map[string]*rt.RuntimeSnapshot
	reading   sync.Mutex
}

// Source is the source read an observation of the pass made, nil before one.
func (s *SharedReads) Source() *sourceport.ProbeResult {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.source
}

// SetSource records the source read an observation of the pass made.
func (s *SharedReads) SetSource(source *sourceport.ProbeResult) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.source = source
}

// SharedSnapshot is the snapshot of sha in the project's repository, read once for every observation that
// shares reads: the definitions of both goals live in the same commit. A failed read is not kept.
func SharedSnapshot(ctx context.Context, c *platform.Context, project *cstore.Project, sha string, shared *SharedReads) (*rt.RuntimeSnapshot, error) {
	shared.reading.Lock()
	defer shared.reading.Unlock()
	shared.mu.Lock()
	snapshot, ok := shared.snapshots[sha]
	shared.mu.Unlock()
	if ok {
		return snapshot, nil
	}
	if c.Source == nil {
		return nil, fail(domain.NotReady)
	}
	secret, err := c.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return nil, err
	}
	snapshot, err = c.Source.Snapshot(ctx, project.Connection, platform.SourceCredential(secret), sha)
	if err != nil {
		return nil, err
	}
	shared.mu.Lock()
	if shared.snapshots == nil {
		shared.snapshots = map[string]*rt.RuntimeSnapshot{}
	}
	shared.snapshots[sha] = snapshot
	shared.mu.Unlock()
	return snapshot, nil
}

// DefinitionTarget is the record one observation of a goal's definition writes: the project, the record it was
// made from (nil for none yet), the record id, the goal and the definition's path.
type DefinitionTarget struct {
	Project  *cstore.Project
	Previous *jsjson.Object
	ID       string
	Goal     cstore.FactoryGoal
	Path     string
}

// SaveDefinitionRecord records an observation (the record's fields besides its identity, in the order the
// record keeps them) of one goal's definition on the record it was made from, and answers the record as
// stored. A record another observation wrote since — of a newer commit, an older one or the same — is kept as
// it is, and this write fails with conflict, so a read that lands late never replaces a newer record and one
// commit observed twice changes the record once. alongside (nil for nothing) runs in the same transaction,
// after that check.
func SaveDefinitionRecord(ctx context.Context, c *platform.Context, target DefinitionTarget, observation *jsjson.Object,
	alongside func(ctx context.Context) error) (json.RawMessage, error) {
	var saved json.RawMessage
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		raw, err := c.Store.Get(ctx, "factoryDefinitions", target.ID)
		if err != nil {
			return err
		}
		var current *jsjson.Object
		if raw != nil {
			if current, err = storedObject(raw); err != nil {
				return err
			}
		}
		if revisionOf(current) != revisionOf(target.Previous) {
			return fail(domain.Conflict)
		}
		if alongside != nil {
			if err := alongside(ctx); err != nil {
				return err
			}
		}
		record := current
		if record == nil {
			entity, err := c.Entity(target.Project.ID, target.ID)
			if err != nil {
				return err
			}
			record = entity.Object()
		}
		record = record.Clone().Set("goal", string(target.Goal)).Set("path", target.Path)
		for _, key := range observation.Keys() {
			value, _ := observation.Get(key)
			record.Set(key, value)
		}
		record.Set("observedAt", c.Now()).Set("updatedAt", c.Now())
		saved, err = c.Store.Put(ctx, "factoryDefinitions", jsjson.MustStringify(record), revisionOf(current))
		return err
	})
	return saved, err
}

// revisionOf is a stored record's revision, 0 for none.
func revisionOf(record *jsjson.Object) int64 {
	if record == nil {
		return 0
	}
	revision, _ := record.Number("revision")
	return int64(revision)
}

// HeldDefinition is a definition whose hold for an improvement batch is judged: its file digest, the profile
// that would hold it (empty for none), the definition the default branch holds now and the text's own digest
// (nil when unknown).
type HeldDefinition struct {
	Digest        string
	ProfileID     *string
	BranchDigest  *string
	ContentDigest *string
}

// DefinitionProjects is the part of the projects feature the observation calls.
type DefinitionProjects interface {
	// Profile stores a validated profile candidate (a jsjson value) for the project at its revision expected,
	// as an administrator's revision is, and answers it as stored; alongside runs in the same transaction once
	// the candidate is stored, so what fails there stores nothing.
	Profile(ctx context.Context, actor *cstore.User, projectID string, candidate *jsjson.Object, expected int64,
		alongside func(ctx context.Context, profile json.RawMessage) error) (json.RawMessage, error)
	// DefinitionHold is why a profile holding the definition may not be selected outside an improvement
	// batch's bundle, or "" when it may; a failed provider read fails it.
	DefinitionHold(ctx context.Context, projectID string, definition HeldDefinition) (string, error)
	// BatchPullsToRead are the pull requests Milo records open of undecided improvement batches that change the
	// factory definition.
	BatchPullsToRead(ctx context.Context, projectID string) ([]string, error)
}

// PullRefresher is the delivery feature's read of a pull request from the provider, recording what it shows
// now, a merge included, as the control pass's read does.
type PullRefresher interface {
	Refresh(ctx context.Context, actor *cstore.User, projectID, pullID string) error
}

// ReadBefore is a factory loop record as read before the pass's source read (nil Record for none).
type ReadBefore struct {
	Record json.RawMessage
}

// LoopObserver is the factory loop feature's observation of the factory goal's definition, beside this one.
// readBefore, when given, is its record as read before shared's source read.
type LoopObserver interface {
	Observe(ctx context.Context, admin *cstore.User, projectID string, shared *SharedReads, readBefore *ReadBefore) (json.RawMessage, error)
}

// FactoryDefinitions observes each project's factory definition on its default branch and turns a new, valid
// one into a profile candidate under the administrator's authority. It never activates anything: activation
// stays an administrator's action on the exact candidate.
type FactoryDefinitions struct {
	ctx      *platform.Context
	projects DefinitionProjects
	delivery PullRefresher
	// FactoryLoop is the factory goal's definition, observed beside this one.
	FactoryLoop LoopObserver

	mu       sync.Mutex
	observed map[string]int64
}

// NewFactoryDefinitions makes the observation over the context, the projects feature, the delivery feature
// that reads batches' pull requests before a definition is judged held, and the factory loop's observation.
func NewFactoryDefinitions(c *platform.Context, projects DefinitionProjects, delivery PullRefresher, loop LoopObserver) *FactoryDefinitions {
	return &FactoryDefinitions{ctx: c, projects: projects, delivery: delivery, FactoryLoop: loop, observed: map[string]int64{}}
}

// ObserveAll observes every active project with a human administrator at most once a minute; failures stay
// on the project's record or retry, and a failure of one goal's observation leaves the other's record as it
// is. No project's observation starts at or after until (milliseconds; math.Inf(1) for no bound): the projects
// observed longest ago come first, so the ones a bounded pass leaves are the first the next pass observes.
func (d *FactoryDefinitions) ObserveAll(ctx context.Context, until float64) error {
	now := d.ctx.Now()
	raws, err := d.ctx.Store.List(ctx, "projects", nil)
	if err != nil {
		return err
	}
	projects := make([]*cstore.Project, 0, len(raws))
	for _, raw := range raws {
		project, err := decoded[cstore.Project]("projects", raw)
		if err != nil {
			return err
		}
		projects = append(projects, project)
	}
	d.mu.Lock()
	last := func(id string) int64 {
		if at, ok := d.observed[id]; ok {
			return at
		}
		return math.MinInt64
	}
	slices.SortStableFunc(projects, func(a, b *cstore.Project) int {
		switch x, y := last(a.ID), last(b.ID); {
		case x < y:
			return -1
		case x > y:
			return 1
		}
		return 0
	})
	d.mu.Unlock()
	for _, project := range projects {
		if float64(d.ctx.Now()) >= until {
			break
		}
		if project.Status != cstore.ProjectStatusActive {
			continue
		}
		d.mu.Lock()
		at, seen := d.observed[project.ID]
		if seen && at > now-observeMS {
			d.mu.Unlock()
			continue
		}
		d.observed[project.ID] = now
		d.mu.Unlock()
		admin, err := d.ctx.Administrator(ctx, project.ID)
		if err != nil {
			return err
		}
		if admin == nil {
			continue
		}
		// Each goal's definition is observed on its own, but both use the one source read and snapshot of the
		// commit they share. Each observation reads its record before the branch head, so the factory loop's
		// record is read before the product observation reads the head.
		shared := &SharedReads{}
		loopPrevious, err := d.ctx.Store.Get(ctx, "factoryDefinitions", FactoryLoopRecordID(project.ID))
		if err != nil {
			return err
		}
		// A provider failure leaves the last record; the next pass reads again.
		_, _ = d.Observe(ctx, admin, project.ID, shared)
		if d.FactoryLoop != nil {
			_, _ = d.FactoryLoop.Observe(ctx, admin, project.ID, shared, &ReadBefore{Record: loopPrevious})
		}
	}
	return nil
}

// observationParts are the optional fields one observation records.
type observationParts struct {
	problems   []string
	profileID  *string
	operations any // a JSON object, nil for null; keptOperations when unset
	set        bool
	ignored    []string
	adjusted   []cstore.FactoryAdjustment
}

func stringList(values []string) []any {
	items := make([]any, len(values))
	for i, value := range values {
		items[i] = value
	}
	return items
}

func orNull(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// operationsObject is a definition's operational settings as the record keeps them.
func operationsObject(operations cstore.FactoryOperations) *jsjson.Object {
	number := func(value *float64) any {
		if value == nil {
			return nil
		}
		return *value
	}
	byState := jsjson.NewObject()
	for _, entry := range operations.MaxConcurrentByState {
		byState.Set(entry.Key, entry.Value)
	}
	return jsjson.Obj("pollIntervalMs", number(operations.PollIntervalMS), "maxConcurrent", number(operations.MaxConcurrent),
		"maxConcurrentByState", byState, "stallMs", number(operations.StallMS), "turnTimeoutMs", number(operations.TurnTimeoutMS),
		"readTimeoutMs", number(operations.ReadTimeoutMS))
}

// Observe observes the product definition on the default branch now and answers its record as stored. A
// commit is read once per active profile: a candidate is built, or an equal one reused, only over the profile
// active now, so applying it never brings back what an earlier active profile held. A definition an
// improvement batch changed gets no candidate: it is recorded held and its digest kept among the record's
// heldDigests. Before judging that, it reads the pull requests Milo records open of undecided batches that
// change the definition, so a merge a person made since is recorded first; if one cannot be read the
// observation fails and records nothing. So it does when the provider cannot be read for whether a
// candidate's commit holds such a merge.
//
// The same commit under the same active profile is read again only when whether its definition is held
// changed since it was recorded, as when Milo saw the merge of a batch waiting on it only after recording a
// candidate; never while the active profile itself holds that definition, from which a hold withholds nothing.
//
// What it records, and the candidate it builds, are written only while the record is still the one the
// observation started from: an observation that lands after another one recorded meanwhile, by this process
// or another, writes nothing and fails with conflict, leaving that record, its operational settings and its
// candidate as they are (see SaveDefinitionRecord). shared may be nil.
func (d *FactoryDefinitions) Observe(ctx context.Context, admin *cstore.User, projectID string, shared *SharedReads) (json.RawMessage, error) {
	if shared == nil {
		shared = &SharedReads{}
	}
	id := FactoryDefinitionRecordID(projectID)
	// The record is read before the branch head: a newer head another observation records after this read then
	// changes the record's revision, so this observation's write is refused instead of replacing it.
	previousRaw, err := d.ctx.Store.Get(ctx, "factoryDefinitions", id)
	if err != nil {
		return nil, err
	}
	var previousObject *jsjson.Object
	var previous *cstore.FactoryDefinitionRecord
	if previousRaw != nil {
		if previousObject, err = storedObject(previousRaw); err != nil {
			return nil, err
		}
		if previous, err = decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", previousRaw); err != nil {
			return nil, err
		}
	}
	source, err := d.ctx.CurrentSource(ctx, admin.ID, projectID)
	if err != nil {
		return nil, err
	}
	shared.SetSource(source)
	project, err := d.ctx.Project(ctx, admin.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if previous != nil && previous.Commit == source.BranchSHA {
		if active, ok := previous.ActiveProfileID.Get(); ok && active == project.ProfileID {
			changed, err := d.holdChanged(ctx, projectID, previous)
			if err != nil {
				return nil, err
			}
			if !changed {
				return previousRaw, nil
			}
		}
	}
	snapshot, err := SharedSnapshot(ctx, d.ctx, project, source.BranchSHA, shared)
	if err != nil {
		return nil, err
	}
	var file *rt.RuntimeSnapshotFile
	for i := range snapshot.Files {
		if snapshot.Files[i].Path == domain.FactoryPath {
			file = &snapshot.Files[i]
			break
		}
	}
	// Operational settings follow the definition without adoption; an invalid definition keeps the last valid
	// ones.
	var kept any
	if previousObject != nil {
		if operations, ok := previousObject.Get("operations"); ok {
			if _, undefined := operations.(jsjson.Undefined); !undefined {
				kept = operations
			}
		}
	}
	// The text's own digest, once the file reads as text: the same whichever provider reads it.
	var textDigest *string
	heldDigests := []string{}
	if previous != nil {
		heldDigests = append(heldDigests, previous.HeldDigests...)
	}
	record := func(ctx context.Context, status cstore.FactoryDefinitionRecordStatus, digest *string, parts observationParts) (json.RawMessage, error) {
		problems, ignored, adjusted := parts.problems, parts.ignored, parts.adjusted
		if problems == nil {
			problems = []string{}
		}
		if ignored == nil {
			ignored = []string{}
		}
		adjustments := make([]any, len(adjusted))
		for i, item := range adjusted {
			adjustments[i] = jsjson.Obj("key", item.Key, "value", item.Value)
		}
		operations := kept
		if parts.set {
			operations = parts.operations
		}
		held := heldDigests
		if status == cstore.Held && digest != nil {
			held = []string{}
			for _, item := range append(append([]string{}, heldDigests...), *digest) {
				if !slices.Contains(held, item) {
					held = append(held, item)
				}
			}
		}
		observation := jsjson.Obj("commit", source.BranchSHA, "digest", orNull(digest), "status", string(status),
			"problems", stringList(problems), "profileId", orNull(parts.profileID), "operations", operations,
			"ignored", stringList(ignored), "adjusted", adjustments, "activeProfileId", project.ProfileID,
			"contentDigest", orNull(textDigest), "heldDigests", stringList(held))
		return SaveDefinitionRecord(ctx, d.ctx, DefinitionTarget{Project: project, Previous: previousObject, ID: id,
			Goal: cstore.Product, Path: domain.FactoryPath}, observation, nil)
	}
	if file == nil {
		return record(ctx, cstore.Absent, nil, observationParts{set: true})
	}
	digest := file.Digest
	text, readable := profiledomain.DefinitionText(*file)
	if !readable {
		return record(ctx, cstore.FactoryDefinitionRecordStatusInvalid, &digest, observationParts{problems: []string{profiledomain.UnreadableDefinition}})
	}
	contentDigest := profiledomain.ContentDigest(text)
	textDigest = &contentDigest
	parsed, problems := profiledomain.ParseFactoryDefinition(text, cstore.Product)
	if problems != nil {
		return record(ctx, cstore.FactoryDefinitionRecordStatusInvalid, &digest, observationParts{problems: problems})
	}
	read := func(parts observationParts) observationParts {
		parts.ignored, parts.adjusted = parsed.Ignored, parsed.Adjusted
		return parts
	}
	operations, _ := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	applied := func(parts observationParts) observationParts {
		parts = read(parts)
		parts.operations, parts.set = operationsObject(operations), true
		return parts
	}
	profiles, err := d.ctx.Store.List(ctx, "profiles", &projectID)
	if err != nil {
		return nil, err
	}
	activeRaw, err := d.ctx.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	active, err := decoded[cstore.Profile]("profiles", activeRaw)
	if err != nil {
		return nil, err
	}
	candidate, err := profiledomain.FactoryCandidate(*active, parsed.Definition, parsed.Body, cstore.FactorySource{
		Path: domain.FactoryPath, Commit: source.BranchSHA, Digest: file.Digest, ContentDigest: &contentDigest,
	})
	if err != nil {
		return nil, err
	}
	candidateObject, err := jsonObject(candidate)
	if err != nil {
		return nil, err
	}
	candidatePreview(candidateObject, parsed.Definition, active.Factory)
	normalized, problems, err := normalizedCandidate(candidateObject)
	if err != nil {
		return nil, err
	}
	if problems != nil {
		return record(ctx, cstore.FactoryDefinitionRecordStatusInvalid, &digest, read(observationParts{problems: problems}))
	}
	activeObject, err := storedObject(activeRaw)
	if err != nil {
		return nil, err
	}
	// Nothing needs adoption: the active profile holds this very definition, or only operational settings
	// changed and they need no candidate.
	if sameAdoptedContent(activeObject, normalized, parsed.Definition) {
		status := cstore.Applied
		if source, ok := active.Source.Get(); ok && source.Path == domain.FactoryPath && source.Digest == file.Digest {
			status = cstore.Unchanged
		}
		activeID := active.ID
		return record(ctx, status, &digest, applied(observationParts{profileID: &activeID}))
	}
	// No extension can be registered in this installation, so a candidate that would reference one is refused.
	if extensions, _ := normalized.Get("extensions"); len(asList(extensions)) > 0 {
		return record(ctx, cstore.FactoryDefinitionRecordStatusInvalid, &digest, read(observationParts{problems: []string{ExtensionsRefusedReason}}))
	}
	// An earlier candidate is reused only when it holds exactly what this definition yields over the active
	// profile, whatever profile it was first built over.
	var pending *string
	for _, raw := range profiles {
		object, err := storedObject(raw)
		if err != nil {
			return nil, err
		}
		profile, err := decoded[cstore.Profile]("profiles", raw)
		if err != nil {
			return nil, err
		}
		source, sourced := profile.Source.Get()
		if profile.ID != active.ID && sourced && source.Path == domain.FactoryPath && sameAdoptedContent(object, normalized, parsed.Definition) {
			pendingID := profile.ID
			pending = &pendingID
			break
		}
	}
	// A definition an improvement batch changed becomes no candidate of its own, over whichever profile: only
	// that batch's bundle activates it, after its comparison. The record names why instead. A person may have
	// merged such a batch since Milo last read its pull request, so it is read now and its merge recorded before
	// the definition the merge left is judged; a read that fails records nothing.
	if err := d.readBatchPulls(ctx, admin, projectID); err != nil {
		return nil, err
	}
	held, err := d.projects.DefinitionHold(ctx, projectID, HeldDefinition{Digest: digest, ProfileID: pending,
		BranchDigest: &digest, ContentDigest: textDigest})
	if err != nil {
		return nil, err
	}
	if held != "" {
		return record(ctx, cstore.Held, &digest, applied(observationParts{problems: []string{held}}))
	}
	if pending != nil {
		return record(ctx, cstore.Unchanged, &digest, applied(observationParts{profileID: pending}))
	}
	// A reviewed workflow bound to evidence the branch has moved past cannot be checked against it until an
	// administrator revises it; that lasts, so it is recorded with its reason instead of read again as a race.
	workflow, err := normalizedWorkflow(normalized)
	if err != nil {
		return nil, err
	}
	stale, err := StaleWorkflowReferences(ctx, d.ctx, project, workflow, source.BranchSHA)
	if err != nil {
		return nil, err
	}
	if stale {
		return record(ctx, cstore.FactoryDefinitionRecordStatusInvalid, &digest, read(observationParts{problems: []string{staleWorkflowProblem}}))
	}
	// The candidate and the record naming it are written in one transaction, under the record's condition.
	var proposed json.RawMessage
	_, err = d.projects.Profile(ctx, admin, projectID, candidateObject, int64(project.Revision), func(ctx context.Context, profile json.RawMessage) error {
		stored, err := decoded[cstore.Profile]("profiles", profile)
		if err != nil {
			return err
		}
		profileID := stored.ID
		proposed, err = record(ctx, cstore.FactoryDefinitionRecordStatusProposed, &digest, applied(observationParts{profileID: &profileID}))
		return err
	})
	if err == nil {
		return proposed, nil
	}
	// The same validations as an administrator's revision: secrets, extensions and workflow compatibility. A
	// race or a provider failure is not the definition's fault: nothing is recorded, and it is read again.
	var public *domain.Error
	if !errors.As(err, &public) || (public.Code != domain.InvalidInput && public.Code != domain.NotReady) {
		return nil, err
	}
	return record(ctx, cstore.FactoryDefinitionRecordStatusInvalid, &digest,
		read(observationParts{problems: []string{fmt.Sprintf("프로파일 검증을 통과하지 못했습니다 (%s).", public.Code)}}))
}

// readBatchPulls reads, from the provider, the pull requests Milo records open of undecided improvement
// batches that change the definition, recording what each shows now (a merge included) as the control pass's
// read does. A read that fails fails the observation, which then records nothing. Without the delivery
// feature nothing is read.
func (d *FactoryDefinitions) readBatchPulls(ctx context.Context, admin *cstore.User, projectID string) error {
	pulls, err := d.projects.BatchPullsToRead(ctx, projectID)
	if err != nil {
		return err
	}
	if d.delivery == nil {
		return nil
	}
	for _, pull := range pulls {
		if err := d.delivery.Refresh(ctx, admin, projectID, pull); err != nil {
			return err
		}
	}
	return nil
}

// holdChanged reports whether the definition previous recorded would now be held for an improvement batch, or
// no longer is: a candidate recorded before Milo saw the merged batch waiting on it, or before a batch's
// comparison took that definition up. Only what can need a candidate is judged again; an absent, invalid or
// applied definition, and one the active profile itself holds, stand as recorded: a hold withholds nothing
// from the active profile, so the same commit under it is not read again.
func (d *FactoryDefinitions) holdChanged(ctx context.Context, projectID string, previous *cstore.FactoryDefinitionRecord) (bool, error) {
	if previous.Digest == nil || *previous.Digest == "" {
		return false, nil
	}
	switch previous.Status {
	case cstore.FactoryDefinitionRecordStatusProposed, cstore.Unchanged, cstore.Held:
	default:
		return false, nil
	}
	if active, ok := previous.ActiveProfileID.Get(); previous.ProfileID != nil && ok && *previous.ProfileID == active {
		return false, nil
	}
	var content *string
	if value, ok := previous.ContentDigest.Get(); ok {
		content = &value
	}
	held, err := d.projects.DefinitionHold(ctx, projectID, HeldDefinition{Digest: *previous.Digest, ProfileID: previous.ProfileID,
		BranchDigest: previous.Digest, ContentDigest: content})
	if err != nil {
		return false, err
	}
	return (held != "") != (previous.Status == cstore.Held), nil
}

// normalizedCandidate is the candidate as a stored profile holds it (schema-normalized, with its validated
// workflow), or the problems that keep it from becoming one. They lie in the definition together with the
// active profile it applies to, so they are recorded like the definition's own errors instead of being read
// again and again.
func normalizedCandidate(candidate *jsjson.Object) (*jsjson.Object, []string, error) {
	parsed, issues := ParseCandidate(candidate)
	if issues != nil {
		if len(issues) > profiledomain.ProblemsMax {
			issues = issues[:profiledomain.ProblemsMax]
		}
		problems := make([]string, len(issues))
		for i, issue := range issues {
			path := issue.Path
			if path == "" {
				path = "(root)"
			}
			problems[i] = "프로파일 후보 " + path + ": " + issue.Message
		}
		return nil, problems, nil
	}
	workflow, err := ValidatedWorkflow(parsed)
	if err != nil {
		var public *domain.Error
		if errors.As(err, &public) {
			return nil, []string{fmt.Sprintf("활성 워크플로우가 이 정의의 검사와 맞지 않습니다 (%s).", public.Code)}, nil
		}
		return nil, nil, err
	}
	workflowObject, err := jsonValue(workflow)
	if err != nil {
		return nil, nil, err
	}
	return parsed.Clone().Set("workflow", workflowObject), nil, nil
}

// ValidatedWorkflow is the workflow a schema-normalized profile candidate (or profile) runs by: its explicit
// workflow validated against its stages, checks and limits, or the one its stages and checks generate.
func ValidatedWorkflow(profile *jsjson.Object) (rt.Workflow, error) {
	var fields struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits rt.Limits                 `json:"limits"`
	}
	if err := json.Unmarshal(jsjson.MustStringify(profile), &fields); err != nil {
		return rt.Workflow{}, err
	}
	input := domain.WorkflowProfile{Stages: fields.Stages, Checks: fields.Checks, Limits: fields.Limits}
	if workflow, ok := profile.Get("workflow"); ok {
		if _, undefined := workflow.(jsjson.Undefined); !undefined {
			input.Workflow = jsjson.MustStringify(workflow)
		}
	}
	return domain.ValidateWorkflow(input)
}

// normalizedWorkflow is a normalized candidate's workflow.
func normalizedWorkflow(normalized *jsjson.Object) (*rt.Workflow, error) {
	value, _ := normalized.Get("workflow")
	var workflow rt.Workflow
	if err := json.Unmarshal(jsjson.MustStringify(value), &workflow); err != nil {
		return nil, err
	}
	return &workflow, nil
}

// sameAdoptedContent reports whether a normalized candidate would change nothing that needs adoption compared
// with a stored profile (each a JSON object): the same checks, external CI, limits, stages, instructions and
// their template treatment, extensions, factory settings and workflow whatever their key order, and the
// definition names the profile's name or none.
func sameAdoptedContent(profile, candidate *jsjson.Object, definition rt.FactoryDefinition) bool {
	adopted := func(value *jsjson.Object) string {
		member := func(key string, fallback any) any {
			item, ok := value.Get(key)
			if _, undefined := item.(jsjson.Undefined); !ok || undefined || (item == nil && fallback != nil) {
				return fallback
			}
			return item
		}
		template, _ := value.Get("instructionsTemplate")
		return profiledomain.Canonical([]any{
			member("checks", jsjson.Undefined{}), member("requiredCi", jsjson.Undefined{}), member("limits", jsjson.Undefined{}),
			member("stages", jsjson.Undefined{}), member("harnessInstructions", jsjson.Undefined{}), template == true,
			member("extensions", jsjson.Undefined{}), member("factory", jsjson.NewObject()), member("workflow", nil),
		})
	}
	name, named := definition.Name.Get()
	profileName, _ := profile.String("name")
	return adopted(profile) == adopted(candidate) && (!named || name == profileName)
}

// asList is a JSON array's items, none for anything else.
func asList(value any) []any {
	items, _ := value.([]any)
	return items
}

// jsonValue is a Go value as a JSON value.
func jsonValue(value any) (any, error) {
	data, err := json.Marshal(value)
	if err != nil {
		return nil, err
	}
	return jsjson.ParseBytes(data)
}

// jsonObject is a Go value as a JSON object.
func jsonObject(value any) (*jsjson.Object, error) {
	parsed, err := jsonValue(value)
	if err != nil {
		return nil, err
	}
	object, ok := parsed.(*jsjson.Object)
	if !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

// candidatePreview writes a candidate's preview setting as the definition merges it over the active profile's,
// key by key: a key neither gives is absent, which the contract's preview type cannot hold, so the candidate's
// validation names the missing part of a preview left incomplete once merged.
func candidatePreview(candidate *jsjson.Object, definition rt.FactoryDefinition, inherited *cstore.ProfileFactory) {
	value, set := definition.Preview.Get()
	settings, ok := candidate.Object("factory")
	if !set || !ok {
		return
	}
	var from *cstore.ProfileFactoryPreview
	if inherited != nil {
		from = inherited.Preview
	}
	preview := jsjson.NewObject()
	list := func(key string, own schemaset.Nullable[[]string], base func() []string) {
		switch {
		case own.Null:
		case own.Present:
			preview.Set(key, stringList(own.Value))
		case from != nil:
			preview.Set(key, stringList(base()))
		}
	}
	number := func(key string, own schemaset.Nullable[int64], base func() *float64) {
		switch {
		case own.Null:
		case own.Present:
			preview.Set(key, float64(own.Value))
		case from != nil && base() != nil:
			preview.Set(key, *base())
		}
	}
	list("command", value.Command, func() []string { return from.Command })
	number("port", value.Port, func() *float64 { return &from.Port })
	list("routes", value.Routes, func() []string { return from.Routes })
	number("readySeconds", value.ReadySeconds, func() *float64 { return from.ReadySeconds })
	settings = settings.Clone()
	if preview.Len() == 0 {
		settings.Delete("preview")
	} else {
		settings.Set("preview", preview)
	}
	candidate.Set("factory", settings)
}
