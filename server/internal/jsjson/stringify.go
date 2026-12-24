package jsjson

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"math"
	"strconv"
	"strings"
)

// FormatNumber writes a number as JavaScript's Number#toString does; NaN and the infinities are null in JSON.
func FormatNumber(f float64) string {
	if math.IsNaN(f) || math.IsInf(f, 0) {
		return "null"
	}
	if f == 0 {
		return "0"
	}
	sign := ""
	if f < 0 {
		sign, f = "-", -f
	}
	// The shortest digits that read back as f, and the exponent n of the decimal point after them.
	formatted := strconv.FormatFloat(f, 'e', -1, 64)
	mantissa, exponent, _ := strings.Cut(formatted, "e")
	digits := strings.Replace(mantissa, ".", "", 1)
	e, _ := strconv.Atoi(exponent)
	k, n := len(digits), e+1
	switch {
	case k <= n && n <= 21:
		return sign + digits + strings.Repeat("0", n-k)
	case 0 < n && n <= 21:
		return sign + digits[:n] + "." + digits[n:]
	case -6 < n && n <= 0:
		return sign + "0." + strings.Repeat("0", -n) + digits
	}
	exp := n - 1
	expSign := "+"
	if exp < 0 {
		expSign, exp = "-", -exp
	}
	if k == 1 {
		return sign + digits + "e" + expSign + strconv.Itoa(exp)
	}
	return sign + digits[:1] + "." + digits[1:] + "e" + expSign + strconv.Itoa(exp)
}

const hexDigits = "0123456789abcdef"

// AppendQuote appends the string as JSON.stringify quotes it: no HTML escaping, lone surrogates as \udxxx.
func AppendQuote(b []byte, s string) []byte {
	b = append(b, '"')
	for i := 0; i < len(s); {
		c := s[i]
		if c < 0x80 {
			switch c {
			case '"':
				b = append(b, '\\', '"')
			case '\\':
				b = append(b, '\\', '\\')
			case '\b':
				b = append(b, '\\', 'b')
			case '\f':
				b = append(b, '\\', 'f')
			case '\n':
				b = append(b, '\\', 'n')
			case '\r':
				b = append(b, '\\', 'r')
			case '\t':
				b = append(b, '\\', 't')
			default:
				if c < 0x20 {
					b = append(b, '\\', 'u', '0', '0', hexDigits[c>>4], hexDigits[c&0xF])
				} else {
					b = append(b, c)
				}
			}
			i++
			continue
		}
		r, size := DecodeRune(s, i)
		if isSurrogate(r) {
			b = append(b, '\\', 'u', hexDigits[r>>12&0xF], hexDigits[r>>8&0xF], hexDigits[r>>4&0xF], hexDigits[r&0xF])
		} else if size == 1 {
			// Not UTF-8 at all, which a JavaScript string cannot hold: written as U+FFFD.
			b = append(b, "�"...)
		} else {
			b = append(b, s[i:i+size]...)
		}
		i += size
	}
	return append(b, '"')
}

// QuotedLength is how many bytes AppendQuote appends for s, counted without building the quoted text.
func QuotedLength(s string) int {
	n := 2
	for i := 0; i < len(s); {
		c := s[i]
		if c < 0x80 {
			switch {
			case c == '"' || c == '\\' || c == '\b' || c == '\f' || c == '\n' || c == '\r' || c == '\t':
				n += 2
			case c < 0x20:
				n += 6
			default:
				n++
			}
			i++
			continue
		}
		r, size := DecodeRune(s, i)
		switch {
		case isSurrogate(r):
			n += 6
		case size == 1:
			n += len("�")
		default:
			n += size
		}
		i += size
	}
	return n
}

// Stringify writes the value as JSON.stringify(value) does. A top-level Undefined has no JSON and is an error.
func Stringify(value any) ([]byte, error) {
	if _, ok := value.(Undefined); ok {
		return nil, fmt.Errorf("jsjson: undefined has no JSON")
	}
	return appendValue(nil, value)
}

// MustStringify is Stringify for values the caller built, which always have JSON.
func MustStringify(value any) []byte {
	b, err := Stringify(value)
	if err != nil {
		panic(err)
	}
	return b
}

func appendValue(b []byte, value any) ([]byte, error) {
	switch v := value.(type) {
	case nil:
		return append(b, "null"...), nil
	case Undefined:
		return append(b, "null"...), nil
	case bool:
		if v {
			return append(b, "true"...), nil
		}
		return append(b, "false"...), nil
	case float64:
		return append(b, FormatNumber(v)...), nil
	case float32:
		return append(b, FormatNumber(float64(v))...), nil
	case int:
		return append(b, FormatNumber(float64(v))...), nil
	case int64:
		return append(b, FormatNumber(float64(v))...), nil
	case int32:
		return append(b, FormatNumber(float64(v))...), nil
	case uint64:
		return append(b, FormatNumber(float64(v))...), nil
	case string:
		return AppendQuote(b, v), nil
	case json.RawMessage:
		if len(v) < canonicalMin {
			parsed, err := ParseBytes(v)
			if err != nil {
				return nil, err
			}
			return appendValue(b, parsed)
		}
		key := sha256.Sum256(v)
		if canonical.has(key) {
			return append(b, v...), nil
		}
		parsed, err := ParseBytes(v)
		if err != nil {
			return nil, err
		}
		start := len(b)
		if b, err = appendValue(b, parsed); err != nil {
			return nil, err
		}
		if bytes.Equal(b[start:], v) {
			canonical.add(key)
		}
		return b, nil
	case []string:
		b = append(b, '[')
		for i, s := range v {
			if i > 0 {
				b = append(b, ',')
			}
			b = AppendQuote(b, s)
		}
		return append(b, ']'), nil
	case []any:
		b = append(b, '[')
		for i, element := range v {
			if i > 0 {
				b = append(b, ',')
			}
			var err error
			if b, err = appendValue(b, element); err != nil {
				return nil, err
			}
		}
		return append(b, ']'), nil
	case []*Object:
		items := make([]any, len(v))
		for i, o := range v {
			items[i] = o
		}
		return appendValue(b, items)
	case *Object:
		if v == nil {
			return append(b, "null"...), nil
		}
		b = append(b, '{')
		first := true
		for _, key := range v.Keys() {
			member := v.values[key]
			if _, skip := member.(Undefined); skip {
				continue
			}
			if !first {
				b = append(b, ',')
			}
			first = false
			b = AppendQuote(b, key)
			b = append(b, ':')
			var err error
			if b, err = appendValue(b, member); err != nil {
				return nil, err
			}
		}
		return append(b, '}'), nil
	}
	return nil, fmt.Errorf("jsjson: cannot write %T", value)
}
