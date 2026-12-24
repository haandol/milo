package reviewtier

import (
	"encoding/json"
	"math"
	"slices"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The structural rules of a rubric and of a review's output. A rule judges a JSON value as JSON.parse reads it:
// an object accepts exactly its fields, all of them required; a string's length counts code points; an integer
// is a safe integer. Nothing is coerced: a value of any other shape fails.
type rule func(value any) bool

func object(fields map[string]rule) rule {
	return func(value any) bool {
		members, ok := value.(map[string]any)
		if !ok || len(members) != len(fields) {
			return false
		}
		for key, member := range members {
			check, known := fields[key]
			if !known || !check(member) {
				return false
			}
		}
		return true
	}
}

func text(least, most int) rule {
	return func(value any) bool {
		s, ok := value.(string)
		if !ok {
			return false
		}
		n := jsjson.CodePoints(s)
		return n >= least && n <= most
	}
}

func literal(want string) rule {
	return func(value any) bool { s, ok := value.(string); return ok && s == want }
}

func oneOf[T ~string](values []T) rule {
	return func(value any) bool { s, ok := value.(string); return ok && slices.Contains(values, T(s)) }
}

func boolean(value any) bool { _, ok := value.(bool); return ok }

// integer accepts a safe integer of at least least.
func integer(least float64) rule {
	return func(value any) bool {
		n, ok := value.(float64)
		return ok && n == math.Trunc(n) && math.Abs(n) <= 1<<53-1 && n >= least
	}
}

func list(item rule, least, most int) rule {
	return func(value any) bool {
		items, ok := value.([]any)
		if !ok || len(items) < least || len(items) > most {
			return false
		}
		for _, element := range items {
			if !item(element) {
				return false
			}
		}
		return true
	}
}

func nullable(check rule) rule {
	return func(value any) bool { return value == nil || check(value) }
}

func either(a, b rule) rule {
	return func(value any) bool { return a(value) || b(value) }
}

// maxTextLength bounds a free text the review writes, as every text of the core schemas is bounded.
const maxTextLength = 100_000

var (
	idText     = text(1, 200)
	globText   = text(1, 1000)
	reasonText = text(1, 4000)
	freeText   = text(1, maxTextLength)
)

// repositoryPath is a relative repository path: not absolute, no backslash, no empty, `.` or `..` segment, and
// no control character.
func repositoryPath(value any) bool {
	if !text(1, 2000)(value) {
		return false
	}
	path := value.(string)
	if strings.HasPrefix(path, "/") || strings.Contains(path, `\`) {
		return false
	}
	for _, part := range strings.Split(path, "/") {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	for _, r := range path {
		if r < 0x20 {
			return false
		}
	}
	return true
}

// evidence cites a repository file or the fixed request statement.
var evidence = object(map[string]rule{
	"path":   either(repositoryPath, literal(domain.RequestStatementPath)),
	"digest": freeText,
	"quote":  text(0, 4000),
})

var bound = object(map[string]rule{"maxLines": integer(0), "maxFiles": integer(0), "maxContexts": integer(0)})

var fastLane = object(map[string]rule{
	"name":             text(1, 200),
	"maxLines":         integer(1),
	"maxFiles":         integer(1),
	"allowedPaths":     list(globText, 1, 100),
	"excludedPaths":    list(globText, 0, 100),
	"purpose":          text(1, 4000),
	"maxImportance":    literal("low"),
	"requiresOntology": boolean,
	"changeType":       text(1, 500),
	"allowedEffects":   list(oneOf(LaneEffects), 0, len(LaneEffects)),
})

// tierRubric names a location list for every fixed category; a missing category is an incomplete rubric.
var tierRubric = func() rule {
	fixedPaths := map[string]rule{}
	for _, category := range FixedCategories {
		fixedPaths[string(category)] = list(globText, 0, 100)
	}
	return object(map[string]rule{
		"business": object(map[string]rule{
			"coreContexts": list(idText, 0, 200), "coreRules": list(idText, 0, 500),
		}),
		"complexity": object(map[string]rule{"low": bound, "medium": bound}),
		"fixedPaths": object(fixedPaths),
		"extraHigh": list(object(map[string]rule{
			"name": text(1, 200), "paths": list(globText, 1, 100),
		}), 0, 50),
		"fastLanes": list(fastLane, 0, 20),
	})
}()

var reviewEffects = []cstore.ReviewEffect{
	cstore.State, cstore.Concurrency, cstore.ReviewEffectStorage, cstore.ReviewEffectInterface,
	cstore.ReviewEffectDocumentation, cstore.ReviewEffectRuntime,
}

var perspectiveTiers = []cstore.Importance{
	cstore.ImportanceLow, cstore.ImportanceMedium, cstore.ImportanceHigh, cstore.ImportanceUnknown,
}

// pullReview is strict review output: unknown fields, other tiers or authority-bearing extras fail.
var pullReview = object(map[string]rule{
	"perspectives": list(object(map[string]rule{
		"perspective": oneOf(Perspectives),
		"tier":        oneOf(perspectiveTiers),
		"reasons":     list(reasonText, 0, 20),
		"evidence":    list(evidence, 0, 50),
	}), 0, 8),
	"similar": list(object(map[string]rule{
		"path": repositoryPath, "startLine": integer(1), "endLine": integer(1), "reason": reasonText,
	}), 0, 20),
	"fixedCategories": list(object(map[string]rule{
		"category": oneOf(FixedCategories), "reason": reasonText, "evidence": list(evidence, 0, 20),
	}), 0, 20),
	"newStructure":   nullable(boolean),
	"newIntegration": nullable(boolean),
	"newDependency":  nullable(boolean),
	"weakening": object(map[string]rule{
		"weakens": nullable(boolean), "reasons": list(reasonText, 0, 20), "evidence": list(evidence, 0, 20),
	}),
	"defects": list(object(map[string]rule{
		"summary": reasonText, "path": nullable(repositoryPath), "evidence": list(evidence, 0, 20),
	}), 0, 50),
	"importance":         oneOf(perspectiveTiers),
	"importanceEvidence": list(evidence, 0, 20),
	"effects":            list(oneOf(reviewEffects), 0, 6),
	"fastLane": nullable(object(map[string]rule{
		"name":              text(1, 200),
		"purposeMatches":    nullable(boolean),
		"changeTypeMatches": nullable(boolean),
		"reason":            reasonText,
	})),
	"uncertainties": list(freeText, 0, 50),
})

// parse reads raw as JSON, checks it and decodes it into out. A text that is no JSON, or a value the rule
// rejects, is invalid input.
func parse(raw []byte, check rule, out any) error {
	var value any
	if err := json.Unmarshal(raw, &value); err != nil || !check(value) {
		return domain.NewError(domain.InvalidInput)
	}
	if err := json.Unmarshal(raw, out); err != nil {
		return domain.NewError(domain.InvalidInput)
	}
	return nil
}

// ParseTierRubric reads a rubric an administrator states. A rubric names its complexity bounds, a location
// list for every fixed category, its extra escalations and at most 20 fast lanes, each of which states its
// size, paths, purpose, change type and allowed effects, its maximum importance low; it holds nothing else, so
// it can add escalations but never relax the fixed categories, the weakening rule or the human floor.
func ParseTierRubric(raw []byte) (cstore.TierRubric, error) {
	var rubric cstore.TierRubric
	err := parse(raw, tierRubric, &rubric)
	return rubric, err
}

// ParsePullReview reads the review task's output. It is evidence for the conditions of the active rubric
// only, and it is strict: an unknown field, another tier or an authority-bearing extra makes it invalid.
func ParsePullReview(raw []byte) (cstore.PullReview, error) {
	var review cstore.PullReview
	err := parse(raw, pullReview, &review)
	return review, err
}
