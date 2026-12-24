package requestsdomain

import (
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

func field(item any, name string) any {
	value, _ := item.(*jsjson.Object).Get(name)
	return value
}

// The statement is the file TypeScript cites (the recorded TypeScript behavior, testdata/typescript-requests.json):
// its path, digest, text, encoding, kind and reason, a lone surrogate kept in its text and read as U+FFFD by its
// digest.
func TestRequestStatementIsTheCitedFile(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-requests.json")
	if err != nil {
		t.Fatal(err)
	}
	cases, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	for _, item := range cases.([]any) {
		request, want := field(item, "request"), field(item, "statement")
		got := RequestStatement(field(request, "title").(string), field(request, "body").(string))
		file := jsjson.Obj("path", got.Path, "digest", got.Digest, "content", *got.Content, "encoding", string(got.Encoding),
			"kind", string(got.Kind), "reason", nil)
		if got.Reason != nil || got.Mode != nil || string(jsjson.MustStringify(file)) != string(jsjson.MustStringify(want)) {
			t.Errorf("RequestStatement(%s) = %s, TypeScript %s", jsjson.MustStringify(request), jsjson.MustStringify(file),
				jsjson.MustStringify(want))
		}
	}
}
