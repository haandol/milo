// Package config assembles the API's platform from a component's environment, as the TypeScript server's
// configuration does: the canonical store and job artifacts (see persistence), the provider origins and the
// source providers (GitHub and CodeCommit) and trackers over them, the Code Runtime transport and runner, the
// operator telemetry, the installation concurrency and the operational log, and the services composed over
// them. Production has no local fallback: a missing or invalid setting is not ready.
//
// MILO_PROVIDER_ORIGINS are the provider origins Milo may reach, comma-separated (https://api.github.com and
// https://api.linear.app by default). Production calls the Code Runtime MILO_RUNTIME_ARN, or the one the
// MILO_RUNTIME_ARN_PARAMETER record names, at MILO_RUNTIME_QUALIFIER, running MILO_RUNTIME_REVISION; elsewhere
// the development host MILO_RUNTIME_URL (http://127.0.0.1:8086) with MILO_RUNTIME_CONTROL_TOKEN (its _FILE, or
// runtime-token in the data directory). MILO_CONCURRENCY is the installation's concurrent work. Production
// exports telemetry to CloudWatch as the component of MILO_NAMESPACE unless MILO_TELEMETRY=off. MILO_PUBLIC_URL,
// or the record MILO_PUBLIC_URL_PARAMETER names, is the console's address, https in production.
// MILO_CANARY_PROJECT is the factory canary's project, empty for none. MILO_INPUT_TOKEN_PRICE, MILO_CACHED_INPUT_TOKEN_PRICE and MILO_OUTPUT_TOKEN_PRICE (USD per million tokens)
// and MILO_RUNTIME_HOUR_PRICE (USD per hour of Code Runtime active time) are the prices a run's cost is
// estimated at when it ends, each empty while unset; a price that is no non-negative decimal is not ready.
// MILO_DAILY_TOKEN_LIMIT is the installation's rolling 24-hour token cap (400,000,000 when empty); one that is no
// integer from 1 to 1,000,000,000,000 is not ready. MILO_RUNTIME_CONTRACT=current, development only, sends the
// Code Runtime every input key its contract defines, which needs a MILO_RUNTIME_REVISION of the runtime's own
// build (see RuntimeInputs); empty withholds what a previous runtime image may not know.
package config

import (
	"context"
	"io"
	"net/url"
	"os"
	"regexp"
	"slices"
	"strings"

	metrics "github.com/haandol/milo/server/internal/domain/telemetry"

	"github.com/aws/aws-sdk-go-v2/aws"

	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/storage"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/connectors/codecommit"
	"github.com/haandol/milo/server/internal/connectors/forge"
	"github.com/haandol/milo/server/internal/connectors/git"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	"github.com/haandol/milo/server/internal/connectors/values"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/runcost"
	"github.com/haandol/milo/server/internal/store"
)

// DefaultProviderOrigins are the provider origins of an installation that names none.
const DefaultProviderOrigins = "https://api.github.com,https://api.linear.app"

// localRevision is the development host's image revision when none is given.
var localRevision = strings.Repeat("0", 40)

// buildRevision is a build's source revision: forty lowercase hexadecimal digits.
var buildRevision = regexp.MustCompile(`^[0-9a-f]{40}$`)

func notReady() error { return domain.NewError(domain.NotReady) }

// required is the value when it holds more than whitespace; not_ready otherwise.
func required(value string) (string, error) {
	if strings.TrimSpace(value) == "" {
		return "", notReady()
	}
	return value, nil
}

// Options name the component being assembled, which is the service its telemetry is sent as, and what it runs.
type Options struct {
	Component telemetry.Component
	// Worker is the leased controller: it checks its lease before each admission and writes the operational log.
	Worker bool
	// Steps are the conductor steps, which are fenced per run and write the operational log.
	Steps bool
	// Output receives the operational log and alarm metric lines; standard output when nil.
	Output io.Writer
}

func (o Options) output() io.Writer {
	if o.Output == nil {
		return os.Stdout
	}
	return o.Output
}

