package sandbox

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"testing"
	"time"
)

// bundledCatalog is a catalog as `codex debug models --bundled` prints it, with the members the runtime changes
// and some it keeps.
const bundledCatalog = `{"models":[
	{"slug":"fixture-1-small","context_window":128000,"max_context_window":128000,"model_messages":null,"base_instructions":"Older instructions."},
	{"slug":"fixture-1","display_name":"Fixture 1","context_window":500000,"max_context_window":872000,
	 "apply_patch_tool_type":"freeform","truncation_policy":{"mode":"tokens","limit":10000},
	 "model_messages":{"instructions_template":"Use rg.\n- Batch reads in one functions.exec call.\nKeep edits small.\n","approvals":{"never":"x"}},
	 "base_instructions":"Use rg.","use_responses_lite":true,"tool_mode":"code_mode_only","multi_agent_version":"v2",
	 "supports_search_tool":true,"experimental_supported_tools":["clock"],"web_search_tool_type":"text_and_image",
	 "additional_speed_tiers":["fast"],"service_tiers":[{"id":"priority"}],"default_service_tier":"priority",
	 "availability_nux":{"message":"New."},"upgrade":{"model":"fixture-2"}}
]}`

func catalogEntry(t *testing.T, model string) map[string]any {
	t.Helper()
	raw, err := ModelCatalog([]byte(bundledCatalog), model)
	if err != nil {
		t.Fatal(err)
	}
	var catalog struct {
		Models []map[string]any `json:"models"`
	}
	if err := json.Unmarshal(raw, &catalog); err != nil {
		t.Fatal(err)
	}
	if len(catalog.Models) != 1 {
		t.Fatalf("the catalog has %d models", len(catalog.Models))
	}
	return catalog.Models[0]
}

func TestTheModelCatalogKnowsAnInferenceProfileByItsModel(t *testing.T) {
	want := map[string]any{
		"slug":                  "eu.openai.fixture-1",
		"display_name":          "Fixture 1",
		"apply_patch_tool_type": "freeform",
		"truncation_policy":     map[string]any{"mode": "tokens", "limit": 10000.0},
		// The window stays below the input length that costs a multiple of the price.
		"context_window":     272000.0,
		"max_context_window": 272000.0,
		// No instruction names a tool the runtime does not offer.
		"model_messages": map[string]any{
			"instructions_template": "Use rg.\nKeep edits small.\n",
			"approvals":             map[string]any{"never": "x"},
		},
		// One agent, whose tools are all in the request's own list and act only through Codex.
		"use_responses_lite":           false,
		"tool_mode":                    "direct",
		"multi_agent_version":          "disabled",
		"supports_search_tool":         false,
		"experimental_supported_tools": []any{},
		"web_search_tool_type":         "text",
		"additional_speed_tiers":       []any{},
		"service_tiers":                []any{},
		"default_service_tier":         nil,
		"availability_nux":             nil,
		"upgrade":                      nil,
	}
	if got := catalogEntry(t, "eu.openai.fixture-1"); !reflect.DeepEqual(got, want) {
		t.Fatalf("entry = %v\nwant %v", got, want)
	}
	// The model's own name, as at its provider's endpoint, gets the same entry.
	if got := catalogEntry(t, "fixture-1"); got["slug"] != "fixture-1" || got["multi_agent_version"] != "disabled" {
		t.Fatalf("entry = %v", got)
	}
	// A smaller window of the model's own stays, and so do instructions without a template.
	small := catalogEntry(t, "us-gov.openai.fixture-1-small")
	if small["context_window"] != 128000.0 || small["base_instructions"] != "Older instructions." {
		t.Fatalf("entry = %v", small)
	}
}

