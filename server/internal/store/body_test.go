package store

import (
	"testing"

	"github.com/haandol/milo/server/internal/domain"
)

func TestSetsTheRevisionAsTheTypeScriptSpreadDoes(t *testing.T) {
	t.Parallel()
	for _, c := range []struct{ value, want string }{
		// An existing revision keeps its place; every other byte stays as given.
		{`{"id":"a","revision":0,"projectId":"p","name":"<x>& "}`, `{"id":"a","revision":7,"projectId":"p","name":"<x>& "}`},
		// A missing revision is added last.
		{`{"id":"a","projectId":"p","nested":{"revision":1}}`, `{"id":"a","projectId":"p","nested":{"revision":1},"revision":7}`},
		{"{\n  \"id\": \"a\",\n  \"projectId\": \"p\"\n}", "{\n  \"id\": \"a\",\n  \"projectId\": \"p\",\"revision\":7\n}"},
		{`{}`, `{"revision":7}`},
		// An escaped key is the same key.
		{`{"revi\u0073ion":3,"id":"a"}`, `{"revi\u0073ion":7,"id":"a"}`},
	} {
		got, err := withRevision([]byte(c.value), 7)
		if err != nil || string(got) != c.want {
			t.Errorf("withRevision(%s) = %s, %v; want %s", c.value, got, err, c.want)
		}
	}
	for _, value := range []string{``, `[]`, `"x"`, `{"id":}`, `{"id":"a"} x`} {
		_, err := withRevision([]byte(value), 1)
		wantCode(t, err, domain.InvalidInput)
	}
}

func TestReadsTheDocumentIdentity(t *testing.T) {
	t.Parallel()
	id, project, err := identity([]byte(`{"id":"first","projectId":"p","id":"last"}`))
	if err != nil || id != "last" || project != "p" {
		t.Fatalf("identity = %q, %q, %v", id, project, err)
	}
	for _, value := range []string{`{"id":"a"}`, `{"id":1,"projectId":"p"}`, `{"projectId":"p"}`} {
		_, _, err := identity([]byte(value))
		wantCode(t, err, domain.InvalidInput)
	}
}

func TestJudgesTruthinessAsJavaScript(t *testing.T) {
	t.Parallel()
	for value, want := range map[string]bool{
		`{"enabled":true}`: true, `{"enabled":false}`: false, `{"enabled":null}`: false, `{}`: false,
		`{"enabled":0}`: false, `{"enabled":-0.0}`: false, `{"enabled":1}`: true, `{"enabled":""}`: false,
		`{"enabled":"no"}`: true, `{"enabled":{}}`: true, `{"enabled":[]}`: true,
	} {
		if got := truthy([]byte(value), "enabled"); got != want {
			t.Errorf("truthy(%s) = %v", value, got)
		}
	}
}
