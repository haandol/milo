package runtimeplatform

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"strings"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

// Every control is sent as the bytes the TypeScript client sends, or refused before sending as it refuses it: the
// keys in the schema's order whatever order the control lists them in, records in JavaScript's property order,
// and line separators unescaped, so a control near the 64 KiB limit is judged on the same JSON text.
func TestControlRequestsAreTheTypeScriptClientsBytes(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-runtime.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture struct {
		ControlRequests []struct {
			Control json.RawMessage
			Payload *string
			Error   *string
		}
	}
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	if len(fixture.ControlRequests) == 0 {
		t.Fatal("no recorded control requests")
	}
	target := Target{ARN: "arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/milo_fixture", Qualifier: "live",
		Revision: strings.Repeat("a", 40)}
	nearLimit := 0
	for i, c := range fixture.ControlRequests {
		var control rt.RuntimeControl
		if err := json.Unmarshal(c.Control, &control); err != nil {
			t.Fatalf("control %d: %v", i, err)
		}
		payload, err := requestBytes(context.Background(), "session", control, target)
		if c.Error != nil {
			if *c.Error != "invalid_input" {
				t.Fatalf("control %d: unexpected recorded failure %s", i, *c.Error)
			}
			wantFailure(t, err, domain.InvalidInput, true)
			continue
		}
		if err != nil {
			t.Fatalf("control %d (%s) refused: %v", i, control.Operation, err)
		}
		if !bytes.Equal(payload, []byte(*c.Payload)) {
			t.Errorf("control %d (%s) = %s\nwant %s", i, control.Operation, payload, *c.Payload)
		}
		if len(payload) == ControlMaxBytes {
			nearLimit++
		}
	}
	if nearLimit == 0 {
		t.Fatal("no recorded control at the limit")
	}
}
