package routes

import (
	"encoding/json"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The route schemas as the TypeScript routes write them, in the Go rules.
var schemas = map[string]func(value any) (any, bool){
	"revision":   strictOf(Field("revision", PositiveInt())),
	"settlement": strictOf(Field("revision", PositiveInt()), Field("reason", Trimmed(1, 2000))),
	"writeSettlement": strictOf(Field("revision", PositiveInt()), Field("reason", Trimmed(1, 2000)),
		Field("outcome", Optional(Enum("not_applied", "rewritten", "unidentified")))),
	"run": strictOf(Field("kind", Enum("baseline", "ontology", "analysis", "decision", "change")),
		Field("requestId", Default(Nullable(AnyString()), func() any { return nil }))),
	"reviewer": strictOf(Field("identity", Nullable(Trimmed(1, 2048))),
		Field("commitEmails", Default(Array(Email(254), -1, 10), func() any { return []any{} }))),
	"member": strictOf(Field("role", Nullable(Enum("admin", "contributor", "viewer"))), Field("domainExpert", Optional(Boolean()))),
	"feedback": strictOf(Field("targetType", Enum("run", "pull", "policy", "request")), Field("targetId", AnyString()),
		Field("body", String(1, 100000))),
	"validate":   strictOf(Field("revision", PositiveInt()), Field("exampleIds", Array(AnyString(), 1, -1))),
	"reviewMode": strictOf(Field("revision", PositiveInt()), Field("mode", Enum("manual", "display", "apply"))),
	"writeBack":  strictOf(Field("enabled", Boolean()), Field("revision", PositiveInt())),
	"count":      looseOf(Field("after", CoercedCount())),
	"cursor":     looseOf(Field("after", Default(AnyString(), func() any { return "" }))),
	"admin":      strictOf(Field("role", Literal("admin"))),
}

func strictOf(fields ...FieldRule) func(any) (any, bool) {
	return func(value any) (any, bool) {
		out, err := Parse(value, fields...)
		return out, err == nil
	}
}

func looseOf(fields ...FieldRule) func(any) (any, bool) {
	return func(value any) (any, bool) {
		out, err := Loose(value, fields...)
		return out, err == nil
	}
}

// TestRulesParseAsZod compares each recorded input of the route schemas with zod's answer: refused alike, and
// the output the same JSON, key order included.
func TestRulesParseAsZod(t *testing.T) {
	data, err := os.ReadFile("testdata/typescript-input.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Schema string          `json:"schema"`
		Input  json.RawMessage `json:"input"`
		Output json.RawMessage `json:"output"`
	}
	if err := json.Unmarshal(data, &cases); err != nil {
		t.Fatal(err)
	}
	for _, c := range cases {
		input, err := jsjson.ParseBytes(c.Input)
		if err != nil {
			t.Fatal(err)
		}
		out, ok := schemas[c.Schema](input)
		got := "null"
		if ok {
			got = string(jsjson.MustStringify(out))
		}
		want, _ := jsjson.ParseBytes(c.Output)
		if wanted := string(jsjson.MustStringify(want)); got != wanted {
			t.Errorf("%s %s: got %s, want %s", c.Schema, c.Input, got, wanted)
		}
	}
}

// A strict object schema refuses an absent body and every value that is not an object, as zod does.
func TestParseRefusesUndefinedAndNonObjects(t *testing.T) {
	for _, value := range []any{jsjson.Undefined{}, nil, []any{}, "x", float64(1), true} {
		if _, err := Parse(value, Field("revision", PositiveInt())); err == nil {
			t.Errorf("%v was taken", value)
		}
	}
}
