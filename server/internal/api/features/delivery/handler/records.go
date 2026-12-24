package deliveryhandler

import (
	"encoding/json"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Record is a record as the store keeps it (see deliveryrecords.Record).
type Record[T any] = deliveryrecords.Record[T]

// The records the delivery service reads and writes.
type (
	Pull      = Record[cstore.PullsClass]
	Run       = Record[cstore.RunsClass]
	Operation = Record[cstore.Operation]
)

func fail(code domain.Code) error { return domain.NewError(code) }

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// jsonObject is a contract value as the JSON object of its generated type.
func jsonObject(value any) *jsjson.Object {
	raw, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	parsed, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	object, _ := parsed.(*jsjson.Object)
	return object
}

// changeObject is a file change as core writes one: path, content, encoding and, when stated, executable.
func changeObject(change cstore.FileChange) *jsjson.Object {
	var content any
	if change.Content != nil {
		content = *change.Content
	}
	object := jsjson.Obj("path", change.Path, "content", content, "encoding", string(change.Encoding))
	if change.Executable != nil {
		object.Set("executable", *change.Executable)
	}
	return object
}

func changeObjects(changes []cstore.FileChange) []any {
	objects := make([]any, len(changes))
	for i, change := range changes {
		objects[i] = changeObject(change)
	}
	return objects
}

// fileChanges are file changes as JSON values (a record's) as their contract values.
func fileChanges(values []any) ([]cstore.FileChange, error) {
	var changes []cstore.FileChange
	if err := json.Unmarshal(jsjson.MustStringify(values), &changes); err != nil {
		return nil, err
	}
	return changes, nil
}

func items(value any) []any {
	list, _ := value.([]any)
	return list
}

// canonical is a JSON value's text with every object's keys sorted, so two values are the same whatever order
// their keys were written in.
func canonical(value any) string {
	var b strings.Builder
	var write func(value any)
	write = func(value any) {
		switch v := value.(type) {
		case *jsjson.Object:
			keys := v.Keys()
			slices.Sort(keys)
			b.WriteByte('{')
			first := true
			for _, key := range keys {
				item, _ := v.Get(key)
				if _, undefined := item.(jsjson.Undefined); undefined {
					continue
				}
				if !first {
					b.WriteByte(',')
				}
				first = false
				b.Write(jsjson.AppendQuote(nil, key))
				b.WriteByte(':')
				write(item)
			}
			b.WriteByte('}')
		case []any:
			b.WriteByte('[')
			for i, item := range v {
				if i > 0 {
					b.WriteByte(',')
				}
				write(item)
			}
			b.WriteByte(']')
		case jsjson.Undefined:
			b.WriteString("null")
		default:
			b.Write(jsjson.MustStringify(v))
		}
	}
	write(value)
	return b.String()
}

// same reports whether two records hold the same values: what a TypeScript hash comparison of a record and its
// next value establishes, without depending on the order the provider's answer lists its keys in.
func same(a, b any) bool { return canonical(a) == canonical(b) }

// nullText is a nullable text as a JSON value: nil for null.
func nullText(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// orNullMember is `record.key ?? null`.
func orNullMember(object *jsjson.Object, key string) any {
	if object == nil {
		return nil
	}
	return orNull(member(object, key))
}
