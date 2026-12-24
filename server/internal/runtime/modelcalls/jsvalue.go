package modelcalls

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"math"
	"sort"
	"strconv"
	"strings"
	"unicode/utf16"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The recorder reads untrusted provider JSON the way a JavaScript runtime does, so what it records is the same
// whichever language runs it: objects keep their key order, numbers are doubles, and a value it records as
// JSON is serialized as JavaScript's JSON.stringify would. Values are nil (null), bool, float64, string,
// []any and *object.

// object is a JSON object with JavaScript's property order.
type object struct {
	keys   []string
	values map[string]any
}

func (o *object) set(key string, value any) {
	if _, ok := o.values[key]; !ok {
		o.keys = append(o.keys, key)
	}
	o.values[key] = value
}

// get reads a property; a value that is not an object has none of the properties the recorder reads.
func get(value any, key string) (any, bool) {
	o, ok := value.(*object)
	if !ok {
		return nil, false
	}
	v, ok := o.values[key]
	return v, ok
}

// property reads a property, nil when it is missing or null.
func property(value any, key string) any {
	v, _ := get(value, key)
	return v
}

var errTrailing = errors.New("unexpected data after the JSON value")

// parseJSON parses a JSON text as JavaScript's JSON.parse does.
func parseJSON(text string) (any, error) {
	decoder := json.NewDecoder(strings.NewReader(text))
	decoder.UseNumber()
	value, err := decodeValue(decoder)
	if err != nil {
		return nil, err
	}
	if _, err := decoder.Token(); err != io.EOF {
		return nil, errTrailing
	}
	return value, nil
}

func decodeValue(decoder *json.Decoder) (any, error) {
	token, err := decoder.Token()
	if err != nil {
		return nil, err
	}
	switch t := token.(type) {
	case json.Delim:
		switch t {
		case '{':
			o := &object{values: map[string]any{}}
			for decoder.More() {
				key, err := decoder.Token()
				if err != nil {
					return nil, err
				}
				value, err := decodeValue(decoder)
				if err != nil {
					return nil, err
				}
				o.set(key.(string), value)
			}
			if _, err := decoder.Token(); err != nil {
				return nil, err
			}
			return o, nil
		case '[':
			items := []any{}
			for decoder.More() {
				value, err := decodeValue(decoder)
				if err != nil {
					return nil, err
				}
				items = append(items, value)
			}
			if _, err := decoder.Token(); err != nil {
				return nil, err
			}
			return items, nil
		}
		return nil, errTrailing
	case json.Number:
		// A number past a double's range is Infinity, as in JavaScript.
		f, err := strconv.ParseFloat(string(t), 64)
		if err != nil && !errors.Is(err, strconv.ErrRange) {
			return nil, err
		}
		return f, nil
	default:
		return t, nil
	}
}

// truthy is JavaScript's boolean conversion of a JSON value.
func truthy(value any) bool {
	switch v := value.(type) {
	case nil:
		return false
	case bool:
		return v
	case float64:
		return v != 0 && !math.IsNaN(v)
	case string:
		return v != ""
	default:
		return true
	}
}

// stringify is JavaScript's JSON.stringify of a JSON value.
func stringify(value any) string {
	var b strings.Builder
	writeJSON(&b, value)
	return b.String()
}

func writeJSON(b *strings.Builder, value any) {
	switch v := value.(type) {
	case nil:
		b.WriteString("null")
	case bool:
		b.WriteString(strconv.FormatBool(v))
	case float64:
		if math.IsInf(v, 0) || math.IsNaN(v) {
			b.WriteString("null")
		} else {
			b.WriteString(numberString(v))
		}
	case string:
		writeQuoted(b, v)
	case []any:
		b.WriteByte('[')
		for i, item := range v {
			if i > 0 {
				b.WriteByte(',')
			}
			writeJSON(b, item)
		}
		b.WriteByte(']')
	case *object:
		b.WriteByte('{')
		for i, key := range propertyOrder(v.keys) {
			if i > 0 {
				b.WriteByte(',')
			}
			writeQuoted(b, key)
			b.WriteByte(':')
			writeJSON(b, v.values[key])
		}
		b.WriteByte('}')
	}
}

