package sandbox

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/process"
)

func completed() process.Result {
	return process.Result{Code: intp(0), Stdout: "milo-sandbox-ok", Terminated: true}
}

// install writes a plugin tree with skills and a manifest of version, or a manifest without one for "".
func install(t *testing.T, path string, skills []string, version string) {
	t.Helper()
	for _, skill := range skills {
		writeFile(t, filepath.Join(path, "skills", skill, "SKILL.md"), "fixture skill")
	}
	manifest := map[string]any{}
	if version != "" {
		manifest["version"] = version
	}
	data, _ := json.Marshal(manifest)
	writeFile(t, filepath.Join(path, ".codex-plugin", "plugin.json"), string(data))
}

// readinessFixture is a sandbox whose isolation steps answer as ready unless a test replaces them; the real
// namespace checks run in the native gate.
type readinessFixture struct {
	sandbox  *Sandbox
	mu       sync.Mutex
	sessions [][]string
}

func newReadinessFixture(t *testing.T, root, adrWriter, ontologyWriter string) *readinessFixture {
	f := &readinessFixture{sandbox: New(Options{
		CodexExecutable:    self(t),
		BunExecutable:      self(t),
		ADRWriterPath:      adrWriter,
		OntologyWriterPath: ontologyWriter,
		WorkRoot:           root,
	})}
	f.sandbox.steps = &probeSteps{
		require: func() error { return nil },
		command: func(context.Context, string, []string, CommandOptions) (process.Result, error) {
			return completed(), nil
		},
		codex: func(_ context.Context, _ string, args []string, _ CodexOptions) (process.Result, error) {
			result := completed()
			if args[0] == "--version" {
				result.Stdout = contract.CodexVersion + "\n"
			}
			return result, nil
		},
	}
	f.session(func(ctx context.Context, _ string, _ []string, opts SessionOptions) (codexappserver.Session, error) {
		return inProcessAppServer(ctx, opts.OnStdout), nil
	})
	return f
}

// session replaces the app-server start, recording each start's arguments.
func (f *readinessFixture) session(start func(context.Context, string, []string, SessionOptions) (codexappserver.Session, error)) {
	f.sandbox.steps.session = func(ctx context.Context, workspace string, args []string, opts SessionOptions) (codexappserver.Session, error) {
		f.mu.Lock()
		f.sessions = append(f.sessions, args)
		f.mu.Unlock()
		return start(ctx, workspace, args, opts)
	}
}

func probeFailure(t *testing.T, err error) *contract.ProbeFailure {
	t.Helper()
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != contract.ToolUnavailable {
		t.Fatalf("error = %v, want tool_unavailable", err)
	}
	return failure.Failure
}

func pinnedTools(t *testing.T, root string) string {
	tools := filepath.Join(root, "tools")
	install(t, tools, []string{"adr-import", "adr-new", "ontology-build"}, contract.ToolVersion)
	return tools
}

