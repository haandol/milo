package store

import (
	"encoding/json"
	"slices"
	"strings"
	"testing"
)

func record(t *testing.T, id, projectID string) json.RawMessage {
	t.Helper()
	value, err := json.Marshal(map[string]any{"id": id, "projectId": projectID, "revision": 0})
	if err != nil {
		t.Fatal(err)
	}
	return value
}

func TestGetManyAnswersTheDocumentsThatExist(t *testing.T) {
	t.Parallel()
	d := newDatabase(t)
	s := d.store()
	for id, projectID := range map[string]string{"e1": "p", "e2": "q"} {
		if _, err := put(testContext(t), s, "runs", record(t, id, projectID), 0); err != nil {
			t.Fatal(err)
		}
	}
	found, err := s.GetMany(testContext(t), "runs", []string{"e2", "missing", "e1", "e2"})
	if err != nil {
		t.Fatal(err)
	}
	keys := make([]string, 0, len(found))
	for key := range found {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	if strings.Join(keys, ",") != "e1,e2" || fields(t, found["e2"])["projectId"] != "q" {
		t.Fatalf("found = %v", found)
	}
	if none, err := s.GetMany(testContext(t), "runs", nil); err != nil || len(none) != 0 {
		t.Fatalf("none = %v, %v", none, err)
	}
}
