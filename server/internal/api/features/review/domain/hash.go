package reviewdomain

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"slices"
)

// hash is the TypeScript server's hash: the SHA-256 (hex) of a string, or of JSON.stringify of any other
// JSON value (see jsjson).
func hash(value any) string {
	text, ok := value.(string)
	if !ok {
		text = string(jsjson.MustStringify(value))
	}
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// tree reads JSON as JSON.parse does, keeping its key order; nil (JSON null) for empty or unreadable input.
func tree(raw []byte) any {
	if len(raw) == 0 {
		return nil
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil
	}
	return value
}

// treeOf is the JSON value of a Go value as encoding/json writes it.
func treeOf(value any) any {
	raw, err := json.Marshal(value)
	if err != nil {
		return nil
	}
	return tree(raw)
}

// member is a key's value of a JSON object, Undefined when the value is no object or lacks the key.
func member(value any, keys ...string) any {
	for _, key := range keys {
		object, ok := value.(*jsjson.Object)
		if !ok || object == nil {
			return jsjson.Undefined{}
		}
		next, has := object.Get(key)
		if !has {
			return jsjson.Undefined{}
		}
		value = next
	}
	return value
}

// orNull is value, or null when it is undefined (`value ?? null` of a value that is never null-ish otherwise).
func orNull(value any) any {
	if _, undefined := value.(jsjson.Undefined); undefined {
		return nil
	}
	return value
}

// EvidencePayload is the evidence text of a JSON value: its JSON with every object's keys sorted by
// localeCompare, since key order is transport detail, while array order and every supplied value remain part
// of the evidence.
func EvidencePayload(value any) string {
	var canonical func(item any) any
	canonical = func(item any) any {
		switch v := item.(type) {
		case []any:
			items := make([]any, len(v))
			for i, element := range v {
				items[i] = canonical(element)
			}
			return items
		case *jsjson.Object:
			if v == nil {
				return nil
			}
			keys := slices.Clone(v.Keys())
			slices.SortStableFunc(keys, js.LocaleCompare)
			sorted := jsjson.NewObject()
			for _, key := range keys {
				element, _ := v.Get(key)
				sorted.Set(key, canonical(element))
			}
			return sorted
		}
		return item
	}
	return string(jsjson.MustStringify(canonical(value)))
}
