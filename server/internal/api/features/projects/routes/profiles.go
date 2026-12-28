package projectsroutes

import (
	"strings"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The schemas below are core's (packages/core/src/schemas.ts and workflow.ts) as the profile route reads a
// revision with them; no Go domain package holds them as input rules.

// maxTextLength is core's MAX_TEXT_LENGTH.
const maxTextLength = 100_000

// requestStatementPath is the fixed path evidence cites for the request statement.
const requestStatementPath = "milo://request"

// refine is rule.refine(check): a value the rule takes must also pass check.
func refine(rule routes.Rule, check func(any) bool) routes.Rule {
	return func(value any, present bool) (any, bool, bool) {
		out, keep, ok := rule(value, present)
		if !ok || !check(out) {
			return nil, false, false
		}
		return out, keep, true
	}
}

// union is z.union(rules): the first rule that takes the value.
func union(rules ...routes.Rule) routes.Rule {
	return func(value any, present bool) (any, bool, bool) {
		for _, rule := range rules {
			if out, keep, ok := rule(value, present); ok {
				return out, keep, true
			}
		}
		return nil, false, false
	}
}

func text() routes.Rule { return routes.String(1, maxTextLength) }

func notBlank(rule routes.Rule) routes.Rule {
	return refine(rule, func(value any) bool { return jsjson.Trim(value.(string)) != "" })
}

func id() routes.Rule { return routes.String(1, 200) }

func ids(minimum int) routes.Rule { return routes.Array(id(), minimum, -1) }

// path is core's relative repository path: not absolute, no backslash, no empty, "." or ".." segment, and no
// control character.
func path() routes.Rule {
	return refine(routes.String(1, 2000), func(value any) bool {
		text := value.(string)
		if strings.HasPrefix(text, "/") || strings.Contains(text, "\\") {
			return false
		}
		for _, part := range strings.Split(text, "/") {
			if part == "" || part == "." || part == ".." {
				return false
			}
		}
		for _, unit := range jsjson.ToUTF16(text) {
			if unit < 32 {
				return false
			}
		}
		return true
	})
}

func evidence() routes.Rule {
	return routes.Object(
		routes.Field("path", union(path(), routes.Literal(requestStatementPath))),
		routes.Field("digest", text()),
		routes.Field("quote", routes.String(-1, 4000)))
}

// check is core's registered development check.
func check() routes.Rule {
	return routes.Object(
		routes.Field("name", routes.String(1, 200)),
		routes.Field("command", routes.Array(routes.String(-1, 4000), 1, 100)),
		routes.Field("kind", routes.Optional(routes.Enum(domain.CheckKindNames()...))),
		routes.Field("timeoutMs", routes.Optional(checkTimeout())))
}

// checkTimeout is a registered check's own time limit in milliseconds, within domain.CheckTimeoutMS.
func checkTimeout() routes.Rule {
	positive := routes.PositiveInt()
	return func(value any, present bool) (any, bool, bool) {
		parsed, set, ok := positive(value, present)
		if number, _ := parsed.(float64); ok && !domain.CheckTimeoutMS.Within(int64(number)) {
			return nil, false, false
		}
		return parsed, set, ok
	}
}

// limits is core's execution limits: positive safe integers, and optionally the tokens, at most
// domain.MaxTokenLimit.
func limits() routes.Rule {
	positive := routes.PositiveInt()
	tokens := func(value any, present bool) (any, bool, bool) {
		parsed, set, ok := positive(value, present)
		if number, _ := parsed.(float64); ok && number > domain.MaxTokenLimit {
			return nil, false, false
		}
		return parsed, set, ok
	}
	return routes.Object(routes.Field("activeMs", routes.PositiveInt()), routes.Field("rounds", routes.PositiveInt()),
		routes.Field("tokens", routes.Optional(tokens)))
}

var workflowStages = []string{"baseline", "ontology", "analysis", "decision", "change", "review"}

var preconditions = []string{"current_authority", "fixed_basis", "current_merge_policy", "cumulative_budget",
	"adopted_baseline", "ontology_enabled", "analyzed_request", "approval_on_new_contract", "registered_development_checks"}

var stopRules = []string{"authority_lost", "project_inactive", "cancelled", "basis_changed", "budget_exhausted",
	"termination_unknown", "outcome_unknown", "approval_missing", "check_failed", "scope_changed"}

func revisionReference(extra ...routes.FieldRule) routes.Rule {
	return routes.Object(append([]routes.FieldRule{routes.Field("id", id()), routes.Field("revision", routes.PositiveInt())},
		extra...)...)
}

// workflow is core's workflow definition schema.
func workflow() routes.Rule {
	stage := routes.Enum(workflowStages...)
	step := routes.Object(
		routes.Field("id", id()),
		routes.Field("stage", stage),
		routes.Field("purpose", notBlank(text())),
		routes.Field("responsibility", notBlank(text())),
		routes.Field("inputs", ids(1)),
		routes.Field("outputs", ids(1)),
		routes.Field("preconditions", routes.Array(routes.Enum(preconditions...), -1, -1)),
		routes.Field("requiredChecks", routes.Array(check(), -1, -1)),
		routes.Field("stopRules", routes.Array(routes.Enum(stopRules...), -1, -1)),
		routes.Field("contextIds", ids(-1)),
		routes.Field("ruleIds", ids(-1)),
		routes.Field("adrPaths", routes.Array(path(), -1, -1)),
		routes.Field("decisionIds", ids(-1)))
	return routes.Object(
		routes.Field("entries", routes.Array(routes.Object(routes.Field("stage", stage), routes.Field("stepId", id())), -1, -1)),
		routes.Field("steps", routes.Array(step, -1, -1)),
		routes.Field("handoffs", routes.Array(routes.Object(routes.Field("from", id()), routes.Field("to", id()),
			routes.Field("artifacts", ids(1))), -1, -1)),
		routes.Field("references", routes.Optional(routes.Object(
			routes.Field("baseline", revisionReference(routes.Field("sourceSha", id()))),
			routes.Field("ontology", routes.Optional(revisionReference())),
			routes.Field("contextIds", ids(-1)),
			routes.Field("ruleIds", ids(-1)),
			routes.Field("adrs", routes.Array(evidence(), -1, -1)),
			routes.Field("decisions", routes.Array(revisionReference(routes.Field("digest", text())), -1, -1))))))
}

// profileFields are the profile route's revision schema.
func profileFields() []routes.FieldRule {
	return []routes.FieldRule{
		routes.Field("revision", routes.PositiveInt()),
		routes.Field("name", routes.String(1, 200)),
		routes.Field("checks", routes.Array(check(), -1, -1)),
		routes.Field("requiredCi", routes.Array(routes.String(1, -1), -1, -1)),
		routes.Field("limits", limits()),
		routes.Field("stages", routes.Array(routes.Enum("baseline", "ontology", "analysis", "decision", "change"), -1, -1)),
		routes.Field("harnessInstructions", routes.String(-1, 100000)),
		routes.Field("extensions", routes.Array(routes.AnyString(), -1, -1)),
		routes.Field("parentId", routes.Nullable(routes.AnyString())),
		routes.Field("workflow", routes.Optional(workflow())),
	}
}

func registerProfiles(h *routes.HTTP) {
	s := h.Services
	h.Handle("POST", "/api/projects/:projectId/profiles", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID := r.Param("projectId")
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body, profileFields()...)
		if err != nil {
			return nil, err
		}
		expected, _ := input.Number("revision")
		profile := input.Clone()
		profile.Delete("revision")
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		saved, err := s.Projects.Revise(r.Context(), actor, projectID, profile, int64(expected))
		if err != nil {
			return nil, err
		}
		return routes.Raw(saved), nil
	})
	h.Handle("POST", "/api/projects/:projectId/profiles/:id/activate", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		params := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		revision, err := routes.Revision(r)
		if err != nil {
			return nil, err
		}
		activated, err := s.Projects.ActivateProfile(r.Context(), actor, params.ProjectID, params.ID, revision)
		if err != nil {
			return nil, err
		}
		return routes.Raw(activated), nil
	})
}
