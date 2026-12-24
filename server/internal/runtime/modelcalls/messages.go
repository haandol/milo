package modelcalls

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// inlineReasoning matches reasoning a model writes inline into its text, with its tags, up to its closing tag
// or the end of the text. Tag names match in ASCII case only, as the reference implementation's matching does.
var inlineReasoning = regexp.MustCompile(func() string {
	alternatives := make([]string, 0, 3)
	for _, tag := range []string{"think", "thinking", "reasoning"} {
		alternatives = append(alternatives, `<`+asciiFold(tag)+`>(?s:.*?)(?:</`+asciiFold(tag)+`>|$)`)
	}
	return strings.Join(alternatives, "|")
}())

func asciiFold(word string) string {
	var b strings.Builder
	for _, c := range word {
		b.WriteString("[" + strings.ToLower(string(c)) + strings.ToUpper(string(c)) + "]")
	}
	return b.String()
}

func length(value string) int64 { return int64(jsjson.Length(value)) }

func label(value any, fallback string) string {
	if s, ok := value.(string); ok && s != "" {
		return prefix(s, 200)
	}
	return fallback
}

func identifier(value any) *string {
	if s, ok := value.(string); ok && s != "" {
		id := prefix(s, 200)
		return &id
	}
	return nil
}

// serialized is a value as text: a string as it is, nothing as empty, anything else as JSON.
func serialized(value any, present bool) string {
	if s, ok := value.(string); ok {
		return s
	}
	if !present || value == nil {
		return ""
	}
	return stringify(value)
}

// item is one recorded message: its metadata, and the content it was read from, which only identifies it
// within the round (see Recorder) and is never kept.
type item struct {
	message Message
	content []string
}

// texts are the text parts of a text value without the reasoning written inline into it.
func texts(value any) []string {
	s, ok := value.(string)
	if !ok {
		return nil
	}
	if content := inlineReasoning.ReplaceAllLiteralString(s, ""); content != "" {
		return []string{content}
	}
	return nil
}

// contentTexts are the texts of a message's content; images, files and reasoning text are not read.
func contentTexts(value any) []string {
	if _, ok := value.(string); ok {
		return texts(value)
	}
	list, ok := value.([]any)
	if !ok {
		return nil
	}
	var result []string
	for _, part := range list {
		kind, _ := get(part, "type")
		switch kind {
		case "input_text", "output_text", "text":
			text, _ := get(part, "text")
			result = append(result, texts(text)...)
		case "refusal":
			refusal, _ := get(part, "refusal")
			result = append(result, texts(refusal)...)
		}
	}
	return result
}

// toolOutput is what a tool answered: its texts, or its structured output as JSON.
func toolOutput(value any, present bool) string {
	list, ok := value.([]any)
	if !ok {
		return serialized(value, present)
	}
	var result []string
	for _, part := range list {
		if text, _ := get(part, "text"); text != nil {
			if s, ok := text.(string); ok && s != "" {
				result = append(result, s)
			}
		}
	}
	return strings.Join(result, "\n")
}

func message(role Role, parts []Part, content []string) (item, bool) {
	if len(parts) == 0 {
		return item{}, false
	}
	if len(parts) > MessagePartsMax {
		parts = parts[:MessagePartsMax]
	}
	return item{message: Message{Role: role, Parts: parts}, content: append([]string{string(role)}, content...)}, true
}

// itemMessage is one Responses API item as a message with the OpenTelemetry GenAI roles and parts, as
// metadata. Reasoning items, hosted tool items and anything else are not recorded.
func itemMessage(value any) (item, bool) {
	if _, ok := value.(*object); !ok {
		return item{}, false
	}
	// A missing or null type is a message when the item has a role.
	kind := property(value, "type")
	if kind == nil && truthy(property(value, "role")) {
		kind = "message"
	}
	callID := func() *string {
		id := property(value, "call_id")
		if id == nil {
			id = property(value, "id")
		}
		return identifier(id)
	}
	text := func(id *string) string {
		if id == nil {
			return ""
		}
		return *id
	}
	switch kind {
	case "message":
		var role Role
		switch r, _ := get(value, "role"); r {
		case "assistant":
			role = Assistant
		case "user":
			role = User
		case "system", "developer":
			role = System
		default:
			return item{}, false
		}
		content, _ := get(value, "content")
		var parts []Part
		said := contentTexts(content)
		for _, text := range said {
			parts = append(parts, Part{Type: TextPart, Length: length(text)})
		}
		return message(role, parts, said)
	case "function_call", "custom_tool_call", "local_shell_call":
		name, _ := get(value, "name")
		fallback := "tool"
		field := "action"
		switch kind {
		case "local_shell_call":
			fallback = "local_shell"
		case "function_call":
			field = "arguments"
		case "custom_tool_call":
			field = "input"
		}
		raw, present := get(value, field)
		arguments := serialized(raw, present)
		part := Part{Type: ToolCallPart, ID: callID(), Name: label(name, fallback), Length: length(arguments)}
		part.Files, part.OmittedFiles = changedFiles(raw, arguments)
		return message(Assistant, []Part{part}, []string{"call", text(part.ID), part.Name, arguments})
	case "function_call_output", "custom_tool_call_output", "local_shell_call_output":
		raw, present := get(value, "output")
		output := toolOutput(raw, present)
		part := Part{Type: ToolCallResponsePart, ID: callID(), Length: length(output), ExitCode: exitCode(raw, output)}
		return message(Tool, []Part{part}, []string{"answer", text(part.ID), output})
	}
	return item{}, false
}

// messages are the recorded messages of a list of items; anything but a list has none.
func messages(items any) []item {
	list, ok := items.([]any)
	if !ok {
		return nil
	}
	var result []item
	for _, value := range list {
		if m, ok := itemMessage(value); ok {
			result = append(result, m)
		}
	}
	return result
}

// fingerprint identifies a message by the content it was read from, so a later request that repeats it is
// known without keeping its content.
func fingerprint(m item) string {
	raw, err := json.Marshal(m.content)
	if err != nil {
		return ""
	}
	sum := sha256.Sum256(raw)
	return hex.EncodeToString(sum[:])
}

func fingerprints(items []item) []string {
	result := make([]string, len(items))
	for i, m := range items {
		result[i] = fingerprint(m)
	}
	return result
}

func metadata(items []item) []Message {
	result := make([]Message, len(items))
	for i, m := range items {
		result[i] = m.message
	}
	return result
}
