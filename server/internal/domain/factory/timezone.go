package factory

import (
	"regexp"

	"github.com/haandol/milo/server/internal/tz"
)

var offset = regexp.MustCompile(`^[+\-\x{2212}](?:[01][0-9]|2[0-3])(?::?[0-5][0-9])?$`)

// ValidTimeZone reports whether a pattern schedule may name the zone, as the TypeScript server judges it with
// Intl.DateTimeFormat: a zone name ICU takes, in any ASCII letter case (the names tz reads), or a UTC offset of
// hours and minutes such as +09:00, -0530 or +09.
func ValidTimeZone(zone string) bool {
	return offset.MatchString(zone) || tz.Valid(zone)
}
