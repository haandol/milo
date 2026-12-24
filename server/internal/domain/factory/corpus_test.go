package factory_test

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"strings"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The corpus, testdata/corpus.json, is the recorded TypeScript behavior: what the TypeScript parser judged for
// every definition the repository's tests and plugin held and for generated edge cases. Every case must be
// judged the same, except the known divergences. MILO_CORPUS names another corpus of the same form to measure on
// instead.

type corpusCase struct {
	name, goal, text string
	expected         *jsjson.Object
}

func loadCorpus(t *testing.T) (*jsjson.Object, []corpusCase) {
	t.Helper()
	path := "testdata/corpus.json"
	if other := os.Getenv("MILO_CORPUS"); other != "" {
		path = other
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		t.Fatal(err)
	}
	root := parsed.(*jsjson.Object)
	inherited, _ := root.Object("inherited")
	list, _ := root.Get("cases")
	var cases []corpusCase
	for _, item := range list.([]any) {
		o := item.(*jsjson.Object)
		name, _ := o.String("name")
		goal, _ := o.String("goal")
		text, _ := o.String("text")
		cases = append(cases, corpusCase{name: name, goal: goal, text: text, expected: o})
	}
	return inherited, cases
}

func TestCorpusIsJudgedAsTypeScriptJudgesIt(t *testing.T) {
	inheritedValue, cases := loadCorpus(t)
	var inherited cstore.ProfileFactory
	if err := decodeJSON(inheritedValue, &inherited); err != nil {
		t.Fatal(err)
	}
	if len(cases) < 5000 {
		t.Fatalf("the corpus holds %d cases", len(cases))
	}
	failed := 0
	for _, c := range cases {
		if bytes, ok := c.expected.String("bytes"); ok {
			if decoded := jsjson.DecodeUTF8(js.DecodeBase64(bytes)); decoded != c.text {
				t.Errorf("%s: the bytes decode to another text", c.name)
			}
		}
		problems := judge(c, inherited)
		if reason, known := knownDivergences[c.name]; known {
			if len(problems) == 0 {
				t.Errorf("%s now agrees (%s): take it off the known divergences", c.name, reason)
			}
			continue
		}
		if len(problems) > 0 {
			failed++
			if failed <= 60 {
				t.Errorf("%s:\n  %s", c.name, strings.Join(problems, "\n  "))
			}
		}
	}
	if failed > 0 {
		t.Errorf("%d of %d cases differ", failed, len(cases))
	}
}

// knownDivergences are the corpus cases judged differently on purpose or beyond repair: random cases where
// libyaml's syntax and the `yaml` package's disagree in a way no repair reproduces (each class is one the `yaml`
// package reads leniently), and the SystemV zones the server refuses.
var knownDivergences = map[string]string{
	"random 62 [factory]":   "a compact explicit key (`? k: v`) followed by lines at the key's indentation",
	"random 787 [product]":  "a compact explicit key (`? k: v`) followed by lines at the key's indentation",
	"random 1566 [factory]": "a compact explicit key (`? k: v`) followed by lines at the key's indentation",
	"random 1611 [product]": "a compact explicit key (`? k: v`) followed by lines at the key's indentation",
	"random 1761 [product]": "a compact explicit key (`? k: v`) followed by lines at the key's indentation",
	"random 2206 [factory]": "a compact explicit key (`? k: v`) followed by lines at the key's indentation",
	"random 1127 [product]": "a tab before the document's flow collection",
	"random 2229 [product]": "a tab-only line after an indented top-level block scalar",
	"random 2480 [factory]": "a line `: value` indented past the mapping it belongs to",
	// Deliberate: ICU reads the SystemV zones from data the embedded zone database does not hold, so the server
	// refuses them rather than compute a schedule's times from no data (server/internal/tz).
	`schedule zone "SystemV/EST5" [factory]`: "a SystemV zone, which the embedded zone database does not hold",
}

// pollFloor is the polling interval's lower bound and default since the contract change that raised both to 60
// seconds (docs/adr/projects/profile/0001-profile.md); the corpus recorded the TypeScript parser under the
// earlier bounds, 10 seconds to 10 minutes with a 30-second default.
const pollFloor = 60_000

