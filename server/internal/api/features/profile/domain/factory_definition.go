package profiledomain

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"regexp"
	"sort"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ProblemsMax is the number of problems a refused factory definition reports at most.
const ProblemsMax = 20

// UnreadableDefinition is why a definition file a snapshot keeps as no text (binary, or over the size it
// keeps) is no definition.
const UnreadableDefinition = "정의 파일을 텍스트로 읽을 수 없습니다."

// nameMax is a profile name's bound, as every profile candidate has it.
const nameMax = 200

// DefinitionLimits are a definition's limits as a candidate reads them, each absent, null or set.
type DefinitionLimits struct {
	Rounds        schemaset.Nullable[float64]
	ActiveMinutes schemaset.Nullable[float64]
	Tokens        schemaset.Nullable[float64]
}

// CandidateLimits are the definition's limits over the active profile's: a limit left out keeps the active
// value, a limit written empty (or every limit, with limits written empty) returns to the product default.
func CandidateLimits(active cstore.Limits, limits schemaset.Nullable[DefinitionLimits]) cstore.Limits {
	if !limits.Present {
		return active
	}
	if limits.Null {
		return domain.DefaultLimits
	}
	result := active
	switch rounds := limits.Value.Rounds; {
	case !rounds.Present:
	case rounds.Null:
		result.Rounds = domain.DefaultLimits.Rounds
	default:
		result.Rounds = rounds.Value
	}
	switch minutes := limits.Value.ActiveMinutes; {
	case !minutes.Present:
	case minutes.Null:
		result.ActiveMS = domain.DefaultLimits.ActiveMS
	default:
		result.ActiveMS = minutes.Value * 60_000
	}
	// The token limit written empty returns to the product default, which a limits record keeps as none, as it
	// keeps the default written out: a definition filled with the defaults is the same as an empty one.
	switch tokens := limits.Value.Tokens; {
	case !tokens.Present:
	case tokens.Null || tokens.Value == domain.DefaultTokenLimit:
		result.Tokens = nil
	default:
		value := tokens.Value
		result.Tokens = &value
	}
	return result
}

// definitionLimits are a parsed definition's limits as CandidateLimits reads them.
func definitionLimits(limits schemaset.Nullable[runtime.FactoryDefinitionLimits]) schemaset.Nullable[DefinitionLimits] {
	number := func(value schemaset.Nullable[int64]) schemaset.Nullable[float64] {
		return schemaset.Nullable[float64]{Present: value.Present, Null: value.Null, Value: float64(value.Value)}
	}
	return schemaset.Nullable[DefinitionLimits]{Present: limits.Present, Null: limits.Null, Value: DefinitionLimits{
		Rounds: number(limits.Value.Rounds), ActiveMinutes: number(limits.Value.ActiveMinutes), Tokens: number(limits.Value.Tokens),
	}}
}

// ProfileCandidate is the profile a definition yields, before the store gives it its identity, revision,
// times and validation.
type ProfileCandidate struct {
	Name                 string                    `json:"name"`
	Checks               []cstore.DevelopmentCheck `json:"checks"`
	RequiredCi           []string                  `json:"requiredCi"`
	Limits               cstore.Limits             `json:"limits"`
	Stages               []cstore.TaskKind         `json:"stages"`
	HarnessInstructions  string                    `json:"harnessInstructions"`
	InstructionsTemplate bool                      `json:"instructionsTemplate"`
	Extensions           []string                  `json:"extensions"`
	ParentID             string                    `json:"parentId"`
	Workflow             *cstore.ProfileWorkflow   `json:"workflow,omitzero"`
	Source               cstore.FactorySource      `json:"source"`
	Factory              cstore.ProfileFactory     `json:"factory"`
}

var generatedSuffix = regexp.MustCompile(` · MILO\.md [0-9a-f]{7}$`)

// generatedName is the name of a candidate whose definition names none: the active name, without an earlier
// such suffix, then the definition's path and short commit, within the name bound.
func generatedName(active, commit string) string {
	short := u16(commit)
	if len(short) > 7 {
		short = short[:7]
	}
	suffix := " · " + domain.FactoryPath + " " + fromU16(short)
	base := active
	if loc := generatedSuffix.FindStringIndex(base); loc != nil {
		base = base[:loc[0]]
	}
	units := u16(base)
	for len(units)+length16(suffix) > nameMax {
		// Drop the last code point.
		cut := len(units) - 1
		if cut > 0 && units[cut] >= 0xDC00 && units[cut] <= 0xDFFF && units[cut-1] >= 0xD800 && units[cut-1] <= 0xDBFF {
			cut--
		}
		units = units[:cut]
	}
	return fromU16(units) + suffix
}

