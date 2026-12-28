// Package hooks runs a project's workspace hooks in the task workspace with the isolation of registered checks
// and one way out to the network: the supervisor's filtering egress proxy, reached through a Unix socket
// bind-mounted into the hook's otherwise empty network namespace.
package hooks

import (
	"context"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/egress"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// OutputBytes is the tail of a hook's combined output that is kept.
const OutputBytes = 8 * 1024

// ProxySocket is where the supervisor's proxy socket appears inside the hook sandbox.
const ProxySocket = "/run/milo/egress.sock"

// Runner runs inside the hook sandbox, whose network namespace has only a loopback: it listens on 127.0.0.1,
// pipes every connection to the supervisor's proxy socket, and runs the hook script with the proxy variables
// set for it alone and its standard error merged into standard output. Node.js and yarn 2 and later follow a proxy
// only by settings of their own. Bun runs it with `-e`; its
// arguments are the socket path and the script.
const Runner = `'use strict'
const net = require('node:net')
const { spawn } = require('node:child_process')
const [socketPath, script] = process.argv.slice(1)
const server = net.createServer((client) => {
  const upstream = net.connect(socketPath)
  client.on('error', () => upstream.destroy())
  upstream.on('error', () => client.destroy())
  client.pipe(upstream)
  upstream.pipe(client)
})
server.on('error', () => process.exit(125))
server.listen(0, '127.0.0.1', () => {
  const proxy = 'http://127.0.0.1:' + server.address().port
  const env = { ...process.env, HTTP_PROXY: proxy, HTTPS_PROXY: proxy, ALL_PROXY: proxy, http_proxy: proxy, https_proxy: proxy, all_proxy: proxy, NODE_USE_ENV_PROXY: '1', YARN_HTTP_PROXY: proxy, YARN_HTTPS_PROXY: proxy }
  delete env.NO_PROXY
  delete env.no_proxy
  const child = spawn('/bin/bash', ['-c', script], { stdio: ['ignore', 1, 1], env })
  child.on('error', () => process.exit(126))
  child.on('exit', (code) => {
    server.close()
    process.exit(code === null ? 1 : code)
  })
})
`

// CertificateRoots are the public CA certificate directories mounted read-only when they exist, so tools can
// verify HTTPS through the proxy. Private key directories such as /etc/ssl/private are never mounted.
var CertificateRoots = []string{
	"/etc/ssl/certs",
	"/etc/ca-certificates",
	"/etc/pki/ca-trust/extracted",
}

// Error is a hook outcome the runtime could not settle, with the runtime contract's error code. Its message is
// the code alone, so it never carries hook output.
type Error struct {
	Code contract.RuntimeError
}

func (e *Error) Error() string { return string(e.Code) }

// Isolation is the part of the task session's sandbox a hook needs: running a command in it, and the
// command that runs the hook runner with its Bun.
type Isolation interface {
	Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error)
	Bun(args ...string) []string
}

// Egress replaces the proxy's name resolution and connection to vetted addresses; zero fields keep the
// system resolver and a plain TCP dial.
type Egress struct {
	Resolve egress.Resolver
	Dial    egress.Dialer
}

// Process is one script run with the hooks' isolation and egress.
type Process struct {
	// Root is the directory the proxy socket's temporary directory is made in.
	Root string
	// Workspace is the directory mounted as the process's workspace and working directory.
	Workspace string
	// Script runs with /bin/bash -c.
	Script  string
	Timeout time.Duration
	Egress  Egress
	Tools   *sandbox.Tools
	// Env adds variables for the runner's own tool processes; never a credential.
	Env []sandbox.Variable
	// Mounts follow the proxy socket and the certificate directories.
	Mounts          []sandbox.Mount
	DependencyCache bool
}

// Outcome is how a script run with egress ended and how long it took by the runner's own measurement.
type Outcome struct {
	Result     process.Result
	DurationMS int64
}

