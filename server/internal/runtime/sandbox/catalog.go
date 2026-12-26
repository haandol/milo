package sandbox

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// ModelCatalogPath is where Codex reads the catalog entry of the installation's model inside the isolation.
const ModelCatalogPath = "/run/milo/models.json"

// maxContextWindow keeps a conversation below the input length from which a model costs a multiple of its
// price for the whole request. Codex compacts the conversation before it instead.
const maxContextWindow = 272_000

// codeModeTool is the tool of Codex's code mode, which the catalog turns off.
const codeModeTool = "functions.exec"

// ModelCatalog is the Codex model catalog of one model, made from the catalog bundled with the pinned Codex, or
// nil for a model that Codex does not bundle, which then runs with Codex's fallback metadata.
//
// Codex finds a model's metadata by its OpenAI name, so without this it does not know an inference profile such
// as `<geography>.openai.<name>` and falls back to generic metadata without the patch tool. The entry keeps the
// model's own instructions and limits and changes only what the runtime does not provide: the model gateway
// forwards only tools the request itself declares and none of Codex's private headers, a task runs one agent,
// and nobody answers it while it works.
func ModelCatalog(bundled []byte, model string) ([]byte, error) {
	var catalog struct {
		Models []map[string]json.RawMessage `json:"models"`
	}
	if err := json.Unmarshal(bundled, &catalog); err != nil {
		return nil, fmt.Errorf("read the bundled model catalog: %w", err)
	}
	if len(catalog.Models) == 0 {
		return nil, fmt.Errorf("read the bundled model catalog: it has no model")
	}
	name := model
	if _, after, found := strings.Cut(model, ".openai."); found {
		name = after
	}
	for _, entry := range catalog.Models {
		var slug string
		if json.Unmarshal(entry["slug"], &slug) != nil || slug != name {
			continue
		}
		if err := adapt(entry, model); err != nil {
			return nil, fmt.Errorf("adapt the catalog entry of %s: %w", slug, err)
		}
		return json.Marshal(map[string]any{"models": []any{entry}})
	}
	return nil, nil
}

// adapt makes a bundled entry the one this runtime uses for model.
func adapt(entry map[string]json.RawMessage, model string) error {
	window := int64(maxContextWindow)
	if raw, present := entry["context_window"]; present {
		var own *int64
		if err := json.Unmarshal(raw, &own); err != nil {
			return fmt.Errorf("context window: %w", err)
		}
		if own != nil {
			window = min(window, *own)
		}
	}
	messages := map[string]json.RawMessage{}
	if raw, present := entry["model_messages"]; present {
		if err := json.Unmarshal(raw, &messages); err != nil {
			return fmt.Errorf("model messages: %w", err)
		}
	}
	if raw, present := messages["instructions_template"]; present {
		var template *string
		if err := json.Unmarshal(raw, &template); err != nil {
			return fmt.Errorf("instructions: %w", err)
		}
		if template != nil {
			text, err := json.Marshal(withoutCodeMode(*template))
			if err != nil {
				return err
			}
			messages["instructions_template"] = text
			// The older copy of the same instructions, which Codex reads only without a template.
			delete(entry, "base_instructions")
		}
	}
	for key, value := range map[string]any{
		"slug":               model,
		"context_window":     window,
		"max_context_window": window,
		"model_messages":     messages,
		// The lite request form needs a private header, and moves the tools into the input.
		"use_responses_lite": false,
		// Tools are called directly, not from JavaScript that a further host process runs.
		"tool_mode": "direct",
		// The entry's own value overrides features.multi_agent=false.
		"multi_agent_version": "disabled",
		// Tool search is a tool of the provider, which the gateway refuses, and the others wait for a person.
		"supports_search_tool":         false,
		"experimental_supported_tools": []string{},
		"web_search_tool_type":         "text",
		// Tiers with another price are never chosen by default.
		"additional_speed_tiers": []string{},
		"service_tiers":          []string{},
		"default_service_tier":   nil,
		"availability_nux":       nil,
		"upgrade":                nil,
	} {
		raw, err := json.Marshal(value)
		if err != nil {
			return err
		}
		entry[key] = raw
	}
	return nil
}

// withoutCodeMode drops the instruction lines about the code mode tool, which this runtime does not offer.
func withoutCodeMode(instructions string) string {
	var b strings.Builder
	for line := range strings.Lines(instructions) {
		if !strings.Contains(line, codeModeTool) {
			b.WriteString(line)
		}
	}
	return b.String()
}

// WriteModelCatalog writes the model's catalog into directory from the bundled catalog file, and returns its
// path for Options.ModelCatalog; empty for a model that Codex does not bundle.
func WriteModelCatalog(bundled, directory, model string) (string, error) {
	raw, err := os.ReadFile(bundled)
	if err != nil {
		return "", fmt.Errorf("read the bundled model catalog: %w", err)
	}
	catalog, err := ModelCatalog(raw, model)
	if err != nil || catalog == nil {
		return "", err
	}
	if err := os.MkdirAll(directory, 0o700); err != nil {
		return "", fmt.Errorf("write the model catalog: %w", err)
	}
	path := filepath.Join(directory, "codex-model-catalog.json")
	if err := os.WriteFile(path, catalog, 0o600); err != nil {
		return "", fmt.Errorf("write the model catalog: %w", err)
	}
	return path, nil
}
