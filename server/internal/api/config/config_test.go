package config

import (
	"bytes"
	"context"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	metrics "github.com/haandol/milo/server/internal/domain/telemetry"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/credentials"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/storage"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

const (
	token    = "runtime-control-token-of-thirty-two-characters"
	revision = "0123456789abcdef0123456789abcdef01234567"
	arn      = "arn:aws:bedrock-agentcore:ap-northeast-1:111122223333:runtime/milo_code-AbCdEf1234"
)

func environment(values map[string]string) persistence.Lookup {
	return func(name string) (string, bool) {
		value, ok := values[name]
		return value, ok
	}
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func refused(t *testing.T, what string, err error) {
	t.Helper()
	if code(err) != domain.NotReady {
		t.Fatalf("%s: %v, want not_ready", what, err)
	}
}

// tests/cloudwatch-telemetry.test.ts (exports nothing locally or when turned off, and in production as the
// assembled component): a local installation exports nothing; production exports to CloudWatch in its Region
// as the component of the deployment's namespace, unless MILO_TELEMETRY=off; a namespace the deployment did not
// give, or not one it could give, is the default one.
func TestTelemetryIsExportedOnlyInProductionAsTheComponent(t *testing.T) {
	named := environment(map[string]string{"MILO_NAMESPACE": "milo-dev"})
	local := Telemetry(named, false, "ap-northeast-1", telemetry.API, nil)
	if _, disabled := local.(telemetry.Disabled); !disabled || local.Region() != "" {
		t.Fatalf("local telemetry %T in %q, want none", local, local.Region())
	}
	production := Telemetry(named, true, "ap-northeast-1", telemetry.ConductorStep, nil)
	if _, exported := production.(*telemetry.CloudWatch); !exported || production.Region() != "ap-northeast-1" || !production.Enabled() {
		t.Fatalf("production telemetry %T in %q", production, production.Region())
	}
	if resource := TelemetryResource(named, telemetry.Dispatcher); resource != (telemetry.Resource{
		Source: telemetry.Source{Namespace: "milo-dev", Environment: "production"}, Component: telemetry.Dispatcher}) {
		t.Fatalf("resource %+v", resource)
	}
	if off := Telemetry(environment(map[string]string{"MILO_TELEMETRY": "off"}), true, "ap-northeast-1", telemetry.API, nil); off.Enabled() {
		t.Fatal("MILO_TELEMETRY=off still exports")
	}
	for _, values := range []map[string]string{{}, {"MILO_NAMESPACE": "Not A Namespace"}} {
		if namespace := TelemetryResource(environment(values), telemetry.API).Namespace; namespace != "milo" {
			t.Fatalf("namespace %q for %v, want milo", namespace, values)
		}
	}
}

// The provider origins are GitHub's and Linear's APIs by default; each named one is reduced to its origin, and
// one that is not an absolute URL is not ready.
func TestProviderOriginsAreTheOriginsNamed(t *testing.T) {
	origins, err := ProviderOrigins(environment(map[string]string{}))
	if err != nil || !slices.Equal(origins, []string{"https://api.github.com", "https://api.linear.app"}) {
		t.Fatalf("default origins %v, %v", origins, err)
	}
	origins, err = ProviderOrigins(environment(map[string]string{
		"MILO_PROVIDER_ORIGINS": " https://API.github.com:443/path , https://codecommit.ap-northeast-1.amazonaws.com",
	}))
	if err != nil || !slices.Equal(origins, []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}) {
		t.Fatalf("origins %v, %v", origins, err)
	}
	for _, value := range []string{"", "api.github.com", "https://api.github.com,"} {
		_, err := ProviderOrigins(environment(map[string]string{"MILO_PROVIDER_ORIGINS": value}))
		refused(t, value, err)
	}
}

// GitHub and CodeCommit connections reach their own adapters, each checking the connection's origin against
// the allowed ones before anything is sent; a provider without an adapter is not ready.
func TestSourceProvidersRouteEachProviderToItsAdapter(t *testing.T) {
	origins := []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}
	providers := SourceProviders(providerhttp.New(origins, false), origins)
	probe := func(provider cstore.Provider, origin string) error {
		_, err := providers.Probe(t.Context(), sourceport.Target{SourceConnection: cstore.SourceConnection{
			Provider: provider, Origin: origin, Repository: "team-repository", Branch: "main"}}, sourceport.Credential{Token: "x"})
		return err
	}
	for _, provider := range []cstore.Provider{cstore.ProviderGithub, cstore.Codecommit} {
		if err := probe(provider, "https://elsewhere.example"); code(err) != domain.InvalidInput {
			t.Errorf("%s at a disallowed origin: %v, want invalid_input", provider, err)
		}
	}
	refused(t, "gitlab", probe(cstore.Gitlab, "https://gitlab.com"))
}

