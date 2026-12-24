package reviewhandler

import (
	"compress/gzip"
	"context"
	"errors"
	"io"
	"os"
	deep "reflect"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// results are the calls of acceptReview the TypeScript tests made, with what each answered and wrote (the recorded
// TypeScript behavior, testdata/typescript-review-results.json.gz).
var results = func() []any {
	file, err := os.Open("testdata/typescript-review-results.json.gz")
	if err != nil {
		panic(err)
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		panic(err)
	}
	raw, err := io.ReadAll(reader)
	if err != nil {
		panic(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return items(member(value, "cases"))
}()

// resultsWorld is a store of the test's own holding the review a recorded call started from and the project's
// credential, with a context whose clock stands at the call's time.
func resultsWorld(t *testing.T, item any) *world {
	t.Helper()
	s := apitest.NewDatabase(t).Store()
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		if review, ok := member(item, "review").(*jsjson.Object); ok {
			revision, _ := review.Number("revision")
			for expected := int64(0); expected < int64(revision); expected++ {
				if _, err := s.Put(ctx, "reviews", jsjson.MustStringify(review), expected); err != nil {
					return err
				}
			}
		}
		if credential, ok := member(item, "credential").(*jsjson.Object); ok {
			return s.SaveSecret(ctx, text(item, "run", "projectId"), text(credential, "id"),
				*as[store.Credential](t, member(credential, "credential")))
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	now, _ := member(item, "now").(float64)
	c, err := platform.NewContext(platform.Dependencies{Store: s, Now: func() int64 { return int64(now) }})
	if err != nil {
		t.Fatal(err)
	}
	return &world{store: s, ctx: c}
}

// Every review the TypeScript tests accepted or refused (tests/evolution-review.test.ts,
// tests/pattern-periods.test.ts, tests/improvement-batch.test.ts, tests/factory-improvement.test.ts and the
// other review flows): the Go service answers the same review id or failure and writes the same review record,
// byte for byte; a refused assessment leaves the review as it was.
func TestAcceptReviewAsTypeScript(t *testing.T) {
	if len(results) == 0 {
		t.Fatal("no recorded calls")
	}
	for i, item := range results {
		t.Run(text(item, "test")+"#"+jsjson.FormatNumber(float64(i)), func(t *testing.T) {
			t.Parallel()
			w := resultsWorld(t, item)
			raw := member(item, "raw").(*jsjson.Object)
			failure := member(item, "failure")
			// A review recorded as written that the current record contract refuses (a proposal without the
			// registeredCheck the contract requires) can no longer be written: the store writes only records
			// its contract accepts, so accepting the assessment fails and leaves the review as it was.
			if after := member(item, "after"); nullish(failure) && cstore.Validate("reviews", []byte(asJSON(after))) != nil {
				failure = string(domain.InternalError)
			}
			acceptAndCompare(t, w, item, raw, member(item, "partial") == true,
				member(item, "result"), failure, member(item, "after"))
		})
	}
}

func acceptAndCompare(t *testing.T, w *world, item any, raw *jsjson.Object, partial bool, result, failure, after any) {
	t.Helper()
	run := member(item, "run").(*jsjson.Object)
	before := w.current(t)
	var id string
	err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		var err error
		id, err = AcceptReview(ctx, w.ctx, run, raw, partial)
		return err
	})
	if failure, ok := failure.(string); ok {
		if code := failureOf(err); code != failure {
			t.Fatalf("failure %v, want %s", code, failure)
		}
		if !deep.DeepEqual(w.current(t), before) {
			t.Fatal("a refused assessment changed the store")
		}
		return
	}
	if err != nil {
		t.Fatal(err)
	}
	if id != result {
		t.Fatalf("answered %s, want %v", id, result)
	}
	stored, err := w.store.Require(t.Context(), "reviews", id)
	if err != nil {
		t.Fatal(err)
	}
	if got, want := string(stored), asJSON(after); got != want {
		t.Fatalf("review\n%s\nwant\n%s", got, want)
	}
}

// failureOf is a failure as the recording names it: its category, or "thrown" for one that is no domain error.
func failureOf(err error) any {
	var public *domain.Error
	if err != nil && !errors.As(err, &public) {
		return "thrown"
	}
	return codeOf(err)
}
