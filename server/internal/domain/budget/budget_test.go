package budget

import (
	"encoding/json"
	"errors"
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recorded is what the TypeScript budget rules answered: testdata/budgets.json, the recorded TypeScript behavior.
type recorded struct {
	Now     float64 `json:"now"`
	Budgets []struct {
		Name   string          `json:"name"`
		Run    json.RawMessage `json:"run"`
		Budget json.RawMessage `json:"budget"`
	} `json:"budgets"`
	Usages []struct {
		Name   string            `json:"name"`
		Run    json.RawMessage   `json:"run"`
		Runs   []json.RawMessage `json:"runs"`
		Usage  outcome           `json:"usage"`
		UsedUp outcome           `json:"usedUp"`
	} `json:"usages"`
	Ended []struct {
		Name   string          `json:"name"`
		Run    json.RawMessage `json:"run"`
		Ended  json.RawMessage `json:"ended"`
		Record json.RawMessage `json:"record"`
	} `json:"ended"`
	Cancellations []struct {
		Name   string          `json:"name"`
		Run    json.RawMessage `json:"run"`
		Plain  json.RawMessage `json:"plain"`
		Hold   json.RawMessage `json:"hold"`
		Record json.RawMessage `json:"record"`
	} `json:"cancellations"`
}

type outcome struct {
	Value json.RawMessage `json:"value"`
	Error string          `json:"error"`
}

func fixture(t *testing.T) recorded {
	t.Helper()
	raw, err := os.ReadFile("testdata/budgets.json")
	if err != nil {
		t.Fatal(err)
	}
	var out recorded
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func decodeRun(t *testing.T, raw json.RawMessage) *cstore.RunsClass {
	t.Helper()
	var run cstore.RunsClass
	if err := json.Unmarshal(raw, &run); err != nil {
		t.Fatal(err)
	}
	return &run
}

func object(t *testing.T, raw json.RawMessage) *jsjson.Object {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

// canonical is raw re-encoded the way JSON.stringify writes it, in its key order.
func canonical(t *testing.T, raw json.RawMessage) string {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return string(jsjson.MustStringify(value))
}

func code(err error) string {
	var public *domain.Error
	if errors.As(err, &public) {
		return string(public.Code)
	}
	return err.Error()
}

// A run draws on its own allowance, else its request's, else its source version's for its kind; an empty
// request id is none, as JavaScript's truthiness reads it.
func TestRunBudget(t *testing.T) {
	for _, item := range fixture(t).Budgets {
		t.Run(item.Name, func(t *testing.T) {
			got, err := json.Marshal(RunBudget(decodeRun(t, item.Run)))
			if err != nil {
				t.Fatal(err)
			}
			if want := canonical(t, item.Budget); string(got) != want {
				t.Fatalf("got %s, want %s", got, want)
			}
		})
	}
}

// Usage sums the members of the allowance with their live time, never counts missing usage as a fresh
// allowance, and AllowanceUsedUp judges active time and, for change work that does not evaluate, rounds.
func TestUsageAndAllowanceUsedUp(t *testing.T) {
	f := fixture(t)
	for _, item := range f.Usages {
		t.Run(item.Name, func(t *testing.T) {
			runs := make([]*cstore.RunsClass, len(item.Runs))
			for i, raw := range item.Runs {
				runs[i] = decodeRun(t, raw)
			}
			run := decodeRun(t, item.Run)
			activeMS, rounds, err := Usage(runs, run, f.Now)
			if item.Usage.Error != "" {
				if err == nil || code(err) != item.Usage.Error {
					t.Fatalf("usage error = %v, want %s", err, item.Usage.Error)
				}
			} else {
				if err != nil {
					t.Fatal(err)
				}
				got := string(jsjson.MustStringify(jsjson.Obj("activeMs", activeMS, "rounds", rounds)))
				if want := canonical(t, item.Usage.Value); got != want {
					t.Fatalf("usage = %s, want %s", got, want)
				}
			}
			usedUp, err := AllowanceUsedUp(runs, run, f.Now)
			if item.UsedUp.Error != "" {
				if err == nil || code(err) != item.UsedUp.Error {
					t.Fatalf("usedUp error = %v, want %s", err, item.UsedUp.Error)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if got, want := string(jsjson.MustStringify(usedUp)), canonical(t, item.UsedUp.Value); got != want {
				t.Fatalf("usedUp = %s, want %s", got, want)
			}
		})
	}
}

// An ending execution records its active time with its live time and is no longer active, each member keeping
// its place in the record.
func TestEndedActiveTime(t *testing.T) {
	f := fixture(t)
	for _, item := range f.Ended {
		t.Run(item.Name, func(t *testing.T) {
			run := decodeRun(t, item.Run)
			if got, want := string(jsjson.MustStringify(EndedActiveTime(jsjson.NewObject(), run, f.Now))), canonical(t, item.Ended); got != want {
				t.Fatalf("ended = %s, want %s", got, want)
			}
			want, _ := object(t, item.Ended).Number("activeMs")
			if got := EndedActiveMS(run, f.Now); got != want {
				t.Fatalf("active = %v, want %v", got, want)
			}
			if got, want := string(jsjson.MustStringify(EndedActiveTime(object(t, item.Run), run, f.Now))), canonical(t, item.Record); got != want {
				t.Fatalf("record = %s, want %s", got, want)
			}
		})
	}
}

// A cancellation request keeps the first request's time and the hold as its cause only while every stop came
// from the hold, each member keeping its place in the record.
func TestCancellationRequested(t *testing.T) {
	f := fixture(t)
	for _, item := range f.Cancellations {
		t.Run(item.Name, func(t *testing.T) {
			run := decodeRun(t, item.Run)
			for _, c := range []struct {
				hold bool
				want json.RawMessage
			}{{false, item.Plain}, {true, item.Hold}} {
				got := string(jsjson.MustStringify(CancellationRequested(jsjson.NewObject(), run, f.Now, c.hold)))
				if want := canonical(t, c.want); got != want {
					t.Fatalf("hold %v: got %s, want %s", c.hold, got, want)
				}
			}
			got := string(jsjson.MustStringify(CancellationRequested(object(t, item.Run), run, f.Now, true)))
			if want := canonical(t, item.Record); got != want {
				t.Fatalf("record = %s, want %s", got, want)
			}
		})
	}
}
