package js

import (
	"math"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// ObjectValues is what Object.values gives for a JSON value: an object's values in property order, an array's
// elements, a string's UTF-16 code units, and nothing for a number, a boolean or null.
func ObjectValues(value any) []any {
	switch v := value.(type) {
	case *jsjson.Object:
		items := make([]any, 0, v.Len())
		for _, key := range v.Keys() {
			item, _ := v.Get(key)
			items = append(items, item)
		}
		return items
	case []any:
		return v
	case string:
		units := jsjson.ToUTF16(v)
		items := make([]any, len(units))
		for i, unit := range units {
			items[i] = jsjson.FromUTF16([]uint16{unit})
		}
		return items
	}
	return nil
}

// String converts a JSON value as JavaScript's String(value) does: NaN and the infinities by name, an array as
// its elements joined with commas (null and undefined as nothing), an object as "[object Object]".
func String(value any) string {
	switch v := value.(type) {
	case nil:
		return "null"
	case jsjson.Undefined:
		return "undefined"
	case bool:
		if v {
			return "true"
		}
		return "false"
	case float64:
		switch {
		case math.IsNaN(v):
			return "NaN"
		case math.IsInf(v, 1):
			return "Infinity"
		case math.IsInf(v, -1):
			return "-Infinity"
		}
		return jsjson.FormatNumber(v)
	case string:
		return v
	case []any:
		parts := make([]string, len(v))
		for i, item := range v {
			switch item.(type) {
			case nil, jsjson.Undefined:
			default:
				parts[i] = String(item)
			}
		}
		return strings.Join(parts, ",")
	}
	return "[object Object]"
}
