package main

import (
	"bytes"
	"context"
	"errors"
	"strings"
	"testing"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
)

func text(value string) *string { return &value }

// runtime-check reports each tool's readiness the probe found, versions included, and succeeds only when every
// one is ready; a probe that cannot be asked fails with nothing reported.
func TestRuntimeCheckReportsTheProbesReadiness(t *testing.T) {
	t.Parallel()
	ready := runtimeplatform.ToolReadiness{Runtime: true, Codex: text("codex-1"), AdrWriter: text("adr-1"),
		OntologyWriter: text("ontology-1"), ModelConfigured: true}
	var out bytes.Buffer
	if err := runtimeCheck(t.Context(), func(context.Context) (runtimeplatform.ToolReadiness, error) { return ready, nil }, &out); err != nil {
		t.Fatal(err)
	}
	for _, version := range []string{"codex-1", "adr-1", "ontology-1"} {
		if !strings.Contains(out.String(), version) {
			t.Errorf("output %q has no %q", out.String(), version)
		}
	}
	missing := func(change func(*runtimeplatform.ToolReadiness)) runtimeplatform.ToolReadiness {
		readiness := ready
		change(&readiness)
		return readiness
	}
	for name, readiness := range map[string]runtimeplatform.ToolReadiness{
		"unreachable":     runtimeplatform.Unavailable(),
		"no runtime":      missing(func(r *runtimeplatform.ToolReadiness) { r.Runtime = false }),
		"no model":        missing(func(r *runtimeplatform.ToolReadiness) { r.ModelConfigured = false }),
		"no codex":        missing(func(r *runtimeplatform.ToolReadiness) { r.Codex = nil }),
		"no ADR writer":   missing(func(r *runtimeplatform.ToolReadiness) { r.AdrWriter = nil }),
		"no ontology one": missing(func(r *runtimeplatform.ToolReadiness) { r.OntologyWriter = nil }),
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			var out bytes.Buffer
			err := runtimeCheck(t.Context(), func(context.Context) (runtimeplatform.ToolReadiness, error) { return readiness, nil }, &out)
			if !errors.Is(err, errNotReady) || out.Len() == 0 {
				t.Fatalf("%v with output %q", err, out.String())
			}
		})
	}
	unasked := errors.New("not assembled")
	out.Reset()
	if err := runtimeCheck(t.Context(), func(context.Context) (runtimeplatform.ToolReadiness, error) {
		return runtimeplatform.ToolReadiness{}, unasked
	}, &out); !errors.Is(err, unasked) || out.Len() != 0 {
		t.Fatalf("%v with output %q", err, out.String())
	}
}
