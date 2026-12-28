package factoryloophandler

import (
	"context"
	"encoding/json"
	"errors"
	"sync"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Problems a factory loop definition is recorded invalid with.
const (
	secretShapedProblem  = "정의에 비밀처럼 보이는 값이 있습니다."
	projectSecretProblem = "정의에 프로젝트 비밀이 있습니다."
)

// ActiveFactoryLoopDefinition is the project's active factory loop definition, or nil when an administrator
// activated none.
func ActiveFactoryLoopDefinition(ctx context.Context, s platform.StateStore, project *cstore.Project) (*cstore.FactoryLoopDefinition, error) {
	id, ok := project.FactoryLoopDefinitionID.Get()
	if !ok || id == "" {
		return nil, nil
	}
	return required[cstore.FactoryLoopDefinition](ctx, s, "factoryLoopDefinitions", id)
}

// FactoryLoopDefinitions are the factory goal of a project's factory definition: they observe
// `.milo/factory/MILO.md` on the default branch under the same rules as `MILO.md` — Codex time limits apply at
// once, everything else becomes a candidate an administrator activates — and activate the exact candidate an
// administrator chooses.
type FactoryLoopDefinitions struct {
	ctx *platform.Context
}

var _ profilehandler.LoopObserver = (*FactoryLoopDefinitions)(nil)

// NewFactoryLoopDefinitions returns the factory loop definitions of the context.
func NewFactoryLoopDefinitions(c *platform.Context) *FactoryLoopDefinitions {
	return &FactoryLoopDefinitions{ctx: c}
}

// FactoryLoopRecordID is the record of a project's factory loop definition observation.
func FactoryLoopRecordID(projectID string) string {
	return profilehandler.FactoryLoopRecordID(projectID)
}

// nullable is a JSON value of a nullable member: absent is Undefined, null is nil.
func nullable[T any](value schemaset.Nullable[T], convert func(T) any) any {
	switch {
	case !value.Present:
		return jsjson.Undefined{}
	case value.Null:
		return nil
	}
	return convert(value.Value)
}

func isUndefined(value any) bool {
	_, undefined := value.(jsjson.Undefined)
	return undefined
}

// over is a definition's value over an inherited one, as core's overInherited: absent inherits, null clears
// (Undefined), anything else is the value.
func over(value, inherited any) any {
	if isUndefined(value) {
		return inherited
	}
	if value == nil {
		return jsjson.Undefined{}
	}
	return value
}

// section is a definition section over an inherited one: absent inherits, null clears (Undefined), a map merges
// key by key into an object of the merged keys that are set, Undefined when none is.
func section(value any, inherited any, merge func(from *jsjson.Object) *jsjson.Object) any {
	if isUndefined(value) {
		return inherited
	}
	if value == nil {
		return jsjson.Undefined{}
	}
	from, _ := inherited.(*jsjson.Object)
	merged := merge(from)
	result := jsjson.NewObject()
	for _, key := range merged.Keys() {
		if item, _ := merged.Get(key); !isUndefined(item) {
			result.Set(key, item)
		}
	}
	if result.Len() == 0 {
		return jsjson.Undefined{}
	}
	return result
}

func integer(value int64) any    { return float64(value) }
func plainText(value string) any { return value }

// recordObject is a record of strings or integers as a JSON object, in the record's order.
func recordObject[T any](record schemaset.Record[T], convert func(T) any) *jsjson.Object {
	object := jsjson.NewObject()
	for _, item := range record {
		object.Set(item.Key, convert(item.Value))
	}
	return object
}

// scheduleObject is a pattern schedule as the definition schema yields it.
func scheduleObject(schedule rt.PatternSchedule) any {
	object := jsjson.Obj("unit", string(schedule.Unit), "time", schedule.Time, "timezone", schedule.Timezone)
	if schedule.Weekday != nil {
		object.Set("weekday", float64(*schedule.Weekday))
	}
	if schedule.MonthDay != nil {
		object.Set("monthDay", float64(*schedule.MonthDay))
	}
	return object
}

func checksArray(checks []rt.Check) any {
	items := make([]any, len(checks))
	for i, check := range checks {
		item := jsjson.Obj("name", check.Name, "command", stringList(check.Command))
		if check.Kind != nil {
			item.Set("kind", string(*check.Kind))
		}
		if check.TimeoutMS != nil {
			item.Set("timeoutMs", float64(*check.TimeoutMS))
		}
		items[i] = item
	}
	return items
}

func stringList(values []string) []any {
	items := make([]any, len(values))
	for i, value := range values {
		items[i] = value
	}
	return items
}

// loopCandidate is the factory loop definition a definition file yields over the inherited settings (a stored
// definition, or the default settings), as the TypeScript server builds it, in its key order: a key the file
// leaves out keeps the inherited value as it is, a key written empty clears it (no schedule, the default limits,
// no added checks or setting), a section it writes merges key by key, and a file without a body keeps the
// inherited instructions. A definition without a name is named after the path and the short commit. source and
// parentID are left out when nil.
func loopCandidate(inherited *jsjson.Object, definition rt.FactoryDefinition, body string, source *jsjson.Object, parentID any) *jsjson.Object {
	from := func(key string) any { return member(inherited, key) }
	sub := func(object *jsjson.Object, key string) any {
		if object == nil {
			return jsjson.Undefined{}
		}
		return member(object, key)
	}
	agent := section(nullable(definition.Agent, func(v rt.FactoryDefinitionAgent) any { return v }), from("agent"),
		func(base *jsjson.Object) *jsjson.Object {
			value := definition.Agent.Value
			return jsjson.Obj("maxTurns", over(nullable(value.MaxTurns, integer), sub(base, "maxTurns")),
				"retryBackoffMaxMs", over(nullable(value.MaxRetryBackoffMS, integer), sub(base, "retryBackoffMaxMs")))
		})
	hooks := section(nullable(definition.Hooks, func(v rt.FactoryDefinitionHooks) any { return v }), from("hooks"),
		func(base *jsjson.Object) *jsjson.Object {
			value := definition.Hooks.Value
			return jsjson.Obj("afterCreate", over(nullable(value.AfterCreate, plainText), sub(base, "afterCreate")),
				"beforeRun", over(nullable(value.BeforeRun, plainText), sub(base, "beforeRun")),
				"afterRun", over(nullable(value.AfterRun, plainText), sub(base, "afterRun")),
				"beforeRemove", over(nullable(value.BeforeRemove, plainText), sub(base, "beforeRemove")),
				"timeoutMs", over(nullable(value.TimeoutMS, integer), sub(base, "timeoutMs")))
		})
	tools := over(nullable(definition.Tools, func(v rt.Record[string]) any { return recordObject(v, plainText) }), from("tools"))
	inheritedMetrics := from("metrics")
	if !jsjson.Truthy(inheritedMetrics) {
		inheritedMetrics = jsjson.Undefined{}
	}
	defaults := factoryloopdomain.DefaultMetrics
	orDefault := func(value, fallback any) any {
		if isUndefined(value) || value == nil {
			return fallback
		}
		return value
	}
	metrics := section(nullable(definition.Metrics, func(v rt.FactoryDefinitionMetrics) any { return v }), inheritedMetrics,
		func(base *jsjson.Object) *jsjson.Object {
			value := definition.Metrics.Value
			goal := nullable(value.Goal, func(v rt.FactoryDefinitionMetricsGoal) any { return string(v) })
			tension := nullable(value.Tension, func(v rt.FactoryDefinitionMetricsTension) any { return string(v) })
			return jsjson.Obj("goal", orDefault(over(goal, sub(base, "goal")), string(defaults.Goal)),
				"tension", orDefault(over(tension, sub(base, "tension")), string(defaults.Tension)),
				"windowDays", orDefault(over(nullable(value.WindowDays, integer), sub(base, "windowDays")), defaults.WindowDays))
		})
	name, named := definition.Name.Get()
	if !named {
		commit, _ := source.String("commit")
		name = factoryloopdomain.FactoryLoopPath + " " + js.PrefixUTF16(commit, 7)
	}
	inheritedSchedule := from("schedule")
	if inheritedSchedule == nil {
		inheritedSchedule = jsjson.Undefined{}
	}
	schedule := over(nullable(definition.Schedule, scheduleObject), inheritedSchedule)
	if isUndefined(schedule) {
		schedule = nil
	}
	limits := from("limits")
	if definition.Limits.Present {
		base, _ := limits.(*jsjson.Object)
		rounds := any(float64(domain.DefaultLimits.Rounds))
		activeMS := any(float64(domain.DefaultLimits.ActiveMS))
		// A token limit left out keeps the inherited one; written empty, it returns to the default, kept as none.
		var tokens any
		if !definition.Limits.Null {
			value := definition.Limits.Value
			if picked := over(nullable(value.Rounds, integer), sub(base, "rounds")); !isUndefined(picked) && picked != nil {
				rounds = picked
			}
			if !value.ActiveMinutes.Present {
				activeMS = sub(base, "activeMs")
			} else if minutes, ok := value.ActiveMinutes.Get(); ok {
				activeMS = float64(minutes * 60_000)
			}
			// The default written out is kept as none, so a definition filled with the defaults is an empty one.
			if picked := over(nullable(value.Tokens, integer), sub(base, "tokens")); !isUndefined(picked) && picked != nil &&
				picked != any(float64(domain.DefaultTokenLimit)) {
				tokens = picked
			}
		}
		limits = jsjson.Obj("rounds", rounds, "activeMs", activeMS)
		if tokens != nil {
			limits.(*jsjson.Object).Set("tokens", tokens)
		}
	}
	checks := from("checks")
	if definition.Checks.Present {
		checks = checksArray(definition.Checks.Value)
	}
	instructions := any(body)
	if body == "" {
		instructions = from("instructions")
	}
	candidate := jsjson.Obj("name", name, "schedule", schedule, "limits", limits, "checks", checks)
	for _, part := range []struct {
		key   string
		value any
	}{{"agent", agent}, {"hooks", hooks}, {"tools", tools}, {"metrics", metrics}} {
		if jsjson.Truthy(part.value) {
			candidate.Set(part.key, part.value)
		}
	}
	candidate.Set("instructions", instructions)
	if source != nil {
		candidate.Set("source", source)
	}
	if parentID != nil || source != nil {
		candidate.Set("parentId", parentID)
	}
	return candidate
}

var (
	defaultsOnce sync.Once
	defaults     *jsjson.Object
)

// defaultSettings are the settings the default definition yields over nothing, in the TypeScript key order:
// the factory loop's settings without an active definition.
func defaultSettings() *jsjson.Object {
	defaultsOnce.Do(func() {
		parsed, problems := profiledomain.ParseFactoryDefinition(factoryloopdomain.DefaultFactoryLoopDefinition, cstore.Factory)
		if problems != nil {
			panic("the default factory loop definition is invalid")
		}
		base := jsjson.Obj("schedule", nil,
			"limits", jsjson.Obj("activeMs", float64(domain.DefaultLimits.ActiveMS), "rounds", float64(domain.DefaultLimits.Rounds)),
			"checks", []any{}, "instructions", "")
		candidate := loopCandidate(base, parsed.Definition, parsed.Body, nil, nil)
		candidate.Delete("name")
		defaults = candidate
	})
	return defaults.Clone()
}

// loopSettings are the adopted settings of a candidate or definition (a JSON object).
func loopSettings(object *jsjson.Object) (factoryloopdomain.FactoryLoopSettings, error) {
	var settings factoryloopdomain.FactoryLoopSettings
	err := json.Unmarshal(jsjson.MustStringify(object), &settings)
	return settings, err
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

// loopObservation is what one observation records besides its commit, status and digest.
type loopObservation struct {
	problems   []string
	profileID  any // a string or nil
	operations any // a JSON object or nil; Undefined keeps the previous record's
	ignored    []string
	adjusted   []cstore.FactoryAdjustment
}

// Observe observes the factory loop definition on the default branch now and answers its record as stored. A
// commit is read once per active definition, and what it records is written only on the record it started
// from, as for `MILO.md` (see profilehandler.SaveDefinitionRecord). shared may be nil; readBefore, when given,
// is the record as read before shared's source read, when another observation of the pass read the source.
func (d *FactoryLoopDefinitions) Observe(ctx context.Context, admin *cstore.User, projectID string, shared *profilehandler.SharedReads,
	readBefore *profilehandler.ReadBefore) (json.RawMessage, error) {
	c := d.ctx
	if shared == nil {
		shared = &profilehandler.SharedReads{}
	}
	id := FactoryLoopRecordID(projectID)
	// The record is read before the branch head, as the product goal's observation does: a source another
	// observation of this pass read stands only for a record read before it.
	reuse := readBefore != nil && shared.Source() != nil
	var previousRaw json.RawMessage
	var err error
	if reuse {
		previousRaw = readBefore.Record
	} else if previousRaw, err = c.Store.Get(ctx, "factoryDefinitions", id); err != nil {
		return nil, err
	}
	var previous *jsjson.Object
	if previousRaw != nil {
		if previous, err = record(previousRaw); err != nil {
			return nil, err
		}
	}
	source := shared.Source()
	if !reuse {
		if source, err = c.CurrentSource(ctx, admin.ID, projectID); err != nil {
			return nil, err
		}
	}
	project, err := c.Project(ctx, admin.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	var activeID any
	if value, ok := project.FactoryLoopDefinitionID.Get(); ok {
		activeID = value
	}
	if previous != nil && member(previous, "commit") == source.BranchSHA && member(previous, "activeProfileId") == activeID {
		return previousRaw, nil
	}
	snapshot, err := profilehandler.SharedSnapshot(ctx, c, project, source.BranchSHA, shared)
	if err != nil {
		return nil, err
	}
	var file *rt.RuntimeSnapshotFile
	for i := range snapshot.Files {
		if snapshot.Files[i].Path == factoryloopdomain.FactoryLoopPath {
			file = &snapshot.Files[i]
			break
		}
	}
	save := func(status cstore.FactoryDefinitionRecordStatus, digest any, extra loopObservation, alongside func(ctx context.Context) error) (json.RawMessage, error) {
		operations := extra.operations
		if isUndefined(operations) {
			operations = nil
			if previous != nil {
				if kept := member(previous, "operations"); !isUndefined(kept) {
					operations = kept
				}
			}
		}
		problems, ignored := extra.problems, extra.ignored
		if problems == nil {
			problems = []string{}
		}
		if ignored == nil {
			ignored = []string{}
		}
		adjusted := make([]any, len(extra.adjusted))
		for i, item := range extra.adjusted {
			adjusted[i] = jsjson.Obj("key", item.Key, "value", item.Value)
		}
		observation := jsjson.Obj("commit", source.BranchSHA, "digest", digest, "status", string(status),
			"problems", stringList(problems), "profileId", extra.profileID, "operations", operations,
			"ignored", stringList(ignored), "adjusted", adjusted, "activeProfileId", activeID)
		return profilehandler.SaveDefinitionRecord(ctx, c, profilehandler.DefinitionTarget{Project: project, Previous: previous,
			ID: id, Goal: cstore.Factory, Path: factoryloopdomain.FactoryLoopPath}, observation, alongside)
	}
	if file == nil {
		return save(cstore.Absent, nil, loopObservation{operations: nil}, nil)
	}
	keep := jsjson.Undefined{}
	text, readable := profiledomain.DefinitionText(*file)
	if !readable {
		return save(cstore.FactoryDefinitionRecordStatusInvalid, file.Digest,
			loopObservation{problems: []string{profiledomain.UnreadableDefinition}, operations: keep}, nil)
	}
	parsed, problems := profiledomain.ParseFactoryDefinition(text, cstore.Factory)
	if problems != nil {
		return save(cstore.FactoryDefinitionRecordStatusInvalid, file.Digest, loopObservation{problems: problems, operations: keep}, nil)
	}
	read := func(extra loopObservation) loopObservation {
		extra.ignored, extra.adjusted = parsed.Ignored, parsed.Adjusted
		return extra
	}
	parts, _ := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	applied := func(profileID string) loopObservation {
		return read(loopObservation{operations: operationsObject(parts), profileID: profileID})
	}
	active, err := ActiveFactoryLoopDefinition(ctx, c.Store, project)
	if err != nil {
		return nil, err
	}
	inherited := defaultSettings()
	var parentID any
	if active != nil {
		raw, err := c.Store.Require(ctx, "factoryLoopDefinitions", active.ID)
		if err != nil {
			return nil, err
		}
		if inherited, err = record(raw); err != nil {
			return nil, err
		}
		parentID = active.ID
	}
	candidate := loopCandidate(inherited, parsed.Definition, parsed.Body,
		jsjson.Obj("path", factoryloopdomain.FactoryLoopPath, "commit", source.BranchSHA, "digest", file.Digest), parentID)
	if profiledomain.SecretShaped(string(jsjson.MustStringify(candidate))) {
		return save(cstore.FactoryDefinitionRecordStatusInvalid, file.Digest, read(loopObservation{problems: []string{secretShapedProblem}, operations: keep}), nil)
	}
	if err := platform.AssertNoProjectSecret(ctx, c.Store, projectID, candidate); err != nil {
		var public *domain.Error
		if !errors.As(err, &public) {
			return nil, err
		}
		return save(cstore.FactoryDefinitionRecordStatusInvalid, file.Digest, read(loopObservation{problems: []string{projectSecretProblem}, operations: keep}), nil)
	}
	settings, err := loopSettings(candidate)
	if err != nil {
		return nil, err
	}
	if active != nil && factoryloopdomain.SameSettings(factoryloopdomain.FactoryLoopSettingsOf(active), settings) {
		status := cstore.Applied
		if active.Source.Digest == file.Digest {
			status = cstore.Unchanged
		}
		return save(status, file.Digest, applied(active.ID), nil)
	}
	definitions, err := listed[cstore.FactoryLoopDefinition](ctx, c.Store, "factoryLoopDefinitions", &projectID)
	if err != nil {
		return nil, err
	}
	for _, item := range definitions {
		if (active == nil || item.ID != active.ID) && factoryloopdomain.SameSettings(factoryloopdomain.FactoryLoopSettingsOf(item), settings) {
			return save(cstore.Unchanged, file.Digest, applied(item.ID), nil)
		}
	}
	definitionID := platform.Hash(jsjson.Obj("factoryLoopDefinition", projectID, "digest", file.Digest, "parent", parentID))[:36]
	return save(cstore.FactoryDefinitionRecordStatusProposed, file.Digest, applied(definitionID), func(ctx context.Context) error {
		existing, err := c.Store.Get(ctx, "factoryLoopDefinitions", definitionID)
		if err != nil {
			return err
		}
		if existing == nil {
			entity, err := c.Entity(projectID, definitionID)
			if err != nil {
				return err
			}
			object := entity.Object()
			for _, key := range candidate.Keys() {
				value, _ := candidate.Get(key)
				object.Set(key, value)
			}
			if _, err := c.Store.Put(ctx, "factoryLoopDefinitions", jsjson.MustStringify(object), 0); err != nil {
				return err
			}
		}
		return c.Store.Audit(ctx, projectID, admin.ID, "factory_loop_definition.proposed", definitionID, c.Now())
	})
}

// Activate is an administrator's activation of the exact factory loop definition definitionID for new work at
// the project revision expected: its schedule applies from now, and the next pattern review and improvement
// request run under it. Work already started keeps what it fixed. Only an administrator activates; another
// member's request is refused and changes nothing. It answers the project as stored.
func (d *FactoryLoopDefinitions) Activate(ctx context.Context, actor *cstore.User, projectID, definitionID string, expected int64) (json.RawMessage, error) {
	c := d.ctx
	var saved json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "factory_loop_definition.activated", definitionID, func(ctx context.Context) error {
		project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
		if err != nil {
			return err
		}
		if int64(project.Revision) != expected {
			return domain.NewError(domain.Conflict)
		}
		definition, err := required[cstore.FactoryLoopDefinition](ctx, c.Store, "factoryLoopDefinitions", definitionID)
		if err != nil {
			return err
		}
		if definition.ProjectID != projectID {
			return domain.NewError(domain.NotFound)
		}
		raw, err := c.Store.Require(ctx, "projects", projectID)
		if err != nil {
			return err
		}
		object, err := record(raw)
		if err != nil {
			return err
		}
		object = object.Clone().Set("factoryLoopDefinitionId", definition.ID).Set("factoryLoopActivatedAt", c.Now()).
			Set("updatedAt", c.Now())
		saved, err = c.Store.Put(ctx, "projects", jsjson.MustStringify(object), expected)
		return err
	})
	return saved, err
}