// Production calls the AgentCore runtime the deployment names at its qualifier and revision, each required;
// elsewhere the development host with its control token, which must be there.
func TestTheRuntimeTransportIsTheDeploymentsRuntime(t *testing.T) {
	ctx := t.Context()
	unread := func(context.Context, string) (string, bool, error) {
		t.Fatal("a record was read")
		return "", false, nil
	}
	production := &persistence.Settings{Production: true, Region: "ap-northeast-1", AWS: aws.Config{Region: "ap-northeast-1"}}
	complete := map[string]string{"MILO_RUNTIME_ARN": arn, "MILO_RUNTIME_QUALIFIER": "live", "MILO_RUNTIME_REVISION": revision}
	transport, err := Transport(ctx, environment(complete), production, unread)
	if err != nil {
		t.Fatal(err)
	}
	if _, aws := transport.(*runtimeplatform.AWSTransport); !aws ||
		transport.Target() != (runtimeplatform.Target{ARN: arn, Qualifier: "live", Revision: revision}) {
		t.Fatalf("transport %T at %+v", transport, transport.Target())
	}
	recordName := "/milo/runtime-arn"
	recorded := map[string]string{"MILO_RUNTIME_ARN_PARAMETER": recordName, "MILO_RUNTIME_QUALIFIER": "live", "MILO_RUNTIME_REVISION": revision}
	var reads []string
	transport, err = Transport(ctx, environment(recorded), production, func(_ context.Context, name string) (string, bool, error) {
		reads = append(reads, name)
		return arn, true, nil
	})
	if err != nil || transport.Target().ARN != arn || !slices.Equal(reads, []string{recordName}) {
		t.Fatalf("transport %v after reads %v: %v", transport, reads, err)
	}
	for _, missing := range []string{"MILO_RUNTIME_ARN", "MILO_RUNTIME_QUALIFIER", "MILO_RUNTIME_REVISION"} {
		values := map[string]string{}
		for name, value := range complete {
			if name != missing {
				values[name] = value
			}
		}
		_, err := Transport(ctx, environment(values), production, unread)
		refused(t, "without "+missing, err)
	}
	blank := map[string]string{"MILO_RUNTIME_ARN": arn, "MILO_RUNTIME_QUALIFIER": "  ", "MILO_RUNTIME_REVISION": revision}
	_, err = Transport(ctx, environment(blank), production, unread)
	refused(t, "a blank qualifier", err)

	directory := t.TempDir()
	development := &persistence.Settings{Region: "us-east-1", DataDirectory: directory}
	_, err = Transport(ctx, environment(map[string]string{}), development, unread)
	refused(t, "no control token", err)
	if err := os.WriteFile(filepath.Join(directory, "runtime-token"), []byte(token+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	transport, err = Transport(ctx, environment(map[string]string{}), development, unread)
	if err != nil {
		t.Fatal(err)
	}
	if _, local := transport.(*runtimeplatform.LocalTransport); !local ||
		transport.Target() != (runtimeplatform.Target{ARN: "local:127.0.0.1:8086", Qualifier: "local", Revision: strings.Repeat("0", 40)}) {
		t.Fatalf("transport %T at %+v", transport, transport.Target())
	}
}

// assembled is a component assembled over a store of the test's own, whose deployment records hold nothing.
func assembled(t *testing.T, values map[string]string, production bool, options Options) (*Platform, error) {
	t.Helper()
	return assembledWith(t, values, production, options, func(context.Context, string) (string, bool, error) { return "", false, nil })
}

// assembledWith is a component assembled over a store of the test's own, reading the records with read.
func assembledWith(t *testing.T, values map[string]string, production bool, options Options,
	read runtimeplatform.RecordReader) (*Platform, error) {
	t.Helper()
	canonical := apitest.NewDatabase(t).Store()
	config := aws.Config{Region: "ap-northeast-1", Credentials: credentials.NewStaticCredentialsProvider("a", "b", "")}
	artifacts, err := storage.New("milo-local", config, storage.Options{Endpoint: "http://127.0.0.1:9006", PathStyle: true})
	if err != nil {
		t.Fatal(err)
	}
	settings := &persistence.Settings{Production: production, Region: "ap-northeast-1", DataDirectory: t.TempDir(), AWS: config}
	if !production {
		values["MILO_RUNTIME_CONTROL_TOKEN"] = token
	} else {
		values["MILO_RUNTIME_ARN"], values["MILO_RUNTIME_QUALIFIER"], values["MILO_RUNTIME_REVISION"] = arn, "live", revision
		t.Cleanup(func() { metrics.ConfigureAlarmMetrics(nil) })
	}
	assembledPlatform, err := Assemble(t.Context(), environment(values), settings, canonical, artifacts, options, read)
	if assembledPlatform != nil {
		t.Cleanup(func() { _ = assembledPlatform.Runner.Close() })
	}
	return assembledPlatform, err
}

// The leased controller checks its lease at admission and writes the operational log; the conductor steps and
// the API write it without the lease check (the API's cancellations and clean-ups end runs, whose cost lines the
// observability contract requires from every path). Log lines carry identifiers and codes only.
func TestWorkersCheckTheirLeaseAndLogOperations(t *testing.T) {
	for _, c := range []struct {
		name          string
		options       Options
		guard, logged bool
	}{
		{"api", Options{Component: telemetry.API}, false, true},
		{"worker", Options{Component: telemetry.Dispatcher, Worker: true}, true, true},
		{"steps", Options{Component: telemetry.ConductorStep, Steps: true}, false, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			var output bytes.Buffer
			c.options.Output = &output
			p, err := assembled(t, map[string]string{}, false, c.options)
			if err != nil {
				t.Fatal(err)
			}
			if (p.Dependencies.ControlGuard != nil) != c.guard || (p.Dependencies.OperationsLog != nil) != c.logged ||
				p.Services.Ctx.Logging() != c.logged {
				t.Fatalf("guard %v, log %v", p.Dependencies.ControlGuard != nil, p.Dependencies.OperationsLog != nil)
			}
			p.Services.Ctx.Log("run.started", platform.LogKeys{RunID: "run-1", Code: "the run's title"})
			want := ""
			if c.logged {
				want = `{"log":"milo_operations","event":"run.started","at":`
			}
			if !strings.HasPrefix(output.String(), want) || strings.Contains(output.String(), "title") {
				t.Fatalf("log %q", output.String())
			}
			if _, exported := p.Dependencies.Telemetry.(telemetry.Disabled); !exported || p.Production || p.PublicURL != "http://127.0.0.1:4310" {
				t.Fatalf("telemetry %T, production %v, public URL %q", p.Dependencies.Telemetry, p.Production, p.PublicURL)
			}
		})
	}
}

// The operator's concurrency bounds admitted work; one outside 1 to the maximum is refused.
func TestConcurrencyIsTheOperatorsSetting(t *testing.T) {
	for value, want := range map[string]int{"7": 7, "": platform.DefaultConcurrency, "0": 0, "51": 0, "2.5": 0, "many": 0} {
		t.Run(value, func(t *testing.T) {
			values := map[string]string{}
			if value != "" {
				values["MILO_CONCURRENCY"] = value
			}
			p, err := assembled(t, values, false, Options{Component: telemetry.API})
			if want == 0 {
				if !errors.Is(err, platform.ErrConcurrency) {
					t.Fatalf("%v, want the concurrency refused", err)
				}
				return
			}
			if err != nil || p.Services.Ctx.Concurrency != want || p.Dependencies.Concurrency != want {
				t.Fatalf("concurrency %v: %v", p, err)
			}
		})
	}
}

// The factory canary runs only for the project the operator named; none leaves it off.
func TestTheCanaryProjectIsTheOperatorsSetting(t *testing.T) {
	for value, want := range map[string]string{"": "", "  ": "", "project-1": "project-1"} {
		t.Run(value, func(t *testing.T) {
			p, err := assembled(t, map[string]string{"MILO_CANARY_PROJECT": value}, false, Options{Component: telemetry.API})
			if err != nil || p.Services.Ctx.CanaryProject != want {
				t.Fatalf("canary project %q: %v", p.Services.Ctx.CanaryProject, err)
			}
		})
	}
}

// A run's cost is estimated at the four prices the operator set; there is no default, an empty price is unset,
// and one that is no non-negative decimal is not ready.
func TestThePricesAreTheOperatorsSettings(t *testing.T) {
	names := []string{"MILO_INPUT_TOKEN_PRICE", "MILO_CACHED_INPUT_TOKEN_PRICE", "MILO_OUTPUT_TOKEN_PRICE", "MILO_RUNTIME_HOUR_PRICE"}
	p, err := assembled(t, map[string]string{}, false, Options{Component: telemetry.API})
	if err != nil || p.Services.Ctx.Prices.Complete() || p.Services.Ctx.Prices.InputPerMillion != nil {
		t.Fatalf("prices without settings %+v: %v", p.Services.Ctx.Prices, err)
	}
	set := map[string]string{names[0]: "1.25", names[1]: "0.125", names[2]: "10", names[3]: " 0.0895 "}
	p, err = assembled(t, set, false, Options{Component: telemetry.Dispatcher, Worker: true})
	if err != nil {
		t.Fatal(err)
	}
	prices := p.Services.Ctx.Prices
	if !prices.Complete() || *prices.InputPerMillion != 1.25 || *prices.CachedInputPerMillion != 0.125 ||
		*prices.OutputPerMillion != 10 || *prices.RuntimePerHour != 0.0895 {
		t.Fatalf("prices %+v", prices)
	}
	partial := map[string]string{names[0]: "1.25", names[1]: "", names[2]: "10", names[3]: "0"}
	if p, err = assembled(t, partial, false, Options{Component: telemetry.ConductorStep, Steps: true}); err != nil ||
		p.Services.Ctx.Prices.Complete() || p.Services.Ctx.Prices.CachedInputPerMillion != nil || *p.Services.Ctx.Prices.RuntimePerHour != 0 {
		t.Fatalf("partial prices %+v: %v", p.Services.Ctx.Prices, err)
	}
	for _, value := range []string{"-1", "1e3", "abc", "1.", ".5", "1,5", "Infinity", "0x10"} {
		t.Run(value, func(t *testing.T) {
			_, err := assembled(t, map[string]string{names[2]: value}, false, Options{Component: telemetry.API})
			refused(t, "price "+value, err)
		})
	}
}

// Production serves the console over https only, exports telemetry as its component and writes its alarm
// metrics to its own log.
func TestProductionRefusesAPlainPublicURL(t *testing.T) {
	for name, values := range map[string]map[string]string{"default": {}, "http": {"MILO_PUBLIC_URL": "http://milo.example"}} {
		t.Run(name, func(t *testing.T) {
			_, err := assembled(t, values, true, Options{Component: telemetry.API})
			refused(t, name+" public URL", err)
		})
	}
	var output bytes.Buffer
	p, err := assembled(t, map[string]string{"MILO_PUBLIC_URL": "https://milo.example", "MILO_NAMESPACE": "milo-prod"}, true,
		Options{Component: telemetry.Dispatcher, Output: &output})
	if err != nil {
		t.Fatal(err)
	}
	if _, exported := p.Dependencies.Telemetry.(*telemetry.CloudWatch); !exported || !p.Production || p.Transport.Target().ARN != arn {
		t.Fatalf("telemetry %T, transport %+v", p.Dependencies.Telemetry, p.Transport.Target())
	}
	metrics.RecordAlarmMetrics(metrics.AlarmMetricValues{{Metric: metrics.WorkProgressed, Value: 1}}, 1)
	if !strings.Contains(output.String(), `"Namespace":"Milo/milo-prod"`) {
		t.Fatalf("alarm metrics %q", output.String())
	}
	// A metric query that gets no answer (its context is over before any request leaves) is in the same log.
	output.Reset()
	cancelled, cancel := context.WithCancel(t.Context())
	cancel()
	p.Dependencies.Telemetry.Query(cancelled, `sum({"secret-query"})`)
	if line := output.String(); !strings.HasPrefix(line, `{"log":"milo_operations","event":"telemetry.query_failed","at":`) ||
		!strings.HasSuffix(line, `,"code":"query.unanswered"}`+"\n") || strings.Contains(line, "secret-query") {
		t.Fatalf("query failure log %q", line)
	}
}

// The API, which the distribution fronts, reads the console's address from the record its deployment names.
func TestTheConsoleAddressMayComeFromItsRecord(t *testing.T) {
	var reads []string
	p, err := assembledWith(t, map[string]string{"MILO_PUBLIC_URL_PARAMETER": "/milo/console/public-url"}, true,
		Options{Component: telemetry.API}, func(_ context.Context, name string) (string, bool, error) {
			reads = append(reads, name)
			if name == "/milo/console/public-url" {
				return "https://console.example", true, nil
			}
			return "", false, nil
		})
	if err != nil || p.PublicURL != "https://console.example" || !slices.Contains(reads, "/milo/console/public-url") {
		t.Fatalf("public URL %v after reads %v: %v", p, reads, err)
	}
	_, err = assembled(t, map[string]string{"MILO_PUBLIC_URL_PARAMETER": "/milo/console/public-url"}, true,
		Options{Component: telemetry.API})
	refused(t, "an unrecorded public URL", err)
}

// A telemetry failure's log line is its event, time and code only.
func TestTelemetryFailuresAreLoggedByEventAndCode(t *testing.T) {
	var output bytes.Buffer
	TelemetryLog(&output)(telemetry.Failure{Event: telemetry.Rejected, Signal: telemetry.TracesSignal, Status: 400, At: time.UnixMilli(1_700_000_000_123)})
	if got := output.String(); got != `{"log":"milo_operations","event":"telemetry.rejected","at":1700000000123,"code":"traces.400"}`+"\n" {
		t.Fatalf("line %q", got)
	}
}

// Every key the runtime contract defines is sent only to a development runtime bound to one build: without the
// setting the release projection is sent; `current` needs development and a build's own revision, not the
// placeholder every development build shares; any other value, and any value in production, is not ready.
func TestRuntimeInputsAreDeclaredOnlyForASameBuildDevelopmentRuntime(t *testing.T) {
	t.Parallel()
	placeholder := strings.Repeat("0", 40)
	for _, c := range []struct {
		name       string
		values     map[string]string
		production bool
		want       runtimeplatform.InputProjection
		refused    bool
	}{
		{"unset", map[string]string{"MILO_RUNTIME_REVISION": revision}, false, runtimeplatform.ReleaseInputs, false},
		{"empty", map[string]string{"MILO_RUNTIME_CONTRACT": " ", "MILO_RUNTIME_REVISION": revision}, false, runtimeplatform.ReleaseInputs, false},
		{"unset in production", map[string]string{"MILO_RUNTIME_REVISION": revision}, true, runtimeplatform.ReleaseInputs, false},
		{"current of a build", map[string]string{"MILO_RUNTIME_CONTRACT": "current", "MILO_RUNTIME_REVISION": revision}, false, runtimeplatform.CurrentInputs, false},
		{"current of the placeholder", map[string]string{"MILO_RUNTIME_CONTRACT": "current", "MILO_RUNTIME_REVISION": placeholder}, false, runtimeplatform.ReleaseInputs, true},
		{"current of no revision", map[string]string{"MILO_RUNTIME_CONTRACT": "current"}, false, runtimeplatform.ReleaseInputs, true},
		{"current of no build's revision", map[string]string{"MILO_RUNTIME_CONTRACT": "current", "MILO_RUNTIME_REVISION": strings.ToUpper(revision)}, false, runtimeplatform.ReleaseInputs, true},
		{"another value", map[string]string{"MILO_RUNTIME_CONTRACT": "yes", "MILO_RUNTIME_REVISION": revision}, false, runtimeplatform.ReleaseInputs, true},
		{"current in production", map[string]string{"MILO_RUNTIME_CONTRACT": "current", "MILO_RUNTIME_REVISION": revision}, true, runtimeplatform.ReleaseInputs, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			got, err := RuntimeInputs(environment(c.values), c.production)
			if c.refused {
				refused(t, c.name, err)
			} else if err != nil {
				t.Fatal(err)
			}
			if got != c.want {
				t.Fatalf("inputs %+v, want %+v", got, c.want)
			}
		})
	}
}