// RunWithEgress runs the script with /bin/bash in the workspace with the isolation of registered checks: the
// same mounts, a cleared environment without credentials or gateway tokens, and an empty network namespace
// whose only way out is a filtering proxy started for this one process. The proxy and its socket are gone when
// it returns.
func RunWithEgress(ctx context.Context, iso Isolation, p Process) (Outcome, error) {
	directory, err := os.MkdirTemp(p.Root, "egress-")
	if err != nil {
		return Outcome{}, fmt.Errorf("create the proxy directory: %w", err)
	}
	defer os.RemoveAll(directory)
	socketPath := filepath.Join(directory, "proxy.sock")
	proxy, err := egress.Start(ctx, egress.Options{SocketPath: socketPath, Resolve: p.Egress.Resolve, Dial: p.Egress.Dial})
	if err != nil {
		return Outcome{}, fmt.Errorf("start the egress proxy: %w", err)
	}
	defer proxy.Close()
	started := time.Now()
	mounts := append([]sandbox.Mount{{Source: socketPath, Target: ProxySocket, Writable: true}}, certificateMounts()...)
	mounts = append(mounts, p.Mounts...)
	result, err := iso.Command(ctx, p.Workspace, iso.Bun("-e", Runner, ProxySocket, p.Script), sandbox.CommandOptions{
		Timeout:         p.Timeout,
		Loopback:        true,
		Mounts:          mounts,
		Tools:           p.Tools,
		Env:             p.Env,
		DependencyCache: p.DependencyCache,
	})
	if err != nil {
		return Outcome{}, fmt.Errorf("run with egress: %w", err)
	}
	return Outcome{Result: result, DurationMS: Elapsed(started)}, nil
}

// Elapsed is the whole milliseconds since started, rounded up.
func Elapsed(started time.Time) int64 {
	return max(0, int64(math.Ceil(float64(time.Since(started))/float64(time.Millisecond))))
}

func certificateMounts() []sandbox.Mount {
	var mounts []sandbox.Mount
	for _, path := range CertificateRoots {
		if _, err := os.Stat(path); err == nil {
			mounts = append(mounts, sandbox.Mount{Source: path, Target: path})
		}
	}
	return mounts
}

// Hook is one adopted workspace hook to run.
type Hook struct {
	Root      string
	Workspace string
	Hook      contract.HookResultHook
	Script    string
	Timeout   time.Duration
	Egress    Egress
	// Tools are the installed language tools on the hook's PATH.
	Tools           *sandbox.Tools
	DependencyCache bool
}

// RunHook runs one adopted workspace hook in the task workspace with the hooks' isolation and egress (see
// RunWithEgress). It passes on exit code 0 without an output overflow and times out at its deadline; output is
// kept as a truncated tail. A process whose end was not confirmed is an outcome_unknown *Error; a cancellation
// or a deadline is the caller's to act on.
func RunHook(ctx context.Context, iso Isolation, h Hook) (contract.HookResult, error) {
	outcome, err := RunWithEgress(ctx, iso, Process{
		Root:            h.Root,
		Workspace:       h.Workspace,
		Script:          h.Script,
		Timeout:         h.Timeout,
		Egress:          h.Egress,
		Tools:           h.Tools,
		DependencyCache: h.DependencyCache,
	})
	if err != nil {
		return contract.HookResult{}, err
	}
	result := outcome.Result
	if !result.Terminated {
		return contract.HookResult{}, &Error{Code: contract.RuntimeErrorOutcomeUnknown}
	}
	status := contract.HookResultStatusFailed
	switch {
	case result.TimedOut:
		status = contract.HookResultStatusTimedOut
	case result.Code != nil && *result.Code == 0 && !result.Overflow:
		status = contract.HookResultStatusPassed
	}
	return contract.HookResult{
		Hook:       h.Hook,
		Status:     status,
		DurationMS: outcome.DurationMS,
		Output:     Output(result.Stdout + result.Stderr),
	}, nil
}

// Output keeps the last OutputBytes of the output, cut at a character boundary.
func Output(output string) string {
	if len(output) <= OutputBytes {
		return output
	}
	start := len(output) - OutputBytes
	// Skip UTF-8 continuation bytes so the kept tail starts on a character.
	for start < len(output) && output[start]&0xc0 == 0x80 {
		start++
	}
	return output[start:]
}

// Timeout is the hook's time limit within what remains of the round: the declared limit, or the default one.
func Timeout(hooks contract.FactoryHooks, remaining time.Duration) time.Duration {
	limit := domain.FactoryHookTimeoutMS.Default
	if hooks.TimeoutMS != nil {
		limit = *hooks.TimeoutMS
	}
	return min(time.Duration(limit)*time.Millisecond, remaining)
}
