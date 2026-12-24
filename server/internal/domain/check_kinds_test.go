package domain

import (
	"encoding/json"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func TestAStoredCheckWithoutAKindReadsAndConvertsUnchanged(t *testing.T) {
	var check cstore.DevelopmentCheck
	if err := json.Unmarshal([]byte(`{"name":"unit","command":["npm","test"]}`), &check); err != nil {
		t.Fatal(err)
	}
	if check.Kind != nil || CheckKindOf(check.Kind) != cstore.Other {
		t.Errorf("kind %v", check.Kind)
	}
	registered := RegisteredCheck(check)
	if registered.Kind != nil {
		t.Errorf("registered kind %v", *registered.Kind)
	}
	written, err := json.Marshal(StoredCheck(registered))
	if err != nil || string(written) != `{"command":["npm","test"],"name":"unit"}` {
		t.Errorf("written %s %v", written, err)
	}
	lint := cstore.Lint
	if back := StoredCheck(RegisteredCheck(cstore.DevelopmentCheck{Name: "lint", Command: []string{"x"}, Kind: &lint})); back.Kind == nil || *back.Kind != lint {
		t.Errorf("kind %v", back.Kind)
	}
}
