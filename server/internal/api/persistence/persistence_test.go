package persistence

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/storetest"
)

const key = "1111111111111111111111111111111111111111111111111111111111111111"

func environment(values map[string]string) Lookup {
	return func(name string) (string, bool) {
		value, ok := values[name]
		return value, ok
	}
}

// secrets answers the given secret string and records each read.
type secrets struct {
	value string
	err   error
	reads []string
}

func (s *secrets) read(_ context.Context, _ aws.Config, id string) (string, error) {
	s.reads = append(s.reads, id)
	return s.value, s.err
}

func notReadyError(t *testing.T, err error) {
	t.Helper()
	var public *domain.Error
	if !errors.As(err, &public) || public.Code != domain.NotReady {
		t.Fatalf("error = %v, want not_ready", err)
	}
}

func TestRefusesSettingsThatAreNotReady(t *testing.T) {
	production := map[string]string{
		"MILO_ENVIRONMENT": "production", "MILO_TABLE": "milo-canonical",
		"MILO_DATA_SECRET_ARN": "arn:aws:secretsmanager:us-west-2:111122223333:secret:milo-data",
		// No credentials or shared configuration of this host are read.
		"AWS_CONFIG_FILE": os.DevNull, "AWS_SHARED_CREDENTIALS_FILE": os.DevNull,
	}
	with := func(changes map[string]string) map[string]string {
		values := map[string]string{}
		for name, value := range production {
			values[name] = value
		}
		for name, value := range changes {
			if value == "-" {
				delete(values, name)
			} else {
				values[name] = value
			}
		}
		return values
	}
	cases := map[string]struct {
		values map[string]string
		secret string
	}{
		"an unknown environment":             {values: map[string]string{"MILO_ENVIRONMENT": "staging", "MILO_ENCRYPTION_KEY": key}},
		"production without a table":         {values: with(map[string]string{"MILO_TABLE": "-"})},
		"production with an empty table":     {values: with(map[string]string{"MILO_TABLE": " "})},
		"production without the data secret": {values: with(map[string]string{"MILO_DATA_SECRET_ARN": " "})},
		"production with a malformed key":    {values: production, secret: "not-a-key"},
		"production with an uppercase key":   {values: production, secret: strings.ToUpper(strings.Repeat("ab", 32))},
		"development without a data key": {values: map[string]string{
			"MILO_DATA_DIR": t.TempDir(), "MILO_ENCRYPTION_KEY": " ",
		}},
		"development with an empty key file": {values: map[string]string{
			"MILO_ENCRYPTION_KEY_FILE": write(t, "data-key", " \n"),
		}},
	}
	for name, c := range cases {
		t.Run(name, func(t *testing.T) {
			read := &secrets{value: c.secret}
			settings, err := load(context.Background(), environment(c.values), read.read)
			notReadyError(t, err)
			if settings != nil {
				t.Fatalf("settings = %+v, want none", settings)
			}
		})
	}
}

func TestProductionReadsTheDataKeyFromItsSecretOnly(t *testing.T) {
	arn := "arn:aws:secretsmanager:us-west-2:111122223333:secret:milo-data"
	values := map[string]string{
		"MILO_ENVIRONMENT": "production", "MILO_TABLE": "milo-canonical",
		"MILO_AWS_REGION": "us-west-2", "AWS_REGION": "eu-west-1", "MILO_DATA_SECRET_ARN": arn,
		// A local key or endpoint never reaches production.
		"MILO_ENCRYPTION_KEY": strings.Repeat("2", 64), "MILO_DYNAMODB_ENDPOINT": "http://127.0.0.1:1",
		"AWS_CONFIG_FILE": os.DevNull, "AWS_SHARED_CREDENTIALS_FILE": os.DevNull,
	}
	read := &secrets{value: " " + key + "\n"}
	settings, err := load(context.Background(), environment(values), read.read)
	if err != nil {
		t.Fatal(err)
	}
	if len(read.reads) != 1 || read.reads[0] != arn {
		t.Fatalf("secret reads = %v", read.reads)
	}
	if !settings.Production || settings.Region != "us-west-2" || settings.Store.Table != "milo-canonical" || settings.Store.EncryptionKey != key {
		t.Fatalf("settings = %+v", settings)
	}
	if client := clientOptions(t, settings); client.Region != "us-west-2" || client.BaseEndpoint != nil {
		t.Fatalf("client region %q, endpoint %v", client.Region, client.BaseEndpoint)
	}
	if settings.AWS.Region != "us-west-2" {
		t.Fatalf("AWS region = %q", settings.AWS.Region)
	}
}

