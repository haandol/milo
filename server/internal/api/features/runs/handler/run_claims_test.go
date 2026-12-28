package runshandler

import (
	"context"
	"testing"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// queuedChange is a change waiting for the next pass, its runner holding every execution it starts, and another
// change of the project that works with a conductor of its own, changed by edit.
func queuedChange(t *testing.T, edit func(other *jsjson.Object)) *raceWorld {
	t.Helper()
	w, _ := newContendedChange(t, func(run *jsjson.Object) {
		run.Set("status", "queued").Set("stage", "queued").Set("conductor", nil).Set("activeSince", nil)
		run.Delete("execution")
	})
	raw, err := w.w.Store.Require(t.Context(), "runs", w.runID)
	if err != nil {
		t.Fatal(err)
	}
	other := replaytest.Object(t, raw)
	profile, _ := other.Object("profile")
	other.Set("id", "other-change").Set("revision", 0).Set("status", "running").Set("stage", "preparing").
		Set("budget", jsjson.Obj("id", "other-change", "limits", member(profile, "limits")))
	conducted("other-conductor")(other)
	edit(other)
	if err := w.w.Store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := w.w.Store.Put(ctx, "runs", jsjson.MustStringify(other), 0)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return w
}

// pass runs one dispatch pass and waits for the work it started.
func (w *raceWorld) pass() *cstore.RunsClass {
	w.t.Helper()
	if err := w.runs.Tick(context.Background()); err != nil {
		w.t.Fatal(err)
	}
	if err := w.runs.Idle(context.Background()); err != nil {
		w.t.Fatal(err)
	}
	return w.run()
}

// One logical change has one writer at a time, while different changes of a repository work side by side.
func TestAChangeWaitsOnlyWhileAnotherRunWritesTheSameLogicalChange(t *testing.T) {
	t.Parallel()
	for _, item := range []struct {
		name, key string
		started   int
	}{{"the same change", "", 0}, {"another change", "another-change", 3}} {
		t.Run(item.name, func(t *testing.T) {
			t.Parallel()
			w := queuedChange(t, func(other *jsjson.Object) {
				if item.key != "" {
					other.Set("logicalKey", item.key)
				}
			})
			run := w.pass()
			started, _ := w.runner.counts()
			if started != item.started || (run.Status == cstore.RunStatusQueued) != (item.started == 0) {
				t.Fatalf("status %s, stage %s, started %d", run.Status, run.Stage, started)
			}
		})
	}
}

// operating records the operational settings the project's definition of the record id last applied.
func (w *raceWorld) operating(id, goal string, operations *jsjson.Object) {
	w.t.Helper()
	err := w.w.Store.Atomic(context.Background(), func(ctx context.Context) error {
		revision := 0.0
		stored, err := w.w.Store.Get(ctx, "factoryDefinitions", id)
		if err != nil {
			return err
		}
		if stored != nil {
			revision, _ = replaytest.Object(w.t, stored).Number("revision")
		}
		_, err = w.w.Store.Put(ctx, "factoryDefinitions", jsjson.MustStringify(jsjson.Obj("id", id, "projectId", w.run().ProjectID,
			"revision", revision, "createdAt", 1, "updatedAt", 1, "goal", goal, "path", "MILO.md", "commit", "commit", "digest", "digest",
			"status", "applied", "profileId", nil, "problems", []any{}, "observedAt", 1, "operations", operations)), int64(revision))
		return err
	})
	if err != nil {
		w.t.Fatal(err)
	}
}

func operationsWith(changes ...any) *jsjson.Object {
	operations := jsjson.Obj("maxConcurrent", nil, "maxConcurrentByState", jsjson.NewObject(), "pollIntervalMs", nil,
		"readTimeoutMs", nil, "stallMs", nil, "turnTimeoutMs", nil)
	for i := 0; i < len(changes); i += 2 {
		operations.Set(changes[i].(string), changes[i+1])
	}
	return operations
}

// The time and turn limits a run works under are those in effect when it started: a later change of the settings
// reaches only work that starts after it. The factory loop's work takes its own definition's time limits.
func TestARunKeepsTheLimitsInEffectWhenItStarted(t *testing.T) {
	t.Parallel()
	for _, item := range []struct {
		name  string
		edit  func(run *jsjson.Object)
		stall float64
	}{
		{"product work", func(*jsjson.Object) {}, 120_000},
		{"factory loop work", func(run *jsjson.Object) {
			run.Set("improvement", jsjson.Obj("caseIds", []any{}, "casesLeftOut", []any{}, "points", []any{}, "reviewId", "review"))
		}, 90_000},
	} {
		t.Run(item.name, func(t *testing.T) {
			t.Parallel()
			w := queuedChange(t, func(other *jsjson.Object) { other.Set("logicalKey", "another-change") })
			w.edit(func(run *jsjson.Object) {
				profile, _ := run.Object("profile")
				run.Set("profile", profile.Clone().Set("factory", jsjson.Obj("agent", jsjson.Obj("maxTurns", 7))))
				item.edit(run)
			})
			projectID := w.run().ProjectID
			settings := func(product, loop float64) {
				w.operating(profilehandler.FactoryDefinitionRecordID(projectID), "product", operationsWith("stallMs", product, "readTimeoutMs", 9_000))
				w.operating(profilehandler.FactoryLoopRecordID(projectID), "factory", operationsWith("stallMs", loop, "readTimeoutMs", 9_000))
			}
			settings(120_000, 90_000)
			if err := w.runs.Tick(context.Background()); err != nil {
				t.Fatal(err)
			}
			settings(240_000, 240_000)
			want := func(run *cstore.RunsClass) {
				t.Helper()
				if got := run.Execution; got == nil || got.StallMS != item.stall || got.ReadTimeoutMS != 9_000 || got.MaxTurns != 7 {
					t.Fatalf("status %s, limits %+v", run.Status, got)
				}
			}
			want(w.run())
			w.runner.open()
			if err := w.runs.Idle(context.Background()); err != nil {
				t.Fatal(err)
			}
			want(w.run())
		})
	}
}

// A project that limits work by ticket state starts no more of it than the state allows.
func TestAChangeWaitsWhileItsTicketStateIsAtItsLimit(t *testing.T) {
	t.Parallel()
	for _, item := range []struct {
		limit float64
		waits bool
	}{{1, true}, {2, false}} {
		w := queuedChange(t, func(other *jsjson.Object) { other.Set("logicalKey", "another-change") })
		run := w.run()
		if err := w.w.Store.Atomic(t.Context(), func(ctx context.Context) error {
			raw, err := w.w.Store.Require(ctx, "requests", *run.RequestID)
			if err != nil {
				return err
			}
			request := replaytest.Object(t, raw)
			revision, _ := request.Number("revision")
			request.Set("ticket", jsjson.Obj("createdAt", nil, "identifier", "T-1", "labels", []any{}, "observedAt", 1, "priority", nil, "state", "In Progress"))
			_, err = w.w.Store.Put(ctx, "requests", jsjson.MustStringify(request), int64(revision))
			return err
		}); err != nil {
			t.Fatal(err)
		}
		w.operating(profilehandler.FactoryDefinitionRecordID(run.ProjectID), "product",
			operationsWith("maxConcurrentByState", jsjson.Obj("in progress", item.limit)))
		if err := w.runs.Tick(context.Background()); err != nil {
			t.Fatal(err)
		}
		if queued := w.run().Status == cstore.RunStatusQueued; queued != item.waits {
			t.Errorf("a limit of %v: status %s", item.limit, w.run().Status)
		}
		w.runner.open()
		if err := w.runs.Idle(context.Background()); err != nil {
			t.Fatal(err)
		}
	}
}
