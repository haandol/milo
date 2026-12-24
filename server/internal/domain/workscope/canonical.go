package workscope

import (
	"encoding/json"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"slices"
)

// jsValue is a contract value as JSON writes it, read back as a JavaScript JSON value. A contract type always
// encodes, so an error here is a programming error.
func jsValue(value any) any {
	data, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		panic(err)
	}
	return parsed
}

func stringify(value any) string { return string(jsjson.MustStringify(value)) }

// canonical orders a JSON value so that object key order and list order carry no meaning: an object's keys by
// the root collation and a list's elements by the root collation of their JSON, both stably. Keys named in
// skip are left out at every depth.
func canonical(value any, skip ...string) any {
	switch v := value.(type) {
	case []any:
		items := make([]any, len(v))
		texts := make([]string, len(v))
		for i, item := range v {
			items[i] = canonical(item, skip...)
		}
		for i, item := range items {
			texts[i] = stringify(item)
		}
		order := make([]int, len(items))
		for i := range order {
			order[i] = i
		}
		slices.SortStableFunc(order, func(a, b int) int { return js.LocaleCompare(texts[a], texts[b]) })
		sorted := make([]any, len(items))
		for i, at := range order {
			sorted[i] = items[at]
		}
		return sorted
	case *jsjson.Object:
		if v == nil {
			return nil
		}
		var keys []string
		for _, key := range v.Keys() {
			if !slices.Contains(skip, key) {
				keys = append(keys, key)
			}
		}
		slices.SortStableFunc(keys, js.LocaleCompare)
		object := jsjson.NewObject()
		for _, key := range keys {
			item, _ := v.Get(key)
			object.Set(key, canonical(item, skip...))
		}
		return object
	}
	return value
}

// unique reports whether no value repeats.
func unique[T comparable](values []T) bool {
	seen := make(map[T]bool, len(values))
	for _, value := range values {
		if seen[value] {
			return false
		}
		seen[value] = true
	}
	return true
}

// dedupe keeps the first occurrence of each problem, in order. It never returns nil.
func dedupe(problems []string) []string {
	seen := make(map[string]bool, len(problems))
	out := make([]string, 0, len(problems))
	for _, problem := range problems {
		if !seen[problem] {
			seen[problem] = true
			out = append(out, problem)
		}
	}
	return out
}

// orderedSet is a set that remembers the order its members were first added.
type orderedSet struct {
	members map[string]bool
	order   []string
}

func newOrderedSet() *orderedSet { return &orderedSet{members: map[string]bool{}} }

func (s *orderedSet) add(value string) {
	if !s.members[value] {
		s.members[value] = true
		s.order = append(s.order, value)
	}
}

func (s *orderedSet) has(value string) bool { return s.members[value] }
