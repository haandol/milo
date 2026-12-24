package schemaset

import (
	"bytes"
	"encoding/json"
	"errors"
)

// Record is a contract object whose keys are data, such as language tools by name, kept in the order its
// JSON states them, as a JavaScript object keeps them: the order can carry meaning, which a Go map would
// lose. Unset (nil) is left out with the omitzero tag; an empty record is written as {}.
type Record[V any] []Entry[V]

// Entry is one key and its value in a Record.
type Entry[V any] struct {
	Key   string
	Value V
}

// Get answers the value of key and whether the record has it.
func (r Record[V]) Get(key string) (V, bool) {
	for _, entry := range r {
		if entry.Key == key {
			return entry.Value, true
		}
	}
	var zero V
	return zero, false
}

// Keys are the record's keys in order.
func (r Record[V]) Keys() []string {
	keys := make([]string, len(r))
	for i, entry := range r {
		keys[i] = entry.Key
	}
	return keys
}

func (r Record[V]) MarshalJSON() ([]byte, error) {
	var b bytes.Buffer
	b.WriteByte('{')
	for i, entry := range r {
		if i > 0 {
			b.WriteByte(',')
		}
		key, err := json.Marshal(entry.Key)
		if err != nil {
			return nil, err
		}
		value, err := json.Marshal(entry.Value)
		if err != nil {
			return nil, err
		}
		b.Write(key)
		b.WriteByte(':')
		b.Write(value)
	}
	b.WriteByte('}')
	return b.Bytes(), nil
}

// UnmarshalJSON reads an object in order. A repeated key keeps its first position and takes its last value,
// as JSON.parse does.
func (r *Record[V]) UnmarshalJSON(data []byte) error {
	if bytes.Equal(bytes.TrimSpace(data), []byte("null")) {
		*r = nil
		return nil
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	token, err := decoder.Token()
	if err != nil {
		return err
	}
	if delimiter, ok := token.(json.Delim); !ok || delimiter != '{' {
		return errors.New("a record is a JSON object")
	}
	record := Record[V]{}
	position := map[string]int{}
	for decoder.More() {
		token, err := decoder.Token()
		if err != nil {
			return err
		}
		key, _ := token.(string)
		var value V
		if err := decoder.Decode(&value); err != nil {
			return err
		}
		if index, seen := position[key]; seen {
			record[index].Value = value
			continue
		}
		position[key] = len(record)
		record = append(record, Entry[V]{key, value})
	}
	if _, err := decoder.Token(); err != nil {
		return err
	}
	*r = record
	return nil
}

// Set gives key its value: in its place when the record has it, otherwise as the last entry.
func (r *Record[V]) Set(key string, value V) {
	for i := range *r {
		if (*r)[i].Key == key {
			(*r)[i].Value = value
			return
		}
	}
	*r = append(*r, Entry[V]{key, value})
}