// FactoryCandidate is the candidate a definition yields: its settings over the active profile's. A key the
// definition leaves out keeps the active value; a key written empty clears it (no checks or external CI, the
// default limits). A definition without a body keeps the active instructions as they are, template or plain
// text; a body is a template. A workflow that is the default for the active checks follows the new checks; a
// reviewed custom workflow stays. Its factory settings are the definition's over the active profile's, as
// factory.FactoryDefinitionParts splits them.
func FactoryCandidate(active cstore.Profile, definition runtime.FactoryDefinition, body string, source cstore.FactorySource) (ProfileCandidate, error) {
	checks := active.Checks
	if definition.Checks.Present {
		checks = []cstore.DevelopmentCheck{}
		for _, check := range definition.Checks.Value {
			checks = append(checks, domain.StoredCheck(check))
		}
	}
	var inherited cstore.ProfileFactory
	if active.Factory != nil {
		inherited = *active.Factory
	}
	_, settings := factory.FactoryDefinitionParts(definition, inherited)
	requiredCi := active.RequiredCi
	if definition.RequiredCi.Present {
		requiredCi = definition.RequiredCi.Value
		if definition.RequiredCi.Null || requiredCi == nil {
			requiredCi = []string{}
		}
	}
	name, named := definition.Name.Get()
	if !named {
		name = generatedName(active.Name, source.Commit)
	}
	candidate := ProfileCandidate{
		Name:                 name,
		Checks:               checks,
		RequiredCi:           requiredCi,
		Limits:               CandidateLimits(active.Limits, definitionLimits(definition.Limits)),
		Stages:               active.Stages,
		HarnessInstructions:  active.HarnessInstructions,
		InstructionsTemplate: active.InstructionsTemplate != nil && *active.InstructionsTemplate,
		Extensions:           active.Extensions,
		ParentID:             active.ID,
		Source:               source,
		Factory:              settings,
	}
	if body != "" {
		candidate.HarnessInstructions = body
		candidate.InstructionsTemplate = true
	}
	if active.Workflow != nil {
		stages := make([]domain.Stage, len(active.Stages))
		for i, stage := range active.Stages {
			stages[i] = domain.Stage(stage)
		}
		activeDefault, err := canonicalOf(domain.DefaultWorkflow(stages, runtimeChecks(active.Checks)))
		if err != nil {
			return ProfileCandidate{}, err
		}
		stored, err := canonicalOf(active.Workflow)
		if err != nil {
			return ProfileCandidate{}, err
		}
		candidate.Workflow = active.Workflow
		if stored == activeDefault {
			var workflow cstore.ProfileWorkflow
			if err := convert(domain.DefaultWorkflow(stages, runtimeChecks(checks)), &workflow); err != nil {
				return ProfileCandidate{}, err
			}
			candidate.Workflow = &workflow
		}
	}
	return candidate, nil
}

func runtimeChecks(checks []cstore.DevelopmentCheck) []runtime.Check {
	converted := make([]runtime.Check, len(checks))
	for i, check := range checks {
		converted[i] = domain.RegisteredCheck(check)
	}
	return converted
}

// convert moves a value between two Go types of the same JSON.
func convert(from any, to any) error {
	data, err := json.Marshal(from)
	if err != nil {
		return err
	}
	return json.Unmarshal(data, to)
}

// canonicalOf is Canonical of a Go value's JSON.
func canonicalOf(value any) (string, error) {
	data, err := json.Marshal(value)
	if err != nil {
		return "", err
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		return "", err
	}
	return Canonical(parsed), nil
}

// ContentDigest is the sha256 (hex) of a definition's text as UTF-8: the same whichever provider later reads
// the file.
func ContentDigest(text string) string {
	sum := sha256.Sum256([]byte(jsjson.WellFormed(text)))
	return hex.EncodeToString(sum[:])
}

// DefinitionText is the text of a definition file as a snapshot holds it, decoded from base64 when the
// snapshot keeps it so, or false when the snapshot keeps it as no text (binary, or over the size it keeps).
func DefinitionText(file runtime.RuntimeSnapshotFile) (string, bool) {
	if file.Kind != runtime.RuntimeSnapshotFileKindText || file.Content == nil {
		return "", false
	}
	if file.Encoding == runtime.Base64 {
		return jsjson.DecodeUTF8(js.DecodeBase64(*file.Content)), true
	}
	return *file.Content, true
}

// Canonical is the JSON of a JSON value (nil, bool, float64, string, []any, *jsjson.Object) with every
// object's keys sorted, so equal content compares equal whatever the key order. Keys that are array indices
// come first in ascending order, as JavaScript orders them.
func Canonical(value any) string {
	return string(jsjson.MustStringify(sortedKeys(value)))
}

func sortedKeys(value any) any {
	switch v := value.(type) {
	case []any:
		items := make([]any, len(v))
		for i, item := range v {
			items[i] = sortedKeys(item)
		}
		return items
	case *jsjson.Object:
		if v == nil {
			return nil
		}
		keys := v.Keys()
		sort.SliceStable(keys, func(i, j int) bool { return js.CompareUTF16(keys[i], keys[j]) < 0 })
		sorted := jsjson.NewObject()
		for _, key := range keys {
			item, _ := v.Get(key)
			sorted.Set(key, sortedKeys(item))
		}
		return sorted
	}
	return value
}
