package js

import "github.com/haandol/milo/server/internal/jsjson"

// StrictEqual is JavaScript's === between JSON values: objects and lists are equal only to themselves, and a
// list never compares equal here, since a Go slice has no identity to compare.
func StrictEqual(a, b any) bool {
	switch x := a.(type) {
	case nil:
		return b == nil
	case jsjson.Undefined:
		_, ok := b.(jsjson.Undefined)
		return ok
	case bool:
		y, ok := b.(bool)
		return ok && x == y
	case float64:
		y, ok := b.(float64)
		return ok && x == y
	case string:
		y, ok := b.(string)
		return ok && x == y
	case *jsjson.Object:
		y, ok := b.(*jsjson.Object)
		return ok && x == y
	}
	return false
}
