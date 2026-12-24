package profiledomain

import (
	"math"
	"math/big"
	"strconv"
	"strings"
	"unicode/utf16"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The template engine works on JavaScript values, as the engine the TypeScript server used does, so a body
// renders to the same text in both languages. A value is one of:
//
//   - nil: undefined
//   - jsNull: null
//   - bool, float64 (every number), string (a JavaScript string kept as WTF-8, see jsjson)
//   - *jsArray: an array, compared by identity
//   - *jsjson.Object: a plain object, compared by identity
//   - *drop: one of the engine's own objects (nil, empty, blank and the loop records)

type nullValue struct{}

var jsNull = &nullValue{}

type jsArray struct{ items []any }

func newArray(items ...any) *jsArray {
	if items == nil {
		items = []any{}
	}
	return &jsArray{items: items}
}

type dropKind int

const (
	dropNil dropKind = iota
	dropEmpty
	dropBlank
	dropForloop
	dropTablerow
)

// drop is one of the engine's objects: the `nil`, `empty` and `blank` literals and the `forloop` and
// `tablerowloop` records. A loop record's own properties are i, length, name (and cols for a table row).
type drop struct {
	kind   dropKind
	i      float64
	length float64
	name   string
	cols   any
}

// The literals are one object each, as the engine shares them.
var (
	nilDrop   = &drop{kind: dropNil}
	emptyDrop = &drop{kind: dropEmpty}
	blankDrop = &drop{kind: dropBlank}
)

func isNil(v any) bool { return v == nil || v == jsNull }

// isObject is JavaScript's object type test: arrays, plain objects and drops.
func isObject(v any) bool {
	switch v.(type) {
	case *jsArray, *jsjson.Object, *drop:
		return true
	}
	return false
}

func isComparable(v any) bool {
	d, ok := v.(*drop)
	return ok && (d.kind == dropNil || d.kind == dropEmpty || d.kind == dropBlank)
}

func isEmptyDrop(v any) bool {
	d, ok := v.(*drop)
	return ok && (d.kind == dropEmpty || d.kind == dropBlank)
}

// toValue is the engine's toValue: a drop reads as its valueOf().
func toValue(v any) any {
	d, ok := v.(*drop)
	if !ok {
		return v
	}
	switch d.kind {
	case dropNil:
		return jsNull
	case dropEmpty, dropBlank:
		return ""
	}
	text, _ := jsonStringify(d, "")
	return text
}

// truthy is JavaScript's ToBoolean.
func truthy(v any) bool {
	switch x := v.(type) {
	case nil, *nullValue:
		return false
	case bool:
		return x
	case float64:
		return x != 0 && !math.IsNaN(x)
	case string:
		return x != ""
	}
	return true
}

// falsy is the engine's falsiness: only false, undefined and null.
func falsy(v any) bool {
	v = toValue(v)
	b, ok := v.(bool)
	return (ok && !b) || isNil(v)
}

// toPrimitive is JavaScript's ToPrimitive for these values; hint is "number", "string" or "default".
func toPrimitive(v any, hint string) any {
	switch x := v.(type) {
	case *jsArray:
		return arrayJoin(x, ",")
	case *jsjson.Object:
		return "[object Object]"
	case *drop:
		if hint == "string" {
			return "[object Object]"
		}
		return toValue(x)
	}
	return v
}

// toNumber is JavaScript's ToNumber.
func toNumber(v any) float64 {
	switch x := v.(type) {
	case nil:
		return math.NaN()
	case *nullValue:
		return 0
	case bool:
		if x {
			return 1
		}
		return 0
	case float64:
		return x
	case string:
		return stringToNumber(x)
	}
	return toNumber(toPrimitive(v, "number"))
}

// liquidNumber is the engine's toNumber: +toValue(v) || 0.
func liquidNumber(v any) float64 {
	n := toNumber(toValue(v))
	if n == 0 || math.IsNaN(n) {
		return 0
	}
	return n
}

// stringToNumber is JavaScript's StringToNumber.
func stringToNumber(s string) float64 {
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
			n, ok := new(big.Int).SetString(s[2:], base)
			if !ok || strings.ContainsAny(s[2:], "_+-") {
				return math.NaN()
			}
			f, _ := new(big.Float).SetInt(n).Float64()
			return f
		}
	}
	if !decimalLiteral(s) {
		return math.NaN()
	}
	f, err := strconv.ParseFloat(s, 64)
	if err != nil {
		if ne, ok := err.(*strconv.NumError); ok && ne.Err == strconv.ErrRange {
			return f
		}
		return math.NaN()
	}
	return f
}

