package objects

import (
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/js"
)

func TestReadsPolicyExpirationsAsDateParseDoes(t *testing.T) {
	utc := map[string]int64{
		"2026-12-05":                1796428800000,
		"2026-12-05T10:00:00Z":      1796464800000,
		"2026-12-05T10:00:00.1234Z": 1796464800123,
		"2026-02-30T00:00:00Z":      1772409600000,
		"2026-12-05T24:00:00Z":      1796515200000,
		"2026":                      1767225600000,
		"2026-12":                   1796083200000,
		"+002026-12-05T00:00:00Z":   1796428800000,
		"2026-12-05T10:00:00+09:00": 1796432400000,
	}
	for text, want := range utc {
		if got, ok := parseDate(text); !ok || got != want {
			t.Fatalf("%s = %d, %v; want %d", text, got, ok, want)
		}
	}
	// A time without an offset reads as UTC wherever the runtime runs, as Node does in the runtime image and on
	// AgentCore, where no zone is set; the host's zone never decides it.
	defer func(previous *time.Location) { time.Local = previous }(time.Local)
	time.Local = time.FixedZone("elsewhere", 9*3600)
	noOffset := time.Date(2026, 12, 5, 10, 0, 0, 0, time.UTC).UnixMilli()
	if got, ok := parseDate("2026-12-05T10:00"); !ok || got != noOffset {
		t.Fatalf("a time without an offset = %d, %v; want %d", got, ok, noOffset)
	}
	for _, text := range []string{"2026-12-05T10Z", "2026-13-01", "2026-12-05T10:00:60Z", "2026-12-05T25:00Z", "-000000-01-01", "soon"} {
		if _, ok := parseDate(text); ok {
			t.Fatalf("%s was read", text)
		}
	}
}

func TestDecodesPoliciesAsALenientBase64DecoderDoes(t *testing.T) {
	for text, want := range map[string]string{
		"eyJh Ig==":  `{"a"`,
		"eyJhIjo-_x": "{\"a\":>\xff",
		"e=yJh":      "",
		"eyJ*hIg":    `{"a"`,
	} {
		if got := string(js.DecodeBase64(text)); got != want {
			t.Fatalf("%q = %q, want %q", text, got, want)
		}
	}
}
