package runtimeplatform

import (
	"context"
	"encoding/json"
	"os"
	"strings"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// normalizedRecord is the stored record with the drawn identities replaced, as the generator writes it.
func normalizedRecord(record *jsjson.Object) string {
	id, _ := record.String("id")
	digest, _ := record.String("inputDigest")
	session, _ := record.String("sessionId")
	text := string(jsjson.MustStringify(record))
	for _, pair := range [][2]string{{digest, "DIGEST"}, {session, "SESSION"}, {id, "ID"}} {
		text = strings.ReplaceAll(text, pair[0], pair[1])
	}
	return text
}

// reportingStep is a runtime whose start reports the modifying step, completing at once when complete is set.
func reportingStep(f *runnerFixture, complete bool) {
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation != rt.PurpleStart {
			return f.protocol.normal(call)
		}
		if _, err := f.protocol.normal(call); err != nil {
			return Reply{}, err
		}
		f.protocol.setState(call.workID(), func(state *rt.RuntimeObservation) {
			state.Phase = rt.Nullable[rt.RuntimeObservationPhase]{Present: true, Value: rt.RuntimeObservationPhaseModifying}
		})
		if complete {
			if _, err := f.protocol.complete(call.workID(), nil, true); err != nil {
				return Reply{}, err
			}
		}
		state, _ := f.protocol.state(call.workID())
		return Reply{Observation: &state}, nil
	})
}

func TestExecutionRecordsAreWrittenAsTheTypeScriptRunnerWritesThem(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-runner.json")
	if err != nil {
		t.Fatal(err)
	}
	var recorded struct {
		Records map[string]string `json:"records"`
	}
	if err := json.Unmarshal(raw, &recorded); err != nil {
		t.Fatal(err)
	}
	fixed := func() int64 { return 1_700_000_000_000 }
	scenarios := map[string]func(t *testing.T, f *runnerFixture){
		// Work that completes: the record from its creation to its collected end.
		"completed": func(t *testing.T, f *runnerFixture) {
			reportingStep(f, true)
			if _, err := f.newRunner(fixed).Perform(background(), fixtureWork("change", 60_000), nil); err != nil {
				t.Fatal(err)
			}
		},
		// Work left running by a step that ended: the observed start with its reported step.
		"running": func(t *testing.T, f *runnerFixture) {
			reportingStep(f, false)
			runner := f.newRunner(fixed)
			detach, end := context.WithCancel(context.Background())
			done := async(func() (*WorkResult, error) {
				return runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, detach).value)
			})
			eventually(t, func() bool {
				records := f.records()
				return len(records) == 1 && records[0].State == cstore.RuntimeExecutionStateRunning
			})
			end()
			wait(t, done)
		},
		// Work whose status reads went unanswered for its stall time: an unknown end with the unanswered span.
		"unanswered": func(t *testing.T, f *runnerFixture) {
			now := &clock{}
			now.now.Store(1_000_000)
			runner := f.newRunner(now.read)
			reportingStep(f, false)
			normal := f.protocol.handler
			f.protocol.setHandler(func(call invocation) (Reply, error) {
				if call.control.Operation == rt.Status || call.control.Operation == rt.Cancel {
					now.advance(30_000)
					return Reply{}, domain.NewError(domain.ProviderUnavailable)
				}
				return normal(call)
			})
			_, _ = runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value)
		},
		// Work whose authority was refused after its record was made: never sent, closed.
		"unsent": func(t *testing.T, f *runnerFixture) {
			reportingStep(f, true)
			f.authority.set(func(context.Context, Scope) error {
				records, _ := f.runner.records(context.Background(), nil)
				for _, record := range records {
					if record.State == cstore.RuntimeExecutionStateSent {
						return domain.NewError(domain.Forbidden)
					}
				}
				return nil
			})
			_, _ = f.newRunner(fixed).Perform(background(), fixtureWork("change", 60_000), nil)
		},
		// An earlier image's execution whose output recovery collects.
		"recovered": func(t *testing.T, f *runnerFixture) {
			record := savedExecution("old-work", "imageRevision", strings.Repeat("b", 40))
			f.put(record)
			f.setOutputOf(record)
			if _, err := f.newRunner(fixed).Recover(background(), nil, nil); err != nil {
				t.Fatal(err)
			}
		},
	}
	for name, scenario := range scenarios {
		t.Run(name, func(t *testing.T) {
			f := newRunnerFixture(t)
			scenario(t, f)
			if got, want := normalizedRecord(f.rawRecords()[0]), recorded.Records[name]; got != want {
				t.Fatalf("record\n got %s\nwant %s", got, want)
			}
		})
	}
}