// decimalLiteral reports whether s is a StrDecimalLiteral without the infinities: [+-] digits [. digits]
// [e [+-] digits], with at least one digit before the exponent.
func decimalLiteral(s string) bool {
	i := 0
	if i < len(s) && (s[i] == '+' || s[i] == '-') {
		i++
	}
	digits := 0
	for i < len(s) && s[i] >= '0' && s[i] <= '9' {
		i++
		digits++
	}
	if i < len(s) && s[i] == '.' {
		i++
		for i < len(s) && s[i] >= '0' && s[i] <= '9' {
			i++
			digits++
		}
	}
	if digits == 0 {
		return false
	}
	if i < len(s) && (s[i] == 'e' || s[i] == 'E') {
		i++
		if i < len(s) && (s[i] == '+' || s[i] == '-') {
			i++
		}
		exp := 0
		for i < len(s) && s[i] >= '0' && s[i] <= '9' {
			i++
			exp++
		}
		if exp == 0 {
			return false
		}
	}
	return i == len(s)
}

// numberString is JavaScript's Number#toString.
func numberString(f float64) string {
	switch {
	case math.IsNaN(f):
		return "NaN"
	case math.IsInf(f, 1):
		return "Infinity"
	case math.IsInf(f, -1):
		return "-Infinity"
	}
	return jsjson.FormatNumber(f)
}

// toStr is JavaScript's ToString (String(v)).
func toStr(v any) string {
	switch x := v.(type) {
	case nil:
		return "undefined"
	case *nullValue:
		return "null"
	case bool:
		if x {
			return "true"
		}
		return "false"
	case float64:
		return numberString(x)
	case string:
		return x
	}
	return toStr(toPrimitive(v, "string"))
}

// arrayJoin is Array#join: undefined and null elements are empty.
func arrayJoin(a *jsArray, sep string) string {
	var b strings.Builder
	for i, item := range a.items {
		if i > 0 {
			b.WriteString(sep)
		}
		if !isNil(item) {
			b.WriteString(toStr(item))
		}
	}
	return b.String()
}

// stringify is the engine's stringify: nothing for undefined and null, an array's elements run together.
func stringify(v any) string {
	v = toValue(v)
	switch x := v.(type) {
	case string:
		return x
	case nil, *nullValue:
		return ""
	case *jsArray:
		var b strings.Builder
		for _, item := range x.items {
			b.WriteString(stringify(item))
		}
		return b.String()
	}
	return toStr(v)
}

// lessThan is JavaScript's abstract relational comparison x < y: true, false, or undefined (ok false) when a
// number is NaN.
func lessThan(x, y any) (less bool, ok bool) {
	px, py := toPrimitive(x, "number"), toPrimitive(y, "number")
	sx, xs := px.(string)
	sy, ys := py.(string)
	if xs && ys {
		return js.CompareUTF16(sx, sy) < 0, true
	}
	nx, ny := toNumber(px), toNumber(py)
	if math.IsNaN(nx) || math.IsNaN(ny) {
		return false, false
	}
	return nx < ny, true
}

func jsLess(x, y any) bool { less, _ := lessThan(x, y); return less }

func jsGreater(x, y any) bool { less, _ := lessThan(y, x); return less }

func jsLessEqual(x, y any) bool {
	greater, ok := lessThan(y, x)
	return ok && !greater
}

func jsGreaterEqual(x, y any) bool {
	less, ok := lessThan(x, y)
	return ok && !less
}

