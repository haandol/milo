package profilehandler

import (
	"regexp"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// CandidateIssue is one problem the profile candidate schema finds: the path joined with "." ("" for the
// root) and zod's message.
type CandidateIssue struct {
	Path    string
	Message string
}

// ParseCandidate validates a profile candidate (a jsjson value: nil, bool, float64, string, []any,
// *jsjson.Object) as the TypeScript server's profileCandidateSchema.safeParse does: the output (the schema's
// keys in its order, state names and labels trimmed) when it passes, or the issues in zod's order and English
// wording. Every candidate passes it wherever it is made: an administrator's revision, a repository definition,
// a review or improvement bundle.
func ParseCandidate(candidate any) (*jsjson.Object, []CandidateIssue) {
	p := &zPayload{value: candidate}
	candidateSchema.run(p)
	if len(p.issues) > 0 {
		issues := make([]CandidateIssue, len(p.issues))
		for i, issue := range p.issues {
			issues[i] = CandidateIssue{Path: strings.Join(issue.path, "."), Message: issue.message}
		}
		return nil, issues
	}
	return p.value.(*jsjson.Object), nil
}

var (
	candCommitPattern   = regexp.MustCompile(`^[a-f0-9]{40}(?:[a-f0-9]{24})?$`)
	candSha256Pattern   = regexp.MustCompile(`^[a-f0-9]{64}$`)
	candRoutePattern    = regexp.MustCompile(`^/[A-Za-z0-9._~!$&'()*+,;=:@%/?#-]*$`)
	candVersionPattern  = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9.+-]*$`)
	candDigitPattern    = regexp.MustCompile(`[0-9]`)
	candToolNamePattern = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]{0,63}$`)
	candUIRolePattern   = regexp.MustCompile(`^[a-z]{1,40}$`)
	candUITestIDPattern = regexp.MustCompile(`^[A-Za-z0-9_.:-]{1,100}$`)
	candFixturePattern  = regexp.MustCompile(`^[^\x00-\x1f\x7f]+$`)
	candidateSchema     = candBuildCandidateSchema()
)

// The bounds core's schemas give the values a candidate holds.
const (
	candRequestStatement = "milo://request"
	candMaxTextLength    = 100_000
	candHookMax          = 20_000
	candListMax          = 50
)

func candIdSchema() *zSchema   { return zString().with(zMin(1), zMax(200)) }
func candTextSchema() *zSchema { return zString().with(zMin(1), zMax(candMaxTextLength)) }

func candNotBlank(v any) bool { s, _ := v.(string); return jsjson.Trim(s) != "" }

