package gateway

import (
	"bytes"
	"context"
	"encoding/json"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"os"
	"strings"
)

// modelSecretMaxLength is the longest model secret read, in UTF-16 code units.
const modelSecretMaxLength = 64 * 1024

// ParseModelSecret reads the development model secret, a JSON object of exactly an apiKey and the model it
// is for, and returns its key. A secret cannot change the configured model: one for another model, an empty
// or space-containing key, or any other shape is not ready.
func ParseModelSecret(value, expectedModel string) (string, error) {
	notReady := domain.NewError(domain.NotReady)
	if jsjson.DecodedLength(value) > modelSecretMaxLength || strings.TrimFunc(expectedModel, jsjson.IsSpace) == "" {
		return "", notReady
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal([]byte(value), &fields); err != nil || fields == nil || len(fields) != 2 {
		return "", notReady
	}
	key, keyOK := jsonString(fields["apiKey"])
	model, modelOK := jsonString(fields["model"])
	if !keyOK || !modelOK || model != expectedModel {
		return "", notReady
	}
	key = strings.TrimFunc(key, jsjson.IsSpace)
	if key == "" || strings.IndexFunc(key, jsjson.IsSpace) >= 0 {
		return "", notReady
	}
	return key, nil
}

// ModelSecretFileLoader returns a key loader that reads and parses the model secret file on every call. The
// development assembly calls it only after native readiness, never from model code; any failure to read or
// parse the file is not ready.
func ModelSecretFileLoader(path, expectedModel string) func(context.Context) (string, error) {
	return func(context.Context) (string, error) {
		data, err := os.ReadFile(path)
		if err != nil {
			return "", domain.NewError(domain.NotReady)
		}
		return ParseModelSecret(string(bytes.ToValidUTF8(data, []byte("\uFFFD"))), expectedModel)
	}
}

// jsonString decodes raw when it is a JSON string.
func jsonString(raw json.RawMessage) (string, bool) {
	if len(raw) == 0 || raw[0] != '"' {
		return "", false
	}
	var value string
	if err := json.Unmarshal(raw, &value); err != nil {
		return "", false
	}
	return value, true
}
