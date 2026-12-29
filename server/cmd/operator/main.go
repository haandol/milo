// Command operator manages the local installation's users for bun run operator: create-user <name> records an
// enabled user who is no operator with a new private token written under the data directory (users/<id>.token,
// mode 0600), disable-user <id> disables one so its sessions no longer authorize access, and check reports
// whether the development operator's token is recorded and how many users there are. Production users sign in
// through Cognito, so it creates no token there. runtime-check asks the Code Runtime's probe once, as the API
// assembles it, which records the tools' readiness a management screen shows, and reports each tool's readiness, failing
// when the runtime is not ready; the probe runs no model and writes nothing outside the canonical store. Its
// settings are the API's canonical store settings (see package persistence), and for runtime-check the API's
// platform settings (see package config).
package main

import (
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/config"
	"github.com/haandol/milo/server/internal/api/persistence"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

const usage = "Usage: bun run operator <create-user|disable-user|check|runtime-check> [arguments]"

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

func createUser(ctx context.Context, s *store.Store, settings *persistence.Settings, name string, out io.Writer) error {
	if settings.Production {
		return errors.New("production users must sign in through Cognito; token creation is local only")
	}
	if name == "" {
		return errors.New("usage: bun run operator create-user <name>")
	}
	id, err := randomUUID()
	if err != nil {
		return err
	}
	secret := make([]byte, 32)
	if _, err := rand.Read(secret); err != nil {
		return err
	}
	token := base64.RawURLEncoding.EncodeToString(secret)
	directory := filepath.Join(settings.DataDirectory, "users")
	if err := os.MkdirAll(directory, 0o700); err != nil {
		return err
	}
	path := filepath.Join(directory, id+".token")
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	if _, err := file.WriteString(token + "\n"); err != nil {
		_ = file.Close()
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	now := time.Now().UnixMilli()
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		if _, err := s.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", id, "projectId", auth.Installation,
			"revision", 0, "createdAt", now, "updatedAt", now, "name", name, "operator", false, "enabled", true)), 0); err != nil {
			return err
		}
		if err := s.AddToken(ctx, token, id, nil); err != nil {
			return err
		}
		return s.Audit(ctx, auth.Installation, "local-operator", "user.created", id, now)
	}); err != nil {
		return err
	}
	_, err = fmt.Fprintf(out, "User ID: %s\nPrivate token file: %s\nAn administrator of a project gives the user a role on your management screen (PUT /api/projects/{projectId}/members/{id}).\n", id, path)
	return err
}

func disableUser(ctx context.Context, s *store.Store, id string, out io.Writer) error {
	if id == "" {
		return errors.New("usage: bun run operator disable-user <id>")
	}
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		raw, err := s.Require(ctx, "users", id)
		if err != nil {
			return err
		}
		var user map[string]json.RawMessage
		if err := json.Unmarshal(raw, &user); err != nil {
			return err
		}
		var revision int64
		if err := json.Unmarshal(user["revision"], &revision); err != nil {
			return err
		}
		now := time.Now().UnixMilli()
		user["enabled"], user["updatedAt"] = json.RawMessage("false"), json.RawMessage(fmt.Sprint(now))
		value, err := json.Marshal(user)
		if err != nil {
			return err
		}
		if _, err := s.Put(ctx, "users", value, revision); err != nil {
			return err
		}
		return s.Audit(ctx, auth.Installation, "local-operator", "user.disabled", id, now)
	}); err != nil {
		return err
	}
	_, err := fmt.Fprintln(out, "User disabled. Existing sessions no longer authorize access.")
	return err
}

func check(ctx context.Context, s *store.Store, settings *persistence.Settings, out io.Writer) error {
	initialized := false
	if content, err := os.ReadFile(filepath.Join(settings.DataDirectory, "admin-token")); err == nil {
		user, err := s.Authenticate(ctx, strings.TrimSpace(string(content)), time.Now().UnixMilli())
		if err != nil {
			return err
		}
		initialized = user != nil
	}
	installation := auth.Installation
	users, err := s.List(ctx, "users", &installation)
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(out, "Operator initialized: %t\nUsers: %d\n", initialized, len(users))
	return err
}

// errNotReady is runtime-check's failure: the runtime is unreachable, of another revision, or misses a tool.
var errNotReady = errors.New("the Code Runtime is not ready")

// probe asks the Code Runtime's probe once and records what it reports.
type probe func(ctx context.Context) (runtimeplatform.ToolReadiness, error)

// probeRuntime assembles the platform as the API does and asks its runner's probe once.
func probeRuntime(ctx context.Context) (runtimeplatform.ToolReadiness, error) {
	assembled, err := config.Load(ctx, os.LookupEnv, config.Options{Component: telemetry.API, Output: os.Stderr})
	if err != nil {
		// The cause stays out of the output, as the API's start failure leaves it out of its log.
		return runtimeplatform.ToolReadiness{}, errors.New("the platform could not be assembled from the API's settings")
	}
	defer func() { _ = assembled.Close(ctx) }()
	return assembled.Runner.Readiness(ctx)
}

// runtimeCheck reports each tool's readiness the probe found, never its cause, and fails when any is not ready.
func runtimeCheck(ctx context.Context, ask probe, out io.Writer) error {
	readiness, err := ask(ctx)
	if err != nil {
		return err
	}
	version := func(value *string) string {
		if value == nil {
			return "unavailable"
		}
		return *value
	}
	if _, err := fmt.Fprintf(out, "Runtime: %t\nCodex: %s\nADR writer: %s\nOntology writer: %s\nModel configured: %t\n",
		readiness.Runtime, version(readiness.Codex), version(readiness.AdrWriter), version(readiness.OntologyWriter),
		readiness.ModelConfigured); err != nil {
		return err
	}
	if !readiness.Runtime || !readiness.ModelConfigured || readiness.Codex == nil || readiness.AdrWriter == nil ||
		readiness.OntologyWriter == nil {
		return errNotReady
	}
	return nil
}

func run(ctx context.Context, args []string, out io.Writer) error {
	if len(args) == 0 {
		return errors.New(usage)
	}
	if args[0] == "runtime-check" {
		return runtimeCheck(ctx, probeRuntime, out)
	}
	settings, err := persistence.Load(ctx, os.LookupEnv)
	if err != nil {
		return err
	}
	canonical, _, err := persistence.Open(ctx, settings)
	if err != nil {
		return err
	}
	defer canonical.Close()
	switch args[0] {
	case "create-user":
		return createUser(ctx, canonical, settings, strings.TrimSpace(strings.Join(args[1:], " ")), out)
	case "disable-user":
		id := ""
		if len(args) > 1 {
			id = args[1]
		}
		return disableUser(ctx, canonical, id, out)
	case "check":
		return check(ctx, canonical, settings, out)
	}
	return errors.New(usage)
}

func main() {
	if err := run(context.Background(), os.Args[1:], os.Stdout); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
