package projectshandler

import (
	"math"
	"net/url"
	"regexp"
	"slices"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/sourceproviders"
	"github.com/haandol/milo/server/internal/jsjson"
)

// codecommitRepoName is the shape of a CodeCommit repository name.
var codecommitRepoName = regexp.MustCompile(`^[\w.-]+$`)

// matcher is a pattern a string must match.
type matcher interface{ MatchString(string) bool }

// maxSafeInteger is JavaScript's Number.MAX_SAFE_INTEGER.
const maxSafeInteger = 1<<53 - 1

func invalid() error { return domain.NewError(domain.InvalidInput) }

// fields reads a strict object: a JSON object with only the keys given, each read by its reader. A key whose
// reader is given absent is passed Undefined.
type fields map[string]func(value any) error

func strict(raw any, shape fields) error {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return invalid()
	}
	for _, key := range object.Keys() {
		if _, known := shape[key]; !known {
			return invalid()
		}
	}
	for key, read := range shape {
		value, present := object.Get(key)
		if !present {
			value = jsjson.Undefined{}
		}
		if err := read(value); err != nil {
			return err
		}
	}
	return nil
}

func absent(value any) bool {
	_, undefined := value.(jsjson.Undefined)
	return undefined
}

// textField reads a string of minimum to maximum code points into target.
func textField(target *string, minimum, maximum int) func(any) error {
	return func(value any) error {
		text, ok := value.(string)
		if !ok || jsjson.CodePoints(text) < minimum || jsjson.CodePoints(text) > maximum {
			return invalid()
		}
		*target = text
		return nil
	}
}

// optionalText reads an optional string into target, left nil when absent.
func optionalText(target **string, read func(*string) func(any) error) func(any) error {
	return func(value any) error {
		if absent(value) {
			return nil
		}
		var text string
		if err := read(&text)(value); err != nil {
			return err
		}
		*target = &text
		return nil
	}
}

func patterned(target *string, pattern matcher, maximum int) func(*string) func(any) error {
	return func(out *string) func(any) error {
		return func(value any) error {
			text, ok := value.(string)
			if !ok || (maximum > 0 && jsjson.CodePoints(text) > maximum) || !pattern.MatchString(text) {
				return invalid()
			}
			*out = text
			if target != nil {
				*target = text
			}
			return nil
		}
	}
}

// revisionField reads a positive safe integer into target.
func revisionField(target *int64) func(any) error {
	return func(value any) error {
		number, ok := value.(float64)
		if !ok || number <= 0 || number != math.Trunc(number) || number > maxSafeInteger {
			return invalid()
		}
		*target = int64(number)
		return nil
	}
}

func booleanField(target **bool) func(any) error {
	return func(value any) error {
		if absent(value) {
			return nil
		}
		flag, ok := value.(bool)
		if !ok {
			return invalid()
		}
		*target = &flag
		return nil
	}
}

// check is a registered development check as core's check schema reads it.
type check struct {
	Name    string
	Command []string
	// Kind is what the check verifies; empty when it declares none.
	Kind string
	// TimeoutMS is the check's own time limit; 0 when it declares none.
	TimeoutMS int64
}

func checksField(target *[]check, maximum int) func(any) error {
	return func(value any) error {
		items, ok := value.([]any)
		if !ok || len(items) > maximum {
			return invalid()
		}
		checks := make([]check, 0, len(items))
		for _, item := range items {
			var parsed check
			err := strict(item, fields{
				"name": textField(&parsed.Name, 1, 200),
				"command": func(value any) error {
					parts, ok := value.([]any)
					if !ok || len(parts) < 1 || len(parts) > 100 {
						return invalid()
					}
					for _, part := range parts {
						text, ok := part.(string)
						if !ok || jsjson.CodePoints(text) > 4000 {
							return invalid()
						}
						parsed.Command = append(parsed.Command, text)
					}
					return nil
				},
				"kind": func(value any) error {
					if absent(value) {
						return nil
					}
					kind, ok := value.(string)
					if !ok || !slices.Contains(domain.CheckKinds, cstore.CheckKind(kind)) {
						return invalid()
					}
					parsed.Kind = kind
					return nil
				},
				"timeoutMs": func(value any) error {
					if absent(value) {
						return nil
					}
					limit, ok := value.(float64)
					if !ok || limit != math.Trunc(limit) || math.Abs(limit) > maxSafeInteger || !domain.CheckTimeoutMS.Within(int64(limit)) {
						return invalid()
					}
					parsed.TimeoutMS = int64(limit)
					return nil
				},
			})
			if err != nil {
				return err
			}
			checks = append(checks, parsed)
		}
		*target = checks
		return nil
	}
}

