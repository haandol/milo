package auth

import (
	"bytes"
	"errors"
	"io"
	"net/http"
	"regexp"
	"strconv"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	maxResponseBytes = 64 * 1024
	// requestTimeout bounds each identity-provider request.
	requestTimeoutSeconds = 15
)

var (
	jsonType    = regexp.MustCompile(`(?i)^application/json(?:\s*;|$)`)
	digits      = regexp.MustCompile(`^\d+$`)
	errRedirect = errors.New("auth: the identity provider redirected")
)

// providerClient makes the identity-provider requests: no redirect is followed and no cookie is kept.
func providerClient(transport http.RoundTripper) *http.Client {
	return &http.Client{
		Transport:     transport,
		Timeout:       requestTimeoutSeconds * 1e9,
		CheckRedirect: func(*http.Request, []*http.Request) error { return errRedirect },
	}
}

// providerJSON reads a provider answer, bounding both the declared and the read body before parsing it; any
// failure is provider_unavailable and never carries the provider's text.
func providerJSON(response *http.Response) (any, error) {
	defer response.Body.Close()
	unavailable := domain.NewError(domain.ProviderUnavailable)
	if response.StatusCode != http.StatusOK {
		return nil, unavailable
	}
	if !jsonType.MatchString(response.Header.Get("Content-Type")) {
		return nil, unavailable
	}
	if declared := response.Header.Values("Content-Length"); len(declared) > 0 {
		n, err := strconv.ParseFloat(declared[0], 64)
		if len(declared) != 1 || !digits.MatchString(declared[0]) || err != nil || n > maxResponseBytes {
			return nil, unavailable
		}
	} else if response.ContentLength > maxResponseBytes {
		return nil, unavailable
	}
	data, err := io.ReadAll(io.LimitReader(response.Body, maxResponseBytes+1))
	if err != nil || len(data) > maxResponseBytes {
		return nil, unavailable
	}
	// TextDecoder('utf-8', { fatal: true }) refuses invalid UTF-8 and drops a byte order mark.
	if !utf8.Valid(data) {
		return nil, unavailable
	}
	data = bytes.TrimPrefix(data, []byte("\xEF\xBB\xBF"))
	value, err := jsjson.Parse(string(data))
	if err != nil {
		return nil, unavailable
	}
	return value, nil
}
