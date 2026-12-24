package factory

import (
	"math"
	"strconv"

	"github.com/haandol/milo/server/internal/jsjson"
)

// Front matter is read into JavaScript values as the TypeScript server holds them: nil (null), bool, float64,
// string (WTF-8, as jsjson keeps JavaScript strings), []any, *jsjson.Object, or *opaque for the objects of no
// JSON type that a YAML tag can produce. jsjson.Undefined is an absent value.

// opaque is an object a YAML tag makes that is neither a plain object nor an array: a Buffer (!!binary), a
// Date (!!timestamp), a Set (!!set) or a Map (!!omap). Only a Buffer has own enumerable keys (its byte indices)
// and a length.
type opaque struct {
	class string
	bytes []byte
}

var undefined = jsjson.Undefined{}

func isUndefined(v any) bool { _, ok := v.(jsjson.Undefined); return ok }

// isMapping is `typeof v === 'object' && v !== null && !Array.isArray(v)`.
func isMapping(v any) bool {
	switch v.(type) {
	case *jsjson.Object, *opaque:
		return true
	}
	return false
}

// ownKeys are Object.keys(v) of an object or an array.
func ownKeys(v any) []string {
	switch v := v.(type) {
	case *jsjson.Object:
		return v.Keys()
	case *opaque:
		keys := make([]string, len(v.bytes))
		for i := range v.bytes {
			keys[i] = strconv.Itoa(i)
		}
		return keys
	case []any:
		keys := make([]string, len(v))
		for i := range v {
			keys[i] = strconv.Itoa(i)
		}
		return keys
	}
	return nil
}

// member is v[key] of an object's own key, or undefined.
func member(v any, key string) any {
	switch v := v.(type) {
	case *jsjson.Object:
		if item, ok := v.Get(key); ok {
			return item
		}
	case *opaque:
		if i, err := strconv.Atoi(key); err == nil && i >= 0 && i < len(v.bytes) && strconv.Itoa(i) == key {
			return float64(v.bytes[i])
		}
	}
	return undefined
}

// spread is {...v}: a plain object of v's own enumerable keys.
func spread(v any) *jsjson.Object {
	if o, ok := v.(*jsjson.Object); ok {
		return o.Clone()
	}
	copy := jsjson.NewObject()
	for _, key := range ownKeys(v) {
		copy.Set(key, member(v, key))
	}
	return copy
}

// parsedType is the type name zod's messages give a received value.
func parsedType(v any) string {
	switch v := v.(type) {
	case jsjson.Undefined:
		return "undefined"
	case nil:
		return "null"
	case bool:
		return "boolean"
	case string:
		return "string"
	case float64:
		switch {
		case math.IsNaN(v):
			return "NaN"
		case math.IsInf(v, 1):
			return "Infinity"
		case math.IsInf(v, -1):
			return "-Infinity"
		}
		return "number"
	case []any:
		return "array"
	case *opaque:
		return v.class
	case symbol:
		return "symbol"
	}
	return "object"
}

// numberString is String(n).
func numberString(n float64) string {
	switch {
	case math.IsNaN(n):
		return "NaN"
	case math.IsInf(n, 1):
		return "Infinity"
	case math.IsInf(n, -1):
		return "-Infinity"
	}
	return jsjson.FormatNumber(n)
}

// prefixCodePoints is Array.from(s).slice(0, n).join(”).
func prefixCodePoints(s string, n int) string {
	for i, count := 0, 0; i < len(s); count++ {
		if count == n {
			return s[:i]
		}
		_, size := jsjson.DecodeRune(s, i)
		i += size
	}
	return s
}