// Platform is an assembled component: its store, artifacts, runtime runner and transport, and the services
// over them.
type Platform struct {
	Production   bool
	Region       string
	Store        *store.Store
	Artifacts    *storage.Artifacts
	Runner       *runtimeplatform.AgentCoreRunner
	Transport    runtimeplatform.Transport
	Services     *services.Services
	Dependencies platform.Dependencies
	PublicURL    string
	// Records reads the deployment's records (see runtimeplatform.Recorded).
	Records runtimeplatform.RecordReader
	// AWS is the component's AWS configuration in production (see persistence.Settings); empty elsewhere.
	AWS aws.Config
}

// Close stops the runner and the services' executions and closes the store.
func (p *Platform) Close(ctx context.Context) error {
	closed := p.Runner.Close()
	if err := p.Services.Close(ctx); err != nil && closed == nil {
		closed = err
	}
	p.Store.Close()
	return closed
}

// Load assembles the component from the environment.
func Load(ctx context.Context, lookup persistence.Lookup, options Options) (*Platform, error) {
	settings, err := persistence.Load(ctx, lookup)
	if err != nil {
		return nil, err
	}
	canonical, artifacts, err := persistence.Open(ctx, settings)
	if err != nil {
		return nil, err
	}
	assembled, err := Assemble(ctx, lookup, settings, canonical, artifacts, options, nil)
	if err != nil {
		canonical.Close()
		return nil, err
	}
	return assembled, nil
}

// Assemble assembles the component over an opened store and artifacts. read reads the deployment's records
// (runtimeplatform.ParameterReader of the settings' AWS configuration when nil).
func Assemble(ctx context.Context, lookup persistence.Lookup, settings *persistence.Settings, canonical *store.Store,
	artifacts *storage.Artifacts, options Options, read runtimeplatform.RecordReader) (*Platform, error) {
	production, region := settings.Production, settings.Region
	output := options.output()
	origins, err := ProviderOrigins(lookup)
	if err != nil {
		return nil, err
	}
	http := providerhttp.New(origins, false)
	sources := SourceProviders(http, origins)
	connector, err := trackers.NewConnector(http)
	if err != nil {
		return nil, err
	}
	if read == nil {
		read = runtimeplatform.ParameterReader(settings.AWS)
	}
	transport, err := Transport(ctx, lookup, settings, read)
	if err != nil {
		return nil, err
	}
	// The operator's installation concurrency bounds admitted work and the runtime sessions serving it.
	concurrency, err := platform.ConcurrencySetting(lookup.Get("MILO_CONCURRENCY", ""))
	if err != nil {
		return nil, err
	}
	publicURL, err := runtimeplatform.Recorded(ctx, lookup, "MILO_PUBLIC_URL", "http://127.0.0.1:4310", read)
	if err != nil {
		return nil, err
	}
	if parsed, err := url.Parse(publicURL); err != nil || parsed.Scheme == "" || (production && parsed.Scheme != "https") {
		return nil, notReady()
	}
	prices, err := Prices(lookup)
	if err != nil {
		return nil, err
	}
	// The operator's rolling token cap, past which the dispatcher assigns no new work.
	dailyTokens, err := platform.DailyTokenLimitSetting(lookup.Get("MILO_DAILY_TOKEN_LIMIT", ""))
	if err != nil {
		return nil, err
	}
	inputs, err := RuntimeInputs(lookup, production)
	if err != nil {
		return nil, err
	}
	var composed *services.Services
	runner := runtimeplatform.NewAgentCoreRunner(canonical, artifacts, transport,
		func(ctx context.Context, scope runtimeplatform.Scope) error {
			return services.AuthorizeRuntime(ctx, composed.Ctx, scope)
		},
		runtimeplatform.RunnerOptions{Capacity: concurrency, NewID: platform.RandomUUID})
	dependencies := platform.Dependencies{
		Store: canonical, Source: sources, Runner: runner, Events: connector, Origins: origins,
		Telemetry: Telemetry(lookup, production, region, options.Component, settings.AWS.Credentials), Concurrency: concurrency,
		// The project the operator named for the factory canary, which a scheduled dispatcher pass runs; empty is off.
		CanaryProject: strings.TrimSpace(lookup.Get("MILO_CANARY_PROJECT", "")),
		// The installation's prices, which every component that ends runs freezes a run's cost estimate at.
		Prices: prices, DailyTokenLimit: dailyTokens,
		// What of each input the Code Runtime is sent: everything only for a development runtime of the same build.
		RuntimeInputs: inputs,
		// The installation's own alarms are named after its namespace.
		Namespace: TelemetryResource(lookup, options.Component).Namespace,
		// Operational log lines carry identifiers, closed-set codes and counts only, never request or model text.
		// Every component writes them, the API included: its cancellations and clean-ups end runs too.
		OperationsLog: func(entry platform.OperationsLogEntry) { _, _ = output.Write(entry.Line()) },
	}
	if options.Worker {
		// The leased controller checks its lease before admission; conductor steps are fenced per run instead.
		dependencies.ControlGuard = canonical.AssertControl
	}
	c, err := services.NewContext(dependencies)
	if err != nil {
		_ = runner.Close()
		return nil, err
	}
	if composed, err = services.New(c); err != nil {
		_ = runner.Close()
		return nil, err
	}
	// A production Lambda writes its alarm metrics as Embedded Metric Format lines in its own log, whether or not
	// it exports OTLP telemetry; CloudWatch Logs turns them into the metrics the installation's alarms watch.
	if production {
		metrics.ConfigureAlarmMetrics(&metrics.AlarmMetricsSink{
			Namespace: TelemetryResource(lookup, options.Component).Namespace,
			Write:     func(line string) { _, _ = io.WriteString(output, line+"\n") },
		})
	}
	// Every component's own log says when its telemetry is refused or its metric queries fail.
	if exporter, exports := dependencies.Telemetry.(*telemetry.CloudWatch); exports {
		exporter.OnFailure(TelemetryLog(output))
	}
	return &Platform{Production: production, Region: region, Store: canonical, Artifacts: artifacts, Runner: runner,
		Transport: transport, Services: composed, Dependencies: dependencies, PublicURL: publicURL, Records: read, AWS: settings.AWS}, nil
}

