package app

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/bedrock"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/task"
)

// The image's sealed paths.
const (
	// RevisionFile holds the image's source revision.
	RevisionFile = "/opt/milo/revision"
	// StateRoot holds the session's journal and the tasks' work.
	StateRoot = "/var/lib/milo-runtime"
	// CodexExecutable is the image's pinned Codex CLI.
	CodexExecutable = "/usr/local/bin/codex"
	// ADRWriterPath is the image's pinned adr-writer plugin.
	ADRWriterPath = "/opt/milo/tools/adr-writer"
	// OntologyWriterPath is the image's pinned ontology-writer plugin.
	OntologyWriterPath = "/opt/milo/tools/ontology-writer"
	// ModelCatalogFile is the model catalog bundled with the image's pinned Codex CLI.
	ModelCatalogFile = "/opt/milo/codex-models.json"
)

// DefaultWorker is the runtime worker the image runs each round in when MILO_RUNTIME_WORKER is unset.
var DefaultWorker = []string{"/opt/milo/bin/runtime-worker"}

// Environment looks up one environment variable and whether it is set, as os.LookupEnv does.
type Environment func(key string) (string, bool)

func (env Environment) or(key, fallback string) string {
	if value, ok := env(key); ok {
		return value
	}
	return fallback
}

// worker reads MILO_RUNTIME_WORKER, a JSON array of the worker's executable and its arguments.
func (env Environment) worker() ([]string, error) {
	value, ok := env("MILO_RUNTIME_WORKER")
	if !ok {
		return append([]string(nil), DefaultWorker...), nil
	}
	var worker []string
	if json.Unmarshal([]byte(value), &worker) != nil || len(worker) == 0 || worker[0] == "" {
		return nil, fail(contract.RuntimeErrorNotReady)
	}
	return worker, nil
}

// ProductionSettings are the production runtime's settings from its environment.
type ProductionSettings struct {
	// Model is MILO_MODEL, or Bedrock's default model when unset.
	Model string
	// Region is AWS_REGION, or AWS_DEFAULT_REGION when unset.
	Region string
	// Origin is MILO_JOB_S3_ORIGIN, the one S3 bucket origin grants may name.
	Origin string
	// WorkspaceCache is MILO_WORKSPACE_CACHE, the session storage mount; empty makes a new workspace each round.
	WorkspaceCache string
	// Worker is MILO_RUNTIME_WORKER, or DefaultWorker when unset.
	Worker []string
	// RevisionFile and Address are the image's revision file and the listening address; empty means
	// RevisionFile and every interface on Port.
	RevisionFile, Address string
}

// ReadProductionSettings reads the production settings. Production accepts no fixture switch and no raw model
// key in its environment or arguments; a missing region or origin is not ready.
func ReadProductionSettings(env Environment) (ProductionSettings, error) {
	settings := ProductionSettings{
		Model:          env.or("MILO_MODEL", bedrock.DefaultModel),
		Region:         env.or("AWS_REGION", env.or("AWS_DEFAULT_REGION", "")),
		Origin:         env.or("MILO_JOB_S3_ORIGIN", ""),
		WorkspaceCache: env.or("MILO_WORKSPACE_CACHE", ""),
	}
	if settings.Region == "" || settings.Origin == "" {
		return settings, fail(contract.RuntimeErrorNotReady)
	}
	worker, err := env.worker()
	if err != nil {
		return settings, err
	}
	settings.Worker = worker
	return settings, nil
}

func readRevision(path string) (string, error) {
	if path == "" {
		path = RevisionFile
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		return "", fmt.Errorf("read the image revision: %w", err)
	}
	return strings.TrimSpace(string(raw)), nil
}

// modelCatalog writes the catalog of the configured model into the runtime's state; empty without a model.
func modelCatalog(bundled, stateRoot, model string) (string, error) {
	if model == "" {
		return "", nil
	}
	if bundled == "" {
		bundled = ModelCatalogFile
	}
	return sandbox.WriteModelCatalog(bundled, stateRoot, model)
}

func address(configured string) string {
	if configured != "" {
		return configured
	}
	return net.JoinHostPort("0.0.0.0", strconv.Itoa(Port))
}

// StartProduction assembles the production runtime, with its Bedrock model backend, and serves it on Port.
// The returned release stops the runtime; CloseOnSignal calls it on shutdown.
func StartProduction(ctx context.Context, settings ProductionSettings) (*Server, func(), error) {
	revision, err := readRevision(settings.RevisionFile)
	if err != nil {
		return nil, nil, err
	}
	backend, err := bedrock.New(ctx, settings.Region, settings.Model, bedrock.Options{})
	if err != nil {
		return nil, nil, err
	}
	roots, err := sandbox.CodexInstallationRoots(CodexExecutable)
	if err != nil {
		return nil, nil, err
	}
	catalog, err := modelCatalog("", StateRoot, settings.Model)
	if err != nil {
		return nil, nil, err
	}
	runtime, err := New(Options{
		Revision:     revision,
		Model:        settings.Model,
		Grants:       objects.Options{AllowedS3Origins: []string{settings.Origin}},
		ModelBackend: backend,
		StateFile:    filepath.Join(StateRoot, "session.json"),
		Task: task.New(task.Options{
			Model:          settings.Model,
			Worker:         settings.Worker,
			WorkspaceCache: settings.WorkspaceCache,
			Sandbox: sandbox.Options{
				CodexExecutable:    CodexExecutable,
				ADRWriterPath:      ADRWriterPath,
				OntologyWriterPath: OntologyWriterPath,
				RuntimeReadRoots:   roots,
				WorkRoot:           filepath.Join(StateRoot, "tasks"),
				ModelCatalog:       catalog,
			},
		}),
	})
	if err != nil {
		return nil, nil, err
	}
	server, err := Listen(runtime, address(settings.Address), HandlerOptions{})
	if err != nil {
		runtime.Close()
		return nil, nil, err
	}
	return server, runtime.Close, nil
}