// strictEquals is JavaScript's ===.
func strictEquals(a, b any) bool {
	switch x := a.(type) {
	case nil:
		return b == nil
	case float64:
		y, ok := b.(float64)
		return ok && x == y
	case string:
		y, ok := b.(string)
		return ok && x == y
	case bool:
		y, ok := b.(bool)
		return ok && x == y
	}
	return a == b
}

// sameValueZero is the equality of a Set or a Map key: === except that NaN equals NaN.
func sameValueZero(a, b any) bool {
	if x, ok := a.(float64); ok {
		if y, ok := b.(float64); ok && math.IsNaN(x) && math.IsNaN(y) {
			return true
		}
	}
	return strictEquals(a, b)
}

// jsAdd is JavaScript's + operator.
func jsAdd(a, b any) any {
	pa, pb := toPrimitive(a, "default"), toPrimitive(b, "default")
	_, as := pa.(string)
	_, bs := pb.(string)
	if as || bs {
		return toStr(pa) + toStr(pb)
	}
	return toNumber(pa) + toNumber(pb)
}

// toIntegerOrInfinity is JavaScript's ToIntegerOrInfinity.
func toIntegerOrInfinity(v any) float64 {
	n := toNumber(v)
	if math.IsNaN(n) {
		return 0
	}
	return math.Trunc(n)
}

// relativeIndex resolves a slice bound against length, as Array#slice and String#slice do.
func relativeIndex(v any, length int, fallback int) int {
	if v == nil {
		return fallback
	}
	n := toIntegerOrInfinity(v)
	if n < 0 {
		n += float64(length)
		if n < 0 {
			return 0
		}
		return int(n)
	}
	if n > float64(length) {
		return length
	}
	return int(n)
}

// sliceArray is Array#slice(start, end).
func sliceArray(a *jsArray, start, end any) *jsArray {
	n := len(a.items)
	from := relativeIndex(start, n, 0)
	to := relativeIndex(end, n, n)
	if to <= from {
		return newArray()
	}
	return newArray(append([]any(nil), a.items[from:to]...)...)
}

func u16(s string) []uint16 { return jsjson.ToUTF16(s) }

func fromU16(u []uint16) string { return jsjson.FromUTF16(u) }

func length16(s string) int { return jsjson.Length(s) }

// codePointAt reads the code point at a UTF-16 index, as String#codePointAt does.
func codePointAt(u []uint16, i int) rune {
	c := rune(u[i])
	if c >= 0xD800 && c <= 0xDBFF && i+1 < len(u) && u[i+1] >= 0xDC00 && u[i+1] <= 0xDFFF {
		return utf16.DecodeRune(c, rune(u[i+1]))
	}
	return c
}

// indexUnits is String#indexOf over code units from a position.
func indexUnits(s, sub []uint16, from int) int {
	if from < 0 {
		from = 0
	}
	if len(sub) == 0 {
		if from > len(s) {
			return len(s)
		}
		return from
	}
	for i := from; i+len(sub) <= len(s); i++ {
		if equalUnits(s[i:i+len(sub)], sub) {
			return i
		}
	}
	return -1
}

func lastIndexUnits(s, sub []uint16) int {
	for i := len(s) - len(sub); i >= 0; i-- {
		if equalUnits(s[i:i+len(sub)], sub) {
			return i
		}
	}
	return -1
}

func equalUnits(a, b []uint16) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

// splitString is String#split with a string separator: an empty separator splits into code units.
func splitString(s, sep string) []string {
	us, usep := u16(s), u16(sep)
	if len(usep) == 0 {
		parts := make([]string, len(us))
		for i := range us {
			parts[i] = fromU16(us[i : i+1])
		}
		return parts
	}
	var parts []string
	start := 0
	for {
		i := indexUnits(us, usep, start)
		if i < 0 {
			break
		}
		parts = append(parts, fromU16(us[start:i]))
		start = i + len(usep)
	}
	return append(parts, fromU16(us[start:]))
}

func stringsToArray(parts []string) *jsArray {
	items := make([]any, len(parts))
	for i, p := range parts {
		items[i] = p
	}
	return newArray(items...)
}

