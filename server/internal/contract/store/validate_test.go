package store

import (
	"reflect"
	"slices"
	"testing"
)

func TestEveryStoreDocumentCompiles(t *testing.T) {
	names, err := set.Names()
	if err != nil || len(names) == 0 {
		t.Fatalf("no store documents: %v", err)
	}
	for _, name := range names {
		if _, err := set.Compile(name); err != nil {
			t.Errorf("%s does not compile: %v", name, err)
		}
	}
}

// Every record kind has a document and a Go type, and nothing else is taken for one.
func TestEveryKindHasADocumentAndAType(t *testing.T) {
	kinds := Kinds()
	contract := reflect.TypeFor[Contract]()
	if len(kinds) != contract.NumField() {
		t.Fatalf("%d kind documents, %d Go types", len(kinds), contract.NumField())
	}
	for _, kind := range kinds {
		if _, err := Empty(kind); err != nil {
			t.Errorf("%s: %v", kind, err)
		}
	}
	if !slices.Contains(kinds, "runs") {
		t.Fatalf("kinds = %v", kinds)
	}
	for _, name := range []string{"definitions/Run", "Run", "unknown"} {
		if err := Validate(name, []byte(`{}`)); err == nil {
			t.Errorf("%s was taken for a record kind", name)
		}
	}
}

func TestValidateRefusesAMalformedRecord(t *testing.T) {
	user := `{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true}`
	var decoded User
	if err := Decode("users", []byte(user), &decoded); err != nil || decoded.Name != "U" {
		t.Fatalf("decoded %+v, %v", decoded, err)
	}
	for label, raw := range map[string]string{
		"extra field":   `{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true,"token":"x"}`,
		"missing field": `{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false}`,
		"wrong type":    `{"id":"u","projectId":"installation","revision":"1","createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true}`,
	} {
		if err := Validate("users", []byte(raw)); err == nil {
			t.Errorf("a user with a %s was accepted", label)
		}
	}
}

// A pass decodes the same records again and again: a body the contract accepted is decoded again without
// validating it, and a refused body is refused every time it is read.
func TestDecodeRemembersOnlyAcceptedBodies(t *testing.T) {
	user := []byte(`{"id":"u-again","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true}`)
	validating := testing.AllocsPerRun(20, func() { _ = set.Validate("users", user) })
	var first User
	if err := Decode("users", user, &first); err != nil || first.ID != "u-again" {
		t.Fatalf("decoded %+v, %v", first, err)
	}
	again := testing.AllocsPerRun(20, func() {
		var decoded User
		if err := Decode("users", user, &decoded); err != nil || decoded.Name != "U" {
			t.Fatalf("decoded %+v, %v", decoded, err)
		}
	})
	if again >= validating {
		t.Fatalf("decoding the body again allocated %v times, validating it once %v", again, validating)
	}
	refused := []byte(`{"id":"u-refused","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false}`)
	for range 2 {
		var decoded User
		if err := Decode("users", refused, &decoded); err == nil {
			t.Fatal("a user without a required field was accepted")
		}
		if err := Validate("users", refused); err == nil {
			t.Fatal("a user without a required field was accepted")
		}
	}
}
