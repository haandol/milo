package factory

import (
	"math"
	"os"
	"strings"
	"testing"

	"encoding/base64"
	"github.com/haandol/milo/server/internal/jsjson"
)

// testdata/parse.json, the recorded TypeScript behavior, holds what the `yaml` package's parse made of every text:
// the front matter of the definition corpus, CI pipelines, and aliases, merge keys, duplicate keys, tags and
// documents at and past its limits, with parse's defaults and, where it differs, with the definition parser's
// options. Every text must be read the same, except the known divergences.

type parseCase struct {
	name, text string
	expected   *jsjson.Object
}

func loadParseCases(t *testing.T) []parseCase {
	t.Helper()
	data, err := os.ReadFile("testdata/parse.json")
	if err != nil {
		t.Fatal(err)
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		t.Fatal(err)
	}
	var cases []parseCase
	for _, item := range parsed.([]any) {
		o := item.(*jsjson.Object)
		name, _ := o.String("name")
		text, _ := o.String("text")
		cases = append(cases, parseCase{name: name, text: text, expected: o})
	}
	return cases
}

// knownParseDivergences are the texts read otherwise than parse reads them, with the reason: the definition
// corpus's known divergences of libyaml's syntax, and documents that declare YAML 1.1, whose schema ReadYAML
// does not read and refuses. Each holds for the text written with CRLF line breaks as well.
var knownParseDivergences = func() map[string]string {
	const compactKey = "a compact explicit key (`? k: v`) followed by lines at the key's indentation"
	const yaml11 = "a %YAML 1.1 document, whose YAML 1.1 schema ReadYAML refuses to read"
	known := map[string]string{
		"definition random 62":                                   compactKey,
		"definition random 787":                                  compactKey,
		"definition random 1566":                                 compactKey,
		"definition random 1611":                                 compactKey,
		"definition random 1761":                                 compactKey,
		"definition random 2206":                                 compactKey,
		"definition random 1127":                                 "a tab before the document's flow collection",
		"definition random 2229":                                 "a tab-only line after an indented top-level block scalar",
		"definition random 2480":                                 "a line `: value` indented past the mapping it belongs to",
		"pipeline GitHub workflow with on as a YAML 1.1 boolean": yaml11,
		"pipeline GitHub workflow with a YAML 1.1 merge key":     yaml11,
		"pipeline GitLab pipeline with a YAML 1.1 merge":         yaml11,
		"merge: YAML 1.1 merge":                                  yaml11,
		"merge: YAML 1.1 booleans":                               yaml11,
		"yaml: directive then YAML 1.1":                          yaml11,
		"yaml: YAML 1.1 then a later version":                    yaml11,
	}
	all := map[string]string{}
	for name, reason := range known {
		all[name], all[name+" (CRLF)"] = reason, reason
	}
	return all
}()

func TestReadYAMLReadsAsParseReads(t *testing.T) {
	cases := loadParseCases(t)
	if len(cases) < 5000 {
		t.Fatalf("the corpus holds %d texts", len(cases))
	}
	failed := 0
	for _, c := range cases {
		var problems []string
		if problem := compareOutcome(c.text, DefaultYAML, c.expected); problem != "" {
			problems = append(problems, "parse: "+problem)
		}
		expected := c.expected
		if definition, ok := c.expected.Object("definition"); ok {
			expected = definition
		}
		if problem := compareOutcome(c.text, DefinitionYAML, expected); problem != "" {
			problems = append(problems, "definition options: "+problem)
		}
		if reason, known := knownParseDivergences[c.name]; known {
			if len(problems) == 0 {
				t.Errorf("%s now agrees (%s): take it off the known divergences", c.name, reason)
			}
			continue
		}
		if len(problems) > 0 {
			failed++
			if failed <= 60 {
				t.Errorf("%s (%q):\n  %s", c.name, clip(c.text), strings.Join(problems, "\n  "))
			}
		}
	}
	if failed > 0 {
		t.Errorf("%d of %d texts differ", failed, len(cases))
	}
}

