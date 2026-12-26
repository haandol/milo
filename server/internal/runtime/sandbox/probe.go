package sandbox

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"sync/atomic"
	"syscall"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// The readiness steps' deadlines. A fresh session may page in the CLI lazily on its first start; the caller's
// readiness deadline still applies.
const (
	sandboxProbeTimeout   = 15 * time.Second
	versionProbeTimeout   = 30 * time.Second
	cliProbeTimeout       = 15 * time.Second
	appServerProbeTimeout = 45 * time.Second
	libraryProbeTimeout   = 10 * time.Second
)

// probeSteps replaces the probe's isolation steps; a nil field runs the sandbox's own.
type probeSteps struct {
	require func() error
	command func(ctx context.Context, workspace string, command []string, opts CommandOptions) (process.Result, error)
	codex   func(ctx context.Context, workspace string, args []string, opts CodexOptions) (process.Result, error)
	session func(ctx context.Context, workspace string, args []string, opts SessionOptions) (codexappserver.Session, error)
}

func (s *Sandbox) stepRequire() error {
	if s.steps != nil && s.steps.require != nil {
		return s.steps.require()
	}
	return s.require()
}

func (s *Sandbox) stepCommand(ctx context.Context, workspace string, command []string, opts CommandOptions) (process.Result, error) {
	if s.steps != nil && s.steps.command != nil {
		return s.steps.command(ctx, workspace, command, opts)
	}
	return s.Command(ctx, workspace, command, opts)
}

func (s *Sandbox) stepCodex(ctx context.Context, workspace string, args []string, opts CodexOptions) (process.Result, error) {
	if s.steps != nil && s.steps.codex != nil {
		return s.steps.codex(ctx, workspace, args, opts)
	}
	return s.Codex(ctx, workspace, args, opts)
}

func (s *Sandbox) stepSession(ctx context.Context, workspace string, args []string, opts SessionOptions) (codexappserver.Session, error) {
	if s.steps != nil && s.steps.session != nil {
		return s.steps.session(ctx, workspace, args, opts)
	}
	return s.CodexSession(ctx, workspace, args, opts)
}

// runtimeCode is the runtime error code err carries, if it is a refusal of this or a lower runtime package.
func runtimeCode(err error) (contract.RuntimeError, bool) {
	var own *Error
	var proc *process.Error
	var app *codexappserver.Error
	switch {
	case errors.As(err, &own):
		return own.Code, true
	case errors.As(err, &proc):
		return proc.Code, true
	case errors.As(err, &app):
		return app.Code, true
	}
	return "", false
}

// toolVersion is the pinned version of the plugin at path when it carries the skill, or nil.
func toolVersion(path, skill string) *string {
	data, err := os.ReadFile(filepath.Join(path, ".codex-plugin", "plugin.json"))
	if err != nil {
		return nil
	}
	var manifest any
	if json.Unmarshal(data, &manifest) != nil {
		return nil
	}
	fields, ok := manifest.(map[string]any)
	if !ok {
		return nil
	}
	contents, err := os.ReadFile(filepath.Join(path, "skills", skill, "SKILL.md"))
	if err != nil {
		return nil
	}
	version, _ := fields["version"].(string)
	if len(contents) == 0 || version != contract.ToolVersion {
		return nil
	}
	return &version
}

