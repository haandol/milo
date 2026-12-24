package httpauth

import (
	"strings"
	"testing"
)

func TestEveryDocumentCompiles(t *testing.T) {
	names := Names()
	if len(names) != 7 {
		t.Fatalf("documents = %v", names)
	}
	for _, name := range names {
		if _, err := set.Compile(directory + name); err != nil {
			t.Errorf("%s does not compile: %v", name, err)
		}
	}
	for _, name := range []string{"../../store/definitions/User", "User", "unknown"} {
		if err := Validate(name, []byte(`{}`)); err == nil {
			t.Errorf("%s was taken for a document of the contract", name)
		}
	}
}

// The token's length counts UTF-16 code units, as the TypeScript route counts it.
func TestSessionRequestCountsTheTokenInUTF16(t *testing.T) {
	for raw, valid := range map[string]bool{
		`{"token":"x"}`: true,
		`{"token":"` + strings.Repeat("a", 8192) + `"}`: true,
		`{"token":"` + strings.Repeat("😀", 4096) + `"}`: true,
		`{"token":"` + strings.Repeat("😀", 4097) + `"}`: false,
		`{"token":"` + strings.Repeat("a", 8193) + `"}`: false,
		`{"token":""}`:               false,
		`{"token":"x","admin":true}`: false,
		`{"token":1}`:                false,
		`["x"]`:                      false,
	} {
		if err := Validate("sessionRequest", []byte(raw)); (err == nil) != valid {
			t.Errorf("%.40s: %v, want valid %v", raw, err, valid)
		}
	}
}

func TestDecodeReadsTheGeneratedType(t *testing.T) {
	var response SessionResponse
	user := `{"user":{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":true,"enabled":true}}`
	if err := Decode("sessionResponse", []byte(user), &response); err != nil || response.User.Name != "U" {
		t.Fatalf("decoded %+v, %v", response, err)
	}
	if err := Decode("sessionResponse", []byte(`{"user":{"id":"u"}}`), &response); err == nil {
		t.Fatal("a partial user decoded")
	}
}
