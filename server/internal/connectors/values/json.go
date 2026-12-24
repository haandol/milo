package values

import (
	"errors"
	"math"
	"strconv"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ErrShape is a provider answer whose shape is not the one read: an object, a list of objects, a string or a
// number where the provider documents one. It is not a public failure category, so it reaches people only as
// an internal error, never as the provider's text.
var ErrShape = errors.New("values: provider answer has another shape")

// Object returns the value as a JSON object; anything else, null and lists included, is ErrShape.
func Object(value any) (*jsjson.Object, error) {
	o, ok := value.(*jsjson.Object)
	if !ok || o == nil {
		return nil, ErrShape
	}
	return o, nil
}

// Objects returns the value as a list of JSON objects; anything else is ErrShape.
func Objects(value any) ([]*jsjson.Object, error) {
	list, ok := value.([]any)
	if !ok {
		return nil, ErrShape
	}
	out := make([]*jsjson.Object, 0, len(list))
	for _, item := range list {
		o, err := Object(item)
		if err != nil {
			return nil, err
		}
		out = append(out, o)
	}
	return out, nil
}

// Strings returns the value as a list of strings; anything else is ErrShape.
func Strings(value any) ([]string, error) {
	list, ok := value.([]any)
	if !ok {
		return nil, ErrShape
	}
	out := make([]string, 0, len(list))
	for _, item := range list {
		s, ok := item.(string)
		if !ok {
			return nil, ErrShape
		}
		out = append(out, s)
	}
	return out, nil
}

// String returns the value as a string; anything else is ErrShape.
func String(value any) (string, error) {
	s, ok := value.(string)
	if !ok {
		return "", ErrShape
	}
	return s, nil
}

// Number returns the value as a finite number; anything else is ErrShape.
func Number(value any) (float64, error) {
	n, ok := value.(float64)
	if !ok || math.IsInf(n, 0) || math.IsNaN(n) {
		return 0, ErrShape
	}
	return n, nil
}

// Child returns the member `key` as an object when it is a truthy object or list (a list is ErrShape), and an
// empty object when it is absent or anything else.
func Child(o *jsjson.Object, key string) (*jsjson.Object, error) {
	value, _ := o.Get(key)
	switch v := value.(type) {
	case *jsjson.Object:
		if v != nil {
			return v, nil
		}
	case []any:
		return nil, ErrShape
	}
	return jsjson.NewObject(), nil
}

// Member returns the member `key`, or Undefined when the object (which may be nil) has none.
func Member(o *jsjson.Object, key string) any {
	if value, ok := o.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

// IsNullish reports JavaScript's null or undefined.
func IsNullish(value any) bool {
	switch value.(type) {
	case nil, jsjson.Undefined:
		return true
	}
	return false
}

// JSNumber converts a JSON value as JavaScript's Number(value) does.
func JSNumber(value any) float64 {
	switch v := value.(type) {
	case nil:
		return 0
	case jsjson.Undefined:
		return math.NaN()
	case bool:
		if v {
			return 1
		}
		return 0
	case float64:
		return v
	case string:
		return stringNumber(v)
	case []any:
		return stringNumber(js.String(v))
	default:
		return math.NaN()
	}
}

func stringNumber(s string) float64 {
	s = jsjson.Trim(s)
	if s == "" {
		return 0
	}
	switch s {
	case "Infinity", "+Infinity":
		return math.Inf(1)
	case "-Infinity":
		return math.Inf(-1)
	}
	if len(s) > 2 && s[0] == '0' {
		base := 0
		switch s[1] {
		case 'x', 'X':
			base = 16
		case 'o', 'O':
			base = 8
		case 'b', 'B':
			base = 2
		}
		if base != 0 {
			n, err := strconv.ParseUint(s[2:], base, 64)
			if err != nil {
				return math.NaN()
			}
			return float64(n)
		}
	}
	for _, c := range s {
		if !(c >= '0' && c <= '9') && c != '.' && c != 'e' && c != 'E' && c != '+' && c != '-' {
			return math.NaN()
		}
	}
	n, err := strconv.ParseFloat(s, 64)
	if err != nil {
		var numErr *strconv.NumError
		if errors.As(err, &numErr) && errors.Is(numErr.Err, strconv.ErrRange) {
			return n
		}
		return math.NaN()
	}
	return n
}
