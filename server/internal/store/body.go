package store

import (
	"bytes"
	"encoding/json"
	"strconv"

	"github.com/haandol/milo/server/internal/domain"
)

// member is one top-level member of a JSON object: its decoded key and the byte range of its value.
type member struct {
	key        string
	valueStart int
	valueEnd   int
}

// objectMembers returns the top-level members of a JSON object in their order, with duplicates kept, and the
// index of the object's closing brace.
func objectMembers(value []byte) ([]member, int, bool) {
	if !json.Valid(value) {
		return nil, 0, false
	}
	i := skipSpace(value, 0)
	if value[i] != '{' {
		return nil, 0, false
	}
	i = skipSpace(value, i+1)
	var members []member
	if value[i] == '}' {
		return members, i, true
	}
	for {
		keyEnd := skipString(value, i)
		var key string
		if err := json.Unmarshal(value[i:keyEnd], &key); err != nil {
			return nil, 0, false
		}
		i = skipSpace(value, keyEnd) + 1 // the colon
		start := skipSpace(value, i)
		end := skipValue(value, start)
		members = append(members, member{key: key, valueStart: start, valueEnd: end})
		i = skipSpace(value, end)
		if value[i] == '}' {
			return members, i, true
		}
		i = skipSpace(value, i+1) // the comma
	}
}

func skipSpace(value []byte, i int) int {
	for i < len(value) && (value[i] == ' ' || value[i] == '\t' || value[i] == '\n' || value[i] == '\r') {
		i++
	}
	return i
}

// skipString returns the index after the string starting at i.
func skipString(value []byte, i int) int {
	for i++; i < len(value); i++ {
		switch value[i] {
		case '\\':
			i++
		case '"':
			return i + 1
		}
	}
	return i
}

// skipValue returns the index after the (valid) value starting at i.
func skipValue(value []byte, i int) int {
	switch value[i] {
	case '"':
		return skipString(value, i)
	case '{', '[':
		depth := 0
		for i < len(value) {
			switch value[i] {
			case '"':
				i = skipString(value, i)
				continue
			case '{', '[':
				depth++
			case '}', ']':
				depth--
				if depth == 0 {
					return i + 1
				}
			}
			i++
		}
		return i
	default:
		for i < len(value) && !bytes.ContainsRune([]byte(",}] \t\n\r"), rune(value[i])) {
			i++
		}
		return i
	}
}

// field returns the raw value of the object's last top-level member named key, as JSON.parse keeps the last.
func field(members []member, value []byte, key string) ([]byte, bool) {
	for i := len(members) - 1; i >= 0; i-- {
		if members[i].key == key {
			return value[members[i].valueStart:members[i].valueEnd], true
		}
	}
	return nil, false
}

func stringField(members []member, value []byte, key string) (string, bool) {
	raw, ok := field(members, value, key)
	if !ok || raw[0] != '"' {
		return "", false
	}
	var text string
	if err := json.Unmarshal(raw, &text); err != nil {
		return "", false
	}
	return text, true
}

// identity returns the document's id and project, which the store keys it by.
func identity(value []byte) (string, string, error) {
	members, _, ok := objectMembers(value)
	if !ok {
		return "", "", fail(domain.InvalidInput)
	}
	id, okID := stringField(members, value, "id")
	project, okProject := stringField(members, value, "projectId")
	if !okID || !okProject {
		return "", "", fail(domain.InvalidInput)
	}
	return id, project, nil
}

// withRevision returns the document with its revision set, as `{...value, revision}` does: an existing
// revision member keeps its place, a missing one is added last, and every other byte stays as given.
func withRevision(value []byte, revision int64) ([]byte, error) {
	members, closing, ok := objectMembers(value)
	if !ok {
		return nil, fail(domain.InvalidInput)
	}
	number := strconv.FormatInt(revision, 10)
	result := make([]byte, 0, len(value)+len(number)+12)
	last := 0
	replaced := false
	for _, m := range members {
		if m.key != "revision" {
			continue
		}
		result = append(result, value[last:m.valueStart]...)
		result = append(result, number...)
		last = m.valueEnd
		replaced = true
	}
	if replaced {
		return append(result, value[last:]...), nil
	}
	at, separator := closing, `"revision":`
	if len(members) > 0 {
		at, separator = members[len(members)-1].valueEnd, `,"revision":`
	}
	result = append(result, value[:at]...)
	result = append(result, separator...)
	result = append(result, number...)
	return append(result, value[at:]...), nil
}

// truthy reports whether the object's top-level member key is truthy as JavaScript judges it.
func truthy(value []byte, key string) bool {
	members, _, ok := objectMembers(value)
	if !ok {
		return false
	}
	raw, ok := field(members, value, key)
	if !ok {
		return false
	}
	switch raw[0] {
	case 'f', 'n':
		return false
	case 't', '{', '[':
		return true
	case '"':
		return len(raw) > 2
	default:
		number, err := strconv.ParseFloat(string(raw), 64)
		return err != nil || number != 0
	}
}
