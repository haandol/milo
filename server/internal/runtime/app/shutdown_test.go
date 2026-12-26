package app

import (
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"syscall"
	"testing"
	"time"
)

func listen(t *testing.T, service Service) *Server {
	t.Helper()
	server, err := Listen(service, "127.0.0.1:0", HandlerOptions{})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = server.Close() })
	return server
}

func reachable(server *Server) bool {
	client := http.Client{Timeout: time.Second}
	response, err := client.Get("http://" + server.Addr().String() + "/ping")
	if err != nil {
		return false
	}
	response.Body.Close()
	return true
}

func TestClosesTheRuntimeOnceOnASignalThenDropsConnectionsAndStopsListening(t *testing.T) {
	server := listen(t, fakeService{})
	if !reachable(server) {
		t.Fatal("the server does not answer")
	}
	signals := make(chan os.Signal, 2)
	var releases atomic.Int32
	var reachableDuringRelease atomic.Bool
	exits := make(chan int, 1)
	closed := closeOn(signals, server, func() {
		releases.Add(1)
		// The runtime stops its own work while the server still answers.
		reachableDuringRelease.Store(reachable(server))
	}, func(code int) { exits <- code }, time.Minute)
	signals <- syscall.SIGTERM
	signals <- syscall.SIGINT
	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Fatal("the server did not close")
	}
	if releases.Load() != 1 || !reachableDuringRelease.Load() {
		t.Fatalf("releases %d, reachable during release %v", releases.Load(), reachableDuringRelease.Load())
	}
	if reachable(server) {
		t.Fatal("the server still answers")
	}
	select {
	case code := <-exits:
		t.Fatalf("exited with %d", code)
	default:
	}
}

