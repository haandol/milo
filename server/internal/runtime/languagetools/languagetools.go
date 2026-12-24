// Package languagetools installs a profile's declared language tools with the image's pinned mise, with the
// workspace hooks' isolation and egress, into the session's tools directory outside every workspace, and
// resolves the bin directories later processes put on their PATH.
package languagetools

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// MiseVersion is the mise release the image pins at sandbox.MiseExecutable; the native runtime gate checks
// the image carries it.
const MiseVersion = "2026.11.16"

// binPathsMax is the most bin directories the installed tools may put on PATH.
const binPathsMax = 50

var pathSegment = regexp.MustCompile(`^[A-Za-z0-9._+@~=,-]{1,255}$`)

// isBinPath reports whether line is a bin directory mise may report: under the tools root, without a PATH
// separator, a space or a current or parent step.
func isBinPath(line string) bool {
	rest, ok := strings.CutPrefix(line, sandbox.LanguageToolsRoot+"/")
	if !ok {
		return false
	}
	for _, segment := range strings.Split(rest, "/") {
		if !pathSegment.MatchString(segment) || segment == "." || segment == ".." {
			return false
		}
	}
	return true
}

// reservedExecutables are executables only the runtime image provides: Codex and the sandbox helpers its
// commands find by name. A tool that brought one would put its own program in their place on the PATH of
// Codex's commands, outside the pinned permission profile, so such an installation fails.
var reservedExecutables = []string{"codex", "codex-linux-sandbox", "bwrap"}

// miseScratch is the mise processes' own scratch space inside the isolation; it goes with the process.
const miseScratch = "/tmp/task/mise"

// shellWord single-quotes one shell word.
func shellWord(value string) string {
	return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'"
}

// MiseEnvironment is the environment of the runner's own mise processes. Their data directory is the
// session's tools directory; cache, state and configuration are the process's scratch files. No configuration
// file exists for them to read: the global and system files point at nothing, and they run in an empty
// directory where the search for project files stops, so a repository's `.mise.toml` or `.tool-versions`
// never reaches them. They answer mise's confirmation prompts themselves, as no one else can.
func MiseEnvironment() []sandbox.Variable {
	return []sandbox.Variable{
		{Name: "MISE_DATA_DIR", Value: sandbox.LanguageToolsRoot},
		{Name: "MISE_CACHE_DIR", Value: miseScratch + "/cache"},
		{Name: "MISE_STATE_DIR", Value: miseScratch + "/state"},
		{Name: "MISE_CONFIG_DIR", Value: miseScratch + "/config"},
		{Name: "MISE_GLOBAL_CONFIG_FILE", Value: miseScratch + "/config/config.toml"},
		{Name: "MISE_SYSTEM_CONFIG_FILE", Value: miseScratch + "/system.toml"},
		{Name: "MISE_CEILING_PATHS", Value: "/workspace"},
		{Name: "MISE_YES", Value: "1"},
	}
}

// Tool is one declared language tool: its mise registry name and version.
type Tool struct {
	Name    string
	Version string
}

// Declared lists a definition's tools in the order the definition declares them, which is also their order on
// PATH.
func Declared(tools contract.Record[string]) []Tool {
	list := make([]Tool, 0, len(tools))
	for _, tool := range tools {
		list = append(list, Tool{Name: tool.Key, Version: tool.Value})
	}
	return list
}

// Requests is `name@version` of each tool, in the given order, which is also their order on PATH.
func Requests(tools []Tool) []string {
	requests := make([]string, len(tools))
	for i, tool := range tools {
		requests[i] = tool.Name + "@" + tool.Version
	}
	return requests
}

// Directory is the session's tools directory on the host: outside every workspace, so no tool file enters a
// candidate.
func Directory(opts sandbox.Options) string {
	if opts.ToolsRoot != "" {
		return opts.ToolsRoot
	}
	root := opts.WorkRoot
	if root == "" {
		root = os.TempDir()
	}
	return filepath.Join(root, "language-tools")
}

// reservedExecutable is the first reserved executable one of the bin directories holds, or "".
func reservedExecutable(source string, path []string) string {
	for _, directory := range path {
		for _, name := range reservedExecutables {
			if _, err := os.Lstat(filepath.Join(source, directory[len(sandbox.LanguageToolsRoot):], name)); err == nil {
				return name
			}
		}
	}
	return ""
}

// Isolation is the part of the task session's sandbox an installation needs: the hooks' part and its
// options, which name the mise and the tools directory.
type Isolation interface {
	hooks.Isolation
	Options() sandbox.Options
}

// Installation is one installation of declared tools.
type Installation struct {
	// Root is the directory the empty working directory and the proxy socket's directory are made in.
	Root  string
	Tools []Tool
	// Timeout is the installation's and the resolution's time together: the hooks' time limit.
	Timeout time.Duration
	Egress  hooks.Egress
}

// Installed is the installation's step record and, when it passed, the tools later processes run with.
type Installed struct {
	Result contract.HookResult
	Tools  *sandbox.Tools
}