// compareOutcome reads a text and describes how the outcome differs from the recorded one ({value} or
// {threw}); "" when it does not.
func compareOutcome(text string, options YAMLOptions, expected *jsjson.Object) string {
	value, err := ReadYAML(text, options)
	recorded, read := expected.Get("value")
	threw, _ := expected.String("threw")
	switch {
	case err != nil && read:
		return "refused; parse read " + clip(string(jsjson.MustStringify(recorded)))
	case err != nil:
		return ""
	case !read:
		return "read " + clip(string(jsjson.MustStringify(encodeJS(value, nil)))) + "; parse threw " + threw
	}
	got, want := string(jsjson.MustStringify(encodeJS(value, nil))), string(jsjson.MustStringify(recorded))
	if got != want {
		return "read " + clip(got) + ", parse " + clip(want)
	}
	return ""
}

// identity is what makes a value the same object as another: the backing array of a list, an object pointer.
func identity(v any) any {
	switch v := v.(type) {
	case []any:
		if len(v) > 0 {
			return listKey{&v[0], len(v)}
		}
	case *jsjson.Object:
		return v
	}
	return nil
}

// encodeJS writes a value in the form testdata/parse.json records one.
func encodeJS(v any, ancestors []any) any {
	switch v := v.(type) {
	case nil, bool, string:
		return v
	case jsjson.Undefined:
		return jsjson.NewObject().Set("undefined", true)
	case float64:
		switch {
		case math.IsNaN(v) || math.IsInf(v, 0):
			return jsjson.NewObject().Set("number", numberString(v))
		case v == 0 && math.Signbit(v):
			return jsjson.NewObject().Set("number", "-0")
		}
		return v
	case symbol:
		return jsjson.NewObject().Set("symbol", "Symbol(<<)")
	case *opaque:
		o := jsjson.NewObject().Set("class", v.class)
		if v.class == "Buffer" {
			o.Set("bytes", base64.StdEncoding.EncodeToString(v.bytes))
		}
		return o
	}
	if id := identity(v); id != nil {
		for i, ancestor := range ancestors {
			if ancestor == id {
				return jsjson.NewObject().Set("cycle", float64(len(ancestors)-i))
			}
		}
		ancestors = append(ancestors[:len(ancestors):len(ancestors)], id)
	} else {
		ancestors = append(ancestors[:len(ancestors):len(ancestors)], nil)
	}
	switch v := v.(type) {
	case []any:
		out := make([]any, len(v))
		for i, item := range v {
			out[i] = encodeJS(item, ancestors)
		}
		return out
	case *jsjson.Object:
		entries := []any{}
		for _, key := range v.Keys() {
			item, _ := v.Get(key)
			entries = append(entries, []any{key, encodeJS(item, ancestors)})
		}
		return jsjson.NewObject().Set("object", entries)
	}
	panic("unexpected value")
}

func clip(s string) string {
	if len(s) > 300 {
		return s[:300] + "…"
	}
	return s
}

func TestPlainValueGivesJSONTypes(t *testing.T) {
	value, err := ReadYAML("buffer: !!binary aGk=\ndate: !!timestamp 2001-12-14\nset: !!set {x: ~}\n"+
		"map: !!omap [x: 1]\nsymbol: !!merge <<\nlist: &a [*a]\nshared: &s {k: [1]}\nagain: *s\n", DefaultYAML)
	if err != nil {
		t.Fatal(err)
	}
	plain := PlainValue(value).(*jsjson.Object)
	got := string(jsjson.MustStringify(jsjson.NewObject().
		Set("buffer", member(plain, "buffer")).Set("date", member(plain, "date")).
		Set("set", member(plain, "set")).Set("map", member(plain, "map")).
		Set("shared", member(plain, "shared")).Set("again", member(plain, "again"))))
	if want := `{"buffer":{"0":104,"1":105},"date":{},"set":{},"map":{},"shared":{"k":[1]},"again":{"k":[1]}}`; got != want {
		t.Errorf("plain value %s, want %s", got, want)
	}
	if !isUndefined(member(plain, "symbol")) {
		t.Errorf("symbol became %#v, want undefined", member(plain, "symbol"))
	}
	list := member(plain, "list").([]any)
	if inner, ok := list[0].([]any); !ok || identity(inner) != identity(list) {
		t.Errorf("the list that holds itself became %#v", list)
	}
	if member(plain, "shared") != member(plain, "again") {
		t.Error("the aliased object is no longer shared")
	}
	original := value.(*jsjson.Object)
	if member(original, "shared") == member(plain, "shared") {
		t.Error("the plain value shares an object with the value read")
	}
}
