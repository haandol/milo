package factory

import (
	"strconv"

	"github.com/haandol/milo/server/internal/jsjson"
)

// YAMLOptions are the options of the `yaml` package's parse that ReadYAML reads with. Keys are always unique
// (parse's uniqueKeys): a mapping that repeats a key is refused.
type YAMLOptions struct {
	// MaxAliasCount is parse's maxAliasCount. Each alias counts the expansions of its anchored node: 1 for a
	// scalar, for a collection the largest count among its items, an alias inside it counting what that alias
	// has expanded so far (so a collection holding no scalar never counts). The text is refused once the
	// aliases of a node have expanded it more than MaxAliasCount times, the node itself counting once; 0 refuses
	// every alias of a node that holds a scalar, and a negative count sets no limit.
	MaxAliasCount int
}

var (
	// DefinitionYAML are the options a factory definition's front matter is read with (uniqueKeys true,
	// maxAliasCount 0).
	DefinitionYAML = YAMLOptions{MaxAliasCount: 0}
	// DefaultYAML are parse's defaults (uniqueKeys true, maxAliasCount 100), as `parse(text, { prettyErrors:
	// false })` reads a text.
	DefaultYAML = YAMLOptions{MaxAliasCount: 100}
)

// ReadYAML reads a text as the `yaml` package's parse does with the options, into the JavaScript value parse
// returns: nil (null, also for a text with no document content), bool, float64 (NaN and the infinities
// included), string (WTF-8, as jsjson keeps JavaScript strings), []any, *jsjson.Object with keys in
// JavaScript's property order, and for a few tags values no JSON type holds: a Buffer (!!binary), a Date
// (!!timestamp), a Set (!!set), a Map (!!omap) and the merge symbol (a !!merge scalar outside a key), which
// PlainValue turns into JSON types. An alias yields its anchored node's value itself, so values are shared and
// a list can hold itself. It returns an error where parse throws: text YAML does not allow, more than one
// document, a repeated key, an alias of no anchor before it, or aliases expanded past MaxAliasCount.
func ReadYAML(text string, options YAMLOptions) (any, error) { return read(text, options) }

// PlainValue is a value ReadYAML returned in JSON types only: every object of no JSON type becomes the plain
// object of its own enumerable properties ({...v}, a Buffer's byte indices and nothing of a Date, Set or
// Map), and a symbol jsjson.Undefined. Sharing and lists that hold themselves are kept.
func PlainValue(v any) any {
	return plain(v, map[any]any{})
}

// listKey identifies a list by its backing array, as an alias shares it.
type listKey struct {
	first *any
	n     int
}

func plain(v any, done map[any]any) any {
	switch v := v.(type) {
	case []any:
		if len(v) == 0 {
			return []any{}
		}
		key := listKey{&v[0], len(v)}
		if out, ok := done[key]; ok {
			return out
		}
		out := make([]any, len(v))
		done[key] = out
		for i, item := range v {
			out[i] = plain(item, done)
		}
		return out
	case *jsjson.Object:
		if out, ok := done[v]; ok {
			return out
		}
		out := jsjson.NewObject()
		done[v] = out
		for _, key := range v.Keys() {
			item, _ := v.Get(key)
			out.Set(key, plain(item, done))
		}
		return out
	case *opaque:
		out := jsjson.NewObject()
		for i, b := range v.bytes {
			out.Set(strconv.Itoa(i), float64(b))
		}
		return out
	case symbol:
		return undefined
	}
	return v
}
