package store

import (
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

const testKey = "1111111111111111111111111111111111111111111111111111111111111111"

// typescriptCodec holds outputs of the TypeScript SecretCodec under testKey (testdata/typescript-codec.json):
// fingerprints, one redaction and one sealed credential.
type typescriptCodec struct {
	Fingerprints    [][3]string  `json:"fingerprints"`
	RedactionInput  string       `json:"redactionInput"`
	RedactionOutput string       `json:"redactionOutput"`
	Credentials     []Credential `json:"credentials"`
	Sealed          struct {
		ProjectID  string     `json:"projectId"`
		ID         string     `json:"id"`
		Credential Credential `json:"credential"`
		Sealed     string     `json:"sealed"`
	} `json:"sealed"`
	LenientFingerprint string `json:"lenientFingerprint"`
}

func loadTypescriptCodec(t *testing.T) typescriptCodec {
	t.Helper()
	data, err := os.ReadFile("testdata/typescript-codec.json")
	if err != nil {
		t.Fatal(err)
	}
	var vectors typescriptCodec
	if err := json.Unmarshal(data, &vectors); err != nil {
		t.Fatal(err)
	}
	return vectors
}

func mustCodec(t *testing.T, key string) *codec {
	t.Helper()
	c, err := newCodec(key)
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func wantCode(t *testing.T, err error, code domain.Code) {
	t.Helper()
	var public *domain.Error
	if !errors.As(err, &public) || public.Code != code {
		t.Fatalf("error = %v, want %s", err, code)
	}
}

func TestFingerprintsMatchTypeScript(t *testing.T) {
	t.Parallel()
	vectors := loadTypescriptCodec(t)
	c := mustCodec(t, testKey)
	for _, vector := range vectors.Fingerprints {
		if got := c.fingerprint(vector[0], vector[1]); got != vector[2] {
			t.Errorf("fingerprint(%q, %q) = %s, want %s", vector[0], vector[1], got, vector[2])
		}
	}
	// Node reads a hex key up to its first non-hex pair, so the same 32 bytes are the same key.
	if got := mustCodec(t, testKey+"zz").fingerprint("event", "delivery-1"); got != vectors.LenientFingerprint {
		t.Errorf("lenient key fingerprint = %s, want %s", got, vectors.LenientFingerprint)
	}
}

func TestRedactionMatchesTypeScript(t *testing.T) {
	t.Parallel()
	vectors := loadTypescriptCodec(t)
	c := mustCodec(t, testKey)
	for _, value := range []string{"registered-sensitive", "short", "재료-비밀-값-여덟"} {
		c.register(value)
	}
	if got := c.redactor(vectors.Credentials)(vectors.RedactionInput); got != vectors.RedactionOutput {
		t.Errorf("redaction =\n%s\nwant\n%s", got, vectors.RedactionOutput)
	}
}

func TestOpensACredentialSealedByTypeScript(t *testing.T) {
	t.Parallel()
	vectors := loadTypescriptCodec(t)
	c := mustCodec(t, testKey)
	got, err := c.open(vectors.Sealed.ProjectID, vectors.Sealed.ID, vectors.Sealed.Sealed)
	if err != nil {
		t.Fatal(err)
	}
	want, _ := json.Marshal(vectors.Sealed.Credential)
	if gotJSON, _ := json.Marshal(got); string(gotJSON) != string(want) {
		t.Errorf("opened %s, want %s", gotJSON, want)
	}
	// The ciphertext stays bound to its project and record.
	_, err = c.open("another-project", vectors.Sealed.ID, vectors.Sealed.Sealed)
	wantCode(t, err, domain.NotReady)
	_, err = c.open(vectors.Sealed.ProjectID, "another-credential", vectors.Sealed.Sealed)
	wantCode(t, err, domain.NotReady)
	_, err = mustCodec(t, strings.Repeat("22", 32)).open(vectors.Sealed.ProjectID, vectors.Sealed.ID, vectors.Sealed.Sealed)
	wantCode(t, err, domain.NotReady)
}

func TestSealsInTheTypeScriptFormat(t *testing.T) {
	t.Parallel()
	c := mustCodec(t, testKey)
	username := "user"
	sealed, err := c.seal("project", "credential", Credential{Token: "go-sealed-token", Username: &username})
	if err != nil {
		t.Fatal(err)
	}
	parts := strings.Split(sealed, ".")
	if len(parts) != 3 || len(js.DecodeBase64(parts[0])) != 12 || len(js.DecodeBase64(parts[1])) != 16 {
		t.Fatalf("sealed %q is not base64(iv12).base64(tag16).base64(ciphertext)", sealed)
	}
	if strings.Contains(sealed, "go-sealed-token") {
		t.Fatal("the sealed form holds the token")
	}
	opened, err := c.open("project", "credential", sealed)
	if err != nil || opened.Token != "go-sealed-token" || opened.Username == nil || *opened.Username != "user" ||
		opened.WebhookSecret != nil {
		t.Fatalf("opened %+v, %v", opened, err)
	}
	again, _ := c.seal("project", "credential", Credential{Token: "go-sealed-token"})
	if again == sealed {
		t.Fatal("two seals share an IV")
	}
	for _, broken := range []string{"", "a.b", parts[0] + "." + parts[1], parts[0] + ".AAAA." + parts[2]} {
		_, err := c.open("project", "credential", broken)
		wantCode(t, err, domain.NotReady)
	}
}

func TestRefusesAKeyThatIsNotThirtyTwoBytes(t *testing.T) {
	t.Parallel()
	for _, key := range []string{"", "11", strings.Repeat("11", 31), strings.Repeat("1g", 32)} {
		_, err := newCodec(key)
		wantCode(t, err, domain.NotReady)
	}
}

// A value is also redacted as encodeURIComponent writes it; one with a lone surrogate, which JavaScript refuses
// to encode, as a URL carries it: with U+FFFD in its place.
func TestEncodesURIComponentsAsJavaScript(t *testing.T) {
	t.Parallel()
	for value, want := range map[string]string{
		"A-z_0.9!~*'()":   "A-z_0.9!~*'()",
		"a b/c?d&e=f#g+h": "a%20b%2Fc%3Fd%26e%3Df%23g%2Bh",
		"é😀":              "%C3%A9%F0%9F%98%80",
		"a\xed\xa0\x80b":  "a%EF%BF%BDb",
	} {
		if got := uriComponent(value); got != want {
			t.Errorf("uriComponent(%q) = %q, want %q", value, got, want)
		}
	}
}

func TestRegistersOnlyValuesOfEightUTF16Units(t *testing.T) {
	t.Parallel()
	c := mustCodec(t, testKey)
	c.register("seven77")
	c.register("😀😀😀😀") // four astral characters are eight UTF-16 units
	redact := c.redactor(nil)
	if got := redact("seven77 😀😀😀😀"); got != "seven77 [redacted]" {
		t.Errorf("redaction = %q", got)
	}
	if got := redact("key " + testKey); got != "key [redacted]" {
		t.Errorf("the data key is not redacted: %q", got)
	}
}
