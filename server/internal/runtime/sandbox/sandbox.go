// Package sandbox runs Codex, workspace hooks and development checks inside the task session's Linux
// isolation: bubblewrap on an empty root filesystem with only the runtime executables and the explicit task
// and tool roots mounted, a cleared and fixed environment, no capabilities, and new user, PID, IPC and UTS
// namespaces.
//
// Codex keeps loopback for its trusted model gateway, and the commands it generates run under the granular
// permission profile its configuration names. Hooks and checks additionally leave the session's network through
// unshare: a hook, a registered check, an evaluation probe and a preview each get a network namespace of their
// own whose only interface is a working loopback (CommandOptions.Loopback), so a test can serve and reach its
// own loopback server while nothing outside the namespace is reachable. The argument vectors, mounts,
// environment and paths built here are the isolation contract.
package sandbox

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"syscall"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

const (
	// BwrapExecutable is the image's bubblewrap.
	BwrapExecutable = "/usr/bin/bwrap"
	// UnshareExecutable is the image's unshare, which gives hooks and checks their own network namespace.
	UnshareExecutable = "/usr/bin/unshare"
	// DefaultBunExecutable is the image's Bun, which the isolation mounts for the hook runner, the readiness
	// probe's scripts, the tools' library check and the ontology check.
	DefaultBunExecutable = "/usr/local/bin/bun"
	// CodexPermissionProfile is the permission profile Codex's generated commands run under.
	CodexPermissionProfile = "milo-task"
	// CodexHomeConfiguration is the whole home configuration file of the app-server. `codex app-server` takes
	// a project's trust from its home configuration file and not from `-c` overrides, so without this file it
	// loads the repository's `.codex/config.toml` and starts the MCP servers listed there. The file is mounted
	// read-only into the app-server's otherwise empty Codex home. The one-shot `exec` ignores it
	// (`--ignore-user-config`) and gets the same trust from its override.
	CodexHomeConfiguration = "[projects.\"/workspace\"]\ntrust_level = \"untrusted\"\n"
	// FixedCommandPath is the fixed PATH of every process in the isolation; only installed language tools go
	// before it.
	FixedCommandPath = "/usr/local/bin:/usr/bin:/bin"
	// LanguageToolsRoot is where the session's installed language tools appear inside the isolation. mise
	// records absolute paths in what it installs, so the installation and every later process see the tools at
	// this one place.
	LanguageToolsRoot = "/opt/milo-tools"
	// MiseExecutable is the image's pinned mise. It sits outside the fixed PATH, so no hook, check or Codex
	// command runs it by name and reads the repository's tool version files with it; only the runner calls
	// it, by this path.
	MiseExecutable = "/usr/local/libexec/milo/mise"
	// DependencyCacheRoot is where a task's dependency cache appears inside its hooks and checks.
	DependencyCacheRoot = "/cache"
	// WorkspaceRoot is where the task workspace appears inside the isolation, and every process's working
	// directory.
	WorkspaceRoot = "/workspace"
	// SchemaPath is where a one-shot Codex invocation's output schema appears inside the isolation.
	SchemaPath = "/run/milo/schema.json"
	// CodexStateRoot is Codex's home inside the isolation. Codex's nested filesystem helpers replace /tmp, so
	// its launcher aliases must live outside it.
	CodexStateRoot = "/codex-state"
)

// codexLauncherRoot holds the launcher symlinks Codex re-enters its sandbox through.
const codexLauncherRoot = CodexStateRoot + "/tmp/arg0-linux"

// codexHomeMount is where the app-server's home configuration file appears.
const codexHomeMount = CodexStateRoot + "/config.toml"

// The gateway and model a configuration names when the caller gives none: the probe's, which reach nothing.
const (
	probeGateway = "http://127.0.0.1:1/v1"
	probeModel   = "probe"
)

var systemRoots = []string{"/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc/ld.so.cache", "/etc/alternatives"}

// fixedEnvironment names the variables every isolated process gets and no added variable replaces.
var fixedEnvironment = map[string]bool{"PATH": true, "LANG": true, "HOME": true, "TMPDIR": true, "CODEX_HOME": true}

// Variable is one environment variable added to a process in the isolation, in the order it is set.
type Variable struct {
	Name  string
	Value string
}

