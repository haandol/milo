// Package persistence reads the canonical store's settings from a component's environment, as the TypeScript
// server's persistence does: the environment (production or development), the Region, the canonical
// table and the data key.
//
// MILO_ENVIRONMENT is production, development or unset (development). Production requires MILO_TABLE, the canonical
// DynamoDB table's name, and reads the data key from the MILO_DATA_SECRET_ARN secret, both with the function's
// credentials; elsewhere the table is MILO_TABLE (milo-local by default) of the DynamoDB at MILO_DYNAMODB_ENDPOINT
// (the one bun run local:up starts by default), which takes any credentials, and the data key is
// MILO_ENCRYPTION_KEY, the file MILO_ENCRYPTION_KEY_FILE names, or data-key in the data directory
// (MILO_DATA_DIR, .milo under the repository root by default). Missing or invalid settings are not ready.
//
// The job artifacts bucket, which also holds the store's large bodies, is MILO_ARTIFACT_BUCKET (milo-local by
// default). Production reaches it in the Region with the function's credentials; elsewhere it is the
// development object store at MILO_OBJECT_ENDPOINT (http://127.0.0.1:9006), which the runtime reaches at
// MILO_RUNTIME_OBJECT_ENDPOINT (http://objects:9000), with MILO_OBJECT_ACCESS_KEY and MILO_OBJECT_SECRET_KEY.
package persistence

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"regexp"
	"strings"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/credentials"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/secretsmanager"

	"github.com/haandol/milo/server/internal/api/platform/storage"
	"github.com/haandol/milo/server/internal/awssdk"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
	"github.com/haandol/milo/server/internal/store/table"
)

// LocalEndpoint is the development DynamoDB bun run local:up starts, and LocalTable the canonical table bun run local:up makes in it.
const (
	LocalEndpoint = "http://127.0.0.1:8006"
	LocalTable    = "milo-local"
)

// Lookup reads one environment variable, as os.LookupEnv does.
type Lookup func(string) (string, bool)

// Settings are a component's canonical store settings.
type Settings struct {
	Production bool
	Region     string
	// DataDirectory is where development keeps its local secrets.
	DataDirectory string
	// Store opens the canonical store.
	Store store.Options
	// AWS is the function's AWS configuration in production; empty elsewhere.
	AWS aws.Config
	// Artifacts is where the job artifacts bucket is reached.
	Artifacts Artifacts
}

// Artifacts are the job artifacts bucket's settings: its name, where it is reached, and the AWS configuration
// it is reached with.
type Artifacts struct {
	Bucket  string
	Options storage.Options
	AWS     aws.Config
}

var dataKeyPattern = regexp.MustCompile(`^[a-f0-9]{64}$`)

func notReady() error { return domain.NewError(domain.NotReady) }

// errAWSCall is a failed AWS call. The provider's answer stays out of it: it may carry the provider's detail.
var errAWSCall = errors.New("the AWS call did not succeed")

// Get is the variable's value, or fallback when it is not set.
func (lookup Lookup) Get(name, fallback string) string {
	if value, ok := lookup(name); ok {
		return value
	}
	return fallback
}

// Load reads the settings from the environment.
func Load(ctx context.Context, lookup Lookup) (*Settings, error) {
	return load(ctx, lookup, secretValue)
}

// readSecret answers a Secrets Manager secret's string with the configuration's credentials.
type readSecret func(ctx context.Context, configuration aws.Config, id string) (string, error)