// propertyOrder is JavaScript's own-property order: array indices ascending, then the rest as inserted.
func propertyOrder(keys []string) []string {
	var indices, names []string
	for _, key := range keys {
		if arrayIndex(key) {
			indices = append(indices, key)
		} else {
			names = append(names, key)
		}
	}
	if len(indices) == 0 {
		return keys
	}
	sort.Slice(indices, func(i, j int) bool {
		a, _ := strconv.ParseUint(indices[i], 10, 32)
		c, _ := strconv.ParseUint(indices[j], 10, 32)
		return a < c
	})
	return append(indices, names...)
}

func arrayIndex(key string) bool {
	if key == "" || (len(key) > 1 && key[0] == '0') {
		return false
	}
	n, err := strconv.ParseUint(key, 10, 32)
	return err == nil && n < math.MaxUint32
}

func writeQuoted(b *strings.Builder, s string) {
	const hex = "0123456789abcdef"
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
				b.WriteByte(hex[r>>4])
				b.WriteByte(hex[r&0xf])
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
}

// numberString is JavaScript's Number.prototype.toString for a finite double.
func numberString(v float64) string {
	if v == 0 {
		return "0"
	}
	sign := ""
	if v < 0 {
		sign, v = "-", -v
	}
	// The shortest digits that round-trip, as d.ddde±x.
	formatted := strconv.FormatFloat(v, 'e', -1, 64)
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
	exp := "+"
	if n-1 < 0 {
		exp = "-"
	}
	exp += strconv.Itoa(abs(n - 1))
	if k == 1 {
		return sign + digits + "e" + exp
	}
	return sign + digits[:1] + "." + digits[1:] + "e" + exp
}

func abs(n int) int {
	if n < 0 {
		return -n
	}
	return n
}

// toString is JavaScript's String() of a property value; a missing one is undefined.
func toString(value any, present bool) string {
	if !present {
		return "undefined"
	}
	switch v := value.(type) {
	case nil:
		return "null"
	case bool:
		return strconv.FormatBool(v)
	case float64:
		switch {
		case math.IsNaN(v):
			return "NaN"
		case math.IsInf(v, 1):
			return "Infinity"
		case math.IsInf(v, -1):
			return "-Infinity"
		}
		return numberString(v)
	case string:
		return v
	case []any:
		parts := make([]string, len(v))
		for i, item := range v {
			if item != nil {
				parts[i] = toString(item, true)
			}
		}
		return strings.Join(parts, ",")
	default:
		return "[object Object]"
	}
}

// prefix keeps at most limit UTF-16 code units of s. A character that would be cut in half is left out,
// because half a surrogate pair is no text.
func prefix(s string, limit int) string {
	n := 0
	for i, r := range s {
		n += utf16.RuneLen(r)
		if n > limit {
			return s[:i]
		}
	}
	return s
}

// invalidPrefix is the length of the maximal subpart of an ill-formed sequence at the start of data: a lead
// byte and the continuation bytes that could still have completed it.
func invalidPrefix(data []byte) int {
	lead := data[0]
	var need int
	lower, upper := byte(0x80), byte(0xbf)
	switch {
	case lead >= 0xc2 && lead <= 0xdf:
		need = 1
	case lead >= 0xe0 && lead <= 0xef:
		need = 2
		if lead == 0xe0 {
			lower = 0xa0
		} else if lead == 0xed {
			upper = 0x9f
		}
	case lead >= 0xf0 && lead <= 0xf4:
		need = 3
		if lead == 0xf0 {
			lower = 0x90
		} else if lead == 0xf4 {
			upper = 0x8f
		}
	default:
		return 1
	}
	i := 1
	for ; i <= need && i < len(data); i++ {
		if data[i] < lower || data[i] > upper {
			break
		}
		lower, upper = 0x80, 0xbf
	}
	return i
}

// utf8Decoder decodes a byte stream in chunks, holding back an incomplete character until its next bytes.
type utf8Decoder struct{ held []byte }

func (d *utf8Decoder) write(chunk []byte) string {
	data := append(d.held, chunk...)
	cut := len(data)
	// An incomplete character at the end may still be completed by the next chunk.
	for back := 1; back <= 3 && back <= len(data); back++ {
		c := data[len(data)-back]
		if c < 0x80 {
			break
		}
		if c >= 0xc0 {
			if !utf8.FullRune(data[len(data)-back:]) && invalidPrefix(data[len(data)-back:]) == back {
				cut = len(data) - back
			}
			break
		}
	}
	d.held = bytes.Clone(data[cut:])
	return jsjson.DecodeUTF8(data[:cut])
}

func (d *utf8Decoder) end() string {
	rest := jsjson.DecodeUTF8(d.held)
	d.held = nil
	return rest
}
