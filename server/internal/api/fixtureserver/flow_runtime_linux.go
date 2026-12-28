package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/credentials"

	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/storage"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/runtime/app"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// flowBucket is the test object store's bucket the flow keeps its work inputs and outputs in.
const flowBucket = "milo-flow"

// flowModel is an inference profile name of a model the image's pinned Codex knows.
func flowModel() (string, error) {
	raw, err := os.ReadFile(app.ModelCatalogFile)
	if err != nil {
		return "", err
	}
	var catalog struct {
		Models []struct {
			Slug string `json:"slug"`
		} `json:"models"`
	}
	if err := json.Unmarshal(raw, &catalog); err != nil || len(catalog.Models) == 0 {
		return "", errors.New("the image carries no model catalog of the pinned Codex")
	}
	return "flow.openai." + catalog.Models[0].Slug, nil
}

// codeRuntime starts the image's Code Runtime on loopback with the model's substitute and answers its client, over
// the test object store at objectEndpoint, and the function that stops it. Each flow has a state root of its own.
func (f *fixture) codeRuntime(ctx context.Context, objectEndpoint, flow string, model *script) (*flowRunner, func(), error) {
	name, err := flowModel()
	if err != nil {
		return nil, nil, err
	}
	stateRoot := filepath.Join(app.StateRoot, "flow-"+flow)
	if err := os.MkdirAll(filepath.Join(stateRoot, "tasks"), 0o700); err != nil {
		return nil, nil, err
	}
	catalog, err := sandbox.WriteModelCatalog(app.ModelCatalogFile, stateRoot, name)
	if err != nil {
		return nil, nil, err
	}
	artifacts, err := storage.New(flowBucket, aws.Config{Region: "us-east-1",
		Credentials: credentials.NewStaticCredentialsProvider("milo-local", "milo-local-secret", "")},
		storage.Options{Endpoint: objectEndpoint, PathStyle: true})
	if err != nil {
		return nil, nil, err
	}
	if err := artifacts.InitializeLocal(ctx); err != nil {
		return nil, nil, err
	}
	revision := strings.Repeat("0", 40)
	host, err := app.NewDevelopmentHost(app.DevelopmentOptions{
		Mode: app.DevelopmentMode, Revision: revision, Model: name,
		ObjectStore: objects.DevelopmentObjectStore{Origin: objectEndpoint, Bucket: flowBucket},
		StateRoot:   stateRoot, ModelCatalog: catalog, Worker: app.DefaultWorker,
		ModelBackend: func() (gateway.Backend, error) { return model, nil },
	})
	if err != nil {
		return nil, nil, err
	}
	secret := make([]byte, 32)
	_, _ = rand.Read(secret)
	token := hex.EncodeToString(secret)
	server, err := app.Listen(host, "127.0.0.1:0", app.HandlerOptions{BearerToken: token})
	if err != nil {
		host.Close()
		return nil, nil, err
	}
	transport, err := runtimeplatform.NewLocalTransport("http://"+server.Addr().String(), token, revision)
	if err != nil {
		return nil, nil, err
	}
	client := runtimeplatform.NewAgentCoreRunner(f.store, artifacts, transport,
		func(ctx context.Context, scope runtimeplatform.Scope) error {
			return services.AuthorizeRuntime(ctx, f.services.Ctx, scope)
		}, runtimeplatform.RunnerOptions{Now: f.now, NewID: platform.RandomUUID})
	stop := func() {
		_ = client.Close()
		_ = server.Close()
		host.Close()
	}
	return &flowRunner{AgentCoreRunner: client, candidates: f.runner.candidates, reviewer: f.runner, script: model}, stop, nil
}
