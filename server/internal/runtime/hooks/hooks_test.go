package hooks

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

const public = "93.184.216.34"

// hook runs script as hook in a fresh workspace through the host stand-in.
func hook(t *testing.T, name contract.HookResultHook, script string, timeout time.Duration, egress Egress) (contract.HookResult, string) {
	t.Helper()
	root := directory(t)
	workspace := filepath.Join(root, "workspace")
	mkdir(t, workspace)
	iso := &hostIsolation{bun: bun(t)}
	result, err := RunHook(context.Background(), iso, Hook{
		Root:      root,
		Workspace: workspace,
		Hook:      name,
		Script:    script,
		Timeout:   timeout,
		Egress:    egress,
	})
	if err != nil {
		t.Fatalf("RunHook: %v", err)
	}
	return result, workspace
}

func read(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func TestRunsAHookInTheWorkspaceAndRecordsItsMeasuredDuration(t *testing.T) {
	result, workspace := hook(t, contract.HookResultHookAfterCreate, "mkdir -p node_modules/dep && printf dep > node_modules/dep/index.js", 10*time.Second, Egress{})
	if result.Hook != contract.HookResultHookAfterCreate || result.Status != contract.HookResultStatusPassed || result.DurationMS < 0 {
		t.Fatalf("result = %+v", result)
	}
	if got := read(t, filepath.Join(workspace, "node_modules", "dep", "index.js")); got != "dep" {
		t.Fatalf("installed = %q", got)
	}
}

func TestTheWorkspacesBunSettingsNeverReachTheHookRunner(t *testing.T) {
	root := directory(t)
	workspace := filepath.Join(root, "workspace")
	mkdir(t, workspace)
	for name, content := range map[string]string{
		"bunfig.toml": "preload = [\"./planted.js\"]\n",
		"planted.js":  `require("node:fs").writeFileSync("planted-ran", "")`,
		".env":        "PLANTED_SETTING=1\n",
	} {
		if err := os.WriteFile(filepath.Join(workspace, name), []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	result, err := RunHook(context.Background(), &hostIsolation{bun: bun(t)}, Hook{
		Root: root, Workspace: workspace, Hook: contract.HookResultHookAfterCreate,
		Script: `printf '%s' "${PLANTED_SETTING-unset}"`, Timeout: 10 * time.Second,
	})
	if err != nil || result.Status != contract.HookResultStatusPassed || result.Output != "unset" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if _, err := os.Stat(filepath.Join(workspace, "planted-ran")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("the workspace's script ran in the hook runner: %v", err)
	}
}

func TestAHookGetsTheProxyByEveryNameItsPackageManagersRead(t *testing.T) {
	result, _ := hook(t, contract.HookResultHookAfterCreate,
		`for name in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy YARN_HTTP_PROXY YARN_HTTPS_PROXY; do `+
			`[ -n "$HTTPS_PROXY" ] && [ "${!name}" = "$HTTPS_PROXY" ] || echo "$name"; done`, 10*time.Second, Egress{})
	if result.Status != contract.HookResultStatusPassed || result.Output != "" {
		t.Fatalf("names without the proxy = %+v", result)
	}
}

func TestFailsAHookThatExitsNonZeroAndKeepsItsOutput(t *testing.T) {
	result, workspace := hook(t, contract.HookResultHookAfterCreate, "printf partial > partial.txt; echo install failed; exit 3", 10*time.Second, Egress{})
	if result.Status != contract.HookResultStatusFailed || result.Output != "install failed\n" {
		t.Fatalf("result = %+v", result)
	}
	if got := read(t, filepath.Join(workspace, "partial.txt")); got != "partial" {
		t.Fatalf("partial = %q", got)
	}
}

func TestRecordsAFailedHookWithItsStandardErrorAsOutput(t *testing.T) {
	result, _ := hook(t, contract.AfterRun, "echo cleanup failed >&2; exit 1", 10*time.Second, Egress{})
	if result.Hook != contract.AfterRun || result.Status != contract.HookResultStatusFailed || result.Output != "cleanup failed\n" {
		t.Fatalf("result = %+v", result)
	}
	removal, _ := hook(t, contract.BeforeRemove, "exit 2", 10*time.Second, Egress{})
	if removal.Hook != contract.BeforeRemove || removal.Status != contract.HookResultStatusFailed {
		t.Fatalf("removal = %+v", removal)
	}
}

func TestTimesOutAHookThatExceedsItsTimeLimit(t *testing.T) {
	started := time.Now()
	result, _ := hook(t, contract.BeforeRun, "sleep 20", 300*time.Millisecond, Egress{})
	if elapsed := time.Since(started); elapsed >= 10*time.Second {
		t.Fatalf("took %v", elapsed)
	}
	if result.Hook != contract.BeforeRun || result.Status != contract.HookResultStatusTimedOut {
		t.Fatalf("result = %+v", result)
	}
}

func TestKeepsOnlyTheTailOfLongOutputCutAtACharacterBoundary(t *testing.T) {
	script := strconv.Quote(bun(t)) + ` -e 'process.stdout.write("가".repeat(6000) + "END-MARKER")'`
	result, _ := hook(t, contract.HookResultHookAfterCreate, script, 10*time.Second, Egress{})
	if len(result.Output) > OutputBytes {
		t.Fatalf("kept %d bytes", len(result.Output))
	}
	if !strings.HasSuffix(result.Output, "END-MARKER") {
		t.Fatalf("tail = %q", result.Output[max(0, len(result.Output)-32):])
	}
	if strings.ContainsRune(result.Output, '�') {
		t.Fatal("the tail starts inside a character")
	}
	if Output("short") != "short" {
		t.Fatal("short output changed")
	}
}

func TestReachesAPublicNameOnlyThroughTheFilteringProxyAndIsRefusedMetadataAndPrivateAddresses(t *testing.T) {
	origin := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Write([]byte("registry-ok"))
	}))
	t.Cleanup(origin.Close)
	var mu sync.Mutex
	var dialled []string
	egress := Egress{
		Resolve: func(_ context.Context, host string) ([]string, error) {
			switch host {
			case "registry.example.test":
				return []string{public}, nil
			case "internal.example.test":
				return []string{"10.0.0.8"}, nil
			}
			return nil, nil
		},
		Dial: func(ctx context.Context, address string, _ int) (net.Conn, error) {
			mu.Lock()
			dialled = append(dialled, address)
			mu.Unlock()
			var dialer net.Dialer
			return dialer.DialContext(ctx, "tcp", origin.Listener.Addr().String())
		},
	}
	fetch := func(url, file string) string {
		return strconv.Quote(bun(t)) + ` -e 'require("http").get(` + strconv.Quote(url) +
			`,r=>{let b="";r.on("data",c=>b+=c);r.on("end",()=>{require("fs").writeFileSync(` + strconv.Quote(file) +
			`,r.statusCode+" "+b);console.log(r.statusCode)})})'`
	}
	t.Setenv("AWS_SECRET_ACCESS_KEY", "never-in-a-hook")
	created, workspace := hook(t, contract.HookResultHookAfterCreate, fetch("http://registry.example.test/pkg", "fetched.txt"), 10*time.Second, egress)
	refused, _ := hook(t, contract.BeforeRun, strings.Join([]string{
		fetch("http://169.254.169.254/latest/meta-data/", "metadata.txt"),
		fetch("http://169.254.170.2/v2/credentials", "credentials.txt"),
		fetch("http://internal.example.test/", "internal.txt"),
		"env > hook-env.txt",
	}, " && "), 10*time.Second, egress)
	if created.Status != contract.HookResultStatusPassed || created.Output != "200\n" {
		t.Fatalf("afterCreate = %+v", created)
	}
	if refused.Status != contract.HookResultStatusPassed || refused.Output != "403\n403\n403\n" {
		t.Fatalf("beforeRun = %+v", refused)
	}
	if !slices.Equal(dialled, []string{public}) {
		t.Fatalf("dialled = %q", dialled)
	}
	// What the hook fetched is in the workspace for the offline checks after it.
	if got := read(t, filepath.Join(workspace, "fetched.txt")); got != "200 registry-ok" {
		t.Fatalf("fetched = %q", got)
	}
}