// Prices are the installation's prices: MILO_INPUT_TOKEN_PRICE, MILO_CACHED_INPUT_TOKEN_PRICE,
// MILO_OUTPUT_TOKEN_PRICE and MILO_RUNTIME_HOUR_PRICE, each unset when empty; one that is no non-negative
// decimal is not ready. There is no default price.
func Prices(lookup persistence.Lookup) (runcost.Prices, error) {
	var prices runcost.Prices
	for _, setting := range []struct {
		name  string
		price **float64
	}{
		{"MILO_INPUT_TOKEN_PRICE", &prices.InputPerMillion},
		{"MILO_CACHED_INPUT_TOKEN_PRICE", &prices.CachedInputPerMillion},
		{"MILO_OUTPUT_TOKEN_PRICE", &prices.OutputPerMillion},
		{"MILO_RUNTIME_HOUR_PRICE", &prices.RuntimePerHour},
	} {
		value, err := runcost.ParsePrice(strings.TrimSpace(lookup.Get(setting.name, "")))
		if err != nil {
			return runcost.Prices{}, notReady()
		}
		*setting.price = value
	}
	return prices, nil
}

// ProviderOrigins are the origins MILO_PROVIDER_ORIGINS names, each reduced to its origin; one that is not an
// absolute URL is not ready.
func ProviderOrigins(lookup persistence.Lookup) ([]string, error) {
	var origins []string
	for _, value := range strings.Split(lookup.Get("MILO_PROVIDER_ORIGINS", DefaultProviderOrigins), ",") {
		parsed, err := values.ParseWebURL(strings.TrimSpace(value))
		if err != nil {
			return nil, notReady()
		}
		origins = append(origins, values.Origin(parsed))
	}
	return origins, nil
}

// SourceProviders route GitHub connections to the forge connector over http, cloning from github.com and the
// origins' hosts, and CodeCommit connections to the CodeCommit adapter of the origins.
func SourceProviders(http *providerhttp.Client, origins []string) *source.Providers {
	hosts := []string{"github.com"}
	for _, origin := range origins {
		if parsed, err := url.Parse(origin); err == nil && !slices.Contains(hosts, parsed.Hostname()) {
			hosts = append(hosts, parsed.Hostname())
		}
	}
	return source.NewProviders(map[cstore.Provider]source.Port{
		cstore.ProviderGithub: forge.New(http, git.New(hosts)),
		cstore.Codecommit:     codecommit.New(origins),
	})
}

