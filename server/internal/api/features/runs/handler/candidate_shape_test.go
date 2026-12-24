package runshandler

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// schemaDirectory is where the runtime contract's documents are.
const schemaDirectory = "../../../../contract/runtime/schema"

// derivedShapes are the shapes of the candidate document and every document it refers to, derived from the
// contract's documents as they are now (see candidateShapes).
func derivedShapes(t *testing.T) *jsjson.Object {
	t.Helper()
	shapes := jsjson.Obj()
	pending := []string{"candidate"}
	var derive func(node any) any
	derive = func(node any) any {
		object, ok := node.(*jsjson.Object)
		if !ok {
			return nil
		}
		if ref, ok := object.String("$ref"); ok {
			name := strings.TrimSuffix(ref, ".json")
			if _, known := shapes.Get(name); !known {
				pending = append(pending, name)
			}
			return jsjson.Obj("ref", name)
		}
		for _, key := range []string{"oneOf", "anyOf"} {
			if alternatives, ok := object.Get(key); ok {
				out := []any{}
				for _, alternative := range alternatives.([]any) {
					out = append(out, derive(alternative))
				}
				return jsjson.Obj("union", out)
			}
		}
		if constant, ok := object.Get("const"); ok {
			return jsjson.Obj("const", constant)
		}
		if items, ok := object.Get("items"); ok {
			return jsjson.Obj("array", derive(items))
		}
		properties, ok := object.Object("properties")
		if !ok {
			return nil
		}
		members := []any{}
		for _, key := range properties.Keys() {
			property, _ := properties.Get(key)
			entry := []any{key, derive(property)}
			if value, ok := property.(*jsjson.Object).Get("default"); ok {
				entry = append(entry, value)
			}
			members = append(members, entry)
		}
		return jsjson.Obj("object", members)
	}
	for len(pending) > 0 {
		name := pending[0]
		pending = pending[1:]
		if _, known := shapes.Get(name); known {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(schemaDirectory, name+".json"))
		if err != nil {
			t.Fatal(err)
		}
		document, err := jsjson.ParseBytes(raw)
		if err != nil {
			t.Fatal(err)
		}
		shapes.Set(name, nil)
		shapes.Set(name, derive(document))
	}
	return shapes
}

// The embedded candidate shapes are the contract's documents as they are now. MILO_UPDATE_SHAPES=1 rewrites them.
func TestCandidateShapesAreCurrent(t *testing.T) {
	derived := string(jsjson.MustStringify(derivedShapes(t))) + "\n"
	if os.Getenv("MILO_UPDATE_SHAPES") == "1" {
		if err := os.WriteFile("candidate_shape.json", []byte(derived), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	if string(candidateShapesJSON) != derived {
		t.Fatal("candidate_shape.json is not the contract's documents; run with MILO_UPDATE_SHAPES=1")
	}
}

// A parsed candidate keeps each object's members in the schema's order and sets a change's executable default,
// as core's candidateSchema.parse answers it.
func TestParsedCandidateOrdersMembersAndSetsDefaults(t *testing.T) {
	value, err := jsjson.Parse(`{"scopeChanged":false,"summary":"s","checks":[{"summary":"","status":"passed",` +
		`"durationMs":1,"exitCode":0,"command":["x"],"name":"test"}],"changes":[{"encoding":"utf8","content":"a",` +
		`"path":"a.md"}],"kind":"change"}`)
	if err != nil {
		t.Fatal(err)
	}
	got := string(jsjson.MustStringify(parsedCandidate(value.(*jsjson.Object))))
	want := `{"kind":"change","changes":[{"path":"a.md","content":"a","encoding":"utf8","executable":false}],` +
		`"checks":[{"name":"test","command":["x"],"exitCode":0,"status":"passed","durationMs":1,"summary":""}],` +
		`"summary":"s","scopeChanged":false}`
	if got != want {
		t.Fatalf("parsed %s\nwant %s", got, want)
	}
}
