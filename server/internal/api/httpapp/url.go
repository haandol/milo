package httpapp

import (
	"errors"
	"strings"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

var errMalformedURI = errors.New("httpapp: malformed URI")

func unhex(c byte) (byte, bool) {
	switch {
	case c >= '0' && c <= '9':
		return c - '0', true
	case c >= 'a' && c <= 'f':
		return c - 'a' + 10, true
	case c >= 'A' && c <= 'F':
		return c - 'A' + 10, true
	}
	return 0, false
}

// decodeURIWith decodes percent escapes as JavaScript's decodeURI (reserved ";/?:@&=+$,#" kept as escapes) or
// decodeURIComponent (nothing kept) does, failing as they throw on a malformed escape or UTF-8 sequence.
func decodeURIWith(s string, reserved string) (string, error) {
	if !strings.Contains(s, "%") {
		return s, nil
	}
	var b strings.Builder
	octet := func(i int) (byte, bool) {
		if i+2 >= len(s) || s[i] != '%' {
			return 0, false
		}
		h, ok1 := unhex(s[i+1])
		l, ok2 := unhex(s[i+2])
		return h<<4 | l, ok1 && ok2
	}
	for i := 0; i < len(s); {
		if s[i] != '%' {
			b.WriteByte(s[i])
			i++
			continue
		}
		first, ok := octet(i)
		if !ok {
			return "", errMalformedURI
		}
		if first < 0x80 {
			if strings.IndexByte(reserved, first) >= 0 {
				b.WriteString(s[i : i+3])
			} else {
				b.WriteByte(first)
			}
			i += 3
			continue
		}
		n := 0
		switch {
		case first&0xE0 == 0xC0:
			n = 2
		case first&0xF0 == 0xE0:
			n = 3
		case first&0xF8 == 0xF0:
			n = 4
		default:
			return "", errMalformedURI
		}
		sequence := []byte{first}
		j := i + 3
		for k := 1; k < n; k++ {
			next, ok := octet(j)
			if !ok || next&0xC0 != 0x80 {
				return "", errMalformedURI
			}
			sequence = append(sequence, next)
			j += 3
		}
		r, size := utf8.DecodeRune(sequence)
		if (r == utf8.RuneError && size == 1) || size != n {
			return "", errMalformedURI
		}
		b.Write(sequence)
		i = j
	}
	return b.String(), nil
}

func decodeURIComponent(s string) (string, error) { return decodeURIWith(s, "") }

// routePath is the path a route is matched against, decoded as find-my-way decodes it: decodeURI, keeping
// "%25" as written.
func routePath(s string) (string, error) { return decodeURIWith(s, ";/?:@&=+$,#%") }

const upperHex = "0123456789ABCDEF"

// EncodeURIComponent encodes as JavaScript's encodeURIComponent does (a lone surrogate, which it refuses, as
// U+FFFD).
func EncodeURIComponent(s string) string {
	encoded, _ := js.EncodeURIComponent(jsjson.WellFormed(s))
	return encoded
}

// FormEncode serializes name and value pairs as URLSearchParams#toString does.
func FormEncode(pairs [][2]string) string {
	var b strings.Builder
	encode := func(s string) {
		for _, c := range []byte(jsjson.WellFormed(s)) {
			switch {
			case c == ' ':
				b.WriteByte('+')
			case c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '*' || c == '-' || c == '.' || c == '_':
				b.WriteByte(c)
			default:
				b.WriteByte('%')
				b.WriteByte(upperHex[c>>4])
				b.WriteByte(upperHex[c&0xF])
			}
		}
	}
	for i, pair := range pairs {
		if i > 0 {
			b.WriteByte('&')
		}
		encode(pair[0])
		b.WriteByte('=')
		encode(pair[1])
	}
	return b.String()
}

// pathEncodeSet are the bytes a WHATWG URL parser percent-encodes in the path of a special URL.
func inPathEncodeSet(c byte) bool {
	return c < 0x21 || c > 0x7E || strings.IndexByte("\"#<>?^`{}", c) >= 0
}

func inQueryEncodeSet(c byte) bool {
	return c < 0x21 || c > 0x7E || strings.IndexByte("\"#<>'", c) >= 0
}

func singleDot(segment string) bool { return segment == "." || strings.EqualFold(segment, "%2e") }

func doubleDot(segment string) bool {
	switch strings.ToLower(segment) {
	case "..", ".%2e", "%2e.", "%2e%2e":
		return true
	}
	return false
}

// InjectTarget is the request target as the TypeScript server's in-process injection sees it: the target is
// parsed as a WHATWG URL against http://localhost, so backslashes become slashes, dot segments are resolved and
// path bytes outside the URL code points are percent-encoded. The path a gateway event names reaches the
// application only in this form.
func InjectTarget(target string) string {
	path, query, hasQuery := strings.Cut(target, "?")
	if !strings.HasPrefix(path, "//") {
		path = strings.ReplaceAll(path, "\\", "/")
		if strings.HasPrefix(path, "//") {
			// "/\host/rest" names a host on a special URL; only the path after it remains.
			rest := path[2:]
			if slash := strings.IndexByte(rest, '/'); slash >= 0 {
				path = rest[slash:]
			} else {
				path = "/"
			}
		}
	}
	segments := strings.Split(path[1:], "/")
	var out []string
	for i, segment := range segments {
		last := i == len(segments)-1
		switch {
		case doubleDot(segment):
			if len(out) > 0 {
				out = out[:len(out)-1]
			}
			if last {
				out = append(out, "")
			}
		case singleDot(segment):
			if last {
				out = append(out, "")
			}
		default:
			out = append(out, segment)
		}
	}
	var b strings.Builder
	for _, segment := range out {
		b.WriteByte('/')
		for _, c := range []byte(jsjson.WellFormed(segment)) {
			if inPathEncodeSet(c) {
				b.WriteByte('%')
				b.WriteByte(upperHex[c>>4])
				b.WriteByte(upperHex[c&0xF])
			} else {
				b.WriteByte(c)
			}
		}
	}
	if b.Len() == 0 {
		b.WriteByte('/')
	}
	if hasQuery && query != "" {
		b.WriteByte('?')
		for _, c := range []byte(jsjson.WellFormed(query)) {
			if inQueryEncodeSet(c) {
				b.WriteByte('%')
				b.WriteByte(upperHex[c>>4])
				b.WriteByte(upperHex[c&0xF])
			} else {
				b.WriteByte(c)
			}
		}
	}
	return b.String()
}

// parseQuery reads a query string as fast-querystring (Fastify's parser) does: "+" is a space, an escape that
// does not decode is kept as written, and a repeated name collects every value.
func parseQuery(input string) map[string][]string {
	result := map[string][]string{}
	if input == "" {
		return result
	}
	decode := func(s string, plus, escaped bool) string {
		if plus {
			s = strings.ReplaceAll(s, "+", " ")
		}
		if escaped {
			if decoded, err := decodeURIComponent(s); err == nil && decoded != "" {
				return decoded
			}
		}
		return s
	}
	for _, pair := range strings.Split(input, "&") {
		name, value, hasValue := strings.Cut(pair, "=")
		if !hasValue && name == "" {
			continue
		}
		name = decode(name, strings.Contains(name, "+"), strings.Contains(name, "%"))
		if hasValue {
			value = decode(value, strings.Contains(value, "+"), strings.Contains(value, "%") || strings.Contains(value, "="))
		}
		result[name] = append(result[name], value)
	}
	return result
}
