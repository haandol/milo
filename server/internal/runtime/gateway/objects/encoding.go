package objects

import (
	"regexp"
	"strconv"
	"time"
)

// isoDate is the ECMAScript date time string format: a date (a four-digit or signed six-digit year, then an
// optional month and day), optionally a time of hours and minutes with optional seconds and fraction, and
// an optional offset.
var isoDate = regexp.MustCompile(`^([+-][0-9]{6}|[0-9]{4})(?:-([0-9]{2})(?:-([0-9]{2}))?)?` +
	`(?:T([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?(Z|[+-][0-9]{2}:[0-9]{2})?)?$`)

// parseDate reads a policy's expiration in the ECMAScript date time string format, in milliseconds since
// the Unix epoch, as Date.parse reads it: a date alone is UTC and a time without an offset is local time.
// Other date formats are not read.
func parseDate(text string) (int64, bool) {
	match := isoDate.FindStringSubmatch(text)
	if match == nil || match[1] == "-000000" {
		return 0, false
	}
	number := func(value string, fallback int) int {
		if value == "" {
			return fallback
		}
		parsed, _ := strconv.Atoi(value)
		return parsed
	}
	year := number(match[1], 0)
	month, day := number(match[2], 1), number(match[3], 1)
	hour, minute, second := number(match[4], 0), number(match[5], 0), number(match[6], 0)
	millisecond := 0
	if fraction := match[7]; fraction != "" {
		millisecond = number((fraction + "00")[:3], 0)
	}
	if month < 1 || month > 12 || day < 1 || day > 31 || minute > 59 || second > 59 ||
		hour > 24 || (hour == 24 && (minute != 0 || second != 0 || millisecond != 0)) {
		return 0, false
	}
	// A time without an offset is UTC, as Node reads it where no zone is set (the runtime image, AgentCore).
	location := time.UTC
	switch offset := match[8]; {
	case offset != "" && offset != "Z":
		hours, minutes := number(offset[1:3], 0), number(offset[4:6], 0)
		if hours > 23 || minutes > 59 {
			return 0, false
		}
		seconds := hours*3600 + minutes*60
		if offset[0] == '-' {
			seconds = -seconds
		}
		location = time.FixedZone("", seconds)
	}
	return time.Date(year, time.Month(month), day, hour, minute, second, millisecond*int(time.Millisecond), location).UnixMilli(), true
}