// hasOwn reports whether v has the own property key, as Object.hasOwn does.
func hasOwn(v any, key string) bool {
	switch x := v.(type) {
	case string:
		if key == "length" {
			return true
		}
		i, ok := arrayIndex(key)
		return ok && i < length16(x)
	case *jsArray:
		if key == "length" {
			return true
		}
		i, ok := arrayIndex(key)
		return ok && i < len(x.items)
	case *jsjson.Object:
		return x.Has(key)
	case *drop:
		switch key {
		case "i", "length", "name":
			return x.kind == dropForloop || x.kind == dropTablerow
		case "cols":
			return x.kind == dropTablerow
		}
	}
	return false
}

// getOwn reads an own property; undefined when there is none.
func getOwn(v any, key string) any {
	switch x := v.(type) {
	case string:
		if key == "length" {
			return float64(length16(x))
		}
		if i, ok := arrayIndex(key); ok {
			u := u16(x)
			if i < len(u) {
				return fromU16(u[i : i+1])
			}
		}
	case *jsArray:
		if key == "length" {
			return float64(len(x.items))
		}
		if i, ok := arrayIndex(key); ok && i < len(x.items) {
			return x.items[i]
		}
	case *jsjson.Object:
		value, _ := x.Get(key)
		return value
	case *drop:
		if !hasOwn(x, key) {
			return nil
		}
		switch key {
		case "i":
			return x.i
		case "length":
			return x.length
		case "name":
			return x.name
		case "cols":
			return x.cols
		}
	}
	return nil
}

// arrayIndex reads a canonical array index key.
func arrayIndex(key string) (int, bool) {
	if key == "" || len(key) > 10 || (len(key) > 1 && key[0] == '0') {
		return 0, false
	}
	n := 0
	for i := 0; i < len(key); i++ {
		if key[i] < '0' || key[i] > '9' {
			return 0, false
		}
		n = n*10 + int(key[i]-'0')
	}
	if n >= 1<<32-1 {
		return 0, false
	}
	return n, true
}

// propertyKey is JavaScript's ToPropertyKey.
func propertyKey(v any) string { return toStr(toPrimitive(v, "string")) }

// objectKeys is Object.keys: own enumerable string keys in property order.
func objectKeys(v any) []string {
	switch x := v.(type) {
	case string:
		keys := make([]string, length16(x))
		for i := range keys {
			keys[i] = strconv.Itoa(i)
		}
		return keys
	case *jsArray:
		keys := make([]string, len(x.items))
		for i := range keys {
			keys[i] = strconv.Itoa(i)
		}
		return keys
	case *jsjson.Object:
		return x.Keys()
	case *drop:
		switch x.kind {
		case dropForloop:
			return []string{"i", "length", "name"}
		case dropTablerow:
			return []string{"i", "length", "name", "cols"}
		}
	}
	return nil
}

// Object.prototype's members, which every object here inherits.
var objectPrototype = map[string]bool{
	"constructor": true, "__defineGetter__": true, "__defineSetter__": true, "hasOwnProperty": true,
	"__lookupGetter__": true, "__lookupSetter__": true, "isPrototypeOf": true, "propertyIsEnumerable": true,
	"toString": true, "valueOf": true, "__proto__": true, "toLocaleString": true,
}

// The methods a drop's class gives it.
var (
	comparableMethods = map[string]bool{"equals": true, "gt": true, "geq": true, "lt": true, "leq": true,
		"valueOf": true, "liquidMethodMissing": true}
	forloopMethods = map[string]bool{"next": true, "index0": true, "index": true, "first": true, "last": true,
		"rindex": true, "rindex0": true, "valueOf": true, "liquidMethodMissing": true}
	tablerowMethods = map[string]bool{"row": true, "col0": true, "col": true, "col_first": true,
		"col_last": true}
)

func dropMethod(d *drop, key string) bool {
	switch d.kind {
	case dropForloop:
		return forloopMethods[key]
	case dropTablerow:
		return forloopMethods[key] || tablerowMethods[key]
	}
	return comparableMethods[key]
}