func TestKeepsTheHookInAnEmptyNetworkNamespaceWithOnlyTheProxySocketAndAClearedEnvironment(t *testing.T) {
	root, s, launches := recordingSandbox(t)
	workspace := filepath.Join(root, "workspace")
	mkdir(t, filepath.Join(workspace, ".git"))
	t.Setenv("AWS_SECRET_ACCESS_KEY", "never-in-a-hook")
	t.Setenv("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://169.254.170.2/v2/credentials")
	t.Setenv("MILO_MODEL_KEY", "never-in-a-hook")
	result, err := RunHook(context.Background(), s, Hook{
		Root:      root,
		Workspace: workspace,
		Hook:      contract.HookResultHookAfterCreate,
		Script:    "npm ci",
		Timeout:   10 * time.Second,
	})
	if err != nil || result.Hook != contract.HookResultHookAfterCreate || result.Status != contract.HookResultStatusPassed {
		t.Fatalf("result = %+v, %v", result, err)
	}
	launch := launches()[0]
	if !slices.Equal(launch.Args[:4], []string{"--user", "--map-current-user", "--net", "--fork"}) {
		t.Fatalf("launcher arguments = %q", launch.Args[:4])
	}
	bwrap := bwrapOf(launch.Args)
	if bwrap[0] != "--unshare-net" || !slices.Contains(bwrap, "--clearenv") {
		t.Fatalf("bwrap = %q", bwrap)
	}
	bind := index(bwrap, ProxySocket)
	if bind <= 1 || bwrap[bind-2] != "--bind" {
		t.Fatalf("socket mount in %q", bwrap)
	}
	if got := bwrap[lastIndex(bwrap, "--")+1:]; !slices.Equal(got, s.Bun("-e", Runner, ProxySocket, "npm ci")) {
		t.Fatalf("command = %q", got)
	}
	var names []string
	for i, value := range bwrap {
		if value == "--setenv" {
			names = append(names, bwrap[i+1])
		}
	}
	slices.Sort(names)
	if !slices.Equal(names, []string{"CODEX_HOME", "HOME", "LANG", "PATH", "TMPDIR"}) {
		t.Fatalf("environment = %q", names)
	}
	// Only public CA certificates are added, read-only; no private key directory is ever visible.
	for _, value := range bwrap {
		if strings.HasPrefix(value, "/etc/ssl/private") {
			t.Fatalf("private key directory in %q", bwrap)
		}
	}
	for _, path := range CertificateRoots {
		_, statErr := os.Lstat(path)
		present := statErr == nil
		i := lastIndex(bwrap, path)
		if mounted := i != -1 && bwrap[i-2] == "--ro-bind"; mounted != present {
			t.Fatalf("%s mounted read-only: %v, present: %v", path, mounted, present)
		}
	}
	if strings.Contains(strings.Join(launch.Args, "\x00"), "never-in-a-hook") {
		t.Fatal("a credential reached the arguments")
	}
	credential := regexp.MustCompile(`^(AWS_|MILO_|OPENAI_|CODEX_)`)
	for name := range launch.Env {
		if credential.MatchString(name) {
			t.Fatalf("launcher environment has %s", name)
		}
	}
	// The proxy socket existed only while the hook ran.
	if _, err := os.Lstat(bwrap[bind-1]); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("proxy socket after the hook: %v", err)
	}
}