// candPathSchema is a relative repository path: not absolute, no backslash, no empty, `.` or `..` segment, and no
// control character.
func candPathSchema() *zSchema {
	relative := func(v any) bool {
		s, _ := v.(string)
		if strings.HasPrefix(s, "/") || strings.Contains(s, `\`) {
			return false
		}
		for _, part := range strings.Split(s, "/") {
			if part == ".." || part == "." || part == "" {
				return false
			}
		}
		for _, r := range s {
			if r < 32 {
				return false
			}
		}
		return true
	}
	return zString().with(zMin(1), zMax(2000), zRefine(relative, "Relative repository path required"))
}

func candIntSchema(checks ...zCheck) *zSchema {
	return zNumber().with(append([]zCheck{zInt()}, checks...)...)
}

func candWithin(b domain.Bounds) *zSchema {
	return candIntSchema(zGte(float64(b.Min)), zLte(float64(b.Max)))
}

func candCheckSchema() *zSchema {
	return zObject(
		zField{"name", zString().with(zMin(1), zMax(200))},
		zField{"command", zArray(zString().with(zMax(4000))).with(zMin(1), zMax(100))},
		zField{"kind", zOptional(zEnum(domain.CheckKindNames()...))},
		zField{"timeoutMs", zOptional(candWithin(domain.CheckTimeoutMS))},
	)
}

func candLimitsSchema() *zSchema {
	return zObject(
		zField{"activeMs", candIntSchema(zPositive())},
		zField{"rounds", candIntSchema(zPositive())},
		zField{"tokens", zOptional(candWithin(domain.Bounds{Min: 1, Max: domain.MaxTokenLimit}))},
	)
}

func candIds() *zSchema { return zArray(candIdSchema()) }

func candWorkflowSchema() *zSchema {
	stage := func() *zSchema { return zEnum("baseline", "ontology", "analysis", "decision", "change", "review") }
	precondition := zEnum("current_authority", "fixed_basis", "current_merge_policy", "cumulative_budget",
		"adopted_baseline", "ontology_enabled", "analyzed_request", "approval_on_new_contract",
		"registered_development_checks")
	stopRule := zEnum("authority_lost", "project_inactive", "cancelled", "basis_changed", "budget_exhausted",
		"termination_unknown", "outcome_unknown", "approval_missing", "check_failed", "scope_changed")
	revision := func(extra ...zField) *zSchema {
		return zObject(append([]zField{{"id", candIdSchema()}, {"revision", candIntSchema(zPositive())}}, extra...)...)
	}
	evidence := zObject(
		zField{"path", zUnion(candPathSchema(), zLiteral(candRequestStatement))},
		zField{"digest", candTextSchema()},
		zField{"quote", zString().with(zMax(4000))},
	)
	return zObject(
		zField{"entries", zArray(zObject(zField{"stage", stage()}, zField{"stepId", candIdSchema()}))},
		zField{"steps", zArray(zObject(
			zField{"id", candIdSchema()},
			zField{"stage", stage()},
			zField{"purpose", candTextSchema().with(zRefine(candNotBlank, ""))},
			zField{"responsibility", candTextSchema().with(zRefine(candNotBlank, ""))},
			zField{"inputs", candIds().with(zMin(1))},
			zField{"outputs", candIds().with(zMin(1))},
			zField{"preconditions", zArray(precondition)},
			zField{"requiredChecks", zArray(candCheckSchema())},
			zField{"stopRules", zArray(stopRule)},
			zField{"contextIds", candIds()},
			zField{"ruleIds", candIds()},
			zField{"adrPaths", zArray(candPathSchema())},
			zField{"decisionIds", candIds()},
		))},
		zField{"handoffs", zArray(zObject(
			zField{"from", candIdSchema()}, zField{"to", candIdSchema()}, zField{"artifacts", candIds().with(zMin(1))},
		))},
		zField{"references", zOptional(zObject(
			zField{"baseline", revision(zField{"sourceSha", candIdSchema()})},
			zField{"ontology", zOptional(revision())},
			zField{"contextIds", candIds()},
			zField{"ruleIds", candIds()},
			zField{"adrs", zArray(evidence)},
			zField{"decisions", zArray(revision(zField{"digest", candTextSchema()}))},
		))},
	)
}

// CandidateUITestWithoutPreview is why a profile candidate's UI test is refused when the candidate has no
// preview: the UI test drives the app the preview starts.
const CandidateUITestWithoutPreview = "a UI test needs the preview that starts its app"

func candRouteSchema() *zSchema {
	return zString().with(zMax(500), zPattern(candRoutePattern, "", "a route is an absolute path such as /orders"))
}

func candCommandSchema() *zSchema {
	return zArray(zString().with(zMin(1), zMax(4000))).with(zMin(1), zMax(100))
}

// candUITarget is the element a UI step or the declared login operates or checks.
func candUITarget() *zSchema {
	name := func() *zSchema { return zString().with(zMin(1), zMax(200)) }
	return zDiscriminated("by", map[string]*zSchema{
		"role": zObject(zField{"by", zLiteral("role")},
			zField{"role", zString().with(zPattern(candUIRolePattern, "/^[a-z]{1,40}$/", ""))}, zField{"name", name()}),
		"name": zObject(zField{"by", zLiteral("name")}, zField{"name", name()}),
		"testId": zObject(zField{"by", zLiteral("testId")},
			zField{"testId", zString().with(zPattern(candUITestIDPattern, "/^[A-Za-z0-9_.:-]{1,100}$/", ""))}),
	})
}

// candUIAssert is what a step checks: an element shown or hidden, a text on the page, or the page's path.
func candUIAssert() *zSchema {
	shown := func() *zSchema {
		return zObject(zField{"kind", zEnum("visible", "hidden")}, zField{"target", candUITarget()})
	}
	return zDiscriminated("kind", map[string]*zSchema{
		"visible": shown(),
		"hidden":  shown(),
		"text":    zObject(zField{"kind", zLiteral("text")}, zField{"text", zString().with(zMin(1), zMax(1000))}),
		"path":    zObject(zField{"kind", zLiteral("path")}, zField{"route", candRouteSchema()}),
	})
}

// candUITestSchema is a profile's UI test report lane: its local seed accounts, seed command and declared login.
func candUITestSchema() *zSchema {
	fixture := func() *zSchema {
		return zString().with(zMin(1), zMax(domain.UITestFixtureMax), zPattern(candFixturePattern, "", "a value holds no control characters"))
	}
	accounts := zRecord(zObject(zField{"username", fixture()}, zField{"password", fixture()})).with(zSuperRefine(func(v any) []zIssue {
		object, _ := v.(*jsjson.Object)
		names := object.Keys()
		var issues []zIssue
		if len(names) > domain.UITestAccountsMax {
			issues = append(issues, zIssue{message: "at most " + strconv.Itoa(domain.UITestAccountsMax) + " accounts"})
		}
		for _, name := range names {
			if !factory.AccountName(name) {
				issues = append(issues, zIssue{path: []string{name}, message: `an account name is lowercase letters, digits and "-"`})
			}
		}
		return issues
	}))
	return zObject(
		zField{"seed", zOptional(candCommandSchema())},
		zField{"seedSeconds", zOptional(candWithin(domain.UITestSeedSeconds))},
		zField{"accounts", zOptional(accounts)},
		zField{"login", zOptional(zObject(
			zField{"route", candRouteSchema()},
			zField{"username", candUITarget()},
			zField{"password", candUITarget()},
			zField{"submit", candUITarget()},
			zField{"success", zOptional(candUIAssert())},
		))},
	)
}

func candFactorySettingsSchema() *zSchema {
	stateName := func() *zSchema { return zString().with(zTrim(), zMin(1), zMax(100)) }
	stateList := func() *zSchema { return zArray(stateName()).with(zMax(candListMax)) }
	reviewLabel := func(v any) bool {
		labels, _ := v.([]any)
		for _, label := range labels {
			if name, ok := label.(string); ok && domain.NormalizeName(name) == ticket.ReviewLabel {
				return false
			}
		}
		return true
	}
	hookScript := func() *zSchema { return zString().with(zMin(1), zMax(candHookMax)) }
	version := zString().with(zMax(64),
		zPattern(candVersionPattern, "", `a version holds only letters, digits, ".", "+" and "-"`),
		zRefine(func(v any) bool { s, _ := v.(string); return candDigitPattern.MatchString(s) },
			"a version names explicit numbers, never an alias such as latest"))
	version.errorMessage = `a version is a quoted string such as "3.13"`
	tools := zRecord(version).with(zSuperRefine(func(v any) []zIssue {
		object, _ := v.(*jsjson.Object)
		names := object.Keys()
		var issues []zIssue
		if len(names) > factory.FactoryToolsMax {
			issues = append(issues, zIssue{message: "at most " + strconv.Itoa(factory.FactoryToolsMax) + " tools"})
		}
		for _, name := range names {
			if !candToolNamePattern.MatchString(name) {
				issues = append(issues, zIssue{path: []string{name},
					message: "a tool is a mise registry name such as python, never a backend, URL or path"})
			}
		}
		return issues
	}))
	return zObject(
		zField{"tracker", zOptional(zObject(
			zField{"writeBack", zOptional(zBoolean())},
			zField{"states", zOptional(zObject(
				zField{"ticketReviewed", zOptional(stateName())},
				zField{"started", zOptional(stateName())},
				zField{"review", zOptional(stateName())},
				zField{"done", zOptional(stateName())},
			))},
			zField{"activeStates", zOptional(stateList())},
			zField{"terminalStates", zOptional(stateList())},
			zField{"requiredLabels", zOptional(zArray(zString().with(zTrim(), zMax(100))).with(zMax(candListMax),
				zRefine(reviewLabel, ticket.ReviewLabel+" is Milo's ticket review label and cannot be a required label")))},
		))},
		zField{"landing", zOptional(zObject(
			zField{"enabled", zOptional(zBoolean())},
			zField{"ciRetries", zOptional(candIntSchema(zGte(0), zLte(1)))},
		))},
		zField{"preview", zOptional(zObject(
			zField{"command", candCommandSchema()},
			zField{"port", candIntSchema(zGte(1024), zLte(65535))},
			zField{"routes", zArray(candRouteSchema()).with(zMin(1), zMax(5))},
			zField{"readySeconds", zOptional(candIntSchema(zGte(1), zLte(120)))},
		))},
		zField{"uiTest", zOptional(candUITestSchema())},
		zField{"agent", zOptional(zObject(
			zField{"maxTurns", zOptional(candWithin(domain.FactoryTurns))},
			zField{"retryBackoffMaxMs", zOptional(candWithin(factory.FactoryRetryBackoffMS))},
		))},
		zField{"hooks", zOptional(zObject(
			zField{"afterCreate", zOptional(hookScript())},
			zField{"beforeRun", zOptional(hookScript())},
			zField{"afterRun", zOptional(hookScript())},
			zField{"beforeRemove", zOptional(hookScript())},
			zField{"timeoutMs", zOptional(candWithin(domain.FactoryHookTimeoutMS))},
		))},
		zField{"tools", zOptional(tools)},
		zField{"metrics", zOptional(zObject(
			zField{"goal", zEnum("completion_rate", "ci_first_pass")},
			zField{"tension", zEnum("cost", "rounds")},
			zField{"windowDays", candWithin(factory.FactoryMetricWindowDays)},
		))},
	).with(zSuperRefine(func(v any) []zIssue {
		// Wherever a candidate is made, a UI test without the preview that starts its app is refused.
		settings, ok := v.(*jsjson.Object)
		if ok && settings.Has("uiTest") && !settings.Has("preview") {
			return []zIssue{{path: []string{"uiTest"}, message: CandidateUITestWithoutPreview}}
		}
		return nil
	}))
}

func candBuildCandidateSchema() *zSchema {
	return zObject(
		zField{"name", zString().with(zMin(1), zMax(200))},
		zField{"checks", zArray(candCheckSchema())},
		zField{"requiredCi", zArray(zString().with(zMin(1)))},
		zField{"limits", candLimitsSchema()},
		zField{"stages", zArray(zEnum("baseline", "ontology", "analysis", "decision", "change"))},
		zField{"harnessInstructions", zString().with(zMax(candMaxTextLength))},
		zField{"extensions", zArray(zString())},
		zField{"parentId", zNullable(zString())},
		zField{"workflow", zOptional(candWorkflowSchema())},
		zField{"source", zOptional(zNullable(zObject(
			zField{"path", zString().with(zMin(1), zMax(200))},
			zField{"commit", zString().with(zPattern(candCommitPattern, `/^[a-f0-9]{40}(?:[a-f0-9]{24})?$/`, ""))},
			zField{"digest", zString().with(zMin(1), zMax(200))},
			zField{"contentDigest", zOptional(zString().with(zPattern(candSha256Pattern, `/^[a-f0-9]{64}$/`, "")))},
		)))},
		zField{"factory", zOptional(candFactorySettingsSchema())},
		zField{"instructionsTemplate", zOptional(zBoolean())},
	)
}
