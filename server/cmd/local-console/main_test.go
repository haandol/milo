package main

import (
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// seen is one request the API was sent.
type seen struct {
	method, uri, host, cookie, origin, body string
}

// console serves a built screen of two files over an API that records what it was sent; outside is a file
// beside the built screen that no path may name.
func console(t *testing.T) (served *httptest.Server, sent *[]seen, outside string) {
	t.Helper()
	sent = &[]seen{}
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		*sent = append(*sent, seen{r.Method, r.RequestURI, r.Host, r.Header.Get("Cookie"), r.Header.Get("Origin"), string(body)})
		w.Header().Set("Set-Cookie", "milo_session=s; Path=/; HttpOnly")
		_, _ = io.WriteString(w, `{"ready":true}`)
	}))
	t.Cleanup(api.Close)
	root := t.TempDir()
	web := filepath.Join(root, "web")
	outside = filepath.Join(root, "outside.txt")
	for name, text := range map[string]string{
		filepath.Join(web, "index.html"):     "<!doctype html>console",
		filepath.Join(web, "assets", "a.js"): "export const a = 1",
		outside:                              "outside the console",
	} {
		if err := os.MkdirAll(filepath.Dir(name), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(name, []byte(text), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	s, err := parse([]string{"serve", "--web", web, "--api", api.URL})
	if err != nil {
		t.Fatal(err)
	}
	served = httptest.NewServer(handler(s, slog.New(slog.DiscardHandler)))
	t.Cleanup(served.Close)
	return served, sent, outside
}

func get(t *testing.T, client *http.Client, target string) (int, string) {
	t.Helper()
	response, err := client.Get(target)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	body, _ := io.ReadAll(response.Body)
	return response.StatusCode, string(body)
}

// The API's paths reach the API with their path, query, body and the browser's Host, Cookie and Origin, and
// its answer comes back with its cookies; /health reaches it too.
func TestTheAPIsPathsReachTheAPIAsTheBrowserSentThem(t *testing.T) {
	t.Parallel()
	served, sent, _ := console(t)
	request, err := http.NewRequest(http.MethodPost, served.URL+"/api/session?next=%2Fprojects", strings.NewReader(`{"token":"t"}`))
	if err != nil {
		t.Fatal(err)
	}
	request.Host = "127.0.0.1:4311"
	request.Header.Set("Cookie", "milo_session=a; other=b")
	request.Header.Set("Origin", "http://127.0.0.1:4311")
	response, err := served.Client().Do(request)
	if err != nil {
		t.Fatal(err)
	}
	_ = response.Body.Close()
	if response.StatusCode != http.StatusOK || response.Header.Get("Set-Cookie") != "milo_session=s; Path=/; HttpOnly" {
		t.Fatalf("answer %d with cookie %q", response.StatusCode, response.Header.Get("Set-Cookie"))
	}
	if status, body := get(t, served.Client(), served.URL+"/health"); status != http.StatusOK || body != `{"ready":true}` {
		t.Fatalf("health %d %q", status, body)
	}
	if status, _ := get(t, served.Client(), served.URL+"/api"); status != http.StatusOK {
		t.Fatalf("api %d", status)
	}
	want := []seen{
		{http.MethodPost, "/api/session?next=%2Fprojects", "127.0.0.1:4311", "milo_session=a; other=b", "http://127.0.0.1:4311", `{"token":"t"}`},
		{http.MethodGet, "/health", strings.TrimPrefix(served.URL, "http://"), "", "", ""},
		{http.MethodGet, "/api", strings.TrimPrefix(served.URL, "http://"), "", "", ""},
	}
	if len(*sent) != len(want) {
		t.Fatalf("the API was sent %+v", *sent)
	}
	for i := range want {
		if (*sent)[i] != want[i] {
			t.Errorf("request %d: %+v, want %+v", i, (*sent)[i], want[i])
		}
	}
}

// Every other path is the built screen's file it names, or its index for a path the screen routes itself; no path
// names a file outside the built screen, and none reaches the API.
func TestTheConsoleIsServedFromItsBuiltFilesOnly(t *testing.T) {
	t.Parallel()
	served, sent, outside := console(t)
	for path, want := range map[string]string{
		"/assets/a.js": "export const a = 1",
		"/projects/1":  "<!doctype html>console",
		"/":            "<!doctype html>console",
		"/assets":      "<!doctype html>console",
		"/apis":        "<!doctype html>console",
		"/healthz":     "<!doctype html>console",
	} {
		if status, body := get(t, served.Client(), served.URL+path); status != http.StatusOK || body != want {
			t.Errorf("%s: %d %q, want %q", path, status, body, want)
		}
	}
	// Paths that climb out of the built console, escaped or raw as no client would clean them, serve no file
	// outside it.
	if status, body := get(t, served.Client(), served.URL+"/..%2f"+filepath.Base(outside)); strings.Contains(body, "outside the console") {
		t.Fatalf("an escaped climbing path served %d %q", status, body)
	}
	request := httptest.NewRequest(http.MethodGet, "/x", nil)
	request.URL = &url.URL{Path: "/../" + filepath.Base(outside)}
	recorder := httptest.NewRecorder()
	served.Config.Handler.ServeHTTP(recorder, request)
	if strings.Contains(recorder.Body.String(), "outside the console") {
		t.Fatalf("a climbing path served %q", recorder.Body.String())
	}
	if len(*sent) != 0 {
		t.Fatalf("the API was sent %+v", *sent)
	}
}

// Without a screen its paths are not found while the API answers, and a screen put there later is served as it is.
func TestWithoutAScreenOnlyTheAPIAnswers(t *testing.T) {
	t.Parallel()
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { _, _ = io.WriteString(w, `{"ready":true}`) }))
	t.Cleanup(api.Close)
	web := t.TempDir()
	s, err := parse([]string{"serve", "--web", web, "--api", api.URL})
	if err != nil {
		t.Fatal(err)
	}
	served := httptest.NewServer(handler(s, slog.New(slog.DiscardHandler)))
	t.Cleanup(served.Close)
	for _, path := range []string{"/", "/projects/1"} {
		if status, _ := get(t, served.Client(), served.URL+path); status != http.StatusNotFound {
			t.Errorf("%s: %d without a screen", path, status)
		}
	}
	if status, body := get(t, served.Client(), served.URL+"/api/session"); status != http.StatusOK || body != `{"ready":true}` {
		t.Errorf("the API answered %d %q", status, body)
	}
	const page = "<!doctype html>mine"
	if err := os.WriteFile(filepath.Join(web, "index.html"), []byte(page), 0o644); err != nil {
		t.Fatal(err)
	}
	if status, body := get(t, served.Client(), served.URL+"/"); status != http.StatusOK || body != page {
		t.Errorf("the screen: %d %q", status, body)
	}
}

// The screen's server takes only an API on loopback, by a plain http origin, and needs the screen's directory.
func TestServeRefusesAnAPIOffLoopback(t *testing.T) {
	t.Parallel()
	for _, api := range []string{"http://127.0.0.1:4310", "http://localhost:4310/", "http://[::1]:4310", "http://127.0.0.2:4310"} {
		if _, err := parse([]string{"serve", "--web", "/web", "--api", api}); err != nil {
			t.Errorf("%s: %v", api, err)
		}
	}
	for _, api := range []string{"http://api:4310", "http://10.0.0.5:4310", "http://0.0.0.0:4310", "https://127.0.0.1:4310",
		"http://user:pass@127.0.0.1:4310", "http://127.0.0.1:4310/api", "http://127.0.0.1:4310?x=1", "127.0.0.1:4310"} {
		if _, err := parse([]string{"serve", "--web", "/web", "--api", api}); err == nil {
			t.Errorf("%s was accepted", api)
		}
	}
	for _, args := range [][]string{nil, {"probe"}, {"serve"}, {"serve", "--web", "/web", "extra"}, {"serve", "--web", "/web", "--listen", "4311"}} {
		if _, err := parse(args); err == nil {
			t.Errorf("%v was accepted", args)
		}
	}
}
