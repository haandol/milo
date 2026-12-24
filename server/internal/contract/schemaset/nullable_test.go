package schemaset

import (
	"encoding/json"
	"testing"
)

type nullableHolder struct {
	Revision Nullable[int64] `json:"revision,omitzero"`
}

func TestNullableKeepsAbsentNullAndValueApart(t *testing.T) {
	for _, tc := range []struct{ in, out string }{
		{`{}`, `{}`},
		{`{"revision":null}`, `{"revision":null}`},
		{`{"revision":3}`, `{"revision":3}`},
	} {
		var held nullableHolder
		if err := json.Unmarshal([]byte(tc.in), &held); err != nil {
			t.Fatalf("%s: %v", tc.in, err)
		}
		got, err := json.Marshal(held)
		if err != nil || string(got) != tc.out {
			t.Errorf("%s round-tripped as %s (%v), want %s", tc.in, got, err, tc.out)
		}
	}
	if value, ok := Of[int64](4).Get(); !ok || value != 4 {
		t.Errorf("Of(4).Get() = %d, %v", value, ok)
	}
	if _, ok := Null[int64]().Get(); ok {
		t.Error("a null has a value")
	}
}