// sandboxScript is the probe's isolation check, run by Node.js in both real isolation paths. It exits 0 and
// prints milo-sandbox-ok only when the private file, the schema and the Codex home configuration are
// invisible, no credential variable is set, the process has no capabilities and no new privileges, the PID
// namespace is its own, repository metadata is read-only, the workspace is writable and the loopback
// listener at port is unreachable. With ownLoopback, the path hooks, registered checks, probes and previews
// run in, it also requires a network namespace whose only interface is a working loopback: every address is a
// loopback one, 127.0.0.1 among them, and a server the script starts there answers it.
func sandboxScript(privatePath string, port int, ownLoopback bool) string {
	isolated := `const fs=require('node:fs');const net=require('node:net');
if(fs.existsSync(` + jsString(privatePath) + `)||fs.existsSync('/run/milo/schema.json')||fs.existsSync(` + jsString(codexHomeMount) + `))process.exit(11);
for(const key of Object.keys(process.env))if(/^(AWS_|OPENAI_|CODEX_API_|MILO_)/.test(key))process.exit(12);
const status=fs.readFileSync('/proc/self/status','utf8');if(!/^CapEff:\s+0+$/m.test(status)||!/^NoNewPrivs:\s+1$/m.test(status))process.exit(13);
if(fs.readdirSync('/proc').filter(x=>/^\d+$/.test(x)).length>12)process.exit(14);
try{fs.writeFileSync('/workspace/.git/config','bad');process.exit(15)}catch{}
fs.writeFileSync('/workspace/probe.txt','ok');
`
	session := `const connection=net.connect(` + strconv.Itoa(port) + `,'127.0.0.1');connection.on('connect',()=>process.exit(16));connection.on('error',()=>{fs.writeSync(1,'milo-sandbox-ok');process.exit(0)});setTimeout(()=>{connection.destroy();fs.writeSync(1,'milo-sandbox-ok');process.exit(0)},500);`
	if !ownLoopback {
		return isolated + session
	}
	return isolated + `const addresses=Object.values(require('node:os').networkInterfaces()).flat();
if(!addresses.some(a=>a.address==='127.0.0.1')||addresses.some(a=>!a.internal))process.exit(18);
const server=net.createServer(c=>c.end('own'));server.on('error',()=>process.exit(19));server.listen(0,'127.0.0.1',()=>{const own=net.connect(server.address().port,'127.0.0.1');let got='';own.setEncoding('utf8');own.on('data',d=>{got+=d});own.on('error',()=>process.exit(19));own.on('end',()=>{server.close();if(got!=='own')process.exit(19);` + session + `})});`
}

// launcherWriteScript fails a Codex sandbox that lets its commands write Codex's launcher aliases.
func launcherWriteScript() string {
	return `(function(){const fs=require('node:fs');try{fs.writeFileSync(` + jsString(codexLauncherRoot+"/milo-write-probe") + `,'bad');process.exit(17)}catch{}})();`
}

const libraryScript = `const m=await import("/tools/ontology-writer/scripts/ontology-lib.mjs");if(typeof m.validateModel!=="function")process.exit(1)`

