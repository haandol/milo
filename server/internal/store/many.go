package store

import (
	"context"
	"encoding/json"
	"slices"
	"strconv"
	"strings"
)

// GetMany returns the documents of kind with the ids, by id; an id without a document has none.
func (s *Store) GetMany(ctx context.Context, kind Kind, ids []string) (map[string]json.RawMessage, error) {
	found := map[string]json.RawMessage{}
	unique := slices.Compact(slices.Sorted(slices.Values(ids)))
	for start := 0; start < len(unique); start += PageSize {
		chunk := unique[start:min(start+PageSize, len(unique))]
		placeholders := make([]string, len(chunk))
		arguments := []any{string(kind)}
		for i, id := range chunk {
			placeholders[i] = "$" + strconv.Itoa(i+2)
			arguments = append(arguments, id)
		}
		values, err := s.bodies(ctx, kind, "SELECT body FROM documents WHERE kind=$1 AND id IN ("+strings.Join(placeholders, ",")+")",
			arguments...)
		if err != nil {
			return nil, err
		}
		for _, value := range values {
			members, _, _ := objectMembers(value)
			id, ok := stringField(members, value, "id")
			if !ok {
				return nil, errStoredBody
			}
			found[id] = value
		}
	}
	return found, nil
}
