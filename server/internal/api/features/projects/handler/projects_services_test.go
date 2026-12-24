package projectshandler

import (
	"encoding/json"
	"math"
	"slices"
	"testing"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// withDecisionBasis gives a replayed call's context the requests feature's decision basis rule.
func withDecisionBasis(dependencies *platform.Dependencies) {
	dependencies.DecisionBasis = requestshandler.RelevantDecisionBasis
}

// servicesFixture is testdata/typescript-projects-services.json.gz: the calls the TypeScript tests made on the
// Projects service and the project's operational settings the recorded TypeScript behavior.
func servicesFixture(t *testing.T) *replaytest.Fixture {
	return replaytest.Load(t, "testdata/typescript-projects-services.json.gz")
}

// projectsOf is the projects service of a replayed call's context, with the real approval rules.
func projectsOf(w *replaytest.World) *Projects {
	return NewProjects(w.Ctx, NewApprovals(w.Ctx, requestshandler.DecisionScope{Ctx: w.Ctx}))
}

func rawValue(t *testing.T, raw json.RawMessage, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return replaytest.Value(t, raw), nil
}

func jsonOf(t *testing.T, value any) any {
	data, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return replaytest.Value(t, data)
}

// callProjects makes one recorded call on the Go service.
func callProjects(t *testing.T, c replaytest.Case, w *replaytest.World) (any, error) {
	ctx := t.Context()
	args := replaytest.Object(t, c.Args)
	str := func(key string) string { s, _ := args.String(key); return s }
	get := func(key string) any { value, _ := args.Get(key); return value }
	actor := func() *cstore.User { return replaytest.Actor(t, get("actor")) }
	projects := projectsOf(w)
	switch c.Call {
	case "list":
		raws, err := projects.List(ctx, actor())
		if err != nil {
			return nil, err
		}
		return replaytest.Raw(t, raws...), nil
	case "create":
		raw, err := projects.Create(ctx, actor(), get("raw"))
		return rawValue(t, raw, err)
	case "change":
		raw, err := projects.Change(ctx, actor(), str("projectId"), get("raw"))
		return rawValue(t, raw, err)
	case "reconnect":
		raw, err := projects.Reconnect(ctx, actor(), str("projectId"), get("raw"))
		return rawValue(t, raw, err)
	case "feedback":
		input := get("input").(*jsjson.Object)
		field := func(key string) string { s, _ := input.String(key); return s }
		raw, err := projects.Feedback(ctx, actor(), str("projectId"), FeedbackInput{TargetType: field("targetType"),
			TargetID: field("targetId"), Body: field("body")})
		return rawValue(t, raw, err)
	case "agentEnabled":
		raw, err := projects.AgentEnabled(ctx, actor(), str("userId"), get("raw"))
		return rawValue(t, raw, err)
	case "member":
		var role *cstore.RoleEnum
		if value, ok := args.String("role"); ok {
			r := cstore.RoleEnum(value)
			role = &r
		}
		var expert *bool
		if value, ok := get("domainExpert").(bool); ok {
			expert = &value
		}
		return nil, projects.Member(ctx, actor(), str("projectId"), str("userId"), role, expert)
	case "reviewer":
		input := get("input").(*jsjson.Object)
		var identity *string
		if value, ok := input.String("identity"); ok {
			identity = &value
		}
		emails := []string{}
		for _, item := range jsonList(input, "commitEmails") {
			emails = append(emails, item.(string))
		}
		raw, err := projects.Reviewer(ctx, actor(), str("projectId"), str("userId"), ReviewerInput{Identity: identity, CommitEmails: emails})
		return rawValue(t, raw, err)
	case "revise", "profile":
		expected, _ := args.Number("expected")
		input := get("input").(*jsjson.Object)
		var raw json.RawMessage
		var err error
		if c.Call == "revise" {
			raw, err = projects.Revise(ctx, actor(), str("projectId"), input, int64(expected))
		} else {
			raw, err = projects.Profile(ctx, actor(), str("projectId"), input, int64(expected), nil)
		}
		return rawValue(t, raw, err)
	case "activateProfile":
		expected, _ := args.Number("expected")
		raw, err := projects.ActivateProfile(ctx, actor(), str("projectId"), str("profileId"), int64(expected))
		return rawValue(t, raw, err)
	case "definitionHold":
		definition := get("definition").(*jsjson.Object)
		optional := func(key string) *string {
			if value, ok := definition.String(key); ok {
				return &value
			}
			return nil
		}
		digest, _ := definition.String("digest")
		held, err := projects.DefinitionHold(ctx, str("projectId"), profilehandler.HeldDefinition{Digest: digest,
			ProfileID: optional("profileId"), BranchDigest: optional("branchDigest"), ContentDigest: optional("contentDigest")})
		if err != nil || held == "" {
			return nil, err
		}
		return held, nil
	case "batchPullsToRead":
		ids, err := projects.BatchPullsToRead(ctx, str("projectId"))
		if err != nil {
			return nil, err
		}
		var want []string
		for _, pull := range replaytest.Value(t, c.Result).([]any) {
			id, _ := pull.(*jsjson.Object).String("id")
			want = append(want, id)
		}
		if !slices.Equal(ids, want) {
			t.Errorf("pulls %q, want %q", ids, want)
		}
		return replaytest.Unanswered{}, nil
	case "projectOperations", "factoryLoopOperations":
		read := ProjectOperations
		if c.Call == "factoryLoopOperations" {
			read = FactoryLoopOperations
		}
		operations, err := read(ctx, w.Ctx, str("projectId"))
		if err != nil {
			return nil, err
		}
		// The polling interval's bounds and default rose to 60 s - 10 min, 60 s by default, after the TypeScript
		// answers were recorded (docs/adr/projects/profile/0001-profile.md), and an interval applied under the old ones
		// is read within the new ones: the recorded interval is expected as the new bounds read it.
		want := replaytest.Value(t, c.Result).(*jsjson.Object).Clone()
		if interval, ok := want.Number("pollIntervalMs"); ok {
			want.Set("pollIntervalMs", math.Max(float64(factory.FactoryPollMS.Min), math.Min(interval, float64(factory.FactoryPollMS.Max))))
		}
		if got, wanted := jsjson.MustStringify(jsonOf(t, operations)), jsjson.MustStringify(want); string(got) != string(wanted) {
			t.Errorf("answer:\n got %s\nwant %s", got, wanted)
		}
		return replaytest.Unanswered{}, nil
	}
	t.Fatalf("unknown call %s", c.Call)
	return nil, nil
}

func jsonList(object *jsjson.Object, key string) []any {
	value, _ := object.Get(key)
	items, _ := value.([]any)
	return items
}

// Every call the TypeScript tests made on the Projects service and the operational settings (as
// testdata/typescript-projects-services.json.gz records them) answers, writes and audits on the Go service exactly
// what it did on the TypeScript one, failures included, with the source provider answering as it did.
func TestProjectsServicesAsTypeScript(t *testing.T) {
	replaytest.Replay(t, servicesFixture(t), nil, callProjects, withDecisionBasis)
}
