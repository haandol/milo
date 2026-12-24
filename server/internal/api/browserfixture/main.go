// Command browserfixture serves the console's browser tests (tests/browser): the Go application with every
// route, the built console (packages/web/dist) on the same origin, and controls under /__fixture/ that a spec
// uses to arrange provider state, over a store of its own (a fresh schema of the loopback test database,
// MILO_TEST_DATABASE_URL or the one pnpm local:up starts, dropped on exit). The source provider, the trackers'
// provider I/O and the Code Runtime are deterministic substitutes (source.go, events.go, runner.go): it never
// reaches a provider or a model, and it establishes no real provider acceptance. Long work runs in this process,
// and admission with a pass of the control loop runs every second.
//
// It records the installation operator `admin` with the token test-admin-token and the members viewer,
// contributor and outsider with test-<id>-token; sign-in is the local token sign-in, or the Cognito sign-in
// MILO_FIXTURE_COGNITO describes (identity.go) for the installation agent's client tests. It is a test helper,
// not a product entry point.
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
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/haandol/milo/server/internal/api/access"
	"github.com/haandol/milo/server/internal/api/application"
	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/runcost"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5/pgxpool"
)

// adminToken is the installation operator's token.
const adminToken = "test-admin-token"

// tickEvery is how often the fixture runs admission and a pass of the control loop, as the TypeScript fixture
// did.
var tickEvery = time.Second

// dataKey is the test store's data key.
var dataKey = strings.Repeat("11", 32)

// fixture is one browser fixture server's application and substitutes.
type fixture struct {
	root     string
	store    *store.Store
	services *services.Services
	source   *source
	runner   *runner
	trackers *fixtureTrackers
	guards   *guardedStore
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

// database is a fresh schema of the loopback test database with the canonical tables, and a function that drops
// it.
func database(ctx context.Context, address string) (*pgxpool.Pool, func(), error) {
	parsed, err := url.Parse(address)
	if err != nil {
		return nil, nil, err
	}
	if host := parsed.Hostname(); host != "127.0.0.1" && host != "localhost" && host != "::1" {
		return nil, nil, errors.New("browser verification accepts a loopback test database only")
	}
	admin, err := pgxpool.New(ctx, address)
	if err != nil {
		return nil, nil, err
	}
	suffix := make([]byte, 16)
	_, _ = rand.Read(suffix)
	schema := "milo_browser_" + hex.EncodeToString(suffix)
	statements := "BEGIN; CREATE SCHEMA " + schema + "; SET LOCAL search_path TO " + schema + ",public; " +
		strings.Join(store.SchemaStatements(), "; ") + "; COMMIT"
	if _, err := admin.Exec(ctx, statements); err != nil {
		admin.Close()
		return nil, nil, err
	}
	drop := func() {
		_, _ = admin.Exec(context.Background(), "DROP SCHEMA "+schema+" CASCADE")
		admin.Close()
	}
	config, err := pgxpool.ParseConfig(address)
	if err != nil {
		drop()
		return nil, nil, err
	}
	config.ConnConfig.RuntimeParams["search_path"] = schema + ",public"
	config.MaxConns = 8
	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		drop()
		return nil, nil, err
	}
	return pool, func() { pool.Close(); drop() }, nil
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

// seed records the users and the pull requests every spec may name: #101 to #106 change the guide, #103 an
// authorization file instead, and #102 rewrites more of the guide than the low examples do.
func (f *fixture) seed(ctx context.Context) error {
	if err := f.user(ctx, "admin", "Test operator", true, adminToken); err != nil {
		return err
	}
	for _, id := range []string{"viewer", "contributor", "outsider"} {
		if err := f.user(ctx, id, id, false, "test-"+id+"-token"); err != nil {
			return err
		}
	}
	for _, id := range []string{"101", "102", "103", "104", "105", "106"} {
		pull := remote(id)
		switch id {
		case "103":
			pull.Files = []cstore.DiffFile{{Path: "src/auth.ts", Additions: 1, Deletions: 1, Patch: text("-deny\n+allow"), Kind: cstore.FileKind("text")}}
		case "102":
			pull.Files = []cstore.DiffFile{{Path: "docs/guide.md", Additions: 4, Deletions: 4,
				Patch: text("-Order lookup guide has a spelling eror.\n+Order lookup guide, rewritten in four lines."), Kind: cstore.FileKind("text")}}
		}
		f.source.pulls[id] = pull
	}
	return nil
}

// handler serves the fixture's controls, the API and the console.
func (f *fixture) handler(webRoot string) http.Handler {
	api := httpapp.LocalHandler(f.app, nil)
	controls := f.controls()
	console := httpapp.ConsoleHandler(api, webRoot)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/__fixture/") {
			controls.ServeHTTP(w, r)
			return
		}
		console.ServeHTTP(w, r)
	})
}

func run() error {
	root := persistence.RepositoryRoot()
	port := flag.Int("port", 4312, "loopback port to serve on")
	webRoot := flag.String("web", filepath.Join(root, "packages", "web", "dist"), "built console")
	flag.Parse()
	if value := os.Getenv("MILO_BROWSER_PORT"); value != "" {
		if _, err := fmt.Sscan(value, port); err != nil {
			return err
		}
	}
	address := os.Getenv("MILO_TEST_DATABASE_URL")
	if address == "" {
		address = persistence.LocalDatabaseURL
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	pool, closeDatabase, err := database(ctx, address)
	if err != nil {
		return err
	}
	defer closeDatabase()
	canonical, err := store.New(ctx, store.Options{EncryptionKey: dataKey, Pool: pool, Records: cstore.Records})
	if err != nil {
		return err
	}
	shipped, err := trackers.NewConnector(providerhttp.New([]string{"https://api.github.com"}, false))
	if err != nil {
		return err
	}
	f := &fixture{root: root, store: canonical, source: newSource(), trackers: &fixtureTrackers{shipped: shipped, writes: map[string]ticketBehaviour{},
		issues: map[string][]events.IncomingEvent{}}}
	f.guards = &guardedStore{Store: canonical, exhausted: map[string]bool{}, late: map[string]bool{}}
	f.runner = &runner{store: f.guards, executions: map[string]bool{},
		candidates: &candidates{model: fixtureFile(root, "business-model.json"), ontology: fixtureFile(root, "ontology.ttl")}}
	created := float64(time.Now().UnixMilli())
	f.actor = &cstore.User{ID: "admin", ProjectID: auth.Installation, CreatedAt: created, UpdatedAt: created, Name: "Test operator",
		Operator: true, Enabled: true}
	if err := f.seed(ctx); err != nil {
		return err
	}
	platformContext, err := services.NewContext(platform.Dependencies{Store: f.guards, Source: f.source, Events: f.trackers,
		Runner: f.runner, Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"},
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
		access.Options{Store: f.guards, Identity: identity, Now: f.now}, f.services, routes.Options{})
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
	server := &http.Server{Handler: f.handler(*webRoot), ReadHeaderTimeout: 10 * time.Second}
	go func() {
		<-ctx.Done()
		shutdown, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = server.Shutdown(shutdown)
	}()
	fmt.Printf("Milo browser fixture server listening on %d (PostgreSQL; provider and model substitutes)\n", *port)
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
		fmt.Fprintln(os.Stderr, "browser fixture:", err)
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
