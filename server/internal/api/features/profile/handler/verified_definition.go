package profilehandler

import (
	"encoding/json"
	"regexp"
	"strings"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

var controlRuns = regexp.MustCompile(`[\p{Cc}\x{2028}\x{2029}]+`)

// commentText is an untrusted check name as one line of a YAML comment: control characters and line
// separators become a space, then it is trimmed and cut to 200 UTF-16 code units.
func commentText(value string) string {
	return js.PrefixUTF16(jsjson.Trim(controlRuns.ReplaceAllString(value, " ")), 200)
}

// VerifiedDefinition is the MILO.md Milo proposes from a verified draft: the draft as written, with `checks`
// replaced by the checks that passed, each with the kind the draft declared (an empty list when none did, so
// no unverified check is inherited either) and a comment above it naming each excluded check with its reason. Everything else, the body and the front
// matter's comments included, stays as the draft has it, printed as the `yaml` package prints the edited
// document (two-space indentation, flow lists padded with spaces, no folded lines). False when the draft is
// no valid definition, when the result does not read back as exactly the draft with those checks, so a
// definition that would differ in anything else is never proposed, and for front matter holding YAML the
// editor does not print (anchors, aliases, tags, explicit keys, document markers).
func VerifiedDefinition(text string, passed []cstore.DevelopmentCheck, excluded []cstore.FactoryCheckVerification) (string, bool) {
	original, problems := profiledomain.ParseFactoryDefinition(text, cstore.Product)
	if problems != nil {
		return "", false
	}
	candidate, ok := editedDefinition(text, passed, excluded)
	if !ok {
		return "", false
	}
	proposed, problems := profiledomain.ParseFactoryDefinition(candidate, cstore.Product)
	if problems != nil {
		return "", false
	}
	// An empty list is how a definition writes no checks: it reads as cleared.
	expected := original.Definition
	expected.Checks = schemaset.Null[[]runtime.Check]()
	if len(passed) > 0 {
		checks := make([]runtime.Check, len(passed))
		for i, check := range passed {
			checks[i] = domain.RegisteredCheck(check)
		}
		expected.Checks = schemaset.Of(checks)
	}
	if !sameContent(proposed.Definition, expected) || proposed.Body != original.Body ||
		!sameContent(proposed.Ignored, original.Ignored) || !sameContent(proposed.Adjusted, original.Adjusted) {
		return "", false
	}
	return candidate, true
}

// editedDefinition is the definition text with its checks replaced and the exclusion comment added, printed,
// before it is read back; false for front matter the editor does not print.
func editedDefinition(text string, passed []cstore.DevelopmentCheck, excluded []cstore.FactoryCheckVerification) (string, bool) {
	normalized := strings.ReplaceAll(strings.TrimPrefix(text, "\uFEFF"), "\r\n", "\n")
	front, rest := "", "\n"+normalized
	if strings.HasPrefix(normalized, "---\n") {
		end := strings.Index(normalized[4:], "\n---")
		if end == -1 {
			return "", false
		}
		end += 4
		front, rest = normalized[4:end], normalized[end+4:]
	}
	document, err := parseYAMLDocument(front)
	if err != nil {
		return "", false
	}
	if document.contents == nil {
		document.contents = &yamlNode{kind: mapNode, pairs: []*yamlPair{}}
	}
	root := document.contents
	if root.kind != mapNode {
		return "", false
	}
	value := &yamlNode{kind: seqNode, items: []*yamlNode{}}
	for _, check := range passed {
		command := &yamlNode{kind: seqNode, flow: true, items: []*yamlNode{}}
		for _, part := range check.Command {
			command.items = append(command.items, createdScalar(part))
		}
		pairs := []*yamlPair{
			{key: createdScalar("name"), value: createdScalar(check.Name)},
			{key: createdScalar("command"), value: command},
		}
		if check.Kind != nil {
			pairs = append(pairs, &yamlPair{key: createdScalar("kind"), value: createdScalar(string(*check.Kind))})
		}
		if check.TimeoutMS != nil {
			pairs = append(pairs, &yamlPair{key: createdScalar("timeoutMs"), value: &yamlNode{kind: scalarNode, value: *check.TimeoutMS}})
		}
		value.items = append(value.items, &yamlNode{kind: mapNode, pairs: pairs})
	}
	comment := ""
	if len(excluded) > 0 {
		lines := []string{" Milo가 기준선 커밋의 격리 환경에서 확인해 통과한 검사만 등록했습니다."}
		if len(passed) == 0 {
			lines = append(lines, " 통과한 검사가 없어 등록한 검사가 없습니다(검사 없음).")
		}
		lines = append(lines, " 제외한 검사:")
		for _, check := range excluded {
			label := factory.CheckExclusionLabels[cstore.FactoryCheckVerificationReasonFailed]
			if check.Reason != nil {
				label = factory.CheckExclusionLabels[*check.Reason]
			}
			lines = append(lines, " - "+commentText(check.Name)+": "+label)
		}
		comment = strings.Join(lines, "\n")
	}
	var existing *yamlPair
	for _, pair := range root.pairs {
		if pair.key.kind == scalarNode && pair.key.value == "checks" {
			existing = pair
			break
		}
	}
	if existing != nil {
		existing.value = value
		if comment != "" && existing.key.kind == scalarNode {
			existing.key.commentBefore = joinComment(existing.key.commentBefore, comment)
		}
	} else {
		key := createdScalar("checks")
		key.commentBefore = comment
		root.pairs = append(root.pairs, &yamlPair{key: key, value: value})
	}
	return "---\n" + stringifyDocument(document) + "---" + rest, true
}

// createdScalar is a string node made in code, as document.createNode makes it: no style of its own.
func createdScalar(value string) *yamlNode {
	return &yamlNode{kind: scalarNode, value: value}
}

// sameContent compares two values by their canonical JSON, whatever their key order.
func sameContent(a, b any) bool {
	return canonicalJSON(a) == canonicalJSON(b)
}

func canonicalJSON(value any) string {
	data, err := json.Marshal(value)
	if err != nil {
		return "\x00" + err.Error()
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		return "\x00" + err.Error()
	}
	return profiledomain.Canonical(parsed)
}
