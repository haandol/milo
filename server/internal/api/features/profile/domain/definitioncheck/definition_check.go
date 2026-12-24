// Package definitioncheck judges one factory definition file from its bytes alone, as observing it on the
// default branch would: the check the installation plugin runs before a push. It lives beside the profile
// domain rather than in it because it reads the factory loop's candidate rule, which itself reads the profile
// domain.
package definitioncheck

import (
	"bytes"
	"encoding/json"
	"strings"
	"unicode/utf8"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Paths are the two definition files, each with the goal Milo reads it for.
var Paths = map[string]cstore.FactoryGoal{
	domain.FactoryPath:      cstore.Product,
	factory.FactoryLoopPath: cstore.Factory,
}

// maxFileBytes is the size over which a snapshot keeps no content of a file, so Milo cannot read it as a
// definition.
const maxFileBytes = 2 * 1024 * 1024

// SecretProblem is why a definition holding a secret-shaped value is invalid.
const SecretProblem = "정의에 비밀처럼 보이는 값이 있습니다."

// Status is what the observation of a definition file would record of it from the file alone.
type Status string

// The statuses: Invalid when observing the file on the default branch would record it invalid for a reason of
// its own.
const (
	Absent  Status = "absent"
	Valid   Status = "valid"
	Invalid Status = "invalid"
)

// Check is the judgement of one definition file.
type Check struct {
	Path     string                     `json:"path"`
	Status   Status                     `json:"status"`
	Problems []string                   `json:"problems"`
	Ignored  []string                   `json:"ignored"`
	Adjusted []cstore.FactoryAdjustment `json:"adjusted"`
}

// CheckDefinition is what observing one definition file (a key of Paths; nil content for a file the commit
// does not have) would find wrong with it from the file alone: a file the source snapshot would not keep as
// text (over 2 MiB, holding a NUL byte or bytes that are not UTF-8, as both source providers read a blob), and
// the parse, schema and template problems and the secret-shaped values the observation records as invalid.
// Problems that depend on the project (workflow compatibility with the active profile, extensions, the
// project's stored secrets) and whether the definition applies at once or becomes a candidate are left to the
// observation. Nothing here reads beyond content.
func CheckDefinition(path string, content []byte) Check {
	result := Check{Path: path, Status: Absent, Problems: []string{}, Ignored: []string{}, Adjusted: []cstore.FactoryAdjustment{}}
	if content == nil {
		return result
	}
	if len(content) > maxFileBytes || bytes.IndexByte(content, 0) >= 0 || !utf8.Valid(content) {
		result.Status, result.Problems = Invalid, []string{profiledomain.UnreadableDefinition}
		return result
	}
	goal := Paths[path]
	parsed, problems := profiledomain.ParseFactoryDefinition(string(content), goal)
	if problems != nil {
		result.Status, result.Problems = Invalid, problems
		return result
	}
	if parsed.Ignored != nil {
		result.Ignored = parsed.Ignored
	}
	if parsed.Adjusted != nil {
		result.Adjusted = parsed.Adjusted
	}
	if profiledomain.SecretShaped(string(jsjson.MustStringify(AdoptedContent(goal, parsed.Definition, parsed.Body)))) {
		result.Status, result.Problems = Invalid, []string{SecretProblem}
		return result
	}
	result.Status = Valid
	return result
}

// AdoptedContent is what the observation checks for secret shapes, as a JSON value in the key order the
// TypeScript server writes it: the candidate the definition yields, never its operational settings (polling,
// concurrency, Codex time limits), which apply without one. What the candidate inherits was checked when it
// was adopted, so the definition's own part decides: a factory loop candidate over no active definition, or
// the product definition without its operational keys, with its body.
func AdoptedContent(goal cstore.FactoryGoal, definition runtime.FactoryDefinition, body string) any {
	if goal == cstore.Factory {
		content := factoryloopdomain.FactoryLoopCandidate(nil, definition, body,
			cstore.FactorySource{Path: factory.FactoryLoopPath, Commit: strings.Repeat("0", 40), Digest: ""}, nil)
		return loopContent(valueOf(content))
	}
	value := valueOf(definition)
	rest := jsjson.NewObject()
	for _, key := range productKeys {
		if item, ok := value.Get(key); ok {
			rest.Set(key, productSection(key, item))
		}
	}
	agent := jsjson.NewObject()
	if section, ok := value.Object("agent"); ok {
		for _, key := range []string{"max_turns", "max_retry_backoff_ms"} {
			if item, ok := section.Get(key); ok {
				agent.Set(key, item)
			}
		}
	}
	// Every Codex setting is operational.
	return rest.Set("agent", agent).Set("codex", jsjson.NewObject()).Set("body", body)
}

// productKeys are the definition schema's keys in its order, the operational sections left out.
var productKeys = []string{"name", "checks", "requiredCi", "limits", "tracker", "landing", "preview", "uiTest", "hooks", "tools",
	"schedule", "metrics"}

// productSection is a definition section with its keys in the schema's order.
func productSection(key string, value any) any {
	switch key {
	case "checks":
		return each(value, "name", "command")
	case "limits":
		return reorder(value, "rounds", "activeMinutes", "tokens")
	case "tracker":
		tracker := reorder(value, "writeBack", "states", "active_states", "terminal_states", "required_labels")
		if object, ok := tracker.(*jsjson.Object); ok {
			if states, ok := object.Get("states"); ok {
				object.Set("states", reorder(states, "ticketReviewed", "started", "review", "done"))
			}
		}
		return tracker
	case "landing":
		return reorder(value, "enabled", "ciRetries")
	case "preview":
		return reorder(value, "command", "port", "routes", "readySeconds")
	case "uiTest":
		test := reorder(value, "seed", "seedSeconds", "accounts", "login")
		if object, ok := test.(*jsjson.Object); ok {
			if login, ok := object.Get("login"); ok {
				object.Set("login", reorder(login, "route", "username", "password", "submit", "success"))
			}
		}
		return test
	case "hooks":
		return reorder(value, "after_create", "before_run", "after_run", "before_remove", "timeout_ms")
	case "schedule":
		return reorder(value, scheduleKeys...)
	case "metrics":
		return reorder(value, "goal", "tension", "window_days")
	}
	return value
}

var scheduleKeys = []string{"unit", "time", "timezone", "weekday", "monthDay"}

// loopContent is a factory loop candidate with its keys in the order the TypeScript rule builds them.
func loopContent(value *jsjson.Object) any {
	content := reorder(value, "name", "schedule", "limits", "checks", "agent", "hooks", "tools", "metrics",
		"instructions", "source", "parentId").(*jsjson.Object)
	sections := map[string]func(any) any{
		"schedule": func(v any) any { return reorder(v, scheduleKeys...) },
		"limits":   func(v any) any { return reorder(v, "rounds", "activeMs") },
		"checks":   func(v any) any { return each(v, "name", "command") },
		"agent":    func(v any) any { return reorder(v, "maxTurns", "retryBackoffMaxMs") },
		"hooks": func(v any) any {
			return reorder(v, "afterCreate", "beforeRun", "afterRun", "beforeRemove", "timeoutMs")
		},
		"metrics": func(v any) any { return reorder(v, "goal", "tension", "windowDays") },
		"source":  func(v any) any { return reorder(v, "path", "commit", "digest") },
	}
	for _, key := range content.Keys() {
		if section, ok := sections[key]; ok {
			item, _ := content.Get(key)
			content.Set(key, section(item))
		}
	}
	return content
}

// valueOf is a Go value as a JSON object.
func valueOf(value any) *jsjson.Object {
	data, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		panic(err)
	}
	return parsed.(*jsjson.Object)
}

// reorder is an object with the named keys first, in that order, and its other keys after them as they were;
// anything else is itself.
func reorder(value any, keys ...string) any {
	object, ok := value.(*jsjson.Object)
	if !ok {
		return value
	}
	result := jsjson.NewObject()
	for _, key := range keys {
		if item, ok := object.Get(key); ok {
			result.Set(key, item)
		}
	}
	for _, key := range object.Keys() {
		if !result.Has(key) {
			item, _ := object.Get(key)
			result.Set(key, item)
		}
	}
	return result
}

// each is a list with every object in it reordered.
func each(value any, keys ...string) any {
	items, ok := value.([]any)
	if !ok {
		return value
	}
	result := make([]any, len(items))
	for i, item := range items {
		result[i] = reorder(item, keys...)
	}
	return result
}
