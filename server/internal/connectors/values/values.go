// Package values holds the checks every provider connector applies to the values a provider answers: its
// identifiers and links, the paths a diff shows as generated, and typed reads of the JSON it returned.
package values

import (
	"errors"
	"math"
	"net/url"
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ProviderIdentifier is a provider's id of a resource as text: a positive safe integer, or a string of 1 to
// 1000 UTF-16 code units. Anything else is an answer the provider should not give (provider_unavailable).
func ProviderIdentifier(value any) (string, error) {
	switch v := value.(type) {
	case float64:
		if IsSafeInteger(v) && v > 0 {
			return jsjson.FormatNumber(v), nil
		}
	case string:
		if n := jsjson.Length(v); n > 0 && n <= 1000 {
			return v, nil
		}
	}
	return "", domain.NewError(domain.ProviderUnavailable)
}

var generatedPath = regexp.MustCompile(`(^|/)(dist|build)/|(?:\.min\.js|lock\.json|lock\.yaml)$`)

// IsGeneratedPath reports build output, minified bundles and lock files, which a diff shows as generated
// rather than as text.
func IsGeneratedPath(path string) bool { return generatedPath.MatchString(path) }

// ProviderURL keeps a provider link as data: only an https URL without credentials is accepted, in its
// normalized form; executable or credential-bearing URLs never reach browser anchors (provider_unavailable).
func ProviderURL(value any) (string, error) {
	s, ok := value.(string)
	if !ok {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	u, err := ParseWebURL(s)
	if err != nil || u.Scheme != "https" || u.User != nil {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	return Href(u), nil
}

// ErrURL is a text that is not an absolute URL.
var ErrURL = errors.New("values: not an absolute URL")

// ParseWebURL parses an absolute URL with a host, trimming surrounding whitespace as a browser does and
// lowercasing the scheme and host.
func ParseWebURL(raw string) (*url.URL, error) {
	u, err := url.Parse(strings.Trim(raw, " \t\n\r\f"))
	if err != nil || u.Scheme == "" || u.Host == "" || u.Opaque != "" {
		return nil, ErrURL
	}
	u.Scheme = strings.ToLower(u.Scheme)
	u.Host = strings.ToLower(u.Host)
	return u, nil
}

// Origin is the URL's origin: its scheme and host, without the scheme's default port.
func Origin(u *url.URL) string {
	host := u.Host
	if port := u.Port(); (u.Scheme == "https" && port == "443") || (u.Scheme == "http" && port == "80") {
		host = strings.TrimSuffix(host, ":"+port)
	}
	return u.Scheme + "://" + host
}

// Href is the URL in its serialized form: dot segments removed, the default port left out and an empty path
// written as `/`.
func Href(u *url.URL) string {
	// Resolving against an empty reference removes `.` and `..` segments as the URL standard does.
	c := *u.ResolveReference(&url.URL{})
	c.Host = strings.TrimPrefix(Origin(u), c.Scheme+"://")
	if c.Path == "" && c.RawPath == "" {
		c.Path = "/"
	}
	return c.String()
}

// IsSafeInteger reports whether the number is an integer JavaScript represents exactly.
func IsSafeInteger(v float64) bool {
	return v == math.Trunc(v) && math.Abs(v) <= 1<<53-1
}
