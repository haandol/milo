package workflowartifacts

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/js"
)

// Fingerprint is the runtime's digest of a JSON value: the SHA-256, in hex, of the value's JSON text with every
// object's keys in canonical order, as the TypeScript runtime computes it. The canonical order is the one a
// JavaScript object built from keys sorted by String.prototype.localeCompare keeps: keys that are array
// indices first, in numeric order, then the others in collation order. A value without a JSON form (a channel,
// a NaN) has no fingerprint.
//
// It belongs with the runtime contract once a second component computes it in Go.
func Fingerprint(value any) (string, error) {
	raw, err := json.Marshal(value)
	if err != nil {
		return "", fmt.Errorf("fingerprint a value: %w", err)
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var tree any
	if err := decoder.Decode(&tree); err != nil {
		return "", fmt.Errorf("fingerprint a value: %w", err)
	}
	var b strings.Builder
	if err := writeCanonical(&b, tree); err != nil {
		return "", err
	}
	return digestText(b.String()), nil
}

func digestText(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

func writeCanonical(b *strings.Builder, value any) error {
	switch v := value.(type) {
	case nil:
		b.WriteString("null")
	case bool:
		b.WriteString(strconv.FormatBool(v))
	case string:
		writeQuoted(b, v)
	case json.Number:
		f, err := strconv.ParseFloat(string(v), 64)
		if err != nil {
			return fmt.Errorf("fingerprint a number: %w", err)
		}
		writeNumber(b, f)
	case []any:
		b.WriteByte('[')
		for i, item := range v {
			if i > 0 {
				b.WriteByte(',')
			}
			if err := writeCanonical(b, item); err != nil {
				return err
			}
		}
		b.WriteByte(']')
	case map[string]any:
		b.WriteByte('{')
		for i, key := range canonicalKeys(v) {
			if i > 0 {
				b.WriteByte(',')
			}
			writeQuoted(b, key)
			b.WriteByte(':')
			if err := writeCanonical(b, v[key]); err != nil {
				return err
			}
		}
		b.WriteByte('}')
	default:
		return fmt.Errorf("fingerprint a value of type %T", value)
	}
	return nil
}

// canonicalKeys are an object's keys in the order JSON.stringify writes an object built from them sorted by
// localeCompare: array-index keys ascending, then the rest in collation order. Keys that collate equal keep
// their code-unit order.
func canonicalKeys(object map[string]any) []string {
	var indices, names []string
	for key := range object {
		if _, ok := arrayIndex(key); ok {
			indices = append(indices, key)
		} else {
			names = append(names, key)
		}
	}
	sort.Slice(indices, func(i, j int) bool {
		a, _ := arrayIndex(indices[i])
		b, _ := arrayIndex(indices[j])
		return a < b
	})
	sort.Strings(names)
	sort.SliceStable(names, func(i, j int) bool { return js.LocaleCompare(names[i], names[j]) < 0 })
	return append(indices, names...)
}

// arrayIndex is the value of a key JavaScript treats as an array index: the canonical decimal form of an
// integer below 2^32 - 1.
func arrayIndex(key string) (uint64, bool) {
	if key == "" || len(key) > 10 || (len(key) > 1 && key[0] == '0') {
		return 0, false
	}
	n, err := strconv.ParseUint(key, 10, 64)
	if err != nil || n >= math.MaxUint32 {
		return 0, false
	}
	return n, true
}

// writeNumber writes a finite number as JSON.stringify does: the shortest form that reads back as the same
// number, in exponent form below 1e-6 and from 1e21, and negative zero as 0.
func writeNumber(b *strings.Builder, f float64) {
	if f == 0 {
		b.WriteByte('0')
		return
	}
	format := byte('f')
	if abs := math.Abs(f); abs < 1e-6 || abs >= 1e21 {
		format = 'e'
	}
	text := strconv.FormatFloat(f, format, -1, 64)
	if format == 'e' {
		// Go writes e-07 and e+21; JavaScript writes e-7 and e+21.
		if n := len(text); n >= 4 && text[n-4] == 'e' && text[n-2] == '0' {
			text = text[:n-2] + text[n-1:]
		}
	}
	b.WriteString(text)
}

// writeQuoted writes s as JavaScript's JSON.stringify quotes a string.
func writeQuoted(b *strings.Builder, s string) {
	const hexDigits = "0123456789abcdef"
	b.WriteByte('"')
	for _, r := range s {
		switch r {
		case '"':
			b.WriteString(`\"`)
		case '\\':
			b.WriteString(`\\`)
		case '\b':
			b.WriteString(`\b`)
		case '\f':
			b.WriteString(`\f`)
		case '\n':
			b.WriteString(`\n`)
		case '\r':
			b.WriteString(`\r`)
		case '\t':
			b.WriteString(`\t`)
		default:
			if r < 0x20 {
				b.WriteString(`\u00`)
				b.WriteByte(hexDigits[r>>4])
				b.WriteByte(hexDigits[r&0xf])
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
}