// The assembled component's runner is sent what the setting declares, and a component the setting refuses is not
// assembled.
func TestTheAssembledRunnerIsSentWhatTheSettingDeclares(t *testing.T) {
	p, err := assembled(t, map[string]string{}, false, Options{Component: telemetry.API})
	if err != nil || p.Dependencies.RuntimeInputs != runtimeplatform.ReleaseInputs {
		t.Fatalf("inputs without the setting %+v: %v", p, err)
	}
	p, err = assembled(t, map[string]string{"MILO_RUNTIME_CONTRACT": "current", "MILO_RUNTIME_REVISION": revision}, false,
		Options{Component: telemetry.Dispatcher, Worker: true})
	if err != nil || p.Dependencies.RuntimeInputs != runtimeplatform.CurrentInputs {
		t.Fatalf("inputs of a same-build runtime %+v: %v", p, err)
	}
	_, err = assembled(t, map[string]string{"MILO_RUNTIME_CONTRACT": "current"}, false, Options{Component: telemetry.API})
	refused(t, "current of the placeholder revision", err)
	_, err = assembled(t, map[string]string{"MILO_RUNTIME_CONTRACT": "current", "MILO_PUBLIC_URL": "https://milo.example"}, true,
		Options{Component: telemetry.API})
	refused(t, "current in production", err)
}
