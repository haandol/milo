package requestanswers

import (
	"errors"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The texts the TypeScript bodyWithAnswers wrote for fixed answers, recorded in testdata/answers.json: the source
// text alone without answers, otherwise each answer numbered with its actor, time, questions and body.
func TestBodyWithAnswers(t *testing.T) {
	raw, err := os.ReadFile("testdata/answers.json")
	if err != nil {
		t.Fatal(err)
	}
	cases, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	for _, item := range cases.([]any) {
		c := item.(*jsjson.Object)
		name, _ := c.String("name")
		t.Run(name, func(t *testing.T) {
			source, _ := c.String("sourceBody")
			answers, _ := c.Get("answers")
			want, _ := c.String("body")
			got, err := BodyWithAnswers(source, answers.([]any))
			if err != nil {
				t.Fatal(err)
			}
			if got != want {
				t.Fatalf("got %q, want %q", got, want)
			}
		})
	}
}

// An answer that is not a recorded object is no answer to write: the text is not made.
func TestBodyWithAnswersRefusesAMalformedAnswer(t *testing.T) {
	for _, answers := range [][]any{{"text"}, {nil}, {(*jsjson.Object)(nil)}} {
		_, err := BodyWithAnswers("body", answers)
		var public *domain.Error
		if !errors.As(err, &public) || public.Code != domain.InternalError {
			t.Fatalf("%v: err = %v", answers, err)
		}
	}
}