// DependencyCacheEnvironment is the package-manager configuration a process with the dependency cache gets:
// the caches that default under HOME, which every isolated process gets fresh, point into the task's
// dependency cache instead, so what an install hook downloads is there for the offline checks after it.
func DependencyCacheEnvironment() []Variable {
	return []Variable{
		{"XDG_CACHE_HOME", DependencyCacheRoot + "/xdg"},
		{"GOPATH", DependencyCacheRoot + "/go"},
		{"GOMODCACHE", DependencyCacheRoot + "/go/pkg/mod"},
		{"GOCACHE", DependencyCacheRoot + "/go/build"},
		{"CARGO_HOME", DependencyCacheRoot + "/cargo"},
		{"GRADLE_USER_HOME", DependencyCacheRoot + "/gradle"},
		{"MAVEN_OPTS", "-Dmaven.repo.local=" + DependencyCacheRoot + "/m2/repository"},
		{"npm_config_cache", DependencyCacheRoot + "/npm"},
		{"YARN_CACHE_FOLDER", DependencyCacheRoot + "/yarn"},
		// yarn 4 keeps the packages a Plug'n'Play project loads at run time here.
		{"YARN_GLOBAL_FOLDER", DependencyCacheRoot + "/yarn/global"},
		{"PIP_CACHE_DIR", DependencyCacheRoot + "/pip"},
		{"UV_CACHE_DIR", DependencyCacheRoot + "/uv"},
		{"POETRY_CACHE_DIR", DependencyCacheRoot + "/poetry"},
	}
}

// DependencyCacheOf is a task workspace's dependency cache: beside the workspace, in the directory the task
// owns.
func DependencyCacheOf(workspace string) string {
	return filepath.Join(filepath.Dir(workspace), "dependency-cache")
}

// Tools are the installed language tools a process runs with: the session's tools directory, mounted
// read-only so no process changes what later rounds use, and the installed versions' bin directories, put
// before the fixed PATH.
type Tools struct {
	// Source is the tools directory on the host.
	Source string
	// Path lists directories inside the isolation, under LanguageToolsRoot.
	Path []string
}

// CommandPath is the PATH of a process in the isolation: the installed tools' bin directories first, then
// the fixed one.
func CommandPath(tools *Tools) string {
	var entries []string
	if tools != nil {
		entries = append(entries, tools.Path...)
	}
	return strings.Join(append(entries, FixedCommandPath), ":")
}

func toolMounts(tools *Tools) []Mount {
	if tools == nil {
		return nil
	}
	return []Mount{{Source: tools.Source, Target: LanguageToolsRoot}}
}

// Mount is a host path made visible inside the isolation.
type Mount struct {
	Source string
	Target string
	// Writable mounts the source read-write; otherwise it is read-only.
	Writable bool
	// Optional mounts only when the source exists: a workspace without it has nothing there to protect.
	Optional bool
}

// Options configure a sandbox.
type Options struct {
	CodexExecutable string
	// BunExecutable is the Bun the isolation mounts read-only for the runner's own scripts and Codex's
	// commands may read; DefaultBunExecutable when empty.
	BunExecutable      string
	ADRWriterPath      string
	OntologyWriterPath string
	// WorkRoot is where the readiness probe makes its temporary task; the system temporary directory when
	// empty.
	WorkRoot string
	// RuntimeReadRoots are additional sealed image tools only, never a user home or an operational data
	// directory.
	RuntimeReadRoots []string
	// BwrapExecutable is BwrapExecutable when empty.
	BwrapExecutable string
	// UnshareExecutable is UnshareExecutable when empty.
	UnshareExecutable string
	// MiseExecutable is the mise that installs declared language tools, as the isolation sees it; the image's
	// pinned one (MiseExecutable) when empty.
	MiseExecutable string
	// ToolsRoot is the session's language tools directory on the host, outside every workspace, kept between
	// tasks so an installed version is reused; `language-tools` under the work root when empty.
	ToolsRoot string
	// ModelCatalog is the model's Codex catalog on the host (WriteModelCatalog), mounted read-only for Codex
	// alone; Codex uses its own metadata when empty.
	ModelCatalog string
}

// Error is an isolation the runtime refused or could not prove, with the runtime contract's error code. Its
// message is the code alone. Failure names the readiness step that failed and how its process ended, never
// its output.
type Error struct {
	Code    contract.RuntimeError
	Failure *contract.ProbeFailure
	Err     error
}

func (e *Error) Error() string { return string(e.Code) }

// Unwrap returns the cause, for errors.Is and errors.As; it is never meant for logs.
func (e *Error) Unwrap() error { return e.Err }

func failure(code contract.RuntimeError) error { return &Error{Code: code} }

