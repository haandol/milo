// Command fixtureserver serves the tests of the API's clients (tests/setup-plugin-*): the Go application with every
// route, and controls under /__fixture/ that a test uses to arrange provider state, over a store of its own (a
// fresh table of the loopback test DynamoDB, MILO_TEST_DYNAMODB_ENDPOINT or the test one bun run local:up starts,
// deleted on exit). The source provider, the trackers' provider I/O and the Code Runtime are deterministic
// substitutes (source.go, events.go, runner.go): it never reaches a provider or a model, and it establishes no real
// provider acceptance. Long work runs in this process, and admission with a pass of the control loop runs every
// second.
//
// It records the installation operator `admin` with the token test-admin-token and the members viewer,
// contributor and outsider with test-<id>-token; sign-in is the local token sign-in, or the Cognito sign-in
// MILO_FIXTURE_COGNITO describes (identity.go) for the installation agent's client tests. It is a test helper,
// not a product entry point.
//
// With -flow it serves nobody: in the runtime image it delivers a ticket from its filing to its merge through the
// real Code Runtime, and exits with whether it ended as it must (flow.go); `-flow all` does every one side by side.
package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb"

	"github.com/haandol/milo/server/internal/api/access"
	"github.com/haandol/milo/server/internal/api/application"
	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/runcost"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/haandol/milo/server/internal/store/table"
)

// adminToken is the installation operator's token.
const adminToken = "test-admin-token"

// tickEvery is how often the fixture runs admission and a pass of the control loop.
var tickEvery = time.Second

// dataKey is the test store's data key.
var dataKey = strings.Repeat("11", 32)

// fixture is one fixture server's application and substitutes.
type fixture struct {
	root     string
	store    *store.Store
	services *services.Services
	source   *source
	runner   *runner
	trackers fixtureTrackers
	actor    *cstore.User
	app      *httpapp.App
	// offset is how far a test moved Milo's clock on (milliseconds).
	offset atomic.Int64
	// passing is held by the background pass and by each control, so a pass never acts on state a control is
	// arranging and a control's own reconciliation is not undone by a pass that began before it.
	passing sync.Mutex
}

// now is Milo's clock: the system time moved on by the test's offset.
func (f *fixture) now() int64 { return time.Now().UnixMilli() + f.offset.Load() }

// canonicalTable is a fresh table of the loopback test DynamoDB, and a function that deletes it.
// Compose's own test server counts as loopback for a flow, which runs in a container beside it.
func canonicalTable(ctx context.Context, endpoint string, flow bool) (store.Options, func(), error) {
	parsed, err := url.Parse(endpoint)
	if err != nil {
		return store.Options{}, nil, err
	}
	if host := parsed.Hostname(); host != "127.0.0.1" && host != "localhost" && host != "::1" && !(flow && host == "dynamodb-test") {
		return store.Options{}, nil, errors.New("the fixture accepts a loopback test DynamoDB only")
	}
	client := table.LocalClient(endpoint, "us-east-1")
	suffix := make([]byte, 16)
	_, _ = rand.Read(suffix)
	name := "milo-fixture-" + hex.EncodeToString(suffix)
	if err := table.Create(ctx, client, name); err != nil {
		return store.Options{}, nil, err
	}
	return store.Options{EncryptionKey: dataKey, Table: name, Client: client, Records: cstore.Records}, func() {
		_, _ = client.DeleteTable(context.Background(), &dynamodb.DeleteTableInput{TableName: &name})
	}, nil
}

// user records an enabled installation user with its token.
func (f *fixture) user(ctx context.Context, id, name string, operator bool, token string) error {
	now := time.Now().UnixMilli()
	return f.store.Atomic(ctx, func(ctx context.Context) error {
		if existing, err := f.store.Get(ctx, "users", id); err != nil || existing != nil {
			return err
		}
		if _, err := f.store.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", id, "projectId", auth.Installation,
			"revision", 0, "createdAt", now, "updatedAt", now, "name", name, "operator", operator, "enabled", true)), 0); err != nil {
			return err
		}
		return f.store.AddToken(ctx, token, id, nil)
	})
}

// seed records the users.
func (f *fixture) seed(ctx context.Context) error {
	if err := f.user(ctx, "admin", "Test operator", true, adminToken); err != nil {
		return err
	}
	for _, id := range []string{"viewer", "contributor", "outsider"} {
		if err := f.user(ctx, id, id, false, "test-"+id+"-token"); err != nil {
			return err
		}
	}
	return nil
}

// handler serves the fixture's controls and the API.
func (f *fixture) handler() http.Handler {
	api := httpapp.LocalHandler(f.app, nil)
	controls := f.controls()
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/__fixture/") {
			controls.ServeHTTP(w, r)
			return
		}
		api.ServeHTTP(w, r)
	})
}

