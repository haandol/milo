package sandbox

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// TestNativeIsolationAcceptsThePinnedCLIAndPassesTheRealProbe is the native gate of the runtime image: it
// uses the real pinned CLI and kernel namespaces and never substitutes stand-ins for missing isolation. It
// runs only where the image's pinned Codex is named by MILO_NATIVE_CODEX_EXECUTABLE (tools under
// MILO_NATIVE_TOOLS_ROOT, /opt/milo/tools by default), as in the runtime image's verification.
func TestNativeIsolationAcceptsThePinnedCLIAndPassesTheRealProbe(t *testing.T) {
	codex := os.Getenv("MILO_NATIVE_CODEX_EXECUTABLE")
	if codex == "" {
		t.Skip("the native gate runs in the runtime image with MILO_NATIVE_CODEX_EXECUTABLE naming the pinned Codex")
	}
	toolsRoot := os.Getenv("MILO_NATIVE_TOOLS_ROOT")
	if toolsRoot == "" {
		toolsRoot = "/opt/milo/tools"
	}
	codex, err := filepath.EvalSymlinks(codex)
	if err != nil {
		t.Fatalf("the pinned Codex must already be installed in the runtime image: %v", err)
	}
	node := DefaultNodeExecutable
	if _, err := os.Stat(node); err != nil {
		if node, err = exec.LookPath("node"); err != nil {
			t.Fatal("the runtime image must carry Node.js")
		}
	}
	roots, err := CodexInstallationRoots(codex)
	if err != nil {
		t.Fatal(err)
	}
	root := directory(t)
	sandbox := New(Options{
		CodexExecutable:    codex,
		NodeExecutable:     node,
		ADRWriterPath:      filepath.Join(toolsRoot, "adr-writer"),
		OntologyWriterPath: filepath.Join(toolsRoot, "ontology-writer"),
		RuntimeReadRoots:   roots,
		WorkRoot:           filepath.Join(root, "tasks"),
	})
	// Configuration parsing is verified also on hosts that deny native namespace creation.
	home := filepath.Join(root, "configuration")
	temp := filepath.Join(root, "configuration-temp")
	mkdir(t, home)
	mkdir(t, temp)
	ctx := context.Background()
	for _, tools := range []*Tools{nil, {Source: temp, Path: []string{LanguageToolsRoot + "/installs/python/3.13.1/bin"}}} {
		args := append(sandbox.CodexConfiguration(false, "", "", EffortHigh, tools), "features", "list")
		result, err := process.Run(ctx, codex, args, process.Options{
			Timeout:        10 * time.Second,
			MaxOutputBytes: 64 * 1024,
			Env:            map[string]string{"CODEX_HOME": home, "TMPDIR": temp},
		})
		if err != nil || !result.Terminated || !exited(result, 0) {
			t.Fatalf("the pinned Codex must accept the provider, permission and language tools configuration (tools: %v): %+v %v",
				tools != nil, result.Code, err)
		}
	}
	readiness, err := sandbox.Probe(ctx)
	if err != nil {
		var failure *Error
		if errors.As(err, &failure) && failure.Failure != nil {
			t.Fatalf("actual bwrap/unshare and the pinned Codex permission-profile probe did not pass: %v at %s", err, failure.Failure.Stage)
		}
		t.Fatalf("actual bwrap/unshare and the pinned Codex permission-profile probe did not pass: %v", err)
	}
	if readiness.Codex == nil || *readiness.Codex != contract.CodexVersion || !readiness.Runtime || readiness.ModelConfigured {
		t.Fatalf("readiness = %+v", readiness)
	}
}