// Sandbox is the task session's isolation. It is safe for concurrent use.
type Sandbox struct {
	opts Options
	// steps replaces the probe's steps in tests; nil runs the real ones.
	steps *probeSteps
}

// New returns the sandbox the options describe.
func New(opts Options) *Sandbox {
	return &Sandbox{opts: opts}
}

// Options returns the sandbox's options as given.
func (s *Sandbox) Options() Options { return s.opts }

func (s *Sandbox) bwrap() string { return or(s.opts.BwrapExecutable, BwrapExecutable) }

func (s *Sandbox) unshare() string { return or(s.opts.UnshareExecutable, UnshareExecutable) }

func (s *Sandbox) bun() string { return or(s.opts.BunExecutable, DefaultBunExecutable) }

// Bun is the command that runs one of Milo's own scripts inside the isolation with the mounted Bun.
func (s *Sandbox) Bun(args ...string) []string { return BunCommand(s.bun(), args...) }

// BunCommand is the command that runs one of Milo's own scripts with the Bun at executable. The working directory
// is the target repository's, whose bunfig.toml names scripts Bun would run first and whose .env it would load;
// the flags keep both out.
func BunCommand(executable string, args ...string) []string {
	return append([]string{executable, "--no-env-file", "--config=/dev/null"}, args...)
}

func or(value, fallback string) string {
	if value == "" {
		return fallback
	}
	return value
}

// require refuses a host that cannot provide the isolation: not Linux, running as root, or without the
// launchers.
func (s *Sandbox) require() error {
	if runtime.GOOS != "linux" || os.Getuid() == 0 {
		return failure(contract.ToolUnavailable)
	}
	for _, path := range []string{s.bwrap(), s.unshare()} {
		if syscall.Access(path, 0) != nil {
			return failure(contract.ToolUnavailable)
		}
	}
	return nil
}

// realpath is the canonical absolute path of an existing path.
func realpath(path string) (string, error) {
	if path == "" {
		return "", &fs.PathError{Op: "realpath", Path: path, Err: syscall.ENOENT}
	}
	absolute, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	return filepath.EvalSymlinks(absolute)
}

// merged adds each variable to base in order; a variable already named keeps its place and takes the new
// value.
func merged(base, added []Variable) []Variable {
	out := slices.Clone(base)
	for _, variable := range added {
		index := slices.IndexFunc(out, func(v Variable) bool { return v.Name == variable.Name })
		if index >= 0 {
			out[index].Value = variable.Value
		} else {
			out = append(out, variable)
		}
	}
	return out
}

// within reports whether a mounted directory holds path.
func within(mounted map[string]bool, path string) bool {
	for dir := filepath.Dir(path); ; dir = filepath.Dir(dir) {
		if mounted[dir] {
			return true
		}
		if dir == filepath.Dir(dir) {
			return false
		}
	}
}

// arguments builds bubblewrap's arguments: an empty root, the system and explicit runtime roots read-only,
// fresh /proc, /dev and /tmp, the given mounts, the fixed environment with the extra variables after it, and
// the command.
func (s *Sandbox) arguments(mounts []Mount, command []string, tools *Tools, env []Variable) ([]string, error) {
	if err := s.require(); err != nil {
		return nil, err
	}
	// The fixed variables are never replaced: an extra variable only adds to them.
	for _, variable := range env {
		if fixedEnvironment[variable.Name] {
			return nil, failure(contract.InvalidInput)
		}
	}
	args := []string{
		"--unshare-user",
		"--unshare-pid",
		"--unshare-ipc",
		"--unshare-uts",
		"--new-session",
		"--die-with-parent",
		"--tmpfs",
		"/",
	}
	mounted := map[string]bool{}
	explicit := append([]string{s.bun(), s.opts.CodexExecutable}, s.opts.RuntimeReadRoots...)
	for _, path := range append(slices.Clone(systemRoots), explicit...) {
		canonical, err := realpath(path)
		if err != nil {
			if slices.Contains(explicit, path) {
				return nil, &Error{Code: contract.ToolUnavailable, Err: err}
			}
			continue
		}
		targets := []string{path}
		switch {
		case canonical == path:
		case within(mounted, path):
			// The link came with the root that holds it, and bubblewrap refuses to mount on a link.
			targets = []string{canonical}
		default:
			targets = append(targets, canonical)
		}
		for _, target := range targets {
			if !mounted[target] {
				args = append(args, "--ro-bind", target, target)
			}
			mounted[target] = true
		}
	}
	args = append(args,
		"--proc", "/proc",
		"--dev", "/dev",
		"--tmpfs", "/tmp",
		"--dir", "/tmp/home",
		"--dir", "/tmp/task",
		"--dir", CodexStateRoot,
	)
	for _, mount := range mounts {
		source, err := realpath(mount.Source)
		if err != nil {
			if mount.Optional && errors.Is(err, fs.ErrNotExist) {
				continue
			}
			return nil, fmt.Errorf("resolve a mount source: %w", err)
		}
		flag := "--ro-bind"
		if mount.Writable {
			flag = "--bind"
		}
		args = append(args, flag, source, mount.Target)
	}
	args = append(args,
		"--clearenv",
		"--setenv", "PATH", CommandPath(tools),
		"--setenv", "LANG", "C.UTF-8",
		"--setenv", "HOME", "/tmp/home",
		"--setenv", "TMPDIR", "/tmp/task",
		"--setenv", "CODEX_HOME", CodexStateRoot,
	)
	for _, variable := range env {
		args = append(args, "--setenv", variable.Name, variable.Value)
	}
	args = append(args, "--chdir", WorkspaceRoot, "--cap-drop", "ALL", "--")
	return append(args, command...), nil
}