func load(ctx context.Context, lookup Lookup, read readSecret) (*Settings, error) {
	environment := lookup.Get("MILO_ENVIRONMENT", "")
	if environment != "" && environment != "production" && environment != "development" {
		return nil, notReady()
	}
	production := environment == "production"
	region := lookup.Get("MILO_AWS_REGION", lookup.Get("AWS_REGION", "us-east-1"))
	if production && strings.TrimSpace(lookup.Get("MILO_TABLE", "")) == "" {
		return nil, notReady()
	}
	dataDirectory := lookup.Get("MILO_DATA_DIR", ".milo")
	if !filepath.IsAbs(dataDirectory) {
		dataDirectory = filepath.Join(RepositoryRoot(), dataDirectory)
	}
	settings := &Settings{Production: production, Region: region, DataDirectory: dataDirectory}
	settings.Artifacts.Bucket = lookup.Get("MILO_ARTIFACT_BUCKET", "milo-local")
	if !production {
		settings.Artifacts.Options = storage.Options{
			Endpoint:      lookup.Get("MILO_OBJECT_ENDPOINT", "http://127.0.0.1:9006"),
			GrantEndpoint: lookup.Get("MILO_RUNTIME_OBJECT_ENDPOINT", "http://objects:9000"),
			PathStyle:     true,
		}
		settings.Artifacts.AWS = aws.Config{Region: region, Credentials: credentials.NewStaticCredentialsProvider(
			lookup.Get("MILO_OBJECT_ACCESS_KEY", "milo-local"), lookup.Get("MILO_OBJECT_SECRET_KEY", "milo-local-secret"), "")}
		key, err := LocalSecret(lookup, "MILO_ENCRYPTION_KEY", "data-key", dataDirectory)
		if err != nil {
			return nil, err
		}
		settings.Store = store.Options{
			Table:         lookup.Get("MILO_TABLE", LocalTable),
			Client:        table.LocalClient(lookup.Get("MILO_DYNAMODB_ENDPOINT", LocalEndpoint), region),
			EncryptionKey: key,
		}
		return settings, nil
	}
	loaded, err := config.LoadDefaultConfig(ctx, config.WithRegion(region))
	if err != nil {
		return nil, err
	}
	settings.AWS = awssdk.With(loaded)
	settings.Artifacts.AWS = settings.AWS
	secret := lookup.Get("MILO_DATA_SECRET_ARN", "")
	if strings.TrimSpace(secret) == "" {
		return nil, notReady()
	}
	key, err := read(ctx, settings.AWS, secret)
	if err != nil {
		return nil, err
	}
	if key = strings.TrimSpace(key); !dataKeyPattern.MatchString(key) {
		return nil, notReady()
	}
	settings.Store = store.Options{
		Table: lookup.Get("MILO_TABLE", ""), Client: dynamodb.NewFromConfig(settings.AWS), EncryptionKey: key,
	}
	return settings, nil
}

// InitializeLocal prepares the development stores: it creates the canonical table and the artifacts bucket, with
// versioning, keeping what exists. An installation's are made by its deployment, so it refuses production.
func InitializeLocal(ctx context.Context, settings *Settings) error {
	client, local := settings.Store.Client.(*dynamodb.Client)
	if settings.Production || !local {
		return errors.New("production resources must be configured through the reviewed infrastructure")
	}
	if err := table.Create(ctx, client, settings.Store.Table); err != nil {
		return err
	}
	canonical, artifacts, err := Open(ctx, settings)
	if err != nil {
		return err
	}
	defer canonical.Close()
	return artifacts.InitializeLocal(ctx)
}

// Open opens the settings' artifacts bucket and the canonical store, whose large bodies the bucket holds.
func Open(ctx context.Context, settings *Settings) (*store.Store, *storage.Artifacts, error) {
	artifacts, err := storage.New(settings.Artifacts.Bucket, settings.Artifacts.AWS, settings.Artifacts.Options)
	if err != nil {
		return nil, nil, err
	}
	options := settings.Store
	options.Blobs = artifacts
	// Every record is read as this release's contract knows it and written only as the contract accepts it.
	options.Records = cstore.Records
	canonical, err := store.New(options)
	if err != nil {
		return nil, nil, err
	}
	if err := canonical.Open(ctx); err != nil {
		canonical.Close()
		return nil, nil, err
	}
	return canonical, artifacts, nil
}

// secretValue reads a secret's string from Secrets Manager.
func secretValue(ctx context.Context, configuration aws.Config, id string) (string, error) {
	answer, err := secretsmanager.NewFromConfig(configuration).GetSecretValue(ctx,
		&secretsmanager.GetSecretValueInput{SecretId: aws.String(id)})
	if err != nil || answer.SecretString == nil {
		return "", errAWSCall
	}
	return *answer.SecretString, nil
}

// RepositoryRoot is the nearest directory up from the working directory that holds the server module, where
// the development data directory lives; the working directory when there is none.
func RepositoryRoot() string {
	directory, err := os.Getwd()
	if err != nil {
		return "."
	}
	for candidate := directory; ; candidate = filepath.Dir(candidate) {
		if _, err := os.Stat(filepath.Join(candidate, "server", "go.mod")); err == nil {
			return candidate
		}
		if filepath.Dir(candidate) == candidate {
			return directory
		}
	}
}

// LocalSecret is a development secret: the variable, the file it names with _FILE, or the data directory's
// file. A missing or empty one is not ready.
func LocalSecret(lookup Lookup, name, filename, dataDirectory string) (string, error) {
	if value, ok := lookup(name); ok && strings.TrimSpace(value) != "" {
		return strings.TrimSpace(value), nil
	}
	path := filepath.Join(dataDirectory, filename)
	if file, ok := lookup(name + "_FILE"); ok {
		path = file
	}
	content, err := os.ReadFile(path)
	if err != nil || strings.TrimSpace(string(content)) == "" {
		return "", notReady()
	}
	return strings.TrimSpace(string(content)), nil
}