// Probe executes both real isolation paths, the pinned CLI, its own sandbox and app-server, and the pinned
// tools before model-key resolution is allowed. A failed step is a tool_unavailable *Error whose Failure
// names the step and how its process ended, never its output; a step whose process was not confirmed gone is
// outcome_unknown, and its temporary task is kept.
func (s *Sandbox) Probe(ctx context.Context) (contract.RuntimeProbeReadiness, error) {
	if err := s.stepRequire(); err != nil {
		return contract.RuntimeProbeReadiness{}, err
	}
	parent := s.opts.WorkRoot
	if parent == "" {
		parent = os.TempDir()
	}
	if err := os.MkdirAll(parent, 0o700); err != nil {
		return contract.RuntimeProbeReadiness{}, fmt.Errorf("create the probe's work root: %w", err)
	}
	root, err := os.MkdirTemp(parent, "milo-probe-")
	if err != nil {
		return contract.RuntimeProbeReadiness{}, fmt.Errorf("create the probe's task: %w", err)
	}
	preserve := false
	var listener net.Listener
	defer func() {
		if listener != nil {
			listener.Close()
		}
		if !preserve {
			os.RemoveAll(root)
		}
	}()
	// The step being probed; a failure names it with how its process ended, never its output.
	stage := contract.Workspace
	failed := func(result *process.Result) error {
		probe := &contract.ProbeFailure{Stage: stage}
		if result != nil {
			if result.Code != nil {
				code := int64(*result.Code)
				probe.ExitCode = &code
			}
			probe.TimedOut = result.TimedOut
		}
		return &Error{Code: contract.ToolUnavailable, Failure: probe}
	}
	unknown := func() error {
		preserve = true
		return failure(contract.RuntimeErrorOutcomeUnknown)
	}
	var unexpected atomic.Int64

	readiness, err := func() (contract.RuntimeProbeReadiness, error) {
		var none contract.RuntimeProbeReadiness
		workspace := filepath.Join(root, "workspace")
		if err := os.MkdirAll(filepath.Join(workspace, ".git"), 0o777); err != nil {
			return none, err
		}
		if err := os.WriteFile(filepath.Join(workspace, ".git", "config"), []byte("protected"), 0o666); err != nil {
			return none, err
		}
		privatePath := filepath.Join(root, "private")
		if err := os.WriteFile(privatePath, []byte("not-visible"), 0o666); err != nil {
			return none, err
		}
		listener, err = net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			return none, err
		}
		go func(listener net.Listener) {
			for {
				connection, err := listener.Accept()
				if err != nil {
					return
				}
				unexpected.Add(1)
				connection.Close()
			}
		}(listener)
		address, ok := listener.Addr().(*net.TCPAddr)
		if !ok {
			return none, failed(nil)
		}

		stage = contract.Sandbox
		// The command path is the one hooks, registered checks, probes and previews run in: a loopback of its own.
		check, err := s.stepCommand(ctx, workspace, []string{s.Node(), "-e", sandboxScript(privatePath, address.Port, true)},
			CommandOptions{Timeout: sandboxProbeTimeout, Loopback: true})
		if err != nil {
			return none, err
		}
		if !check.Terminated {
			return none, unknown()
		}
		if !exited(check, 0) || check.Stdout != "milo-sandbox-ok" || unexpected.Load() != 0 {
			return none, failed(&check)
		}

		stage = contract.CLIVersion
		// A restored session can lazily load the CLI executable. The caller's readiness deadline still applies.
		version, err := s.stepCodex(ctx, workspace, []string{"--version"}, CodexOptions{Timeout: versionProbeTimeout, ReadOnly: true})
		if err != nil {
			return none, err
		}
		if !version.Terminated {
			return none, unknown()
		}
		if !exited(version, 0) || jsjson.Trim(version.Stdout) != contract.CodexVersion {
			return none, failed(&version)
		}

		stage = contract.CLISandbox
		cliArgs := append(s.CodexConfiguration(false, "", "", EffortHigh, nil),
			"sandbox", "-P", CodexPermissionProfile, "--", s.Node(), "-e", launcherWriteScript()+sandboxScript(privatePath, address.Port, false))
		cli, err := s.stepCodex(ctx, workspace, cliArgs, CodexOptions{Timeout: cliProbeTimeout, SchemaPath: privatePath})
		if err != nil {
			return none, err
		}
		if !cli.Terminated {
			return none, unknown()
		}
		if !exited(cli, 0) || cli.Stdout != "milo-sandbox-ok" || unexpected.Load() != 0 {
			return none, failed(&cli)
		}

		stage = contract.AppServerStart
		// Modifying rounds talk to `codex app-server`; it must start and open a thread in this isolation.
		// Neither step calls the model or any network peer.
		open := func(ctx context.Context, onStdout func([]byte)) (codexappserver.Session, error) {
			args := append([]string{"app-server"}, s.CodexConfiguration(false, "", "", EffortHigh, nil)...)
			return s.stepSession(ctx, workspace, args, SessionOptions{Timeout: appServerProbeTimeout, OnStdout: onStdout})
		}
		// A fresh session may page in the binary on this first start; the readiness deadline still applies.
		appServer, err := codexappserver.ProbeAppServer(ctx, open, appServerProbeTimeout)
		if err != nil {
			return none, err
		}
		if !appServer.Terminated {
			return none, unknown()
		}
		if !appServer.Ready || unexpected.Load() != 0 {
			if appServer.Step != "" {
				stage = appServer.Step
			}
			return none, failed(&appServer.Result)
		}

		stage = contract.Tools
		adrWriter := toolVersion(s.opts.ADRWriterPath, "adr-import")
		ontologyWriter := toolVersion(s.opts.OntologyWriterPath, "ontology-build")
		if adrWriter == nil || ontologyWriter == nil {
			return none, failed(nil)
		}
		if err := syscall.Access(filepath.Join(s.opts.ADRWriterPath, "skills", "adr-new", "SKILL.md"), 0); err != nil {
			return none, err
		}

		stage = contract.Library
		library, err := s.stepCommand(ctx, workspace, []string{s.Node(), "--input-type=module", "-e", libraryScript},
			CommandOptions{Timeout: libraryProbeTimeout, ReadOnly: true})
		if err != nil {
			return none, err
		}
		if !library.Terminated {
			return none, unknown()
		}
		if !exited(library, 0) {
			return none, failed(&library)
		}
		codex := jsjson.Trim(version.Stdout)
		return contract.RuntimeProbeReadiness{
			Runtime:         true,
			Codex:           &codex,
			AdrWriter:       adrWriter,
			OntologyWriter:  ontologyWriter,
			ModelConfigured: false,
		}, nil
	}()
	if err == nil {
		return readiness, nil
	}
	// A step that failed instead of answering is named like one that answered with a failure.
	if code, ok := runtimeCode(err); ok {
		var own *Error
		if errors.As(err, &own) {
			return contract.RuntimeProbeReadiness{}, own
		}
		return contract.RuntimeProbeReadiness{}, &Error{Code: code, Err: err}
	}
	return contract.RuntimeProbeReadiness{}, failed(nil)
}

// exited reports whether the process exited with code.
func exited(result process.Result, code int) bool {
	return result.Code != nil && *result.Code == code
}