func TestAFailedSecretReadLeavesNoSettings(t *testing.T) {
	values := map[string]string{
		"MILO_ENVIRONMENT": "production", "MILO_TABLE": "milo-canonical", "MILO_DATA_SECRET_ARN": "arn:secret",
		"AWS_CONFIG_FILE": os.DevNull, "AWS_SHARED_CREDENTIALS_FILE": os.DevNull,
	}
	settings, err := load(context.Background(), environment(values), func(context.Context, aws.Config, string) (string, error) {
		return "", errAWSCall
	})
	if !errors.Is(err, errAWSCall) || settings != nil {
		t.Fatalf("settings %+v, error %v", settings, err)
	}
}

func clientOptions(t *testing.T, settings *Settings) dynamodb.Options {
	t.Helper()
	client, ok := settings.Store.Client.(*dynamodb.Client)
	if !ok {
		t.Fatalf("client = %T", settings.Store.Client)
	}
	return client.Options()
}

func TestDevelopmentReadsTheLocalDataKeyAndTable(t *testing.T) {
	directory := t.TempDir()
	if err := os.WriteFile(filepath.Join(directory, "data-key"), []byte(" "+key+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	other := strings.Repeat("3", 64)
	cases := map[string]struct {
		values map[string]string
		key    string
		table  string
		at     string
	}{
		"the data directory's file": {values: map[string]string{"MILO_DATA_DIR": directory}, key: key, table: LocalTable, at: LocalEndpoint},
		"the file the variable names": {values: map[string]string{
			"MILO_DATA_DIR": t.TempDir(), "MILO_ENCRYPTION_KEY_FILE": write(t, "key", other+"\n"),
		}, key: other, table: LocalTable, at: LocalEndpoint},
		"the variable over its file": {values: map[string]string{
			"MILO_ENVIRONMENT": "development", "MILO_DATA_DIR": directory, "MILO_ENCRYPTION_KEY": " " + other + " ",
			"MILO_TABLE": "other", "MILO_DYNAMODB_ENDPOINT": "http://127.0.0.1:1",
		}, key: other, table: "other", at: "http://127.0.0.1:1"},
	}
	for name, c := range cases {
		t.Run(name, func(t *testing.T) {
			read := &secrets{}
			settings, err := load(context.Background(), environment(c.values), read.read)
			if err != nil {
				t.Fatal(err)
			}
			if settings.Production || settings.Store.Table != c.table || settings.Store.EncryptionKey != c.key || len(read.reads) != 0 {
				t.Fatalf("settings = %+v, reads %v", settings, read.reads)
			}
			// The local DynamoDB takes any credentials; none of the developer's are read for it.
			client := clientOptions(t, settings)
			credentials, err := client.Credentials.Retrieve(context.Background())
			if err != nil || client.BaseEndpoint == nil || *client.BaseEndpoint != c.at || credentials.AccessKeyID != "local" {
				t.Fatalf("endpoint %v, credentials %+v, %v", client.BaseEndpoint, credentials.AccessKeyID, err)
			}
			if settings.Region != "us-east-1" {
				t.Fatalf("region = %q", settings.Region)
			}
		})
	}
}

func TestARelativeDataDirectoryIsUnderTheRepository(t *testing.T) {
	settings, err := load(context.Background(), environment(map[string]string{"MILO_ENCRYPTION_KEY": key}),
		(&secrets{}).read)
	if err != nil {
		t.Fatal(err)
	}
	if settings.DataDirectory != filepath.Join(RepositoryRoot(), ".milo") {
		t.Fatalf("data directory = %q", settings.DataDirectory)
	}
	if _, err := os.Stat(filepath.Join(RepositoryRoot(), "pnpm-workspace.yaml")); err != nil {
		t.Fatalf("repository root %q: %v", RepositoryRoot(), err)
	}
}

func write(t *testing.T, name, content string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), name)
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

// The job artifacts bucket is the development object store locally, with its fixed credentials, and S3 in the
// function's Region with the function's configuration in production.
func TestArtifactsAreReachedWhereTheEnvironmentSays(t *testing.T) {
	local, err := load(context.Background(), environment(map[string]string{"MILO_ENCRYPTION_KEY": key}), (&secrets{}).read)
	if err != nil {
		t.Fatal(err)
	}
	if a := local.Artifacts; a.Bucket != "milo-local" || a.Options.Endpoint != "http://127.0.0.1:9006" ||
		a.Options.GrantEndpoint != "http://objects:9000" || !a.Options.PathStyle || a.AWS.Region != "us-east-1" {
		t.Fatalf("local artifacts = %+v", a)
	}
	credentials, err := local.Artifacts.AWS.Credentials.Retrieve(context.Background())
	if err != nil || credentials.AccessKeyID != "milo-local" || credentials.SecretAccessKey != "milo-local-secret" {
		t.Fatalf("local credentials = %+v, %v", credentials, err)
	}
	named, err := load(context.Background(), environment(map[string]string{
		"MILO_ENCRYPTION_KEY": key, "MILO_ARTIFACT_BUCKET": "milo-other", "MILO_OBJECT_ENDPOINT": "http://127.0.0.1:1",
		"MILO_RUNTIME_OBJECT_ENDPOINT": "http://objects:2", "MILO_OBJECT_ACCESS_KEY": "a", "MILO_OBJECT_SECRET_KEY": "b",
	}), (&secrets{}).read)
	if err != nil {
		t.Fatal(err)
	}
	credentials, _ = named.Artifacts.AWS.Credentials.Retrieve(context.Background())
	if a := named.Artifacts; a.Bucket != "milo-other" || a.Options.Endpoint != "http://127.0.0.1:1" ||
		a.Options.GrantEndpoint != "http://objects:2" || credentials.AccessKeyID != "a" || credentials.SecretAccessKey != "b" {
		t.Fatalf("named artifacts = %+v", a)
	}
	production, err := load(context.Background(), environment(map[string]string{
		"MILO_ENVIRONMENT": "production", "MILO_TABLE": "milo-canonical", "MILO_AWS_REGION": "us-west-2", "MILO_DATA_SECRET_ARN": "arn:secret",
		"MILO_ARTIFACT_BUCKET": "milo-artifacts", "MILO_OBJECT_ENDPOINT": "http://127.0.0.1:9006",
		"AWS_CONFIG_FILE": os.DevNull, "AWS_SHARED_CREDENTIALS_FILE": os.DevNull,
	}), (&secrets{value: key}).read)
	if err != nil {
		t.Fatal(err)
	}
	if a := production.Artifacts; a.Bucket != "milo-artifacts" || a.Options.Endpoint != "" || a.Options.GrantEndpoint != "" || a.Options.PathStyle || a.AWS.Region != "us-west-2" {
		t.Fatalf("production artifacts = %+v", a)
	}
}

func TestTheLocalSetupMakesTheTableAndTheBucketAndRefusesProduction(t *testing.T) {
	t.Parallel()
	named := storetest.Named(t)
	settings, err := load(t.Context(), environment(map[string]string{
		"MILO_ENCRYPTION_KEY": key, "MILO_TABLE": named.Name, "MILO_DYNAMODB_ENDPOINT": storetest.Endpoint(t),
		// No object store: the table is made before the bucket is reached.
		"MILO_OBJECT_ENDPOINT": "http://127.0.0.1:1",
	}), (&secrets{}).read)
	if err != nil {
		t.Fatal(err)
	}
	stopped, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	if err := InitializeLocal(stopped, settings); err == nil {
		t.Fatal("the missing object store was not reported")
	}
	if len(named.Items()) != 0 {
		t.Fatal("the setup wrote records")
	}
	settings.Production = true
	if err := InitializeLocal(t.Context(), settings); err == nil {
		t.Fatal("the setup ran against production")
	}
}
