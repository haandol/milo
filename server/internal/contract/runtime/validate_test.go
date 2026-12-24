package runtime

import (
	"encoding/json"
	"testing"
)

func TestValidateAcceptsAndRefusesRuntimeControl(t *testing.T) {
	probe := []byte(`{"version":1,"operation":"probe","expectedRevision":"` + sha(40) + `"}`)
	if err := Validate("runtimeControl", probe); err != nil {
		t.Fatalf("a probe the contract allows was refused: %v", err)
	}
	var control RuntimeControl
	if err := Decode("runtimeControl", probe, &control); err != nil || control.Operation != "probe" {
		t.Fatalf("decoded %+v, %v", control, err)
	}
	for name, raw := range map[string]string{
		"unknown operation": `{"version":1,"operation":"explode","expectedRevision":"` + sha(40) + `"}`,
		"other version":     `{"version":2,"operation":"probe","expectedRevision":"` + sha(40) + `"}`,
		"extra field":       `{"version":1,"operation":"probe","expectedRevision":"` + sha(40) + `","extra":true}`,
		"not JSON":          `{`,
	} {
		if err := Validate("runtimeControl", []byte(raw)); err == nil {
			t.Errorf("%s was accepted", name)
		}
	}
}

func TestEveryContractDocumentCompiles(t *testing.T) {
	entries, err := documents.ReadDir("schema")
	if err != nil || len(entries) == 0 {
		t.Fatalf("no contract documents: %v", err)
	}
	for _, entry := range entries {
		name := entry.Name()[:len(entry.Name())-len(".json")]
		// An empty object is enough to compile the document; whether it validates depends on the contract.
		if err := Validate(name, json.RawMessage(`{}`)); err != nil {
			if _, compileFailed := err.(interface{ Unwrap() error }); compileFailed && contains(err.Error(), "contract "+name) {
				t.Errorf("%s does not compile: %v", name, err)
			}
		}
	}
}

func sha(n int) string {
	out := make([]byte, n)
	for i := range out {
		out[i] = 'a'
	}
	return string(out)
}

func contains(s, sub string) bool {
	for i := 0; i+len(sub) <= len(s); i++ {
		if s[i:i+len(sub)] == sub {
			return true
		}
	}
	return false
}
