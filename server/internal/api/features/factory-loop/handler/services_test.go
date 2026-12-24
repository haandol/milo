package factoryloophandler

import (
	"context"
	"encoding/json"
	"testing"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// servicesFixture is testdata/typescript-factory-loop-services.json.gz: the calls the TypeScript tests made on the
// factory loop definitions, the improvement support rules and the benchmark comparisons: the recorded TypeScript
// behavior.
func servicesFixture(t *testing.T) *replaytest.Fixture {
	return replaytest.Load(t, "testdata/typescript-factory-loop-services.json.gz")
}

func withDecisionBasis(dependencies *platform.Dependencies) {
	dependencies.DecisionBasis = requestshandler.RelevantDecisionBasis
}

func rawValue(t *testing.T, raw json.RawMessage, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return replaytest.Value(t, raw), nil
}

// recordValue is a stored record as the JSON value a service answers, read again by id; nil for none.
func recordValue(t *testing.T, w *replaytest.World, kind, id string) any {
	raw, err := w.Store.Get(t.Context(), store.Kind(kind), id)
	if err != nil {
		t.Fatal(err)
	}
	if raw == nil {
		return nil
	}
	return replaytest.Value(t, raw)
}

func decodeValue[T any](t *testing.T, kind string, value any) *T {
	t.Helper()
	var out T
	if err := cstore.Decode(kind, jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

// snapshotSource answers snapshots from what a pass read before the recorded call.
type snapshotSource struct {
	sourceport.Port
	snapshots map[string]*rt.RuntimeSnapshot
}

func (s snapshotSource) Snapshot(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	return s.snapshots[sha], nil
}

// sharedReads are the reads a pass shared when the recorded call began: the source and every snapshot read.
func sharedReads(t *testing.T, w *replaytest.World, value any, projectID string) *profilehandler.SharedReads {
	object, ok := value.(*jsjson.Object)
	if !ok {
		return nil
	}
	shared := &profilehandler.SharedReads{}
	if source, ok := object.Object("source"); ok {
		var answer struct {
			RepositoryID   string              `json:"repositoryId"`
			Repository     string              `json:"repository"`
			BranchSHA      string              `json:"branchSha"`
			CloneURL       string              `json:"cloneUrl"`
			Capabilities   cstore.Capabilities `json:"capabilities"`
			EnforcedChecks []string            `json:"enforcedChecks"`
		}
		if err := json.Unmarshal(jsjson.MustStringify(source), &answer); err != nil {
			t.Fatal(err)
		}
		shared.SetSource(&sourceport.ProbeResult{RepositoryID: answer.RepositoryID, Repository: answer.Repository,
			BranchSHA: answer.BranchSHA, CloneURL: answer.CloneURL, Capabilities: answer.Capabilities, EnforcedChecks: answer.EnforcedChecks})
	}
	snapshots, _ := object.Object("snapshots")
	if snapshots.Len() == 0 {
		return shared
	}
	read := snapshotSource{snapshots: map[string]*rt.RuntimeSnapshot{}}
	for _, sha := range snapshots.Keys() {
		value, _ := snapshots.Get(sha)
		var snapshot rt.RuntimeSnapshot
		if err := json.Unmarshal(jsjson.MustStringify(value), &snapshot); err != nil {
			t.Fatal(err)
		}
		read.snapshots[sha] = &snapshot
	}
	primer, err := platform.NewContext(platform.Dependencies{Store: w.Store, Source: read, Concurrency: w.Ctx.Concurrency})
	if err != nil {
		t.Fatal(err)
	}
	project := decodeValue[cstore.Project](t, "projects", recordValue(t, w, "projects", projectID))
	for sha := range read.snapshots {
		if _, err := profilehandler.SharedSnapshot(t.Context(), primer, project, sha, shared); err != nil {
			t.Fatal(err)
		}
	}
	return shared
}

// callLoop makes one recorded call on the Go services.
func callLoop(t *testing.T, c replaytest.Case, w *replaytest.World) (any, error) {
	ctx := t.Context()
	args := replaytest.Object(t, c.Args)
	str := func(key string) string { s, _ := args.String(key); return s }
	get := func(key string) any { value, _ := args.Get(key); return value }
	user := func(key string) *cstore.User { return replaytest.Actor(t, get(key)) }
	run := func() *cstore.RunsClass { return decodeValue[cstore.RunsClass](t, "runs", get("run")) }
	benchmarks := NewBenchmarks(w.Ctx)
	benchmarks.OnFinished = func(_ context.Context, benchmark *cstore.Benchmark) error {
		w.Hooks = append(w.Hooks, "onFinished "+benchmark.ID)
		return nil
	}
	switch c.Call {
	case "observe":
		var readBefore *profilehandler.ReadBefore
		if before, ok := get("readBefore").(*jsjson.Object); ok && !before.Has("absent") {
			readBefore = &profilehandler.ReadBefore{}
			if value, _ := before.Get("record"); value != nil {
				readBefore.Record = jsjson.MustStringify(value)
			}
		}
		raw, err := NewFactoryLoopDefinitions(w.Ctx).Observe(ctx, user("admin"), str("projectId"),
			sharedReads(t, w, get("shared"), str("projectId")), readBefore)
		return rawValue(t, raw, err)
	case "activate":
		expected, _ := args.Number("expected")
		raw, err := NewFactoryLoopDefinitions(w.Ctx).Activate(ctx, user("actor"), str("projectId"), str("definitionId"), int64(expected))
		return rawValue(t, raw, err)
	case "start":
		options := StartOptions{}
		if given, ok := args.Object("options"); ok {
			if reuse, ok := given.String("reuse"); ok {
				options.Reuse = &reuse
			}
			if remaining, ok := given.Number("remainingMs"); ok {
				options.RemainingMS = &remaining
			}
		}
		raw, err := benchmarks.Start(ctx, user("actor"), str("projectId"), str("evolutionId"), options)
		return rawValue(t, raw, err)
	case "advance":
		var projectID *string
		if id, ok := args.String("projectId"); ok {
			projectID = &id
		}
		return nil, benchmarks.Advance(ctx, projectID)
	case "record":
		return nil, benchmarks.Record(ctx, run())
	case "comparisonOf":
		benchmark, err := benchmarks.ComparisonOf(ctx, str("evolutionId"))
		if err != nil || benchmark == nil {
			return nil, err
		}
		return recordValue(t, w, "benchmarks", benchmark.ID), nil
	case "activationProblems":
		acknowledged, _ := get("acknowledged").(bool)
		problems, err := benchmarks.ActivationProblems(ctx, str("evolutionId"), acknowledged)
		if err != nil {
			return nil, err
		}
		return stringList(problems), nil
	case "unsettledPublications":
		operations, err := UnsettledPublications(ctx, w.Ctx, run())
		if err != nil {
			return nil, err
		}
		values := make([]any, len(operations))
		for i, operation := range operations {
			values[i] = recordValue(t, w, "operations", operation.ID)
		}
		return values, nil
	case "keptCases":
		kept, err := KeptCases(ctx, w.Ctx, str("projectId"))
		if err != nil {
			return nil, err
		}
		return jsjson.Obj("caseIds", stringList(kept.CaseIDs), "casesLeftOut", stringList(kept.CasesLeftOut)), nil
	case "batchesDeactivated":
		return nil, w.Ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			return BatchesDeactivated(ctx, w.Ctx, str("projectId"), str("from"), str("to"), str("actorId"))
		})
	case "improvementProgress", "improvementInProgress":
		progress, err := ImprovementProgress(ctx, w.Ctx, str("projectId"))
		if err != nil {
			return nil, err
		}
		var open any
		if progress.Open != NoImprovement {
			open = string(progress.Open)
		}
		if c.Call == "improvementInProgress" {
			if open == nil {
				return nil, nil
			}
			return open, nil
		}
		taken := jsjson.NewObject()
		for _, item := range progress.Taken {
			taken.Set(item.Key, string(item.Holder))
		}
		return jsjson.Obj("open", open, "taken", taken), nil
	case "improvementBatchOf":
		batch, err := ImprovementBatchOf(ctx, w.Ctx, str("projectId"), str("evolutionId"))
		if err != nil || batch == nil {
			return nil, err
		}
		return recordValue(t, w, "runs", batch.ID), nil
	}
	t.Fatalf("unknown call %s", c.Call)
	return nil, nil
}

// Every call the TypeScript tests made on the factory loop definitions, the improvement support rules and the
// benchmark comparisons (as testdata/typescript-factory-loop-services.json.gz records them) answers, writes and
// audits on the Go services exactly what it did on the TypeScript ones, failures and the comparison's hook
// included, with the source provider answering as it did.
func TestFactoryLoopServicesAsTypeScript(t *testing.T) {
	replaytest.Replay(t, servicesFixture(t), nil, callLoop, withDecisionBasis)
}

// A dispatcher tick and a replay's conductor advancing the same comparison at once queue one replay for the
// case's arm: the records afterwards are those one advance leaves, and neither fails.
func TestConcurrentAdvancesQueueOneReplay(t *testing.T) {
	f := servicesFixture(t)
	var c replaytest.Case
	for _, item := range f.Cases {
		before, after := replaytest.StateRecords(t, f, item.Before), replaytest.StateRecords(t, f, item.After)
		if item.Call == "advance" && item.Failure == nil && len(item.Hooks) == 0 && len(after["runs"]) == len(before["runs"])+1 {
			c = item
			break
		}
	}
	if c.Call == "" {
		t.Fatal("no recorded advance queued a replay")
	}
	w := replaytest.Start(t, f, c, nil, withDecisionBasis)
	var projectID *string
	if id, ok := replaytest.Object(t, c.Args).String("projectId"); ok {
		projectID = &id
	}
	failures := make(chan error, 2)
	for range 2 {
		go func() { failures <- NewBenchmarks(w.Ctx).Advance(context.Background(), projectID) }()
	}
	for range 2 {
		if err := <-failures; err != nil {
			t.Fatal(err)
		}
	}
	want := replaytest.StateRecords(t, f, c.After)
	got := w.Records(t)
	for _, kind := range []string{"runs", "benchmarks"} {
		if len(got[kind]) != len(want[kind]) {
			t.Fatalf("%s: %d records, want %d", kind, len(got[kind]), len(want[kind]))
		}
		for id, text := range want[kind] {
			if got[kind][id] != text {
				t.Errorf("%s %s:\n got %s\nwant %s", kind, id, got[kind][id], text)
			}
		}
	}
}
