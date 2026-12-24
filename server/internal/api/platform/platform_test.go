package platform

import (
	"bytes"
	"context"
	"encoding/base64"
	"errors"
	"io"
	"os"
	"regexp"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fixture is what the TypeScript helpers answered for the same inputs (the recorded TypeScript behavior,
// testdata/typescript-platform.json), read with JavaScript's JSON rules so lone surrogates survive.
func fixture(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-platform.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func items(t *testing.T, object *jsjson.Object, key string) []any {
	t.Helper()
	value, _ := object.Get(key)
	list, ok := value.([]any)
	if !ok || len(list) == 0 {
		t.Fatalf("fixture has no list %q", key)
	}
	return list
}

func TestHashesMatchTheTypeScriptDigests(t *testing.T) {
	for _, item := range items(t, fixture(t), "hashes") {
		c := item.(*jsjson.Object)
		var value any
		if text, ok := c.String("text"); ok {
			value = text
		} else {
			encoded, _ := c.String("json")
			parsed, err := jsjson.Parse(encoded)
			if err != nil {
				t.Fatal(err)
			}
			value = parsed
		}
		want, _ := c.String("digest")
		if got := Hash(value); got != want {
			t.Errorf("Hash(%q) = %s, want %s", jsjson.MustStringify(value), got, want)
		}
	}
}

// redactor redacts the fixture's secrets as the TypeScript generator's project does.
type redactor struct {
	secrets []string
	err     error
	calls   int
}

func (r *redactor) Redactor(context.Context, string) (func(string) string, error) {
	r.calls++
	if r.err != nil {
		return nil, r.err
	}
	return func(text string) string {
		for _, secret := range r.secrets {
			text = strings.ReplaceAll(text, secret, "[REDACTED]")
		}
		return text
	}, nil
}

func TestPersonTextChecksMatchTheTypeScriptHelpers(t *testing.T) {
	data := fixture(t)
	var secrets []string
	for _, secret := range items(t, data, "secrets") {
		secrets = append(secrets, secret.(string))
	}
	prose := map[string]bool{}
	for _, key := range items(t, data, "prose") {
		prose[key.(string)] = true
	}
	store := &redactor{secrets: secrets}
	for _, item := range items(t, data, "person") {
		c := item.(*jsjson.Object)
		value, _ := c.Get("value")
		described := string(jsjson.MustStringify(value))
		assert, _ := c.String("assert")
		err := AssertNoProjectSecret(context.Background(), store, "project", value)
		switch {
		case assert == "ok" && err != nil:
			t.Errorf("AssertNoProjectSecret(%s) = %v", described, err)
		case assert != "ok" && domain.Safe(err).Code != domain.Code(assert):
			t.Errorf("AssertNoProjectSecret(%s) = %v, want %s", described, err, assert)
		}
		want, _ := c.Object("redacted")
		redacted, err := RedactProse(context.Background(), store, "project", value, prose)
		if code, refused := want.String("error"); refused {
			if domain.Safe(err).Code != domain.Code(code) || redacted != nil {
				t.Errorf("RedactProse(%s) = %v, %v; want %s", described, redacted, err, code)
			}
			continue
		}
		encoded, _ := want.String("json")
		if err != nil || string(jsjson.MustStringify(redacted)) != encoded {
			t.Errorf("RedactProse(%s) = %s, %v; want %s", described, jsjson.MustStringify(redacted), err, encoded)
		}
	}
}

func TestRedactingLeavesTheSentValueUnchanged(t *testing.T) {
	store := &redactor{secrets: []string{"sk-live-123"}}
	sent := jsjson.Obj("body", "one sk-live-123", "tags", []string{"t"})
	redacted, err := RedactProse(context.Background(), store, "project", sent, map[string]bool{"body": true})
	if err != nil {
		t.Fatal(err)
	}
	if body, _ := sent.String("body"); body != "one sk-live-123" {
		t.Fatalf("the sent value changed: %s", body)
	}
	if string(jsjson.MustStringify(redacted)) != `{"body":"one [REDACTED]","tags":["t"]}` {
		t.Fatalf("redacted = %s", jsjson.MustStringify(redacted))
	}
	if _, err := RedactProse(context.Background(), store, "project", []string{"sk-live-123"}, map[string]bool{}); domain.Safe(err).Code != domain.InvalidInput {
		t.Fatalf("a secret in a string list was not refused: %v", err)
	}
}

func TestAFailedRedactorReadFailsTheCheck(t *testing.T) {
	failing := errors.New("store unavailable")
	store := &redactor{err: failing}
	if err := AssertNoProjectSecret(context.Background(), store, "project", "text"); !errors.Is(err, failing) {
		t.Fatalf("err = %v", err)
	}
	if _, err := RedactProse(context.Background(), store, "project", "text", nil); !errors.Is(err, failing) {
		t.Fatalf("err = %v", err)
	}
}

var uuid = regexp.MustCompile(`^[a-f0-9]{8}(-[a-f0-9]{4})-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$`)
var token = regexp.MustCompile(`^[A-Za-z0-9_-]{43}$`)

// replaceKernel makes the kernel source answer with read, recording each close.
func replaceKernel(t *testing.T, read func(p []byte) (int, error)) *int {
	t.Helper()
	closes := 0
	previous, previousRead := kernelEntropy, readKernel
	kernelEntropy = func() (io.ReadCloser, error) { return source{read: read, closes: &closes}, nil }
	readKernel = true
	t.Cleanup(func() { kernelEntropy, readKernel = previous, previousRead })
	return &closes
}

type source struct {
	read   func(p []byte) (int, error)
	closes *int
}

func (s source) Read(p []byte) (int, error) { return s.read(p) }
func (s source) Close() error               { *s.closes++; return nil }

func TestTaskIdentitiesAndOpaqueTokensStayDistinct(t *testing.T) {
	ids, tokens := map[string]bool{}, map[string]bool{}
	for i := 0; i < 32; i++ {
		id, err := RandomUUID()
		if err != nil || !uuid.MatchString(id) {
			t.Fatalf("RandomUUID = %q, %v", id, err)
		}
		ids[id] = true
		raw, err := RandomBytes(32)
		if err != nil {
			t.Fatal(err)
		}
		encoded := base64.RawURLEncoding.EncodeToString(raw)
		if !token.MatchString(encoded) {
			t.Fatalf("token = %q", encoded)
		}
		tokens[encoded] = true
	}
	if len(ids) != 32 || len(tokens) != 32 {
		t.Fatalf("distinct ids = %d, tokens = %d", len(ids), len(tokens))
	}
}

func TestEachCallReadsTheKernelSourceAnew(t *testing.T) {
	if _, err := os.Stat("/dev/urandom"); err != nil {
		t.Skip("no kernel entropy source")
	}
	opened := 0
	previous, previousRead := kernelEntropy, readKernel
	kernelEntropy = func() (io.ReadCloser, error) { opened++; return os.Open("/dev/urandom") }
	readKernel = true
	t.Cleanup(func() { kernelEntropy, readKernel = previous, previousRead })
	first, _ := RandomBytes(32)
	second, _ := RandomBytes(32)
	if opened != 2 || bytes.Equal(first, second) {
		t.Fatalf("opened = %d, equal = %v", opened, bytes.Equal(first, second))
	}
}

func TestUnavailableKernelEntropyFailsWithoutFallingBack(t *testing.T) {
	closes := replaceKernel(t, func([]byte) (int, error) { return 0, nil })
	if _, err := RandomUUID(); !errors.Is(err, ErrNoKernelEntropy) {
		t.Fatalf("err = %v", err)
	}
	if *closes != 1 {
		t.Fatalf("closes = %d, want 1", *closes)
	}
	closes = replaceKernel(t, func([]byte) (int, error) { return 0, io.EOF })
	if _, err := RandomBytes(8); !errors.Is(err, ErrNoKernelEntropy) || *closes != 1 {
		t.Fatalf("err = %v, closes = %d", err, *closes)
	}
}

func TestAShortKernelReadIsFilledBeforeAnswering(t *testing.T) {
	reads := 0
	replaceKernel(t, func(p []byte) (int, error) {
		reads++
		n := len(p)
		if reads == 1 {
			n = 1
		}
		for i := 0; i < n; i++ {
			p[i] = byte(reads)
		}
		return n, nil
	})
	value, err := RandomBytes(32)
	if err != nil || len(value) != 32 || reads != 2 || value[0] != 1 || value[31] != 2 {
		t.Fatalf("value = %v, %v, reads = %d", value, err, reads)
	}
}

func TestEntropySizesAreBounded(t *testing.T) {
	for _, size := range []int{0, -1, 65_537} {
		if _, err := RandomBytes(size); !errors.Is(err, ErrEntropySize) {
			t.Errorf("RandomBytes(%d) = %v", size, err)
		}
	}
	if value, err := RandomBytes(65_536); err != nil || len(value) != 65_536 {
		t.Fatalf("RandomBytes(65536) = %d, %v", len(value), err)
	}
}