// Install installs exactly the declared language tools with mise and resolves their bin directories. The
// installation has the workspace hooks' isolation and network rules: no secrets, egress only through the
// filtering proxy to public addresses. It runs in an empty directory instead of the workspace and writes only
// the session's tools directory; a version installed there before is reused. The resolution has no network.
// The step's record ends with the resolved bin directories, which name the installed versions. A failure or
// timeout, a bin directory outside the tools root or a tool that brings one of the image's reserved
// executables returns no tools, and the caller ends the round before Codex. An unconfirmed termination is an
// outcome_unknown *hooks.Error, as for a hook.
func Install(ctx context.Context, iso Isolation, in Installation) (Installed, error) {
	requests := Requests(in.Tools)
	opts := iso.Options()
	mise := opts.MiseExecutable
	if mise == "" {
		mise = sandbox.MiseExecutable
	}
	source := Directory(opts)
	if err := os.MkdirAll(source, 0o700); err != nil {
		return Installed{}, fmt.Errorf("create the tools directory: %w", err)
	}
	neutral, err := os.MkdirTemp(in.Root, "tools-")
	if err != nil {
		return Installed{}, fmt.Errorf("create the installation directory: %w", err)
	}
	defer os.RemoveAll(neutral)
	started := time.Now()
	deadline := started.Add(in.Timeout)
	env := MiseEnvironment()
	mounts := []sandbox.Mount{{Source: source, Target: sandbox.LanguageToolsRoot, Writable: true}}
	record := func(status contract.HookResultStatus, output string) Installed {
		return Installed{Result: contract.HookResult{
			Hook:       contract.HookResultHookInstallTools,
			Status:     status,
			DurationMS: hooks.Elapsed(started),
			Output:     hooks.Output(output),
		}}
	}
	words := make([]string, 0, len(requests)+2)
	for _, word := range append([]string{mise, "install"}, requests...) {
		words = append(words, shellWord(word))
	}
	outcome, err := hooks.RunWithEgress(ctx, iso, hooks.Process{
		Root:      in.Root,
		Workspace: neutral,
		Script:    "exec " + strings.Join(words, " "),
		Timeout:   in.Timeout,
		Egress:    in.Egress,
		Env:       env,
		Mounts:    mounts,
	})
	if err != nil {
		return Installed{}, err
	}
	installed := outcome.Result
	if !installed.Terminated {
		return Installed{}, &hooks.Error{Code: contract.RuntimeErrorOutcomeUnknown}
	}
	log := installed.Stdout + installed.Stderr
	if installed.TimedOut {
		return record(contract.HookResultStatusTimedOut, log), nil
	}
	if installed.Code == nil || *installed.Code != 0 || installed.Overflow {
		return record(contract.HookResultStatusFailed, log), nil
	}
	remaining := time.Until(deadline).Truncate(time.Millisecond)
	if remaining <= 0 {
		return record(contract.HookResultStatusTimedOut, log), nil
	}
	// The resolution needs no network: it reads what the installation left.
	resolved, err := iso.Command(ctx, neutral, append([]string{mise, "bin-paths"}, requests...), sandbox.CommandOptions{
		Timeout: remaining,
		Env:     env,
		Mounts:  mounts,
	})
	if err != nil {
		return Installed{}, fmt.Errorf("resolve the language tools: %w", err)
	}
	if !resolved.Terminated {
		return Installed{}, &hooks.Error{Code: contract.RuntimeErrorOutcomeUnknown}
	}
	var path []string
	for _, line := range strings.Split(resolved.Stdout, "\n") {
		if line != "" {
			path = append(path, line)
		}
	}
	valid := resolved.Code != nil && *resolved.Code == 0 && !resolved.Overflow &&
		len(path) > 0 && len(path) <= binPathsMax && !slices.ContainsFunc(path, func(line string) bool { return !isBinPath(line) })
	if !valid {
		status := contract.HookResultStatusFailed
		if resolved.TimedOut {
			status = contract.HookResultStatusTimedOut
		}
		return record(status, log+resolved.Stdout+resolved.Stderr), nil
	}
	resolution := strings.Join(path, "\n") + "\n"
	if reserved := reservedExecutable(source, path); reserved != "" {
		return record(contract.HookResultStatusFailed,
			log+resolution+"A declared tool provides "+reserved+", which only the runtime image provides.\n"), nil
	}
	result := record(contract.HookResultStatusPassed, log+resolution)
	result.Tools = &sandbox.Tools{Source: source, Path: path}
	return result, nil
}

// Removal is the `before_remove` hook of a cached workspace a request leaves behind.
type Removal struct {
	Root      string
	Workspace string
	Script    string
	// Timeout is the hook's time limit; the installation, when there is one, gets it as well.
	Timeout time.Duration
	// Tools are the profile's declared language tools.
	Tools  []Tool
	Egress hooks.Egress
}

// RunRemovalHook runs the `before_remove` hook of a cached workspace a request leaves behind as a round runs
// it: after the profile's declared language tools were installed, within the hook's time limit, with them on
// its PATH. When the installation fails the hook does not run and the installation's record is the answer;
// the removal follows either way, as a failed `before_remove` never stops it.
func RunRemovalHook(ctx context.Context, iso Isolation, r Removal) (contract.HookResult, error) {
	var tools *sandbox.Tools
	if len(r.Tools) > 0 {
		installed, err := Install(ctx, iso, Installation{Root: r.Root, Tools: r.Tools, Timeout: r.Timeout, Egress: r.Egress})
		if err != nil {
			return contract.HookResult{}, err
		}
		if installed.Tools == nil {
			return installed.Result, nil
		}
		tools = installed.Tools
	}
	return hooks.RunHook(ctx, iso, hooks.Hook{
		Root:      r.Root,
		Workspace: r.Workspace,
		Hook:      contract.BeforeRemove,
		Script:    r.Script,
		Timeout:   r.Timeout,
		Egress:    r.Egress,
		Tools:     tools,
	})
}
