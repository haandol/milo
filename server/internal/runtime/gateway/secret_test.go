package gateway_test

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/gateway"
)

func TestValidatesJSONModelSecretsPreservesExpectedModelIdentityAndReportsEmptySetupAsNotReady(t *testing.T) {
	key, err := gateway.ParseModelSecret(`{"apiKey":"test-key","model":"fixture-model"}`, "fixture-model")
	if err != nil || key != "test-key" {
		t.Fatalf("key = %q, %v", key, err)
	}
	for _, value := range []string{
		``,
		`{}`,
		`{"apiKey":"","model":"fixture-model"}`,
		`{"apiKey":"test-key","model":"other-model"}`,
		`test-key`,
	} {
		if _, err := gateway.ParseModelSecret(value, "fixture-model"); code(err) != domain.NotReady {
			t.Fatalf("%q: %v", value, err)
		}
	}
	path := filepath.Join(t.TempDir(), "model-secret.json")
	if err := os.WriteFile(path, []byte(`{"apiKey":"","model":"fixture-model"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	load := gateway.ModelSecretFileLoader(path, "fixture-model")
	if _, err := load(t.Context()); code(err) != domain.NotReady {
		t.Fatalf("an empty key: %v", err)
	}
	if err := os.WriteFile(path, []byte(`{"apiKey":"configured-test-key","model":"fixture-model"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if key, err := load(t.Context()); err != nil || key != "configured-test-key" {
		t.Fatalf("key = %q, %v", key, err)
	}
}
