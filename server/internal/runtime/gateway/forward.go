package gateway

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/domain"
)

// forwardedTools are the tool types a forwarded request may declare, at the top, in an input item or in a
// namespace; hosted tools such as web search would let the provider act outside the sandbox.
var forwardedTools = map[string]bool{"function": true, "custom": true, "namespace": true}

// forwardBody checks a Responses request and returns the body the gateway forwards: the request's own
// members in their order, with store set to false. It must be a JSON object for model, with an input list,
// not in the background, and with only forwardedTools.
func forwardBody(raw []byte, model string) ([]byte, error) {
	invalid := domain.NewError(domain.InvalidInput)
	if !utf8.Valid(raw) {
		raw = bytes.ToValidUTF8(raw, []byte("\uFFFD"))
	}
	keys, members, err := decodeObject(raw)
	if err != nil {
		return nil, invalid
	}
	if name, ok := jsonString(members["model"]); !ok || name != model {
		return nil, invalid
	}
	if bytes.Equal(members["background"], []byte("true")) || !isArray(members["input"]) {
		return nil, invalid
	}
	if !forwardable(members["tools"]) {
		return nil, invalid
	}
	// An input item can declare tools too (`additional_tools`, `tool_search_output`).
	var items []json.RawMessage
	if err := json.Unmarshal(members["input"], &items); err != nil {
		return nil, invalid
	}
	for _, item := range items {
		if len(item) == 0 || item[0] != '{' {
			continue
		}
		var fields map[string]json.RawMessage
		if json.Unmarshal(item, &fields) != nil || !forwardable(fields["tools"]) {
			return nil, invalid
		}
	}
	if _, present := members["store"]; !present {
		keys = append(keys, "store")
	}
	members["store"] = json.RawMessage("false")
	var out bytes.Buffer
	out.WriteByte('{')
	for index, key := range keys {
		if index > 0 {
			out.WriteByte(',')
		}
		name, err := marshalString(key)
		if err != nil {
			return nil, invalid
		}
		out.Write(name)
		out.WriteByte(':')
		if err := json.Compact(&out, members[key]); err != nil {
			return nil, invalid
		}
	}
	out.WriteByte('}')
	return out.Bytes(), nil
}

// forwardable reports whether a tools member is absent, null or a list of only forwardedTools, the members of
// each namespace included.
func forwardable(tools json.RawMessage) bool {
	if len(tools) == 0 || bytes.Equal(tools, []byte("null")) {
		return true
	}
	var list []json.RawMessage
	if !isArray(tools) || json.Unmarshal(tools, &list) != nil {
		return false
	}
	for _, tool := range list {
		var fields map[string]json.RawMessage
		if len(tool) == 0 || tool[0] != '{' || json.Unmarshal(tool, &fields) != nil {
			return false
		}
		if kind, ok := jsonString(fields["type"]); !ok || !forwardedTools[kind] || !forwardable(fields["tools"]) {
			return false
		}
	}
	return true
}

// decodeObject decodes a JSON object into its member names in first-seen order and their raw values, a
// later duplicate replacing the earlier value as JSON.parse does.
func decodeObject(raw []byte) ([]string, map[string]json.RawMessage, error) {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	open, err := decoder.Token()
	if err != nil {
		return nil, nil, err
	}
	if open != json.Delim('{') {
		return nil, nil, errNotObject
	}
	var keys []string
	members := map[string]json.RawMessage{}
	for decoder.More() {
		token, err := decoder.Token()
		if err != nil {
			return nil, nil, err
		}
		key, ok := token.(string)
		if !ok {
			return nil, nil, errNotObject
		}
		var value json.RawMessage
		if err := decoder.Decode(&value); err != nil {
			return nil, nil, err
		}
		if _, seen := members[key]; !seen {
			keys = append(keys, key)
		}
		members[key] = bytes.TrimSpace(value)
	}
	if _, err := decoder.Token(); err != nil {
		return nil, nil, err
	}
	if _, err := decoder.Token(); !errors.Is(err, io.EOF) {
		return nil, nil, errNotObject
	}
	return keys, members, nil
}

var errNotObject = errors.New("not a JSON object")

func isArray(raw json.RawMessage) bool { return len(raw) > 0 && raw[0] == '[' }

// marshalString encodes a member name without HTML escaping, as JSON.stringify writes it.
func marshalString(value string) ([]byte, error) {
	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(value); err != nil {
		return nil, err
	}
	return bytes.TrimSuffix(out.Bytes(), []byte("\n")), nil
}
