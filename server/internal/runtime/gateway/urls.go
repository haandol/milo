package gateway

import (
	"errors"
	"net"
	"net/url"
	"strings"
)

// IsLoopbackURL reports whether u is a plain-HTTP URL of the IPv4 or IPv6 loopback address, the only local
// address a test or development assembly may name. Other spellings of loopback (127.1, a host name) do not
// count.
func IsLoopbackURL(u *url.URL) bool {
	host := u.Hostname()
	return strings.EqualFold(u.Scheme, "http") && (host == "127.0.0.1" || host == "::1")
}

// Origin is u's origin as a browser serializes it: lowercase scheme and host, and the port only when it is
// not the scheme's default.
func Origin(u *url.URL) string {
	scheme := strings.ToLower(u.Scheme)
	host := strings.ToLower(u.Hostname())
	port := u.Port()
	if (scheme == "http" && port == "80") || (scheme == "https" && port == "443") {
		port = ""
	}
	if port != "" {
		return scheme + "://" + net.JoinHostPort(host, port)
	}
	if strings.Contains(host, ":") {
		host = "[" + host + "]"
	}
	return scheme + "://" + host
}

// HasCredentials reports whether u names a user or a password.
func HasCredentials(u *url.URL) bool {
	if u.User == nil {
		return false
	}
	_, password := u.User.Password()
	return u.User.Username() != "" || password
}

// ParseAbsolute parses an absolute URL with a host; anything else is not a URL a grant or endpoint can name.
func ParseAbsolute(value string) (*url.URL, error) {
	u, err := url.Parse(value)
	if err != nil {
		return nil, err
	}
	if u.Scheme == "" || u.Host == "" || u.Opaque != "" {
		return nil, errNotAbsolute
	}
	return u, nil
}

var errNotAbsolute = errors.New("not an absolute URL")