func textsField(target *[]string, minimum, maximum, count int) func(any) error {
	return func(value any) error {
		items, ok := value.([]any)
		if !ok || len(items) > count {
			return invalid()
		}
		texts := make([]string, 0, len(items))
		for _, item := range items {
			var text string
			if err := textField(&text, minimum, maximum)(item); err != nil {
				return err
			}
			texts = append(texts, text)
		}
		*target = texts
		return nil
	}
}

// ProjectInput is a new connection as core's project input schema reads it: GitHub with a token, or CodeCommit
// with a delegated role (and its external ID when the role requires one).
type ProjectInput struct {
	Name            string
	Provider        string
	Origin          string
	Repository      string
	Branch          string
	Checks          []check
	RequiredCI      []string
	OntologyEnabled bool
	Token           string
	RoleARN         string
	ExternalID      *string
}

// urlOrigin is a URL's origin as WHATWG URL serializes it, and whether the text is an absolute URL.
func urlOrigin(text string) (string, bool) {
	parsed, err := url.Parse(text)
	if err != nil || parsed.Scheme == "" || parsed.Opaque != "" {
		return "", false
	}
	scheme := strings.ToLower(parsed.Scheme)
	defaults := map[string]string{"http": "80", "https": "443", "ws": "80", "wss": "443", "ftp": "21"}
	port, special := defaults[scheme]
	if !special {
		return "null", true
	}
	if parsed.Host == "" {
		return "", false
	}
	origin := scheme + "://" + strings.ToLower(parsed.Hostname())
	if given := parsed.Port(); given != "" && given != port {
		origin += ":" + given
	}
	return origin, true
}

// ParseProjectInput reads a new connection (a jsjson value): only GitHub and CodeCommit are taken, each with
// exactly its own keys; anything else is invalid_input. ontologyEnabled defaults to true.
func ParseProjectInput(raw any) (ProjectInput, error) {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return ProjectInput{}, invalid()
	}
	provider, _ := object.String("provider")
	var input ProjectInput
	var ontology *bool
	shape := fields{
		"name":            textField(&input.Name, 1, 200),
		"branch":          textField(&input.Branch, 1, 200),
		"checks":          checksField(&input.Checks, 30),
		"requiredCi":      textsField(&input.RequiredCI, 1, 200, 100),
		"ontologyEnabled": booleanField(&ontology),
		"provider":        func(any) error { return nil },
	}
	switch provider {
	case "github":
		shape["origin"] = func(value any) error {
			text, ok := value.(string)
			if _, valid := urlOrigin(text); !ok || !valid {
				return invalid()
			}
			input.Origin = text
			return nil
		}
		shape["repository"] = textField(&input.Repository, 1, 500)
		shape["token"] = textField(&input.Token, 1, 8000)
	case "codecommit":
		shape["origin"] = patterned(&input.Origin, sourceproviders.CodeCommitOrigin, 0)(new(string))
		shape["repository"] = func(value any) error {
			if err := textField(&input.Repository, 1, 100)(value); err != nil {
				return err
			}
			return patterned(nil, codecommitRepoName, 0)(new(string))(value)
		}
		shape["roleArn"] = patterned(&input.RoleARN, sourceproviders.RoleARN, 2048)(new(string))
		shape["externalId"] = optionalText(&input.ExternalID, func(out *string) func(any) error {
			return patterned(nil, sourceproviders.ExternalID, 0)(out)
		})
	default:
		return ProjectInput{}, invalid()
	}
	if err := strict(object, shape); err != nil {
		return ProjectInput{}, err
	}
	input.Provider = provider
	input.OntologyEnabled = ontology == nil || *ontology
	return input, nil
}

// DelegationCredential is the sealed credential of a role delegation: the serialized role, kept in the sealed
// credential store so redaction covers its values.
func DelegationCredential(role string, external *string) string {
	object := jsjson.Obj("roleArn", role)
	if external != nil && *external != "" {
		object.Set("externalId", *external)
	}
	return string(jsjson.MustStringify(object))
}