// Effort is how much a model process reasons before it answers.
type Effort string

const (
	EffortMedium Effort = "medium"
	EffortHigh   Effort = "high"
)

// CodexConfiguration is the `-c` options every Codex invocation runs with. CLI options override project
// guidance; repository configuration can never add tools or permissions. Installed language tools are
// readable and on the PATH of Codex's commands, never writable. An empty gateway or model names the probe's,
// which reach nothing.
func (s *Sandbox) CodexConfiguration(readOnly bool, gateway, model string, effort Effort, tools *Tools) []string {
	gateway = or(gateway, probeGateway)
	model = or(model, probeModel)
	var roots []string
	if tools != nil {
		roots = append(roots, LanguageToolsRoot)
	}
	roots = append(roots, s.bun())
	roots = append(roots, s.opts.RuntimeReadRoots...)
	grants := make([]string, len(roots))
	for i, root := range roots {
		grants[i] = jsString(root) + `="read"`
	}
	workspace := "write"
	if readOnly {
		workspace = "read"
	}
	values := []string{
		`approval_policy="never"`,
		"default_permissions=" + jsString(CodexPermissionProfile),
		`web_search="disabled"`,
		"allow_login_shell=false",
		"check_for_update_on_startup=false",
		// The isolation reaches only the gateway: Codex would otherwise wait five seconds, as each invocation
		// ends, for its own usage report to leave.
		"analytics.enabled=false",
		`otel.metrics_exporter="none"`,
		"features.apps=false",
		"features.hooks=false",
		"features.multi_agent=false",
		"features.memories=false",
		"features.plugins=false",
		"features.remote_plugin=false",
		"features.skill_mcp_dependency_install=false",
		"features.network_proxy=false",
		"features.use_legacy_landlock=false",
		`history.persistence="none"`,
		`projects."/workspace".trust_level="untrusted"`,
		"model=" + jsString(model),
		"model_reasoning_effort=" + jsString(string(effort)),
		`model_provider="milo"`,
		`model_providers.milo.name="Milo loopback gateway"`,
		"model_providers.milo.base_url=" + jsString(gateway),
		`model_providers.milo.wire_api="responses"`,
		"model_providers.milo.requires_openai_auth=false",
		"model_providers.milo.supports_websockets=false",
		`model_providers.milo.capabilities.remote_compaction="unsupported"`,
		"model_providers.milo.request_max_retries=0",
		"model_providers.milo.stream_max_retries=0",
		// Codex re-enters its sandbox through these launcher symlinks; config and state stay hidden.
		"permissions." + CodexPermissionProfile + `.filesystem={ ":root"="deny", ":minimal"="read", "/tmp"="deny", "/tmp/task"="write", ` +
			jsString(codexLauncherRoot) + `="read", "/workspace"="` + workspace + `", "/workspace/.git"="read", "/workspace/.codex"="read", "/workspace/.agents"="read", "/tools"="read", ` +
			strings.Join(grants, ", ") + " }",
		"permissions." + CodexPermissionProfile + ".network.enabled=false",
		`shell_environment_policy.inherit="none"`,
		"shell_environment_policy.set={ PATH=" + jsString(CommandPath(tools)) +
			`, LANG="C.UTF-8", HOME="/tmp/task", TMPDIR="/tmp/task", TMP="/tmp/task", TEMP="/tmp/task" }`,
	}
	if s.opts.ModelCatalog != "" {
		values = append(values, "model_catalog_json="+jsString(ModelCatalogPath))
	}
	out := make([]string, 0, 2*len(values))
	for _, value := range values {
		out = append(out, "-c", value)
	}
	return out
}

