package main

import (
	"encoding/json"
	"testing"

	"github.com/haandol/milo/server/internal/contract/schemaset"
)

func TestSameJSONKeepsAbsentNullAndEmptyApart(t *testing.T) {
	for _, tc := range []struct {
		original, encoded string
		same              bool
	}{
		{`{"a":1,"b":[2]}`, `{"b":[2],"a":1}`, true},
		{`{"a":null}`, `{}`, false},
		{`{}`, `{"a":null}`, false},
		{`{"a":[]}`, `{}`, false},
		{`{"a":[]}`, `{"a":null}`, false},
		{`{"a":{}}`, `{"a":null}`, false},
		{`{"a":1}`, `{"a":1.5}`, false},
	} {
		if err := sameJSON([]byte(tc.original), []byte(tc.encoded)); (err == nil) != tc.same {
			t.Errorf("%s against %s: %v", tc.original, tc.encoded, err)
		}
	}
}

type inner struct {
	Tools schemaset.Record[string] `json:"tools,omitzero"`
}

type ordered struct {
	Tools schemaset.Record[string]                   `json:"tools,omitzero"`
	Inner schemaset.Nullable[inner]                  `json:"inner,omitzero"`
	List  []schemaset.Record[int]                    `json:"list,omitzero"`
	Map   map[string]string                          `json:"map,omitzero"`
	Deep  schemaset.Record[schemaset.Record[string]] `json:"deep,omitzero"`
}

func TestRecordOrderFindsAReorderedRecordOrAMap(t *testing.T) {
	check := func(raw string, value ordered) error {
		if err := json.Unmarshal([]byte(raw), &value); err != nil {
			t.Fatal(err)
		}
		return recordOrder(&value, []byte(raw))
	}
	if err := check(`{"tools":{"b":"1","a":"2"},"inner":{"tools":{"z":"1","y":"2"}},"list":[{"q":1,"p":2}],"deep":{"k":{"n":"1","m":"2"}}}`, ordered{}); err != nil {
		t.Fatalf("records read in order: %v", err)
	}
	raw := `{"deep":{"k":{"n":"1","m":"2"}}}`
	var decoded ordered
	if err := json.Unmarshal([]byte(raw), &decoded); err != nil {
		t.Fatal(err)
	}
	decoded.Deep[0].Value = schemaset.Record[string]{{Key: "m", Value: "2"}, {Key: "n", Value: "1"}}
	if err := recordOrder(&decoded, []byte(raw)); err == nil {
		t.Error("a nested record in another order passed")
	}
	if err := check(`{"map":{"b":"1","a":"2"}}`, ordered{}); err == nil {
		t.Error("a map passed for a record of two keys")
	}
}
