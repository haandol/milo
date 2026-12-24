package worker

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/task"
)

// buildWorker builds the runtime worker executable into dir.
func buildWorker(t *testing.T, dir string) string {
	t.Helper()
	goTool, err := exec.LookPath("go")
	if err != nil {
		t.Fatalf("the go tool is needed to build the worker: %v", err)
	}
	binary := filepath.Join(dir, "runtime-worker")
	build := exec.Command(goTool, "build", "-o", binary, "github.com/haandol/milo/server/cmd/runtime-worker")
	if output, err := build.CombinedOutput(); err != nil {
		t.Fatalf("go build: %v\n%s", err, output)
	}
	return binary
}

// TestTheTaskDrivesTheBuiltWorkerOverItsChannel runs the real task against the real worker executable: a probe,
// a probe without namespace tooling, a cached workspace's removal, a cancelled round and a round whose
// gateway is refused. The isolation's launchers are the stand-in.
func TestTheTaskDrivesTheBuiltWorkerOverItsChannel(t *testing.T) {
	binary := buildWorker(t, t.TempDir())
	newTask := func(f *fixture, cache string) *task.ProcessTask {
		return task.New(task.Options{
			Model:          "fixture-model",
			Sandbox:        f.sandbox.Options(),
			Worker:         []string{binary},
			WorkspaceCache: cache,
		})
	}

	t.Run("probe", func(t *testing.T) {
		f := newFixture(t)
		readiness, err := newTask(f, "").Probe(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		equalJSON(t, "readiness", []byte(encode(t, readiness)), pinnedReadiness())
		if !containsArgument(f.launches(t), "app-server") {
			t.Fatal("the app-server step did not run in the isolation")
		}
	})

	t.Run("probe without namespace tooling", func(t *testing.T) {
		f := newFixture(t)
		f.sandbox.BwrapExecutable = filepath.Join(f.root, "not-installed-bwrap")
		_, err := newTask(f, "").Probe(context.Background())
		if failure, ok := err.(*task.Error); !ok || failure.Code != contract.ToolUnavailable {
			t.Fatalf("error = %v, want tool_unavailable", err)
		}
		ready := false
		outcome := newTask(f, "").Run(context.Background(), decodeInput(t, checkInput([]string{"/bin/true"}, 60_000)), task.Hooks{
			Ready: func(context.Context, contract.RuntimeProbeReadiness) (string, error) {
				ready = true
				return gateway, nil
			},
			Started: func(int64) {},
		})
		if ready || outcome.Error == nil || *outcome.Error != contract.ToolUnavailable || !outcome.Terminated || outcome.Result != nil {
			t.Fatalf("outcome = %s, ready = %v", encode(t, outcome), ready)
		}
	})

	t.Run("discard", func(t *testing.T) {
		f := newFixture(t)
		cache := f.cache(t)
		result, err := newTask(f, cache).Discard(context.Background(), &contract.DiscardHook{Script: "echo stopping", TimeoutMS: 5_000})
		if err != nil {
			t.Fatal(err)
		}
		if !result.Discarded || result.Hook == nil || result.Hook.Hook != contract.BeforeRemove ||
			result.Hook.Status != contract.HookResultStatusPassed || result.Hook.Output != hookOutput {
			t.Fatalf("result = %s", encode(t, result))
		}
		if _, err := os.Stat(filepath.Join(cache, "workspace")); !os.IsNotExist(err) {
			t.Fatalf("the workspace remains: %v", err)
		}
		if !containsArgument(f.launches(t), "echo stopping") {
			t.Fatal("the hook did not run in the isolation")
		}
	})

	t.Run("cancelled run", func(t *testing.T) {
		f := newFixture(t)
		ctx, cancel := context.WithCancel(context.Background())
		defer cancel()
		var mu sync.Mutex
		var readies, starts int
		var phases []contract.RuntimeObservationPhase
		go func() {
			f.held(t)
			cancel()
		}()
		started := time.Now()
		outcome := newTask(f, "").Run(ctx, decodeInput(t, checkInput([]string{"/bin/sh", "-c", holdMarker}, 60_000)), task.Hooks{
			Ready: func(_ context.Context, readiness contract.RuntimeProbeReadiness) (string, error) {
				mu.Lock()
				defer mu.Unlock()
				readies++
				return gateway, nil
			},
			Started: func(int64) {
				mu.Lock()
				defer mu.Unlock()
				starts++
			},
			Phase: func(phase contract.RuntimeObservationPhase) {
				mu.Lock()
				defer mu.Unlock()
				phases = append(phases, phase)
			},
		})
		mu.Lock()
		defer mu.Unlock()
		if outcome.Error == nil || *outcome.Error != contract.RuntimeErrorCancelled || !outcome.Terminated || outcome.ActiveMS <= 0 {
			t.Fatalf("outcome = %s", encode(t, outcome))
		}
		if readies != 1 || starts != 1 {
			t.Fatalf("ready %d times, started %d times", readies, starts)
		}
		if time.Since(started) > 30*time.Second {
			t.Fatal("the cancellation took past the termination grace")
		}
	})

	t.Run("refused gateway", func(t *testing.T) {
		f := newFixture(t)
		starts := 0
		outcome := newTask(f, "").Run(context.Background(), decodeInput(t, checkInput([]string{"/bin/true"}, 60_000)), task.Hooks{
			Ready: func(context.Context, contract.RuntimeProbeReadiness) (string, error) {
				return "http://127.0.0.1:1/v1/files", nil
			},
			Started: func(int64) { starts++ },
		})
		if outcome.Error == nil || *outcome.Error != contract.RuntimeErrorCancelled || !outcome.Terminated ||
			outcome.Result != nil || starts != 0 {
			t.Fatalf("outcome = %s, started %d times", encode(t, outcome), starts)
		}
	})
}
