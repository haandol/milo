package js

import (
	"github.com/haandol/milo/server/internal/jsjson"
	"math"
	"testing"
)

// The expected values below are what Node.js answers for the same expressions.

func TestEncodeURIComponentAsJavaScript(t *testing.T) {
	for text, want := range map[string]string{
		"team/repo": "team%2Frepo", "a b:c": "a%20b%3Ac", "milo/task": "milo%2Ftask", "é💡": "%C3%A9%F0%9F%92%A1", "-_.!~*()'": "-_.!~*()'",
	} {
		if got, err := EncodeURIComponent(text); err != nil || got != want {
			t.Errorf("%q encoded %q, want %q", text, got, want)
		}
	}
	for _, text := range []string{"\xed\xa0\x80", "a\xed\xb0\x80", "\xed\xb0\x80\xed\xa0\x80"} {
		if _, err := EncodeURIComponent(text); err == nil {
			t.Errorf("the lone surrogate of %q was encoded", text)
		}
	}
	// encodeURIComponent('\ud83d' + '\ude00'): the two halves joined are one character.
	if got, err := EncodeURIComponent("\xed\xa0\xbd\xed\xb8\x80"); err != nil || got != "%F0%9F%98%80" {
		t.Errorf("the joined pair encoded %q, %v", got, err)
	}
}

func TestDateParseAsJavaScript(t *testing.T) {
	for text, want := range map[string]float64{
		"2026-11-13T01:00:00Z": 1794531600000, "2026-11-13": 1794528000000,
		"2026-11-13T01:00:00.5+09:00": 1794499200500, "2026-02-30": 1772409600000,
		"2026-02-31": 1772496000000, "2026-11-13T01:00:00.1234567890Z": 1794531600123, "2026-11-13T24:00Z": 1794614400000,
		"+002026-11-13": 1794528000000, "2026-11-13T01:00:00+0900": 1794499200000, "2026-11-13 01:00:00Z": 1794531600000,
		"Tue, 03 Nov 2026 01:00:00 GMT": 1793667600000,
	} {
		if got := DateParse(text); got != want {
			t.Errorf("%q parsed %v, want %v", text, got, want)
		}
	}
	for _, text := range []string{"garbage", "2026-02-32"} {
		if !math.IsNaN(DateParse(text)) {
			t.Errorf("%q parsed", text)
		}
	}
}

// String(value) as Node.js answers it: NaN and the infinities by name, not as JSON's null.
func TestStringAsJavaScript(t *testing.T) {
	tenth, fifth := 0.1, 0.2
	for want, value := range map[string]any{
		"null": nil, "1,,a": []any{1.0, nil, "a"}, "1e+21": 1e21, "0.30000000000000004": tenth + fifth,
		"[object Object]": jsjson.NewObject(), "undefined": jsjson.Undefined{}, "true": true, "0": math.Copysign(0, -1),
		"NaN": math.NaN(), "Infinity": math.Inf(1), "-Infinity": math.Inf(-1), "NaN,,Infinity,": []any{math.NaN(), jsjson.Undefined{}, math.Inf(1), nil},
	} {
		if got := String(value); got != want {
			t.Errorf("String(%v) = %q, want %q", value, got, want)
		}
	}
}