// raisedPollFloor is the recorded outcome as the raised floor changes it: a positive interval below the floor
// now moves to the floor and is reported as moved, and the effective operations fall back on the floor. The
// recorded interval is the old bounds' result, so a recorded interval below the floor came from a written one
// below it; the move of the interval comes first in the order the settings are moved, so a recorded move keeps
// that place with the new value and a new move takes it.
func raisedPollFloor(expected *jsjson.Object) *jsjson.Object {
	expected = expected.Clone()
	raise := func(value float64) float64 { return max(value, pollFloor) }
	moved := false
	if definition, ok := expected.Object("definition"); ok {
		if polling, ok := definition.Object("polling"); ok {
			if interval, ok := polling.Number("interval_ms"); ok && interval < pollFloor {
				moved = true
				expected.Set("definition", definition.Clone().Set("polling", polling.Clone().Set("interval_ms", float64(pollFloor))))
			}
		}
	}
	if operations, ok := expected.Object("operations"); ok {
		if interval, ok := operations.Number("pollIntervalMs"); ok {
			expected.Set("operations", operations.Clone().Set("pollIntervalMs", raise(interval)))
		}
	}
	if list, ok := get(expected, "effective").([]any); ok {
		raised := make([]any, len(list))
		for i, item := range list {
			raised[i] = item
			if o, ok := item.(*jsjson.Object); ok {
				if interval, ok := o.Number("pollIntervalMs"); ok {
					raised[i] = o.Clone().Set("pollIntervalMs", raise(interval))
				}
			}
		}
		expected.Set("effective", raised)
	}
	if list, ok := get(expected, "adjusted").([]any); ok && moved {
		if len(list) > 0 {
			if first, ok := list[0].(*jsjson.Object); ok {
				if key, _ := first.String("key"); key == "polling.interval_ms" {
					list = list[1:]
				}
			}
		}
		entry := jsjson.Obj("key", "polling.interval_ms", "value", float64(pollFloor))
		expected.Set("adjusted", append([]any{entry}, list...))
	}
	return expected
}

func get(o *jsjson.Object, key string) any {
	value, _ := o.Get(key)
	return value
}

func judge(c corpusCase, inherited cstore.ProfileFactory) []string {
	c.expected = raisedPollFloor(c.expected)
	var differences []string
	differ := func(format string, args ...any) { differences = append(differences, fmt.Sprintf(format, args...)) }
	parsed, problems := factory.Parse(c.text, cstore.FactoryGoal(c.goal), profiledomain.TemplateProblem)
	expectedProblems, refused := c.expected.Get("problems")
	if refused {
		if parsed != nil {
			differ("accepted; TypeScript refused with %s", show(expectedProblems))
			return differences
		}
		if got := show(stringsValue(problems)); got != show(expectedProblems) {
			differ("problems %s, TypeScript %s", got, show(expectedProblems))
		}
		return differences
	}
	if parsed == nil {
		definition, _ := c.expected.Get("definition")
		differ("refused with %s; TypeScript accepted %s", show(stringsValue(problems)), cut(show(definition)))
		return differences
	}
	compare := func(label string, expected any, got any, records ...string) {
		value := toJS(reflect.ValueOf(got))
		if !sameValue(expected, value) {
			differ("%s %s, TypeScript %s", label, cut(show(value)), cut(show(expected)))
			return
		}
		for _, path := range records {
			if a, b := keysAt(expected, path), keysAt(value, path); a != b {
				differ("%s.%s keys in order %s, TypeScript %s", label, path, b, a)
			}
		}
	}
	definition, _ := c.expected.Get("definition")
	compare("definition", definition, parsed.Definition, "tools", "agent.max_concurrent_agents_by_state")
	if body, ok := c.expected.String("body"); ok && body != parsed.Body {
		differ("body %q, TypeScript %q", cut(parsed.Body), cut(body))
	}
	if digest, ok := c.expected.String("bodyDigest"); ok {
		sum := sha256.Sum256([]byte(jsjson.WellFormed(parsed.Body)))
		if hex.EncodeToString(sum[:]) != digest {
			differ("body differs from the TypeScript body's digest")
		}
	}
	ignored, _ := c.expected.Get("ignored")
	if got := show(stringsValue(parsed.Ignored)); got != show(ignored) {
		differ("ignored %s, TypeScript %s", cut(got), cut(show(ignored)))
	}
	adjusted, _ := c.expected.Get("adjusted")
	compare("adjusted", adjusted, parsed.Adjusted)
	if a, b := orderOf(adjusted), orderOf(toJS(reflect.ValueOf(parsed.Adjusted))); a != b {
		differ("adjusted in order %s, TypeScript %s", b, a)
	}
	operations, settings := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	expected, _ := c.expected.Get("operations")
	compare("operations", expected, operations, "maxConcurrentByState")
	expected, _ = c.expected.Get("settings")
	compare("settings", expected, settings, "tools")
	_, over := factory.FactoryDefinitionParts(parsed.Definition, inherited)
	expected, _ = c.expected.Get("inheritedSettings")
	compare("inherited settings", expected, over, "tools")
	effective, _ := c.expected.Get("effective")
	compare("effective operations", effective, []factory.EffectiveOperations{
		factory.Effective(&operations, 10), factory.Effective(&operations, 50),
	})
	return differences
}

