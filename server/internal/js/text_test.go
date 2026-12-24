package js

import (
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The expected values below are what Node.js answers for the same expressions.

func TestDecodeBase64AsNodeJS(t *testing.T) {
	for text, want := range map[string]string{"aGVsbG8": "hello", "aGVs bG8=x": "hello", "_-8": "\xff\xef", "aGk=aGk": "hi"} {
		if got := string(DecodeBase64(text)); got != want {
			t.Errorf("%q decoded %q, want %q", text, got, want)
		}
	}
}

func TestSlice16CountsUTF16CodeUnits(t *testing.T) {
	if got := SliceUTF16("a😀b", 0, 3); got != "a😀" {
		t.Fatalf("got %q", got)
	}
	if got := jsjson.Length(SliceUTF16("a😀b", 0, 2)); got != 2 {
		t.Fatalf("length %d", got)
	}
}

// testdata/tolowercase.json holds what Node.js 26 (Unicode 17) answers for String#toLowerCase: map, each code
// point whose lowercase differs from it (hex code point to its lowercase's hex code points), and contexts,
// strings around a capital sigma, a dotted capital I, case-ignorable and cased characters and lone surrogates
// with their lowercase.
func TestToLowerCaseAsNodeJS(t *testing.T) {
	data, err := os.ReadFile("testdata/tolowercase.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(data)
	if err != nil {
		t.Fatal(err)
	}
	table := value.(*jsjson.Object)
	mapped, _ := table.Object("map")
	for r := rune(0); r <= 0x10FFFF; r++ {
		if r >= 0xD800 && r <= 0xDFFF {
			continue
		}
		want := string(r)
		if points, ok := mapped.String(strconv.FormatInt(int64(r), 16)); ok {
			var b strings.Builder
			for _, point := range strings.Fields(points) {
				n, _ := strconv.ParseInt(point, 16, 32)
				b.WriteRune(rune(n))
			}
			want = b.String()
		}
		if got := ToLowerCase(string(r)); got != want {
			t.Errorf("%U lowered to %+q, want %+q", r, got, want)
		}
	}
	contexts, _ := table.Object("contexts")
	for _, text := range contexts.Keys() {
		want, _ := contexts.String(text)
		if got := ToLowerCase(text); got != want {
			t.Errorf("%+q lowered to %+q, want %+q", text, got, want)
		}
	}
}
