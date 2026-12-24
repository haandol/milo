package routereplay

import (
	"encoding/json"
	"slices"
	"testing"

	sourceport "github.com/haandol/milo/server/internal/connectors/source"
)

func recorded(operation, input string) SourceCall {
	return SourceCall{Operation: operation, Credential: json.RawMessage(`{"token":"t"}`), Input: json.RawMessage(input),
		Answer: json.RawMessage(`null`)}
}

func takeOf(s *Source, operation, input string) error {
	_, err := s.take(operation, sourceport.Credential{Token: "t"}, func(call SourceCall) string {
		if string(call.Input) != input {
			return "input " + input + ", TypeScript sent " + string(call.Input)
		}
		return ""
	})
	return err
}

// Reads made in another order than the TypeScript ones match their recorded calls by operation and arguments,
// each taken once.
func TestReadsMatchOutOfOrder(t *testing.T) {
	s := NewSource(t, []SourceCall{recorded("readBranch", `["a"]`), recorded("readBranch", `["b"]`), recorded("snapshot", `["x"]`)})
	for _, call := range [][2]string{{"snapshot", `["x"]`}, {"readBranch", `["b"]`}, {"readBranch", `["a"]`}} {
		if err := takeOf(s, call[0], call[1]); err != nil {
			t.Fatal(call, err)
		}
	}
	if mismatches, left := s.Mismatches(), s.Left(); len(mismatches) > 0 || len(left) > 0 {
		t.Fatalf("mismatches %q, left %q", mismatches, left)
	}
	if err := takeOf(s, "readBranch", `["a"]`); err == nil || len(s.Mismatches()) != 1 {
		t.Fatalf("a read taken twice: %v %q", err, s.Mismatches())
	}
}

// A read never jumps over a recorded write, and a write is answered only in its recorded place.
func TestWritesStayInOrder(t *testing.T) {
	s := NewSource(t, []SourceCall{recorded("readBranch", `["a"]`), recorded("publish", `[]`), recorded("readBranch", `["b"]`)})
	// The read after the write cannot be taken before it: the first untaken call answers, as a mismatch.
	if err := takeOf(s, "readBranch", `["b"]`); err != nil {
		t.Fatal(err)
	}
	if mismatches := s.Mismatches(); len(mismatches) != 1 {
		t.Fatalf("mismatches %q", mismatches)
	}
	s = NewSource(t, []SourceCall{recorded("readBranch", `["a"]`), recorded("publish", `[]`)})
	if err := takeOf(s, "publish", `[]`); err == nil {
		t.Fatal("a write was answered before the read recorded ahead of it")
	}
	if left := s.Left(); !slices.Equal(left, []string{"2 publish"}) {
		t.Fatalf("left %q", left)
	}
}

// Only a pull request's or an example's remote and a receipt's result are compared without their key order.
func TestNormalizesOnlyTheProviderAnswers(t *testing.T) {
	cases := []struct{ kind, text, want string }{
		{"pulls", `{"id":"p","remote":{"b":1,"a":{"d":1,"c":2}},"z":{"y":1,"x":2}}`, `{"id":"p","remote":{"a":{"c":2,"d":1},"b":1},"z":{"y":1,"x":2}}`},
		{"examples", `{"id":"e","remote":{"b":1,"a":2}}`, `{"id":"e","remote":{"a":2,"b":1}}`},
		{"operations", `{"id":"o","result":"{\"b\":1,\"a\":2}"}`, `{"id":"o","result":"{\"a\":2,\"b\":1}"}`},
		{"runs", `{"id":"r","remote":{"b":1,"a":2}}`, `{"id":"r","remote":{"b":1,"a":2}}`},
	}
	for _, c := range cases {
		if got := Normalized(c.kind, c.text); got != c.want {
			t.Errorf("%s: %s, want %s", c.kind, got, c.want)
		}
	}
	body := `{"pulls":[{"id":"p","remote":{"b":1,"a":2}}],"remote":{"b":1,"a":2},"other":{"b":1,"a":2}}`
	if got, want := NormalizedBody(body), `{"pulls":[{"id":"p","remote":{"a":2,"b":1}}],"remote":{"b":1,"a":2},"other":{"b":1,"a":2}}`; got != want {
		t.Errorf("body %s, want %s", got, want)
	}
}