func TestExitsWithAFailureWhenAShutdownHangs(t *testing.T) {
	server := listen(t, fakeService{})
	signals := make(chan os.Signal, 1)
	hang := make(chan struct{})
	t.Cleanup(func() { close(hang) })
	exits := make(chan int, 1)
	closeOn(signals, server, func() { <-hang }, func(code int) { exits <- code }, 50*time.Millisecond)
	signals <- syscall.SIGTERM
	select {
	case code := <-exits:
		if code != 1 {
			t.Fatalf("exit %d", code)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("a hanging shutdown did not exit")
	}
}

func TestReadsTheProductionSettingsFromTheEnvironmentWithoutAFixtureSwitch(t *testing.T) {
	env := func(values map[string]string) Environment {
		return func(key string) (string, bool) {
			value, ok := values[key]
			return value, ok
		}
	}
	settings, err := ReadProductionSettings(env(map[string]string{
		"AWS_DEFAULT_REGION": "ap-northeast-2", "MILO_JOB_S3_ORIGIN": "https://bucket.s3.ap-northeast-2.amazonaws.com",
	}))
	if err != nil {
		t.Fatal(err)
	}
	if settings.Model != "global.openai.gpt-6.1-sol" || settings.Region != "ap-northeast-2" ||
		settings.WorkspaceCache != "" || strings.Join(settings.Worker, " ") != strings.Join(DefaultWorker, " ") {
		t.Fatalf("settings %+v", settings)
	}
	settings, err = ReadProductionSettings(env(map[string]string{
		"MILO_MODEL": "us.openai.gpt-6.2", "AWS_REGION": "us-east-1", "AWS_DEFAULT_REGION": "ap-northeast-2",
		"MILO_JOB_S3_ORIGIN": "https://bucket.s3.us-east-1.amazonaws.com", "MILO_WORKSPACE_CACHE": "/mnt/session",
		"MILO_RUNTIME_WORKER": `["/opt/milo/bin/runtime-worker","--quiet"]`,
	}))
	if err != nil {
		t.Fatal(err)
	}
	if settings.Model != "us.openai.gpt-6.2" || settings.Region != "us-east-1" || settings.WorkspaceCache != "/mnt/session" ||
		strings.Join(settings.Worker, " ") != "/opt/milo/bin/runtime-worker --quiet" {
		t.Fatalf("settings %+v", settings)
	}
	for _, values := range []map[string]string{
		{"MILO_JOB_S3_ORIGIN": "https://bucket.s3.amazonaws.com"},
		{"AWS_REGION": "us-east-1"},
		// A set but empty region does not fall back to the default one.
		{"AWS_REGION": "", "AWS_DEFAULT_REGION": "us-east-1", "MILO_JOB_S3_ORIGIN": "https://bucket.s3.amazonaws.com"},
		{"AWS_REGION": "us-east-1", "MILO_JOB_S3_ORIGIN": "https://bucket.s3.amazonaws.com", "MILO_RUNTIME_WORKER": ""},
		{"AWS_REGION": "us-east-1", "MILO_JOB_S3_ORIGIN": "https://bucket.s3.amazonaws.com", "MILO_RUNTIME_WORKER": "[]"},
		{"AWS_REGION": "us-east-1", "MILO_JOB_S3_ORIGIN": "https://bucket.s3.amazonaws.com", "MILO_RUNTIME_WORKER": `[""]`},
	} {
		if _, err := ReadProductionSettings(env(values)); codeOf(err, "") != "not_ready" {
			t.Fatalf("%v: %v", values, err)
		}
	}
}

func TestReadsTheDevelopmentSettingsOnlyInTheExplicitDevelopmentMode(t *testing.T) {
	tokenFile := filepath.Join(t.TempDir(), "runtime-token")
	if err := os.WriteFile(tokenFile, []byte(strings.Repeat("t", 40)+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	base := map[string]string{
		"MILO_RUNTIME_MODE": "development", "MILO_RUNTIME_CONTROL_TOKEN_FILE": tokenFile,
		"MILO_MODEL_SECRET_FILE": "/run/secrets/model-secret", "MILO_JOB_S3_ORIGIN": "http://objects:9000",
		"MILO_ARTIFACT_BUCKET": "milo-local",
	}
	read := func(change map[string]string, remove ...string) (DevelopmentSettings, error) {
		values := map[string]string{}
		for key, value := range base {
			values[key] = value
		}
		for key, value := range change {
			values[key] = value
		}
		for _, key := range remove {
			delete(values, key)
		}
		return ReadDevelopmentSettings(func(key string) (string, bool) {
			value, ok := values[key]
			return value, ok
		})
	}
	settings, err := read(nil)
	if err != nil {
		t.Fatal(err)
	}
	if settings.BearerToken != strings.Repeat("t", 40) || settings.Model != "" || settings.Region != "" ||
		settings.StateRoot != "/var/lib/milo-runtime" || settings.Bedrock {
		t.Fatalf("settings %+v", settings)
	}
	settings, err = read(map[string]string{"MILO_RUNTIME_CONTROL_TOKEN": strings.Repeat("d", 40),
		"MILO_MODEL_PROVIDER": "bedrock-runtime", "MILO_RUNTIME_STATE_DIR": "/tmp/milo"}, "MILO_MODEL_SECRET_FILE")
	if err != nil {
		t.Fatal(err)
	}
	if settings.BearerToken != strings.Repeat("d", 40) || !settings.Bedrock || settings.StateRoot != "/tmp/milo" {
		t.Fatalf("settings %+v", settings)
	}
	for _, c := range []struct {
		change map[string]string
		remove []string
	}{
		{remove: []string{"MILO_RUNTIME_MODE"}},
		{change: map[string]string{"MILO_RUNTIME_MODE": "production"}},
		{remove: []string{"MILO_RUNTIME_CONTROL_TOKEN_FILE"}},
		{change: map[string]string{"MILO_RUNTIME_CONTROL_TOKEN": ""}},
		{remove: []string{"MILO_MODEL_SECRET_FILE"}},
		{remove: []string{"MILO_JOB_S3_ORIGIN"}},
		{remove: []string{"MILO_ARTIFACT_BUCKET"}},
	} {
		if _, err := read(c.change, c.remove...); codeOf(err, "") != "not_ready" {
			t.Fatalf("%+v: %v", c, err)
		}
	}
	if _, err := read(map[string]string{"MILO_RUNTIME_CONTROL_TOKEN_FILE": filepath.Join(t.TempDir(), "missing")}); err == nil {
		t.Fatal("a missing token file was accepted")
	}
}

func TestStartsTheDevelopmentAssemblyBehindItsBearerToken(t *testing.T) {
	root := t.TempDir()
	revisionFile := filepath.Join(root, "revision")
	if err := os.WriteFile(revisionFile, []byte(revision+"\n"), 0o444); err != nil {
		t.Fatal(err)
	}
	token := strings.Repeat("t", 40)
	server, release, err := StartDevelopment(DevelopmentSettings{
		BearerToken: token, SecretFile: filepath.Join(root, "model-secret.json"), Origin: "http://objects:9000",
		Bucket: "milo-local", StateRoot: root, Worker: []string{"/nonexistent/worker"},
		RevisionFile: revisionFile, Address: "127.0.0.1:0",
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { release(); _ = server.Close() })
	url := "http://" + server.Addr().String()
	probe := map[string]any{"version": 1, "operation": "probe", "expectedRevision": revision}
	if answer := post(t, url, probe, map[string]string{"Content-Type": "application/json", SessionHeader: sessionID}); answer.status != 401 {
		t.Fatalf("unauthenticated: %d", answer.status)
	}
	answer := post(t, url, probe, map[string]string{
		"Content-Type": "application/json", SessionHeader: sessionID, "Authorization": "Bearer " + token,
	})
	expectMatch(t, answer.body, map[string]any{"revision": revision, "model": "", "error": "not_ready"})
	response, err := http.Get(url + "/ping")
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(response.Body)
	response.Body.Close()
	if !strings.Contains(string(body), `"status":"Healthy"`) {
		t.Fatalf("ping %s", body)
	}
	// The configured model's catalog entry is written from the image's catalog before anything is served; an
	// image without its catalog does not start.
	bundled := filepath.Join(root, "bundled.json")
	if err := os.WriteFile(bundled, []byte(`{"models":[{"slug":"fixture-1"}]}`), 0o444); err != nil {
		t.Fatal(err)
	}
	withModel := DevelopmentSettings{
		BearerToken: token, SecretFile: "x", Origin: "http://objects:9000", Bucket: "b", StateRoot: filepath.Join(root, "model"),
		Model: "global.openai.fixture-1", RevisionFile: revisionFile, Address: "127.0.0.1:0", ModelCatalogFile: bundled,
	}
	modelServer, modelRelease, err := StartDevelopment(withModel)
	if err != nil {
		t.Fatal(err)
	}
	modelRelease()
	_ = modelServer.Close()
	catalog, err := os.ReadFile(filepath.Join(root, "model", "codex-model-catalog.json"))
	if err != nil || !strings.Contains(string(catalog), `"slug":"global.openai.fixture-1"`) {
		t.Fatalf("catalog = %s %v", catalog, err)
	}
	withModel.ModelCatalogFile = filepath.Join(root, "missing.json")
	if _, _, err := StartDevelopment(withModel); err == nil {
		t.Fatal("an image without its model catalog was accepted")
	}
	// A token the listener cannot use stops the start.
	if _, _, err := StartDevelopment(DevelopmentSettings{
		BearerToken: "short", SecretFile: "x", Origin: "http://objects:9000", Bucket: "b", StateRoot: root,
		RevisionFile: revisionFile, Address: "127.0.0.1:0",
	}); err == nil {
		t.Fatal("a short token was accepted")
	}
}