func (s *Sandbox) workspaceMounts(workspace string, readOnly bool) []Mount {
	return []Mount{
		{Source: workspace, Target: WorkspaceRoot, Writable: !readOnly},
		// Repository metadata stays read-only; a probe's copy has none, so its probe cannot tell the candidate
		// from the base by an uncommitted diff.
		{Source: filepath.Join(workspace, ".git"), Target: WorkspaceRoot + "/.git", Optional: true},
		{Source: s.opts.ADRWriterPath, Target: "/tools/adr-writer"},
		{Source: s.opts.OntologyWriterPath, Target: "/tools/ontology-writer"},
	}
}

// codexMounts are the mounts of every Codex process: the workspace's, the language tools and the model catalog.
func (s *Sandbox) codexMounts(workspace string, readOnly bool, tools *Tools) []Mount {
	mounts := append(s.workspaceMounts(workspace, readOnly), toolMounts(tools)...)
	if s.opts.ModelCatalog != "" {
		mounts = append(mounts, Mount{Source: s.opts.ModelCatalog, Target: ModelCatalogPath})
	}
	return mounts
}

// CommandOptions are one hook's or check's limits and isolation.
type CommandOptions struct {
	Timeout  time.Duration
	ReadOnly bool
	Mounts   []Mount
	Input    string
	// Loopback gives the command a network namespace of its own with only a working loopback: a hook reaches
	// its proxy socket, and a check, probe or preview its own loopback servers. Nothing beyond that loopback is
	// reachable, the session's loopback included. Without it the namespace is empty and even its loopback is
	// down, for the runner's own tool processes.
	Loopback bool
	// Tools are the installed language tools the command runs with.
	Tools *Tools
	// Env adds variables to the fixed environment, for the runner's own tool processes; never a credential.
	// Naming a fixed variable is refused as invalid_input.
	Env []Variable
	// DependencyCache mounts the workspace's own dependency cache (see DependencyCacheOf) writable, with
	// DependencyCacheEnvironment, for a workspace hook or a check of the task, or a UI test side; never for a
	// probe, which runs without installed dependencies.
	DependencyCache bool
	// ExtraFiles are the command's descriptors 3, 4, … in order: only the runner's own browser pipe, never a
	// credential. Every process the command starts inherits them unless it closes them. Command closes these
	// copies on every path; the caller keeps and closes its own ends.
	ExtraFiles []*os.File
}

// Command runs a hook or check in the isolation inside an empty network namespace (only a loopback with
// opts.Loopback). The added variables are for the command inside; the launcher keeps the fixed process
// environment.
func (s *Sandbox) Command(ctx context.Context, workspace string, command []string, opts CommandOptions) (process.Result, error) {
	cache := ""
	if opts.DependencyCache {
		cache = DependencyCacheOf(workspace)
		if err := os.MkdirAll(cache, 0o700); err != nil {
			closeFiles(opts.ExtraFiles)
			return process.Result{}, fmt.Errorf("create the dependency cache: %w", err)
		}
	}
	mounts := append(s.workspaceMounts(workspace, opts.ReadOnly), toolMounts(opts.Tools)...)
	env := merged(nil, opts.Env)
	if cache != "" {
		mounts = append(mounts, Mount{Source: cache, Target: DependencyCacheRoot, Writable: true})
		env = merged(DependencyCacheEnvironment(), opts.Env)
	}
	mounts = append(mounts, opts.Mounts...)
	inner, err := s.arguments(mounts, command, opts.Tools, env)
	if err != nil {
		closeFiles(opts.ExtraFiles)
		return process.Result{}, err
	}
	args := []string{"--user", "--map-current-user", "--net", "--fork", "--kill-child=KILL", "--", s.bwrap()}
	if opts.Loopback {
		args = append(args, "--unshare-net")
	}
	args = append(args, inner...)
	// process.Run owns the extra files from here and closes them on every path.
	return process.Run(ctx, s.unshare(), args, process.Options{Timeout: opts.Timeout, Input: opts.Input, ExtraFiles: opts.ExtraFiles})
}

