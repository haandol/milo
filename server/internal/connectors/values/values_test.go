package values

import (
	"errors"
	"math"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The expected values below are what Node.js answers for the same expressions.

func TestProviderURLKeepsOnlyHTTPSLinksWithoutCredentials(t *testing.T) {
	if got, err := ProviderURL("HTTPS://GitHub.com:443/a/../b?x#y"); err != nil || got != "https://github.com/b?x#y" {
		t.Fatalf("normalized %q, %v", got, err)
	}
	for _, value := range []any{"javascript:alert(1)", "http://github.com/x", "https://user:pass@github.com/x", 5.0, nil, "not a url"} {
		var public *domain.Error
		if _, err := ProviderURL(value); !errors.As(err, &public) || public.Code != domain.ProviderUnavailable {
			t.Errorf("%v answered %v", value, err)
		}
	}
}

func TestProviderIdentifier(t *testing.T) {
	for value, want := range map[any]string{101.0: "101", "abc": "abc"} {
		if got, err := ProviderIdentifier(value); err != nil || got != want {
			t.Errorf("%v gave %q, %v", value, got, err)
		}
	}
	for _, value := range []any{0.0, -1.0, 1.5, math.Pow(2, 53), "", nil, true} {
		if _, err := ProviderIdentifier(value); err == nil {
			t.Errorf("%v accepted", value)
		}
	}
}

func TestIsGeneratedPath(t *testing.T) {
	for path, want := range map[string]bool{
		"dist/bundle.js": true, "pkg/build/x.go": true, "app.min.js": true, "package-lock.json": true, "pnpm-lock.yaml": true,
		"src/order.ts": false, "distribution/x": false, "docs/build.md": false,
	} {
		if IsGeneratedPath(path) != want {
			t.Errorf("%s", path)
		}
	}
}

func TestJSNumberConvertsAsJavaScript(t *testing.T) {
	numbers := []struct {
		value any
		want  float64
	}{{"", 0}, {" 12 ", 12}, {"0x1f", 31}, {"1e3", 1000}, {nil, 0}, {[]any{5.0}, 5}, {true, 1}}
	for _, c := range numbers {
		if got := JSNumber(c.value); got != c.want {
			t.Errorf("Number(%v) = %v, want %v", c.value, got, c.want)
		}
	}
	for _, value := range []any{"12px", jsjson.Undefined{}, jsjson.NewObject()} {
		if got := JSNumber(value); !math.IsNaN(got) {
			t.Errorf("Number(%v) = %v, want NaN", value, got)
		}
	}
}

func TestShapeReadsRefuseOtherShapes(t *testing.T) {
	if _, err := Object([]any{}); !errors.Is(err, ErrShape) {
		t.Error("a list read as an object")
	}
	if _, err := Objects([]any{jsjson.NewObject(), 1.0}); !errors.Is(err, ErrShape) {
		t.Error("a list with a number read as objects")
	}
	if _, err := Child(jsjson.Obj("a", []any{}), "a"); !errors.Is(err, ErrShape) {
		t.Error("a list read as a child")
	}
	if child, err := Child(jsjson.Obj("a", "x"), "a"); err != nil || child.Len() != 0 {
		t.Error("a string child is not empty")
	}
	if _, err := Number(math.Inf(1)); !errors.Is(err, ErrShape) {
		t.Error("an infinity read as a number")
	}
}