func TestAModelCodexDoesNotBundleGetsNoCatalog(t *testing.T) {
	for _, model := range []string{"global.openai.fixture-2", "global.openai.fixture-1-large", "fixture", "probe"} {
		if raw, err := ModelCatalog([]byte(bundledCatalog), model); raw != nil || err != nil {
			t.Errorf("%s: %s %v", model, raw, err)
		}
	}
	for _, broken := range []string{"", "[]", `{"models":[]}`, `{"models":[{"slug":"fixture-1","context_window":"wide"}]}`} {
		if raw, err := ModelCatalog([]byte(broken), "global.openai.fixture-1"); raw != nil || err == nil {
			t.Errorf("%q: %s %v", broken, raw, err)
		}
	}
}

func TestWritesTheModelCatalogAgainAtARestart(t *testing.T) {
	root := directory(t)
	bundled := filepath.Join(root, "bundled.json")
	if err := os.WriteFile(bundled, []byte(bundledCatalog), 0o444); err != nil {
		t.Fatal(err)
	}
	state := filepath.Join(root, "state")
	for range 2 {
		path, err := WriteModelCatalog(bundled, state, "global.openai.fixture-1")
		if err != nil {
			t.Fatal(err)
		}
		got, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		want, err := ModelCatalog([]byte(bundledCatalog), "global.openai.fixture-1")
		if err != nil || !slices.Equal(got, want) {
			t.Fatalf("catalog = %s %v", got, err)
		}
	}
	if path, err := WriteModelCatalog(bundled, state, "global.openai.fixture-2"); path != "" || err != nil {
		t.Fatalf("an unknown model: %q %v", path, err)
	}
	if _, err := WriteModelCatalog(filepath.Join(root, "missing.json"), state, "global.openai.fixture-1"); err == nil {
		t.Fatal("a missing bundled catalog was accepted")
	}
}

func TestMountsTheModelCatalogReadOnlyForCodexAlone(t *testing.T) {
	f := recordingSandbox(t)
	catalog := filepath.Join(f.root, "catalog.json")
	if err := os.WriteFile(catalog, []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	opts := f.sandbox.Options()
	opts.ModelCatalog = catalog
	sandbox := New(opts)
	workspace := filepath.Join(f.root, "task", "workspace")
	mkdir(t, workspace)
	ctx := context.Background()
	if _, err := sandbox.Codex(ctx, workspace, []string{"--version"}, CodexOptions{Timeout: 10 * time.Second, ReadOnly: true}); err != nil {
		t.Fatal(err)
	}
	session, err := sandbox.CodexSession(ctx, workspace, []string{"app-server"}, SessionOptions{Timeout: 10 * time.Second, OnStdout: func([]byte) {}})
	if err != nil {
		t.Fatal(err)
	}
	session.Wait()
	if _, err := sandbox.Command(ctx, workspace, []string{"true"}, CommandOptions{Timeout: 10 * time.Second}); err != nil {
		t.Fatal(err)
	}
	launches := f.launches()
	if len(launches) != 3 {
		t.Fatalf("launches = %d", len(launches))
	}
	for i, launch := range launches[:2] {
		if got := bound(launch.Args, ModelCatalogPath); got == nil || *got != (binding{"--ro-bind", catalog}) {
			t.Errorf("launch %d: catalog mount = %v", i, got)
		}
	}
	// A hook or a check never sees it.
	if slices.Contains(launches[2].Args, ModelCatalogPath) {
		t.Error("a command sees the model catalog")
	}
	configuration := sandbox.CodexConfiguration(false, "", "", EffortHigh, nil)
	if got := setting(configuration, "model_catalog_json"); got != `model_catalog_json="/run/milo/models.json"` {
		t.Errorf("configuration = %q", got)
	}
	// Nothing else about the isolation changes, and without a catalog nothing names one.
	if want := f.sandbox.CodexConfiguration(false, "", "", EffortHigh, nil); !slices.Equal(configuration[:len(want)], want) || len(configuration) != len(want)+2 {
		t.Errorf("configuration = %q", configuration)
	}
}
