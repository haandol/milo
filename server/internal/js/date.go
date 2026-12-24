package js

import (
	"math"
	"regexp"
	"strconv"
	"strings"
	"time"
)

var isoDate = regexp.MustCompile(`^([+-]\d{6}|\d{4})(?:-(\d{2})(?:-(\d{2}))?)?(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(Z|[+-]\d{2}:?\d{2})?)?$`)

var legacyLayouts = []string{time.RFC1123, time.RFC1123Z, time.RFC850, time.ANSIC, time.RFC3339Nano}

// DateParse reads a time as V8's Date.parse does on a UTC host for the ISO format (a date-only form and a
// date-time without an offset are UTC, a day up to 31 rolls over past its month's end, a space may stand for the
// T and an offset may omit its colon) and the HTTP date forms, answering milliseconds since the epoch, or NaN
// for a text it cannot read.
func DateParse(s string) float64 {
	if m := isoDate.FindStringSubmatch(s); m != nil {
		if m[1] == "-000000" {
			return math.NaN()
		}
		year, _ := strconv.Atoi(m[1])
		part := func(text string, fallback int) int {
			if text == "" {
				return fallback
			}
			n, _ := strconv.Atoi(text)
			return n
		}
		month, day := part(m[2], 1), part(m[3], 1)
		hour, minute, second := part(m[4], 0), part(m[5], 0), part(m[6], 0)
		millis := 0
		if m[7] != "" {
			fraction := (m[7] + "00")[:3]
			millis, _ = strconv.Atoi(fraction)
		}
		if month < 1 || month > 12 || day < 1 || day > 31 || hour > 24 || minute > 59 || second > 59 ||
			(hour == 24 && (minute != 0 || second != 0 || millis != 0)) {
			return math.NaN()
		}
		// JavaScript reads a date-time without an offset in the host's zone, which is UTC wherever the server
		// runs; it is read as UTC here so no host zone data is consulted.
		t := time.Date(year, time.Month(month), day, hour, minute, second, millis*int(time.Millisecond), time.UTC)
		if offset := m[8]; offset != "" && offset != "Z" {
			digits := strings.ReplaceAll(offset[1:], ":", "")
			hours, _ := strconv.Atoi(digits[0:2])
			minutes, _ := strconv.Atoi(digits[2:4])
			if hours > 23 || minutes > 59 {
				return math.NaN()
			}
			shift := time.Duration(hours)*time.Hour + time.Duration(minutes)*time.Minute
			if offset[0] == '+' {
				t = t.Add(-shift)
			} else {
				t = t.Add(shift)
			}
		}
		ms := float64(t.UnixMilli())
		if math.Abs(ms) > 8.64e15 {
			return math.NaN()
		}
		return ms
	}
	for _, layout := range legacyLayouts {
		if t, err := time.Parse(layout, s); err == nil {
			return float64(t.UnixMilli())
		}
	}
	return math.NaN()
}

// ISOString formats milliseconds since the epoch as JavaScript's Date#toISOString does, for the years 0
// to 9999 (extended years with a sign and six digits outside them).
func ISOString(ms float64) string {
	t := time.UnixMilli(int64(ms)).UTC()
	year := t.Year()
	prefix := ""
	switch {
	case year < 0:
		prefix = "-" + pad(-year, 6)
	case year > 9999:
		prefix = "+" + pad(year, 6)
	default:
		prefix = pad(year, 4)
	}
	return prefix + t.Format("-01-02T15:04:05.000Z")
}

func pad(n, width int) string {
	s := strconv.Itoa(n)
	for len(s) < width {
		s = "0" + s
	}
	return s
}
