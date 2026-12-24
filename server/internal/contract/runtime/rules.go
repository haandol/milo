package runtime

import (
	"encoding/json"
	"net/url"
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/contract/schemaset"
	"github.com/haandol/milo/server/internal/tz"
)

// rules are the contract rules JSON Schema cannot state, by the name the contract documents give them in
// `x-milo-rules`. Each reports whether a value, as JSON decodes it, keeps the rule; a value of another shape is
// left to the document's other keywords.
var rules = map[string]schemaset.Rule{
	"observationArtifacts":    observationArtifacts,
	"earlierCalls":            earlierCalls,
	"httpsWithoutCredentials": httpsWithoutCredentials,
	"timeZone":                timeZone,
}

// observationArtifacts: an observation that binds artifacts names its source digest and binds every input and
// output, once each and in order.
func observationArtifacts(value any) bool {
	observation, ok := value.(map[string]any)
	if !ok {
		return true
	}
	_, inputs := observation["inputArtifacts"]
	_, outputs := observation["outputArtifacts"]
	_, digest := observation["sourceDigest"]
	if !inputs && !outputs && !digest {
		return true
	}
	if !digest {
		return false
	}
	for _, pair := range [][2]string{{"inputs", "inputArtifacts"}, {"outputs", "outputArtifacts"}} {
		ids, _ := observation[pair[0]].([]any)
		bindings, ok := observation[pair[1]].([]any)
		if !ok || len(ids) != len(bindings) {
			return false
		}
		seen := map[any]bool{}
		for index, id := range ids {
			binding, _ := bindings[index].(map[string]any)
			if seen[id] || binding == nil || binding["id"] != id {
				return false
			}
			seen[id] = true
		}
	}
	return true
}

// earlierCalls: a call's earlier messages are in a call before it in the same round.
func earlierCalls(value any) bool {
	calls, ok := value.([]any)
	if !ok {
		return true
	}
	for index, call := range calls {
		record, _ := call.(map[string]any)
		earlier, ok := record["earlier"].(map[string]any)
		if !ok {
			continue
		}
		number, ok := earlier["call"].(json.Number)
		if !ok {
			return false
		}
		position, err := number.Int64()
		if err != nil || position >= int64(index) {
			return false
		}
	}
	return true
}

// httpsWithoutCredentials: a URL that uses HTTPS and carries no user name or password. Go reads URLs as RFC 3986
// does, so a string only a WHATWG parser would repair is refused.
func httpsWithoutCredentials(value any) bool {
	text, ok := value.(string)
	if !ok {
		return true
	}
	parsed, err := url.Parse(text)
	if err != nil || !strings.EqualFold(parsed.Scheme, "https") || parsed.Host == "" {
		return false
	}
	if parsed.User == nil {
		return true
	}
	password, _ := parsed.User.Password()
	return parsed.User.Username() == "" && password == ""
}

var utcOffset = regexp.MustCompile(`^[+-](?:[01]\d|2[0-3])(?::?[0-5]\d)?$`)

// timeZone: a time zone the server knows: an IANA name as the time zone database writes it, or a UTC offset
// such as +05:30.
func timeZone(value any) bool {
	schedule, _ := value.(map[string]any)
	zone, ok := schedule["timezone"].(string)
	if !ok {
		return true
	}
	if utcOffset.MatchString(zone) {
		return true
	}
	if zone == "" || zone == "Local" {
		return false
	}
	_, err := tz.Load(zone)
	return err == nil
}