func TestAcceptsAColdCLIThatReportsItsVersionAfterTheOldTenSecondLimit(t *testing.T) {
	root := directory(t)
	tools := pinnedTools(t, root)
	f := newReadinessFixture(t, root, tools, tools)
	f.sandbox.steps.codex = func(ctx context.Context, _ string, args []string, opts CodexOptions) (process.Result, error) {
		if args[0] != "--version" {
			return completed(), nil
		}
		return process.Run(ctx, "/bin/sh", []string{"-c", "sleep 12; echo '" + contract.CodexVersion + "'"}, process.Options{Timeout: opts.Timeout})
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	readiness, err := f.sandbox.Probe(ctx)
	if err != nil {
		t.Fatal(err)
	}
	codex, version := contract.CodexVersion, contract.ToolVersion
	want := contract.RuntimeProbeReadiness{Runtime: true, Codex: &codex, AdrWriter: &version, OntologyWriter: &version}
	if !reflect.DeepEqual(readiness, want) {
		t.Fatalf("readiness = %+v", readiness)
	}
	if len(f.sessions) != 1 || f.sessions[0][0] != "app-server" {
		t.Fatalf("sessions = %q", f.sessions)
	}
	// Readiness starts the app-server in the probe's isolation with the probe's configuration.
	want2 := append([]string{"app-server"}, f.sandbox.CodexConfiguration(false, "", "", EffortHigh, nil)...)
	if !reflect.DeepEqual(f.sessions[0], want2) {
		t.Fatalf("app-server arguments = %q", f.sessions[0])
	}
	if entries, _ := os.ReadDir(root); len(entries) != 1 {
		t.Fatalf("the probe left %d entries in its work root", len(entries)-1)
	}
}

func TestNamesTheFailedReadinessStepAndHowItsProcessEndedNeverItsOutput(t *testing.T) {
	root := directory(t)
	tools := pinnedTools(t, root)
	f := newReadinessFixture(t, root, tools, tools)
	// The app-server ends at once, printing a secret-looking line, before answering the handshake.
	f.session(func(ctx context.Context, _ string, _ []string, opts SessionOptions) (codexappserver.Session, error) {
		return process.Start(ctx, "/bin/sh", []string{"-c", "echo token=secret-value >&2; exit 3"}, process.Options{
			Timeout: opts.Timeout, OnStdout: opts.OnStdout, DiscardStderr: true,
		})
	})
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	_, err := f.sandbox.Probe(ctx)
	failure := probeFailure(t, err)
	exit := int64(3)
	if !reflect.DeepEqual(failure, &contract.ProbeFailure{Stage: contract.AppServerInitialize, ExitCode: &exit}) {
		t.Fatalf("failure = %+v", failure)
	}
	data, _ := json.Marshal(failure)
	if strings.Contains(string(data), "secret-value") || strings.Contains(err.Error(), "secret-value") {
		t.Fatal("the failure carries the process output")
	}
	// A failure in an earlier step names that step instead.
	f.sandbox.steps.command = func(context.Context, string, []string, CommandOptions) (process.Result, error) {
		return process.Result{Code: intp(14), Terminated: true}, nil
	}
	_, err = f.sandbox.Probe(ctx)
	exit = 14
	if failure := probeFailure(t, err); !reflect.DeepEqual(failure, &contract.ProbeFailure{Stage: contract.Sandbox, ExitCode: &exit}) {
		t.Fatalf("failure = %+v", failure)
	}
}

// adrWriterInstallation writes the adr-writer of a readiness fixture as it differs from the pinned one.
func adrWriterInstallation(t *testing.T, root, installation string) string {
	path := filepath.Join(root, "adr-writer")
	switch installation {
	case "not installed":
	case "without adr-import":
		install(t, path, []string{"adr-new"}, contract.ToolVersion)
	case "another version":
		install(t, path, []string{"adr-import", "adr-new"}, "0.10.0")
	case "without a version":
		install(t, path, []string{"adr-import", "adr-new"}, "")
	default:
		install(t, path, []string{"adr-import", "adr-new"}, contract.ToolVersion)
	}
	return path
}

// probeADRWriter probes a sandbox whose isolation and CLI steps answer as ready, so only the tool check
// decides.
func probeADRWriter(t *testing.T, installation string) (contract.RuntimeProbeReadiness, error) {
	root := directory(t)
	ontologyWriter := filepath.Join(root, "ontology-writer")
	install(t, ontologyWriter, []string{"ontology-build"}, contract.ToolVersion)
	f := newReadinessFixture(t, root, adrWriterInstallation(t, root, installation), ontologyWriter)
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	return f.sandbox.Probe(ctx)
}

func TestReportsThePinnedADRWriterInstalledWithItsImportSkill(t *testing.T) {
	readiness, err := probeADRWriter(t, "pinned")
	if err != nil {
		t.Fatal(err)
	}
	if !readiness.Runtime || readiness.AdrWriter == nil || *readiness.AdrWriter != contract.ToolVersion {
		t.Fatalf("readiness = %+v", readiness)
	}
}

func TestFailsReadinessAtTheToolsStepWithoutThePinnedADRWriter(t *testing.T) {
	for _, installation := range []string{"not installed", "another version", "without a version", "without adr-import"} {
		t.Run(installation, func(t *testing.T) {
			_, err := probeADRWriter(t, installation)
			if failure := probeFailure(t, err); !reflect.DeepEqual(failure, &contract.ProbeFailure{Stage: contract.Tools}) {
				t.Fatalf("failure = %+v", failure)
			}
		})
	}
}

func TestFailsTheRealProbeBeforeAnyStepWhenNamespaceToolingIsAbsent(t *testing.T) {
	root := directory(t)
	sandbox := New(Options{
		CodexExecutable:    self(t),
		BunExecutable:      self(t),
		ADRWriterPath:      root,
		OntologyWriterPath: root,
		WorkRoot:           root,
		BwrapExecutable:    filepath.Join(root, "not-installed-bwrap"),
	})
	_, err := sandbox.Probe(context.Background())
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != contract.ToolUnavailable || failure.Failure != nil {
		t.Fatalf("error = %+v", err)
	}
	if entries, _ := os.ReadDir(root); len(entries) != 0 {
		t.Fatalf("the refused probe made %d entries", len(entries))
	}
}

func TestKeepsTheProbeTaskWhenAStepIsNotConfirmedGone(t *testing.T) {
	root := directory(t)
	tools := pinnedTools(t, root)
	f := newReadinessFixture(t, root, tools, tools)
	f.sandbox.steps.command = func(context.Context, string, []string, CommandOptions) (process.Result, error) {
		return process.Result{Code: nil, Terminated: false}, nil
	}
	_, err := f.sandbox.Probe(context.Background())
	wantRuntimeError(t, err, contract.RuntimeErrorOutcomeUnknown)
	entries, _ := os.ReadDir(root)
	kept := 0
	for _, entry := range entries {
		if strings.HasPrefix(entry.Name(), "milo-probe-") {
			kept++
		}
	}
	if kept != 1 {
		t.Fatalf("kept %d probe tasks", kept)
	}
}

func TestRunsTheProbeScriptsOfTheIsolationContract(t *testing.T) {
	root := directory(t)
	tools := pinnedTools(t, root)
	f := newReadinessFixture(t, root, tools, tools)
	var commands, codex [][]string
	var commandOptions []CommandOptions
	var codexOptions []CodexOptions
	var mu sync.Mutex
	f.sandbox.steps.command = func(_ context.Context, workspace string, command []string, opts CommandOptions) (process.Result, error) {
		mu.Lock()
		commands = append(commands, command)
		commandOptions = append(commandOptions, opts)
		mu.Unlock()
		return completed(), nil
	}
	f.sandbox.steps.codex = func(_ context.Context, _ string, args []string, opts CodexOptions) (process.Result, error) {
		mu.Lock()
		codex = append(codex, args)
		codexOptions = append(codexOptions, opts)
		mu.Unlock()
		result := completed()
		if args[0] == "--version" {
			result.Stdout = contract.CodexVersion + "\n"
		}
		return result, nil
	}
	if _, err := f.sandbox.Probe(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(commands) != 2 || len(codex) != 2 {
		t.Fatalf("commands = %d, codex = %d", len(commands), len(codex))
	}
	// The isolation check runs in the network the checks run in, a loopback of its own; the library check with
	// no cache, tools or loopback. The version runs read-only, and the CLI's own sandbox with the private file as
	// its schema, which it must not see.
	if !reflect.DeepEqual(commandOptions, []CommandOptions{{Timeout: 15 * time.Second, Loopback: true}, {Timeout: 10 * time.Second, ReadOnly: true}}) {
		t.Fatalf("command options = %+v", commandOptions)
	}
	if !reflect.DeepEqual(codexOptions[0], CodexOptions{Timeout: 30 * time.Second, ReadOnly: true}) ||
		codexOptions[1].Timeout != 15*time.Second || codexOptions[1].ReadOnly || filepath.Base(codexOptions[1].SchemaPath) != "private" {
		t.Fatalf("codex options = %+v", codexOptions)
	}
	script := commands[0][len(commands[0])-1]
	if !reflect.DeepEqual(commands[0], f.sandbox.Bun("-e", script)) || !strings.HasPrefix(script, "const fs=require('node:fs');const net=require('node:net');\nif(fs.existsSync(\"") ||
		!strings.Contains(script, `/private")||fs.existsSync('/run/milo/schema.json')||fs.existsSync("/codex-state/config.toml"))process.exit(11);`) ||
		!strings.Contains(script, `if(!/^CapEff:\s+0+$/m.test(status)||!/^NoNewPrivs:\s+1$/m.test(status))process.exit(13);`) {
		t.Fatalf("sandbox script = %q", script)
	}
	// The command path also proves its network: only loopback addresses, and a server of its own answers there,
	// before the session's loopback listener is found unreachable.
	own := strings.Index(script, "const addresses=")
	session := strings.Index(script, "const connection=net.connect(")
	if own < 0 || session < own || !strings.Contains(script, `if(!addresses.some(a=>a.address==='127.0.0.1')||addresses.some(a=>!a.internal))process.exit(18);`) ||
		!strings.Contains(script, `server.listen(0,'127.0.0.1',`) || !strings.Contains(script, `if(got!=='own')process.exit(19);`) {
		t.Fatalf("sandbox script = %q", script)
	}
	cli := codex[1]
	configuration := f.sandbox.CodexConfiguration(false, "", "", EffortHigh, nil)
	wantPrefix := append(append(configuration, "sandbox", "-P", "milo-task", "--"), f.sandbox.Bun("-e")...)
	if !reflect.DeepEqual(cli[:len(wantPrefix)], wantPrefix) || len(cli) != len(wantPrefix)+1 {
		t.Fatalf("cli sandbox arguments = %q", cli)
	}
	// Codex's own sandbox has no network at all; it runs the same checks without the loopback one.
	if want := `(function(){const fs=require('node:fs');try{fs.writeFileSync("/codex-state/tmp/arg0-linux/milo-write-probe",'bad');process.exit(17)}catch{}})();` + script[:own] + script[session:strings.Index(script, "})});")]; cli[len(cli)-1] != want {
		t.Fatalf("cli sandbox script = %q", cli[len(cli)-1])
	}
	if want := f.sandbox.Bun("-e", `const m=await import("/tools/ontology-writer/scripts/ontology-lib.mjs");if(typeof m.validateModel!=="function")process.exit(1)`); !reflect.DeepEqual(commands[1], want) {
		t.Fatalf("library check = %q", commands[1])
	}
}

func TestNamesTheAppServerStartWhenTheSessionCannotStart(t *testing.T) {
	root := directory(t)
	tools := pinnedTools(t, root)
	f := newReadinessFixture(t, root, tools, tools)
	f.session(func(context.Context, string, []string, SessionOptions) (codexappserver.Session, error) {
		return nil, errors.New("launcher failed: secret-value")
	})
	_, err := f.sandbox.Probe(context.Background())
	failure := probeFailure(t, err)
	data, _ := json.Marshal(failure)
	if string(data) != `{"exitCode":null,"stage":"app_server_start","timedOut":false}` {
		t.Fatalf("failure = %s", data)
	}
	if strings.Contains(err.Error(), "secret-value") {
		t.Fatal("the failure carries the cause")
	}
}