// DevelopmentSettings are the explicit development runtime's settings from its environment.
type DevelopmentSettings struct {
	// BearerToken is MILO_RUNTIME_CONTROL_TOKEN, or the trimmed content of MILO_RUNTIME_CONTROL_TOKEN_FILE.
	BearerToken string
	// SecretFile is MILO_MODEL_SECRET_FILE, the Responses endpoint's model secret.
	SecretFile string
	// Bedrock is set by MILO_MODEL_PROVIDER=bedrock-runtime: the supervisor signs model requests with the
	// credentials it was started with, as in production, and task processes never receive them.
	Bedrock bool
	// Origin and Bucket are MILO_JOB_S3_ORIGIN and MILO_ARTIFACT_BUCKET, the local object store.
	Origin, Bucket string
	// Model is MILO_MODEL and Region AWS_REGION; both empty when unset.
	Model, Region string
	// StateRoot is MILO_RUNTIME_STATE_DIR, or StateRoot when unset.
	StateRoot string
	// Worker is MILO_RUNTIME_WORKER, or DefaultWorker when unset.
	Worker []string
	// RevisionFile and Address are the image's revision file and the listening address; empty means
	// RevisionFile and every interface on Port.
	RevisionFile, Address string
	// ModelCatalogFile is the bundled model catalog; empty means ModelCatalogFile.
	ModelCatalogFile string
}

// ReadDevelopmentSettings reads the development settings. Only MILO_RUNTIME_MODE=development enters this
// mode, which the production executable never reads; a missing token, model secret (unless Bedrock), origin
// or bucket is not ready.
func ReadDevelopmentSettings(env Environment) (DevelopmentSettings, error) {
	notReady := fail(contract.RuntimeErrorNotReady)
	if mode, _ := env("MILO_RUNTIME_MODE"); mode != DevelopmentMode {
		return DevelopmentSettings{}, notReady
	}
	token, set := env("MILO_RUNTIME_CONTROL_TOKEN")
	if file := env.or("MILO_RUNTIME_CONTROL_TOKEN_FILE", ""); !set && file != "" {
		raw, err := os.ReadFile(file)
		if err != nil {
			return DevelopmentSettings{}, fmt.Errorf("read the control token: %w", err)
		}
		token = strings.TrimSpace(string(raw))
	}
	settings := DevelopmentSettings{
		BearerToken: token,
		SecretFile:  env.or("MILO_MODEL_SECRET_FILE", ""),
		Bedrock:     env.or("MILO_MODEL_PROVIDER", "") == "bedrock-runtime",
		Origin:      env.or("MILO_JOB_S3_ORIGIN", ""),
		Bucket:      env.or("MILO_ARTIFACT_BUCKET", ""),
		Model:       env.or("MILO_MODEL", ""),
		Region:      env.or("AWS_REGION", ""),
		StateRoot:   env.or("MILO_RUNTIME_STATE_DIR", StateRoot),
	}
	if settings.BearerToken == "" || (settings.SecretFile == "" && !settings.Bedrock) || settings.Origin == "" || settings.Bucket == "" {
		return DevelopmentSettings{}, notReady
	}
	worker, err := env.worker()
	if err != nil {
		return DevelopmentSettings{}, err
	}
	settings.Worker = worker
	return settings, nil
}

// StartDevelopment assembles the development host and serves it on Port behind its bearer token. The
// returned release stops every session; CloseOnSignal calls it on shutdown.
func StartDevelopment(settings DevelopmentSettings) (*Server, func(), error) {
	revision, err := readRevision(settings.RevisionFile)
	if err != nil {
		return nil, nil, err
	}
	catalog, err := modelCatalog(settings.ModelCatalogFile, settings.StateRoot, settings.Model)
	if err != nil {
		return nil, nil, err
	}
	options := DevelopmentOptions{
		Mode:         DevelopmentMode,
		Revision:     revision,
		Model:        settings.Model,
		ObjectStore:  objects.DevelopmentObjectStore{Origin: settings.Origin, Bucket: settings.Bucket},
		StateRoot:    settings.StateRoot,
		Worker:       settings.Worker,
		ModelCatalog: catalog,
		LoadModelKey: func(context.Context) (string, error) {
			return "", nil
		},
	}
	if settings.SecretFile != "" {
		options.LoadModelKey = gateway.ModelSecretFileLoader(settings.SecretFile, settings.Model)
	}
	if settings.Bedrock {
		region, model := settings.Region, settings.Model
		options.ModelBackend = func() (gateway.Backend, error) {
			return bedrock.New(context.Background(), region, model, bedrock.Options{})
		}
	}
	host, err := NewDevelopmentHost(options)
	if err != nil {
		return nil, nil, err
	}
	server, err := Listen(host, address(settings.Address), HandlerOptions{BearerToken: settings.BearerToken})
	if err != nil {
		return nil, nil, err
	}
	return server, host.Close, nil
}