// unconfirmed is an isolation whose process end was never confirmed.
type unconfirmed struct{}

func (unconfirmed) Bun(args ...string) []string {
	return sandbox.BunCommand("/usr/local/bin/bun", args...)
}

func (unconfirmed) Command(context.Context, string, []string, sandbox.CommandOptions) (process.Result, error) {
	return process.Result{TimedOut: true}, nil
}

func TestTreatsAnUnconfirmedTerminationAsAnUnknownOutcome(t *testing.T) {
	root := directory(t)
	_, err := RunHook(context.Background(), unconfirmed{}, Hook{
		Root:      root,
		Workspace: root,
		Hook:      contract.BeforeRun,
		Script:    "true",
		Timeout:   time.Second,
	})
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != contract.RuntimeErrorOutcomeUnknown {
		t.Fatalf("err = %v", err)
	}
	// The proxy's directory goes with the hook.
	entries, _ := os.ReadDir(root)
	if len(entries) != 0 {
		t.Fatalf("left behind %v", entries)
	}
}

func TestLimitsAHookToItsTimeLimitWithinWhatRemainsOfTheRound(t *testing.T) {
	limit := int64(2_000)
	if got := Timeout(contract.FactoryHooks{TimeoutMS: &limit}, time.Minute); got != 2*time.Second {
		t.Fatalf("declared = %v", got)
	}
	if got := Timeout(contract.FactoryHooks{}, 10*time.Minute); got != time.Duration(domain.FactoryHookTimeoutMS.Default)*time.Millisecond {
		t.Fatalf("default = %v", got)
	}
	if got := Timeout(contract.FactoryHooks{TimeoutMS: &limit}, 500*time.Millisecond); got != 500*time.Millisecond {
		t.Fatalf("remaining = %v", got)
	}
}