// Transport is the Code Runtime transport: in production the AgentCore runtime the deployment names, read with
// read when it names a record of it; elsewhere the development host.
func Transport(ctx context.Context, lookup persistence.Lookup, settings *persistence.Settings,
	read runtimeplatform.RecordReader) (runtimeplatform.Transport, error) {
	if !settings.Production {
		token, err := persistence.LocalSecret(lookup, "MILO_RUNTIME_CONTROL_TOKEN", "runtime-token", settings.DataDirectory)
		if err != nil {
			return nil, err
		}
		return runtimeplatform.NewLocalTransport(lookup.Get("MILO_RUNTIME_URL", "http://127.0.0.1:8086"), token,
			lookup.Get("MILO_RUNTIME_REVISION", localRevision))
	}
	arn, err := runtimeplatform.CodeRuntimeARN(ctx, func(name string) string { return lookup.Get(name, "") }, settings.Region, read)
	if err != nil {
		return nil, err
	}
	qualifier, err := required(lookup.Get("MILO_RUNTIME_QUALIFIER", ""))
	if err != nil {
		return nil, err
	}
	revision, err := required(lookup.Get("MILO_RUNTIME_REVISION", ""))
	if err != nil {
		return nil, err
	}
	return runtimeplatform.NewAWSTransport(runtimeplatform.Target{ARN: arn, Qualifier: qualifier, Revision: revision}, settings.AWS)
}

// RuntimeInputs is what of each input the control service sends the Code Runtime. Without MILO_RUNTIME_CONTRACT
// it is runtimeplatform.ReleaseInputs, which withholds what a previous runtime image may not know. `current`
// is runtimeplatform.CurrentInputs, only in development and only for a runtime bound to one build: its
// MILO_RUNTIME_REVISION must be a build's revision, which the runtime refuses every control of another build
// for, and not the development host's placeholder, which every build shares. Any other value, and any value in
// production, is not ready: production sends what every runtime image of a release knows.
func RuntimeInputs(lookup persistence.Lookup, production bool) (runtimeplatform.InputProjection, error) {
	value := strings.TrimSpace(lookup.Get("MILO_RUNTIME_CONTRACT", ""))
	if value == "" {
		return runtimeplatform.ReleaseInputs, nil
	}
	revision := lookup.Get("MILO_RUNTIME_REVISION", localRevision)
	if production || value != "current" || !buildRevision.MatchString(revision) || revision == localRevision {
		return runtimeplatform.ReleaseInputs, notReady()
	}
	return runtimeplatform.CurrentInputs, nil
}

var namespacePattern = regexp.MustCompile(`^[a-z][a-z0-9-]{1,29}$`)

// TelemetryResource is the service a component's telemetry is sent as: the deployment's namespace
// (MILO_NAMESPACE, milo when it names none or none it could name), its environment and the component.
func TelemetryResource(lookup persistence.Lookup, component telemetry.Component) telemetry.Resource {
	namespace := lookup.Get("MILO_NAMESPACE", "")
	if !namespacePattern.MatchString(namespace) {
		namespace = platform.DefaultNamespace
	}
	return telemetry.Resource{Source: telemetry.Source{Namespace: namespace, Environment: "production"}, Component: component}
}

// TelemetryLog writes each telemetry request the provider did not take as an operational log line on output:
// its event and a code of the signal and HTTP status, never the provider's answer, the query or the data.
func TelemetryLog(output io.Writer) func(telemetry.Failure) {
	return func(failure telemetry.Failure) {
		entry := platform.OperationsLogEntry{Event: failure.Event, At: failure.At.UnixMilli(), Code: failure.Code()}
		_, _ = output.Write(entry.Line())
	}
}

// Telemetry is the operator telemetry: production exports to CloudWatch in its own Region with credentials, as
// the component of the installation's namespace, unless MILO_TELEMETRY=off; a local installation exports
// nothing. Constructing it reads no credential and sends nothing.
func Telemetry(lookup persistence.Lookup, production bool, region string, component telemetry.Component,
	credentials aws.CredentialsProvider) telemetry.Port {
	if !production || lookup.Get("MILO_TELEMETRY", "") == "off" {
		return telemetry.Disabled{}
	}
	return telemetry.NewCloudWatch(region, credentials, TelemetryResource(lookup, component), nil, nil)
}