func run() error {
	root := persistence.RepositoryRoot()
	port := flag.Int("port", 4312, "loopback port to serve on")
	flow := flag.String("flow", "", "deliver the named ticket flow, or all, through the image's Code Runtime and exit")
	flag.Parse()
	endpoint := os.Getenv("MILO_TEST_DYNAMODB_ENDPOINT")
	if endpoint == "" {
		endpoint = "http://127.0.0.1:8007"
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	if *flow == "all" {
		return everyFlow(ctx)
	}
	options, deleteTable, err := canonicalTable(ctx, endpoint, *flow != "")
	if err != nil {
		return err
	}
	defer deleteTable()
	canonical, err := store.New(options)
	if err != nil {
		return err
	}
	shipped, err := trackers.NewConnector(providerhttp.New([]string{"https://api.github.com"}, false))
	if err != nil {
		return err
	}
	f := &fixture{root: root, store: canonical, source: newSource(), trackers: fixtureTrackers{shipped: shipped}}
	f.runner = &runner{store: f.store, executions: map[string]bool{},
		candidates: &candidates{model: fixtureFile(root, "business-model.json"), ontology: fixtureFile(root, "ontology.ttl")}}
	created := float64(time.Now().UnixMilli())
	f.actor = &cstore.User{ID: "admin", ProjectID: auth.Installation, CreatedAt: created, UpdatedAt: created, Name: "Test operator",
		Operator: true, Enabled: true}
	if err := f.seed(ctx); err != nil {
		return err
	}
	var tracker platform.EventPort = f.trackers
	var codeRunner runtimeplatform.Runner = f.runner
	var delivery *flowRun
	if *flow != "" {
		if delivery, err = f.newFlow(ctx, *flow, shipped); err != nil {
			return err
		}
		defer delivery.stop()
		tracker, codeRunner, *port = delivery.tracker, delivery.runner, 0
	}
	var operations func(platform.OperationsLogEntry)
	if delivery != nil {
		// What Milo itself logs, identifiers and codes alone, tells why a flow stopped.
		operations = func(entry platform.OperationsLogEntry) { _, _ = os.Stderr.Write(entry.Line()) }
	}
	platformContext, err := services.NewContext(platform.Dependencies{Store: f.store, OperationsLog: operations, Source: f.source, Events: tracker,
		Runner: codeRunner, Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com", "https://api.linear.app"},
		Concurrency: platform.DefaultConcurrency, Now: f.now, Prices: fixturePrices()})
	if err != nil {
		return err
	}
	if f.services, err = services.New(platformContext); err != nil {
		return err
	}
	origin := fmt.Sprintf("http://127.0.0.1:%d", *port)
	identity, err := f.identity()
	if err != nil {
		return err
	}
	f.app, _ = application.New(httpapp.Options{WebOrigins: []string{origin}, APINotFound: true,
		Now: func() time.Time { return time.UnixMilli(f.now()) }},
		access.Options{Store: f.store, Identity: identity, Now: f.now}, f.services, routes.Options{})
	if err := f.services.Runs.Recover(ctx); err != nil {
		return err
	}
	go func() {
		ticker := time.NewTicker(tickEvery)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				f.passing.Lock()
				_ = f.services.Tick(ctx)
				f.passing.Unlock()
			}
		}
	}()
	listener, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", *port))
	if err != nil {
		return err
	}
	server := &http.Server{Handler: f.handler(), ReadHeaderTimeout: 10 * time.Second}
	go func() {
		<-ctx.Done()
		shutdown, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = server.Shutdown(shutdown)
	}()
	if delivery != nil {
		go func() { _ = server.Serve(listener) }()
		defer server.Close()
		return delivery.deliver(ctx, "http://"+listener.Addr().String())
	}
	fmt.Printf("Milo fixture server listening on %d (DynamoDB Local; provider and model substitutes)\n", *port)
	if err := server.Serve(listener); !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	closing, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	_ = f.services.Close(closing)
	return nil
}

func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, "fixture:", err)
		os.Exit(1)
	}
}

// fixturePrices are the fixture installation's prices, high enough that the fake runner's few tokens and
// milliseconds show as a visible estimate: USD 1000, 100 and 2000 per million input, cached input and output
// tokens, and USD 3600 per active hour. They are the fixture's own, not a default of any installation.
func fixturePrices() runcost.Prices {
	price := func(value float64) *float64 { return &value }
	return runcost.Prices{InputPerMillion: price(1000), CachedInputPerMillion: price(100), OutputPerMillion: price(2000),
		RuntimePerHour: price(3600)}
}
