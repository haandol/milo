package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/eventbridge"

	"github.com/haandol/milo/server/internal/api/access"
	apiapp "github.com/haandol/milo/server/internal/api/application"
	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/config"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

type application struct {
	app        *httpapp.App
	production bool
	publicURL  string
	close      func()
}

// randomUUID is a version 4 UUID, the identifier format of every record.
func randomUUID() (string, error) {
	b := make([]byte, 16)
	if _, err := rand.Read(b); err != nil {
		return "", err
	}
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	h := hex.EncodeToString(b)
	return h[0:8] + "-" + h[8:12] + "-" + h[12:16] + "-" + h[16:20] + "-" + h[20:], nil
}

// ensureOperator records the development operator and its token when the token is not recorded yet.
func ensureOperator(ctx context.Context, s *store.Store, token string) error {
	if exists, err := s.TokenExists(ctx, token); err != nil || exists {
		return err
	}
	return s.Atomic(ctx, func(ctx context.Context) error {
		if exists, err := s.TokenExists(ctx, token); err != nil || exists {
			return err
		}
		id, err := randomUUID()
		if err != nil {
			return err
		}
		now := time.Now().UnixMilli()
		if _, err := s.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", id, "projectId", auth.Installation,
			"revision", 0, "createdAt", now, "updatedAt", now, "name", "운영자", "operator", true, "enabled", true)), 0); err != nil {
			return err
		}
		return s.AddToken(ctx, token, id, nil)
	})
}

// bootstrap assembles the API from its environment: the platform (store, ports and composed services) of the api
// component, the operator's development token, the Cognito sign-in in production, and the application with
// every route. Long work is deferred to control jobs.
func bootstrap(ctx context.Context, lookup func(string) (string, bool)) (*application, error) {
	get := func(name, fallback string) string {
		if value, ok := lookup(name); ok {
			return value
		}
		return fallback
	}
	settings, err := persistence.Load(ctx, lookup)
	if err != nil {
		return nil, err
	}
	canonical, artifacts, err := persistence.Open(ctx, settings)
	if err != nil {
		return nil, err
	}
	assembled, err := config.Assemble(ctx, lookup, settings, canonical, artifacts, config.Options{Component: telemetry.API}, nil)
	if err != nil {
		canonical.Close()
		return nil, err
	}
	production, publicURL := assembled.Production, assembled.PublicURL
	fail := func(err error) (*application, error) {
		_ = assembled.Close(context.WithoutCancel(ctx))
		return nil, err
	}
	if !production {
		file := get("MILO_OPERATOR_TOKEN_FILE", filepath.Join(settings.DataDirectory, "admin-token"))
		content, err := os.ReadFile(file)
		if err != nil {
			return fail(err)
		}
		if err := ensureOperator(ctx, canonical, strings.TrimSpace(string(content))); err != nil {
			return fail(err)
		}
	}
	var identity *auth.Identity
	if production {
		var subjects []string
		for _, subject := range strings.Split(get("MILO_OPERATOR_SUBJECTS", ""), ",") {
			if subject != "" {
				subjects = append(subjects, subject)
			}
		}
		// The console's sign-in client is declared after the API, which reads it from its record.
		browserClient, err := runtimeplatform.Recorded(ctx, lookup, "MILO_COGNITO_CLIENT_ID", "", assembled.Records)
		if err != nil {
			return fail(err)
		}
		cognito := auth.Options{
			Issuer: get("MILO_COGNITO_ISSUER", ""), ClientID: browserClient,
			Domain: get("MILO_COGNITO_DOMAIN", ""), PublicURL: publicURL, OperatorSubjects: subjects, Store: canonical,
		}
		// Both are set only when the installation command enabled the installation agent.
		if client, subject := get("MILO_AGENT_CLIENT_ID", ""), get("MILO_AGENT_SUBJECT", ""); client != "" && subject != "" {
			cognito.Agent = &auth.Agent{ClientID: client, Subject: subject}
		}
		if identity, err = auth.New(cognito); err != nil {
			return fail(err)
		}
	}
	origins := []string{publicURL}
	if !production {
		origins = append(origins, "http://127.0.0.1:4311", "http://localhost:4311")
	}
	appOptions := httpapp.Options{WebOrigins: origins, APINotFound: !production}
	if production {
		// A lost announcement loses nothing: the change is committed and the scheduled pass finds it.
		// It names this installation, whose change rule alone delivers it.
		appOptions.Wake = runtimeplatform.ChangeAnnouncer(eventbridge.NewFromConfig(settings.AWS),
			config.TelemetryResource(lookup, telemetry.API).Namespace)
		// Only a request that changed the work list a pass reads is announced.
		appOptions.Changes = platform.TrackWorkChanges
	}
	app, _ := apiapp.New(appOptions, access.Options{
		Store: canonical, Identity: identity, LocalLoginDisabled: production, SecureCookies: production, PublicURL: publicURL,
	}, assembled.Services, routes.Options{LongWork: true})
	return &application{app: app, production: production, publicURL: publicURL, close: func() {
		_ = assembled.Close(context.Background())
	}}, nil
}
