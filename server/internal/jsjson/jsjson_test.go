package jsjson

import (
	"crypto/sha256"
	"encoding/json"
	"os"
	"strconv"
	"strings"
	"testing"
)

// testdata/javascript.json holds what Node.js 26 answers: JSON.stringify(JSON.parse(text)) for each valid text,
// the texts JSON.parse refuses, and JSON.stringify(n) for numbers. It is read with this package, since
// encoding/json would replace its lone surrogate escapes.
func vectors(t *testing.T) *Object {
	t.Helper()
	data, err := os.ReadFile("testdata/javascript.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := ParseBytes(data)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*Object)
}

func TestParseAndStringifyAsJavaScript(t *testing.T) {
	v := vectors(t)
	valid, _ := v.Get("valid")
	for _, pair := range valid.([]any) {
		text, want := pair.([]any)[0].(string), pair.([]any)[1].(string)
		parsed, err := Parse(text)
		if err != nil {
			t.Fatalf("Parse(%q): %v", text, err)
		}
		got, err := Stringify(parsed)
		if err != nil || string(got) != want {
			t.Errorf("Stringify(Parse(%q)) = %q, %v; JavaScript writes %q", text, got, err, want)
		}
	}
	invalid, _ := v.Get("invalid")
	for _, text := range invalid.([]any) {
		if _, err := Parse(text.(string)); err == nil {
			t.Errorf("Parse(%q) accepted a text JSON.parse refuses", text)
		}
	}
	numbers, _ := v.Get("numbers")
	for _, pair := range numbers.([]any) {
		n, want := pair.([]any)[0].(float64), pair.([]any)[1].(string)
		if got := FormatNumber(n); got != want {
			t.Errorf("FormatNumber(%v) = %q; JavaScript writes %q", n, got, want)
		}
	}
}

func TestStringifyKeepsBuiltOrderAndLeavesUndefinedOut(t *testing.T) {
	value := Obj("id", "u", "projectId", "installation", "revision", 0, "skipped", Undefined{}, "name", "<b>&",
		"list", []any{Undefined{}, int64(3), []string{"a"}}, "raw", json.RawMessage(`{"z":1, "a":"é"}`))
	value.Set("revision", 2)
	got := string(MustStringify(value))
	want := `{"id":"u","projectId":"installation","revision":2,"name":"<b>&","list":[null,3,["a"]],"raw":{"z":1,"a":"é"}}`
	if got != want {
		t.Fatalf("got %s, want %s", got, want)
	}
	if _, err := Stringify(Undefined{}); err == nil {
		t.Fatal("a top-level undefined has no JSON")
	}
}

func TestDeepNestingDoesNotRecurse(t *testing.T) {
	text := strings.Repeat("[", 1_000_000) + strings.Repeat("]", 1_000_000)
	if _, err := Parse(text); err != nil {
		t.Fatal(err)
	}
}

func TestTextAsJavaScript(t *testing.T) {
	lone := FromUTF16([]uint16{'a', 0xD800, 'b'})
	if Length(lone) != 3 || !HasLoneSurrogate(lone) || WellFormed(lone) != "a�b" {
		t.Fatalf("lone surrogate string handled wrongly: %q", lone)
	}
	if Length("😀é") != 3 {
		t.Fatal("UTF-16 length")
	}
	// The WHATWG decoder replaces each maximal invalid subsequence once (Buffer#toString).
	cases := map[string]string{
		"\xE2\x82A":          "�A",
		"\xF0\x9F\x98":       "�",
		"\xC0\x80":           "��",
		"\xED\xA0\x80":       "���",
		"a\xFFb\xF4\x90\x80": "a�b���",
	}
	for in, want := range cases {
		if got := DecodeUTF8([]byte(in)); got != want {
			t.Errorf("DecodeUTF8(%q) = %q, want %q", in, got, want)
		}
	}
	if Trim(" \ufeff x \u3000\t") != "x" || Trim("\u200b") != "\u200b" {
		t.Fatal("String#trim whitespace")
	}
}

func TestObjectOrder(t *testing.T) {
	o := Obj("b", 1, "10", 2, "a", 3, "2", 4)
	if got := strings.Join(o.Keys(), ","); got != "2,10,b,a" {
		t.Fatalf("keys %s", got)
	}
	c := o.Clone()
	c.Set("b", 9)
	c.Delete("a")
	if string(MustStringify(c)) != `{"2":4,"10":2,"b":9}` || string(MustStringify(o)) != `{"2":4,"10":2,"b":1,"a":3}` {
		t.Fatal("clone is independent and keeps places")
	}
	if !Truthy("x") || Truthy("") || Truthy(0.0) || !Truthy(NewObject()) || Truthy(nil) {
		t.Fatal("truthiness")
	}
}

// IsSpace holds exactly ECMAScript's WhiteSpace and LineTerminator code points, the set String#trim removes
// and a regular expression's \s matches; U+0085 and U+180E are not in it.
func TestIsSpaceIsTheECMAScriptSet(t *testing.T) {
	set := map[rune]bool{}
	for _, r := range "\t\n\v\f\r \u00a0\u1680\u2028\u2029\u202f\u205f\u3000\ufeff" {
		set[r] = true
	}
	for r := rune(0x2000); r <= 0x200A; r++ {
		set[r] = true
	}
	for r := rune(0); r <= 0x10FFFF; r++ {
		if IsSpace(r) != set[r] {
			t.Fatalf("IsSpace(%U) = %v", r, IsSpace(r))
		}
	}
	if TrimEnd(" x \u3000\ufeff") != " x" || TrimEnd("x\xed\xa0\x80 ") != "x\xed\xa0\x80" {
		t.Fatal("String#trimEnd whitespace")
	}
}

// DecodeRune reads a lone surrogate's three-byte encoding as the surrogate and any other invalid byte as one
// U+FFFD; AppendRune writes the surrogate back the same way.
func TestRunesAsWTF8(t *testing.T) {
	for r := rune(0); r <= 0x10FFFF; r++ {
		s := string(AppendRune([]byte("a"), r))
		if got, size := DecodeRune(s, 1); got != r || size != len(s)-1 {
			t.Fatalf("DecodeRune(%q) = %U, %d", s, got, size)
		}
	}
	for _, s := range []string{"\xff", "\xed\xa0", "\xc0\x80", "\xf4\x90\x80\x80"} {
		if got, size := DecodeRune(s, 0); got != 0xFFFD || size != 1 {
			t.Fatalf("DecodeRune(%q) = %U, %d", s, got, size)
		}
	}
	if DecodedLength("a\xed\xa0\x80😀\xff") != 7 || Length("a\xed\xa0\x80😀\xff") != 5 {
		t.Fatal("decoded length")
	}
}

// CodePoints counts as Array.from(s).length does: a pair once, a lone surrogate once, and a high and a low
// surrogate held apart in WTF-8 once, since joined in JavaScript they are a pair.
func TestCodePointsAsJavaScript(t *testing.T) {
	high, low := FromUTF16([]uint16{0xD83D}), FromUTF16([]uint16{0xDE00})
	for s, want := range map[string]int{"": 0, "a😀é": 3, "a" + high: 2, low + high: 2, high + low: 1, "\xff": 1} {
		if got := CodePoints(s); got != want {
			t.Errorf("CodePoints(%q) = %d, want %d", s, got, want)
		}
	}
	if TrimStart(" \u3000x ") != "x " || Trim("\ufeff x\u2028") != "x" {
		t.Fatal("String#trimStart whitespace")
	}
}

func TestQuotedLengthIsTheLengthOfTheQuotedText(t *testing.T) {
	t.Parallel()
	cases := []string{"", "plain", "\"\\\b\f\n\r\t", "\x00\x01\x1f\x7f", "한글 ✓ 😀", "\xff\xfe broken", "\xed\xa0\x80 lone"}
	v := vectors(t)
	valid, _ := v.Get("valid")
	for _, pair := range valid.([]any) {
		cases = append(cases, pair.([]any)[0].(string))
	}
	for _, s := range cases {
		if got, want := QuotedLength(s), len(AppendQuote(nil, s)); got != want {
			t.Errorf("QuotedLength(%q) = %d, the quoted text has %d bytes", s, got, want)
		}
	}
}

// Responses write the same stored records again and again: a raw value Stringify wrote back byte for byte is
// written again without parsing it, and one it writes differently is parsed and written again every time.
func TestStringifyWritesARawValueAgainWithoutParsingIt(t *testing.T) {
	stored := json.RawMessage(`{"id":"written-again","body":"` + strings.Repeat("x", canonicalMin) + `","n":1}`)
	first, err := Stringify([]any{stored})
	if err != nil || string(first) != "["+string(stored)+"]" {
		t.Fatalf("stringify = %s, %v", first, err)
	}
	parsing := testing.AllocsPerRun(20, func() { _, _ = ParseBytes(stored) })
	again := testing.AllocsPerRun(20, func() {
		if got, err := Stringify([]any{stored}); err != nil || string(got) != string(first) {
			t.Fatalf("stringify = %s, %v", got, err)
		}
	})
	if again >= parsing {
		t.Fatalf("writing the value again allocated %v times, parsing it once %v", again, parsing)
	}
	spaced := json.RawMessage(`{ "id": "spaced", "body": "` + strings.Repeat("y", canonicalMin) + `", "n": 1.0 }`)
	want := `{"id":"spaced","body":"` + strings.Repeat("y", canonicalMin) + `","n":1}`
	for range 2 {
		if got, err := Stringify(spaced); err != nil || string(got) != want {
			t.Fatalf("stringify = %s, %v", got, err)
		}
	}
	if _, err := Stringify(json.RawMessage(`{"broken":` + strings.Repeat(" ", canonicalMin))); err == nil {
		t.Fatal("a value that is not JSON was written")
	}
}

// What Stringify remembers stays bounded however many values a process writes.
func TestStringifyRemembersABoundedNumberOfValues(t *testing.T) {
	remembered := newDigests()
	for i := range canonicalLimit + 1 {
		remembered.add(sha256.Sum256([]byte(strconv.Itoa(i))))
	}
	if n := len(remembered.current) + len(remembered.previous); n > canonicalLimit {
		t.Fatalf("remembered %d values", n)
	}
	if !remembered.has(sha256.Sum256([]byte(strconv.Itoa(canonicalLimit)))) {
		t.Fatal("the last value written was forgotten")
	}
}