func orderOf(list any) string {
	var keys []string
	items, _ := list.([]any)
	for _, item := range items {
		if o, ok := item.(*jsjson.Object); ok {
			key, _ := o.String("key")
			keys = append(keys, key)
		}
	}
	return strings.Join(keys, "|")
}

func stringsValue(list []string) any {
	out := make([]any, len(list))
	for i, item := range list {
		out[i] = item
	}
	return out
}

func show(v any) string { return string(jsjson.MustStringify(v)) }

func cut(s string) string {
	if len(s) > 400 {
		return s[:400] + "…"
	}
	return s
}

// keysAt are the keys of the object at a dotted path, in JavaScript's order.
func keysAt(v any, path string) string {
	for _, part := range strings.Split(path, ".") {
		o, ok := v.(*jsjson.Object)
		if !ok {
			return ""
		}
		v, _ = o.Get(part)
	}
	o, ok := v.(*jsjson.Object)
	if !ok {
		return ""
	}
	return strings.Join(o.Keys(), "|")
}

// sameValue compares two JSON values, objects whatever their key order.
func sameValue(a, b any) bool {
	switch x := a.(type) {
	case *jsjson.Object:
		y, ok := b.(*jsjson.Object)
		if !ok || x.Len() != y.Len() {
			return false
		}
		for _, key := range x.Keys() {
			v, _ := x.Get(key)
			w, ok := y.Get(key)
			if !ok || !sameValue(v, w) {
				return false
			}
		}
		return true
	case []any:
		y, ok := b.([]any)
		if !ok || len(x) != len(y) {
			return false
		}
		for i := range x {
			if !sameValue(x[i], y[i]) {
				return false
			}
		}
		return true
	}
	return show(a) == show(b)
}

// toJS reads a contract value as the JSON value TypeScript holds: an absent field (an unset Nullable, a nil
// pointer or slice, or a zero preview port) left out, a Record as an object in its order.
func toJS(v reflect.Value) any {
	switch v.Kind() {
	case reflect.Pointer, reflect.Interface:
		if v.IsNil() {
			return nil
		}
		return toJS(v.Elem())
	case reflect.Bool:
		return v.Bool()
	case reflect.Int, reflect.Int64, reflect.Int32:
		return float64(v.Int())
	case reflect.Float64:
		return v.Float()
	case reflect.String:
		return v.String()
	case reflect.Slice:
		if v.Type().Elem().Kind() == reflect.Struct && v.Type().Elem().Name() != "" &&
			strings.HasPrefix(v.Type().Elem().Name(), "Entry[") {
			o := jsjson.NewObject()
			for i := 0; i < v.Len(); i++ {
				o.Set(v.Index(i).Field(0).String(), toJS(v.Index(i).Field(1)))
			}
			return o
		}
		items := make([]any, v.Len())
		for i := range items {
			items[i] = toJS(v.Index(i))
		}
		return items
	case reflect.Struct:
		if strings.HasPrefix(v.Type().Name(), "Nullable[") {
			if v.FieldByName("Null").Bool() {
				return nil
			}
			return toJS(v.FieldByName("Value"))
		}
		o := jsjson.NewObject()
		for i := 0; i < v.NumField(); i++ {
			f := v.Type().Field(i)
			name, _, _ := strings.Cut(f.Tag.Get("json"), ",")
			value := v.Field(i)
			switch {
			case strings.HasPrefix(f.Type.Name(), "Nullable["):
				if !value.FieldByName("Present").Bool() {
					continue
				}
			case value.Kind() == reflect.Pointer || value.Kind() == reflect.Slice:
				if value.IsNil() && !(f.Type.Name() == "" && name == "maxConcurrentByState") {
					if !strings.Contains(f.Tag.Get("json"), "omitzero") && value.Kind() == reflect.Pointer {
						o.Set(name, nil)
					}
					continue
				}
			case name == "port" && value.Float() == 0:
				continue
			}
			o.Set(name, toJS(value))
		}
		return o
	}
	panic("unexpected kind " + v.Kind().String())
}

func decodeJSON(value any, into any) error {
	return json.Unmarshal(jsjson.MustStringify(value), into)
}
