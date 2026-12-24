package httpapp

import (
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The readers keep what the Node.js packages under the TypeScript application answer (cookie 1.1.1,
// fast-querystring 1.1.2, WHATWG URL, URLSearchParams); the expected values were taken from them.

func TestCookiesAsTheCookiePackageReadsThem(t *testing.T) {
	cases := map[string]map[string]string{
		"a=1; b=2":           {"a": "1", "b": "2"},
		" a = 1 ;b=%zz; a=3": {"a": "1", "b": "%zz"},
		"novalue; c=3":       {"c": "3"},
		"x":                  {},
		"=v; d=%E2%82%AC":    {"": "v", "d": "€"},
		`e="q"; f=a=b`:       {"e": `"q"`, "f": "a=b"},
	}
	for header, want := range cases {
		if got := parseCookies(header); !reflect.DeepEqual(got, want) {
			t.Errorf("%q: %v, want %v", header, got, want)
		}
	}
}

func TestQueryAsFastQuerystringReadsIt(t *testing.T) {
	cases := map[string]map[string][]string{
		"a=1&a=2&b":           {"a": {"1", "2"}, "b": {""}},
		"c=%zz&d=a+b&e%20f=g": {"c": {"%zz"}, "d": {"a b"}, "e f": {"g"}},
		"=x&&h=1=2":           {"": {"x"}, "h": {"1=2"}},
		"k=%E2%82%AC&k":       {"k": {"€", ""}},
	}
	for query, want := range cases {
		if got := parseQuery(query); !reflect.DeepEqual(got, want) {
			t.Errorf("%q: %v, want %v", query, got, want)
		}
	}
}

func TestTargetsAsTheInjectionParsesThem(t *testing.T) {
	cases := map[string]string{
		"/a^b|c{d}e`f\"g<h>i j~k": "/a%5Eb|c%7Bd%7De%60f%22g%3Ch%3Ei%20j~k",
		"/api/./x/../session":     "/api/session",
		"/api/%2e%2E/session":     "/session",
		"/a\\b":                   "/a/b",
		"/\\evil/x":               "/x",
		"//x/y":                   "//x/y",
		"/é/%zz":                  "/%C3%A9/%zz",
		"/a%2fb":                  "/a%2fb",
		"/a/.%2e/b":               "/b",
		"/a/%2e/b":                "/a/b",
		"/a\x7fb":                 "/a%7Fb",
		"/a/..":                   "/",
		"/a/.":                    "/a/",
		"/..":                     "/",
		"/q?x=1&y=<'>":            "/q?x=1&y=%3C%27%3E",
	}
	for target, want := range cases {
		if got := InjectTarget(target); got != want {
			t.Errorf("%q: %q, want %q", target, got, want)
		}
	}
}

func TestEncodersAsJavaScript(t *testing.T) {
	if got := FormEncode([][2]string{{"a", "~*-._ !é\xed\xa0\x80"}}); got != "a=%7E*-._+%21%C3%A9%EF%BF%BD" {
		t.Fatal(got)
	}
	if got := EncodeURIComponent("a b~!*'()é;/"); got != "a%20b~!*'()%C3%A9%3B%2F" {
		t.Fatal(got)
	}
	for in, want := range map[string]string{"/api/%73ession": "/api/session", "/a%2Fb%25c": "/a%2Fb%c", "/%E2%82%AC": "/€"} {
		if got, err := decodeURI(in); err != nil || got != want {
			t.Errorf("decodeURI(%q) = %q, %v", in, got, err)
		}
	}
	if got, _ := routePath("/a%2Fb%25c%41"); got != "/a%2Fb%25cA" {
		t.Fatal(got)
	}
	for _, bad := range []string{"/%zz", "/%E2%82", "/%ED%A0%80", "/%C0%80", "/%"} {
		if _, err := decodeURI(bad); err == nil {
			t.Errorf("decodeURI(%q) accepted a malformed escape", bad)
		}
	}
}

func TestCookieSerialization(t *testing.T) {
	age := int64(600)
	w := &Response{}
	w.SetCookie("a", "x y", CookieOptions{HTTPOnly: true, Secure: true, MaxAge: &age, Path: "/p"})
	w.SetCookie("b", "1", CookieOptions{SameSite: "strict"})
	w.SetCookie("a", "replaced", CookieOptions{Path: "/p"})
	w.ClearCookie("c", CookieOptions{})
	var got []string
	for _, c := range w.cookies {
		got = append(got, c.serialize())
	}
	want := []string{"a=replaced; Path=/p; SameSite=Lax", "b=1; SameSite=Strict",
		"c=; Max-Age=0; Path=/; Expires=" + time.Unix(0, 0).UTC().Format("Mon, 02 Jan 2006 15:04:05 GMT") + "; SameSite=Lax"}
	if !reflect.DeepEqual(got, want) {
		t.Fatal(got)
	}
}

func TestMediaTypes(t *testing.T) {
	for header, want := range map[string]string{
		"application/json":                  "application/json",
		" Application/JSON ; charset=utf-8": "application/json",
		"text/plain":                        "text/plain",
		"application/json x":                "",
		"json":                              "",
		"":                                  "",
		"undefined":                         "",
	} {
		if got := mediaType(header); got != want {
			t.Errorf("%q: %q, want %q", header, got, want)
		}
	}
}

// The local server answers its own routes as the application does and sends every other request to the
// TypeScript API, as the gateway sends every path not moved to Go.
func TestLocalHandler(t *testing.T) {
	fallback := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("x-served-by", "typescript")
		_, _ = w.Write([]byte(r.Method + " " + r.URL.RequestURI()))
	}))
	defer fallback.Close()
	target, _ := url.Parse(fallback.URL)
	app := New(Options{WebOrigins: []string{"http://allowed"}})
	app.Handle("POST", "/api/echo", func(r *Request, w *Response) (any, error) {
		value, err := r.JSONBody()
		w.SetCookie("c", "1", CookieOptions{})
		return jsjson.Obj("body", value, "cookie", r.Header["cookie"], "accept", r.Header["accept"]), err
	})
	server := httptest.NewServer(LocalHandler(app, target))
	defer server.Close()
	request, _ := http.NewRequest("POST", server.URL+"/api/echo", strings.NewReader(`{"a":"<b>"}`))
	request.Header.Set("Content-Type", "application/json")
	request.Header.Add("Cookie", "a=1")
	request.Header.Add("Cookie", "b=2")
	request.Header.Add("Accept", "x")
	request.Header.Add("Accept", "y")
	request.Header.Set("Origin", "http://allowed")
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(response.Body)
	if response.StatusCode != 200 || string(body) != `{"body":{"a":"<b>"},"cookie":"a=1; b=2","accept":"x, y"}` ||
		response.Header.Get("Set-Cookie") != "c=1; SameSite=Lax" || response.Header.Get("Content-Security-Policy") != ContentSecurityPolicy {
		t.Fatal(response.StatusCode, string(body), response.Header)
	}
	other, err := http.Get(server.URL + "/api/projects?x=1")
	if err != nil {
		t.Fatal(err)
	}
	body, _ = io.ReadAll(other.Body)
	if other.Header.Get("x-served-by") != "typescript" || string(body) != "GET /api/projects?x=1" {
		t.Fatal(string(body))
	}
}

func decodeURI(s string) (string, error) { return decodeURIWith(s, ";/?:@&=+$,#") }