// closeFiles closes each file; one already closed stays closed.
func closeFiles(files []*os.File) {
	for _, f := range files {
		if f != nil {
			_ = f.Close()
		}
	}
}

// CodexOptions are one one-shot Codex invocation's limits and isolation.
type CodexOptions struct {
	Timeout time.Duration
	// Watch reports the invocation's quiet time; a stall the conductor step orders stops it.
	Watch    *watch.Watch
	ReadOnly bool
	// SchemaPath is the host file mounted read-only at SchemaPath; empty mounts none.
	SchemaPath string
	Input      string
	// Tools are the installed language tools Codex's commands run with, mounted for them;
	// CodexConfiguration puts them on the commands' PATH. Codex itself keeps the fixed PATH, so no tool
	// stands in for its own helpers.
	Tools *Tools
}

// Codex runs the Codex CLI once in the isolation with the given arguments.
func (s *Sandbox) Codex(ctx context.Context, workspace string, args []string, opts CodexOptions) (process.Result, error) {
	mounts := s.codexMounts(workspace, opts.ReadOnly, opts.Tools)
	if opts.SchemaPath != "" {
		mounts = append(mounts, Mount{Source: opts.SchemaPath, Target: SchemaPath})
	}
	bwrapArgs, err := s.arguments(mounts, append([]string{s.opts.CodexExecutable}, args...), nil, nil)
	if err != nil {
		return process.Result{}, err
	}
	return process.Run(ctx, s.bwrap(), bwrapArgs, process.Options{Timeout: opts.Timeout, Watch: opts.Watch, Input: opts.Input})
}

// SessionOptions are a long-lived Codex session's limits and output.
type SessionOptions struct {
	Timeout  time.Duration
	OnStdout func(chunk []byte)
	// Tools are the installed language tools Codex's commands run with, as for Codex.
	Tools *Tools
}

// CodexSession starts a long-lived Codex process (the app-server) in exactly the isolation of a modifying
// Codex invocation: the same mounts, writable workspace, cleared environment and launcher, with the read-only
// home configuration CodexHomeConfiguration. Its input stays open and its output is streamed to
// opts.OnStdout; standard error is discarded and never logged.
func (s *Sandbox) CodexSession(ctx context.Context, workspace string, args []string, opts SessionOptions) (*process.Handle, error) {
	// The task's own directory holds the read-only home configuration and is removed with the task.
	home := filepath.Join(filepath.Dir(workspace), ".codex-home-config.toml")
	if err := os.Remove(home); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return nil, fmt.Errorf("replace the Codex home configuration: %w", err)
	}
	if err := os.WriteFile(home, []byte(CodexHomeConfiguration), 0o444); err != nil {
		return nil, fmt.Errorf("write the Codex home configuration: %w", err)
	}
	mounts := s.codexMounts(workspace, false, opts.Tools)
	mounts = append(mounts, Mount{Source: home, Target: codexHomeMount})
	bwrapArgs, err := s.arguments(mounts, append([]string{s.opts.CodexExecutable}, args...), nil, nil)
	if err != nil {
		return nil, err
	}
	return process.Start(ctx, s.bwrap(), bwrapArgs, process.Options{
		Timeout:       opts.Timeout,
		OnStdout:      opts.OnStdout,
		DiscardStderr: true,
	})
}

// CodexInstallationRoots resolves the installation roots of an explicitly supplied Codex executable, for a
// local native validation: its package root, two levels above the canonical executable.
func CodexInstallationRoots(executable string) ([]string, error) {
	canonical, err := realpath(executable)
	if err != nil {
		return nil, fmt.Errorf("resolve the Codex executable: %w", err)
	}
	return []string{filepath.Dir(filepath.Dir(canonical))}, nil
}

// jsString quotes s as JSON.stringify does for a well-formed string: only the quote, the backslash and
// control characters are escaped, so the configuration and probe scripts are byte-identical to the ones the
// isolation contract names.
func jsString(s string) string {
	var b strings.Builder
	b.WriteByte('"')
	for _, r := range s {
		switch r {
		case '"':
			b.WriteString(`\"`)
		case '\\':
			b.WriteString(`\\`)
		case '\b':
			b.WriteString(`\b`)
		case '\f':
			b.WriteString(`\f`)
		case '\n':
			b.WriteString(`\n`)
		case '\r':
			b.WriteString(`\r`)
		case '\t':
			b.WriteString(`\t`)
		default:
			if r < 0x20 {
				fmt.Fprintf(&b, `\u%04x`, r)
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
	return b.String()
}
