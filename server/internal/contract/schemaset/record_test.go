package schemaset

import (
	"encoding/json"
	"reflect"
	"testing"
)

type recordHolder struct {
	Tools Record[string] `json:"tools,omitzero"`
}

// A record keeps its entries in the order the JSON states them, as a JavaScript object does, because the
// order can carry meaning (declared language tools come first on the PATH in their order).
func TestRecordKeepsTheOrderTheJSONStates(t *testing.T) {
	var held recordHolder
	if err := json.Unmarshal([]byte(`{"tools":{"python":"3.14","node":"26","go":"1.27"}}`), &held); err != nil {
		t.Fatal(err)
	}
	if got := held.Tools.Keys(); !reflect.DeepEqual(got, []string{"python", "node", "go"}) {
		t.Fatalf("keys = %v", got)
	}
	if value, ok := held.Tools.Get("node"); !ok || value != "26" {
		t.Fatalf("node = %q, %v", value, ok)
	}
	raw, err := json.Marshal(held)
	if err != nil || string(raw) != `{"tools":{"python":"3.14","node":"26","go":"1.27"}}` {
		t.Fatalf("round trip = %s, %v", raw, err)
	}
}

func TestRecordKeepsAbsentAndEmptyApartAndTakesTheLastOfARepeatedKey(t *testing.T) {
	for _, tc := range []struct{ in, out string }{
		{`{}`, `{}`},
		{`{"tools":{}}`, `{"tools":{}}`},
		// JSON.parse keeps a repeated key where it first appeared, with its last value.
		{`{"tools":{"a":"1","b":"2","a":"3"}}`, `{"tools":{"a":"3","b":"2"}}`},
	} {
		var held recordHolder
		if err := json.Unmarshal([]byte(tc.in), &held); err != nil {
			t.Fatalf("%s: %v", tc.in, err)
		}
		if raw, err := json.Marshal(held); err != nil || string(raw) != tc.out {
			t.Errorf("%s round-tripped as %s (%v), want %s", tc.in, raw, err, tc.out)
		}
	}
	var held recordHolder
	if err := json.Unmarshal([]byte(`{"tools":["a"]}`), &held); err == nil {
		t.Error("a list read as a record")
	}
}

func TestRecordSetsAValueInItsPlaceOrLast(t *testing.T) {
	record := Record[int]{{"a", 1}, {"b", 2}}
	record.Set("a", 3)
	record.Set("c", 4)
	if !reflect.DeepEqual(record, Record[int]{{"a", 3}, {"b", 2}, {"c", 4}}) {
		t.Fatalf("record = %v", record)
	}
}
