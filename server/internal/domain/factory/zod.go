package factory

import (
	"math"
	"math/big"
	"regexp"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// A small validator that judges a value exactly as zod 4 does for the schema constructs the definition schema
// uses: the issues, their order, their paths and their English messages, including when a later check still
// runs after an earlier one failed.

type continuation int8

const (
	stops     continuation = iota // zod's continue: undefined (an aborting issue)
	continues                     // continue: true
	aborts                        // continue: false (an explicit abort)
)

type issue struct {
	code    string
	path    []string
	message string
	cont    continuation
	keys    []string
	// byDefault marks a check's issue whose message is zod's default, which the owning schema's own error
	// message replaces.
	byDefault bool
}

type payload struct {
	value   any
	issues  []issue
	aborted bool
}

// abortedFrom is zod's util.aborted: an issue from start on that does not continue.
func (p *payload) abortedFrom(start int) bool {
	if p.aborted {
		return true
	}
	for _, i := range p.issues[start:] {
		if i.cont != continues {
			return true
		}
	}
	return false
}

func (p *payload) explicitlyAborted() bool {
	if p.aborted {
		return true
	}
	for _, i := range p.issues {
		if i.cont == aborts {
			return true
		}
	}
	return false
}

func (p *payload) add(i issue) { p.issues = append(p.issues, i) }

type check struct {
	// when, if set, decides whether the check runs, also after an aborting issue (zod's `when`).
	when func(any) bool
	run  func(p *payload)
	// length is "min" or "max" for a length check, whose bound is bound.
	length string
	bound  int
}

type schemaKind int

const (
	kindOther schemaKind = iota
	kindObject
	kindArray
	kindOptional
	kindNullable
	kindPipe
	kindRecord
)

type field struct {
	key    string
	schema *schema
}

type schema struct {
	kind    schemaKind
	parse   func(p *payload)
	checks  []check
	inner   *schema // optional, nullable: the wrapped schema; pipe: its output schema
	element *schema // array: the item schema; record: the value schema
	shape   []field
	// errorMessage replaces zod's default message of the issues this schema and its checks raise.
	errorMessage string
}

func (s *schema) run(p *payload) {
	start := len(p.issues)
	s.parse(p)
	s.own(p, start)
	if len(s.checks) == 0 {
		return
	}
	aborted := p.abortedFrom(0)
	for _, c := range s.checks {
		if c.when != nil {
			if p.explicitlyAborted() || !c.when(p.value) {
				continue
			}
		} else if aborted {
			continue
		}
		before := len(p.issues)
		c.run(p)
		if len(p.issues) == before {
			continue
		}
		s.own(p, before)
		if !aborted {
			aborted = p.abortedFrom(before)
		}
	}
}

// own gives the issues this schema raised from start on its error message, where it has one.
func (s *schema) own(p *payload, start int) {
	if s.errorMessage == "" {
		return
	}
	for i := start; i < len(p.issues); i++ {
		if p.issues[i].byDefault {
			p.issues[i].message, p.issues[i].byDefault = s.errorMessage, false
		}
	}
}

func (s *schema) with(checks ...check) *schema {
	s.checks = append(s.checks, checks...)
	return s
}

func (s *schema) shapeOf() []field {
	switch s.kind {
	case kindObject:
		return s.shape
	case kindOptional, kindNullable, kindPipe:
		return s.inner.shapeOf()
	}
	return nil
}

func (s *schema) itemShapeOf() []field {
	switch s.kind {
	case kindArray:
		return s.element.shapeOf()
	case kindOptional, kindNullable, kindPipe:
		return s.inner.itemShapeOf()
	}
	return nil
}

// entryShapeOf is the shape of a record's values, where they are objects.
func (s *schema) entryShapeOf() []field {
	switch s.kind {
	case kindRecord:
		return s.element.shapeOf()
	case kindOptional, kindNullable, kindPipe:
		return s.inner.entryShapeOf()
	}
	return nil
}

func fieldOf(shape []field, key string) *schema {
	for _, f := range shape {
		if f.key == key {
			return f.schema
		}
	}
	return nil
}

func prefixed(issues []issue, key string) []issue {
	for i := range issues {
		issues[i].path = append([]string{key}, issues[i].path...)
	}
	return issues
}

func invalidType(expected string, input any) issue {
	return issue{code: "invalid_type", message: "Invalid input: expected " + expected + ", received " + parsedType(input), byDefault: true}
}

// Schemas.

func zString() *schema {
	s := &schema{}
	s.parse = func(p *payload) {
		if _, ok := p.value.(string); !ok {
			p.add(invalidType("string", p.value))
		}
	}
	return s
}

func isFinite(v any) bool {
	f, ok := v.(float64)
	return ok && !math.IsNaN(f) && !math.IsInf(f, 0)
}

func zNumber() *schema {
	s := &schema{}
	s.parse = func(p *payload) {
		if !isFinite(p.value) {
			p.add(invalidType("number", p.value))
		}
	}
	return s
}

func zBoolean() *schema {
	s := &schema{}
	s.parse = func(p *payload) {
		if _, ok := p.value.(bool); !ok {
			p.add(invalidType("boolean", p.value))
		}
	}
	return s
}

// zArray is an array. A list longer than a bound of the array's leading length checks is refused by the
// first such check alone, without reading its items, as zod does.
func zArray(element *schema) *schema {
	s := &schema{kind: kindArray, element: element}
	s.parse = func(p *payload) {
		items, ok := p.value.([]any)
		if !ok {
			p.add(invalidType("array", p.value))
			return
		}
		for _, c := range s.checks {
			if c.length == "" {
				break
			}
			if c.length == "max" && len(items) > c.bound {
				c.run(p)
				p.issues[len(p.issues)-1].cont = aborts
				return
			}
		}
		out := make([]any, len(items))
		for i, item := range items {
			r := &payload{value: item}
			element.run(r)
			p.issues = append(p.issues, prefixed(r.issues, strconv.Itoa(i))...)
			out[i] = r.value
		}
		p.value = out
	}
	return s
}

// zObject is a strict object: a key outside the shape is an unrecognized key.
func zObject(shape ...field) *schema {
	s := &schema{kind: kindObject, shape: shape}
	s.parse = func(p *payload) {
		input := p.value
		if !isMapping(input) {
			p.add(invalidType("object", input))
			return
		}
		keys := ownKeys(input)
		present := map[string]bool{}
		for _, key := range keys {
			present[key] = true
		}
		out := jsjson.NewObject()
		for _, f := range shape {
			optional := f.schema.kind == kindOptional
			if !present[f.key] && optional {
				continue
			}
			r := &payload{value: member(input, f.key)}
			f.schema.run(r)
			p.issues = append(p.issues, prefixed(r.issues, f.key)...)
			if !present[f.key] {
				continue
			}
			out.Set(f.key, r.value)
		}
		var unrecognized []string
		for _, key := range keys {
			if fieldOf(shape, key) == nil {
				unrecognized = append(unrecognized, key)
			}
		}
		if len(unrecognized) > 0 {
			quoted := make([]string, len(unrecognized))
			for i, key := range unrecognized {
				quoted[i] = `"` + key + `"`
			}
			suffix := ""
			if len(unrecognized) > 1 {
				suffix = "s"
			}
			p.add(issue{code: "unrecognized_keys", keys: unrecognized, cont: continues,
				message: "Unrecognized key" + suffix + ": " + strings.Join(quoted, ", ")})
		}
		p.value = out
	}
	return s
}

// zRecord is a record whose keys the key schema checks and may rewrite.
func zRecord(key, value *schema) *schema {
	s := &schema{kind: kindRecord, element: value}
	s.parse = func(p *payload) {
		input, ok := p.value.(*jsjson.Object)
		if !ok {
			p.add(invalidType("record", p.value))
			return
		}
		out := jsjson.NewObject()
		for _, k := range input.Keys() {
			if k == "__proto__" {
				continue
			}
			kr := &payload{value: k}
			key.run(kr)
			if len(kr.issues) > 0 {
				p.add(issue{code: "invalid_key", path: []string{k}, message: "Invalid key in record"})
				continue
			}
			outKey, _ := kr.value.(string)
			if outKey == "__proto__" {
				continue
			}
			item, _ := input.Get(k)
			r := &payload{value: item}
			value.run(r)
			p.issues = append(p.issues, prefixed(r.issues, k)...)
			out.Set(outKey, r.value)
		}
		p.value = out
	}
	return s
}

func zEnum(values ...string) *schema {
	quoted := make([]string, len(values))
	for i, v := range values {
		quoted[i] = `"` + v + `"`
	}
	s := &schema{}
	s.parse = func(p *payload) {
		v, ok := p.value.(string)
		if ok {
			for _, allowed := range values {
				if v == allowed {
					return
				}
			}
		}
		p.add(issue{code: "invalid_value", message: "Invalid option: expected one of " + strings.Join(quoted, "|")})
	}
	return s
}

// zZero is z.literal(0).
func zZero() *schema {
	s := &schema{}
	s.parse = func(p *payload) {
		if f, ok := p.value.(float64); !ok || f != 0 {
			p.add(issue{code: "invalid_value", message: "Invalid input: expected 0"})
		}
	}
	return s
}

func zUnion(options ...*schema) *schema {
	s := &schema{}
	s.parse = func(p *payload) {
		var results []*payload
		for _, option := range options {
			r := &payload{value: p.value}
			option.run(r)
			if len(r.issues) == 0 {
				p.value = r.value
				return
			}
			results = append(results, r)
		}
		var nonaborted []*payload
		for _, r := range results {
			if !r.abortedFrom(0) {
				nonaborted = append(nonaborted, r)
			}
		}
		if len(nonaborted) == 1 {
			p.value = nonaborted[0].value
			p.issues = append(p.issues, nonaborted[0].issues...)
			return
		}
		p.add(issue{code: "invalid_union", message: "Invalid input"})
	}
	return s
}

// zDiscriminated is z.discriminatedUnion(key, ...): the option whose literal the value's key names judges the
// value alone, and a value naming none is refused at the key. options maps each literal to its option.
func zDiscriminated(key string, options map[string]*schema) *schema {
	s := &schema{}
	s.parse = func(p *payload) {
		if !isMapping(p.value) {
			p.add(invalidType("object", p.value))
			return
		}
		if name, ok := member(p.value, key).(string); ok {
			if option, ok := options[name]; ok {
				option.run(p)
				return
			}
		}
		p.add(issue{code: "invalid_union", path: []string{key}, message: "Invalid input"})
	}
	return s
}

func optional(inner *schema) *schema {
	s := &schema{kind: kindOptional, inner: inner}
	s.parse = func(p *payload) {
		if !isUndefined(p.value) {
			inner.run(p)
		}
	}
	return s
}

func nullable(inner *schema) *schema {
	s := &schema{kind: kindNullable, inner: inner}
	s.parse = func(p *payload) {
		if p.value != nil {
			inner.run(p)
		}
	}
	return s
}

// preprocess is z.preprocess: the transform's output goes to the schema.
func preprocess(transform func(any) any, out *schema) *schema {
	s := &schema{kind: kindPipe, inner: out}
	s.parse = func(p *payload) {
		p.value = transform(p.value)
		for _, i := range p.issues {
			if i.code != "unrecognized_keys" {
				p.aborted = true
				return
			}
		}
		out.run(p)
	}
	return s
}

// Checks.

// hasLength is zod's default `when` of a length check: a value that is not nullish and has a length.
func hasLength(v any) bool {
	switch v := v.(type) {
	case string, []any:
		return true
	case *opaque:
		return v.class == "Buffer"
	case *jsjson.Object:
		length, ok := v.Get("length")
		return ok && !isUndefined(length)
	}
	return false
}

// lengthOf is the length a length check compares, with the origin its message names.
func lengthOf(v any, bound int, minimum bool) (float64, string) {
	switch v := v.(type) {
	case string:
		units := jsjson.Length(v)
		if (!minimum && units > bound) || (minimum && units >= bound && units < bound*2) {
			return float64(jsjson.CodePoints(v)), "string"
		}
		return float64(units), "string"
	case []any:
		return float64(len(v)), "array"
	case *opaque:
		return float64(len(v.bytes)), "unknown"
	case *jsjson.Object:
		length, _ := v.Get("length")
		return toNumber(length), "unknown"
	}
	return math.NaN(), "unknown"
}

var sizing = map[string]string{"string": "characters", "array": "items"}

func maxLength(bound int, message string) check {
	return check{length: "max", bound: bound, when: hasLength, run: func(p *payload) {
		length, origin := lengthOf(p.value, bound, false)
		if length <= float64(bound) {
			return
		}
		text := "Too big: expected " + origin + " to be <=" + strconv.Itoa(bound)
		if unit, ok := sizing[origin]; ok {
			text = "Too big: expected " + origin + " to have <=" + strconv.Itoa(bound) + " " + unit
		}
		p.add(customised(issue{code: "too_big", message: text, cont: continues, byDefault: true}, message))
	}}
}

func minLength(bound int, message string) check {
	return check{length: "min", bound: bound, when: hasLength, run: func(p *payload) {
		length, origin := lengthOf(p.value, bound, true)
		if length >= float64(bound) {
			return
		}
		text := "Too small: expected " + origin + " to be >=" + strconv.Itoa(bound)
		if unit, ok := sizing[origin]; ok {
			text = "Too small: expected " + origin + " to have >=" + strconv.Itoa(bound) + " " + unit
		}
		p.add(customised(issue{code: "too_small", message: text, cont: continues, byDefault: true}, message))
	}}
}

func customised(i issue, message string) issue {
	if message != "" {
		i.message, i.byDefault = message, false
	}
	return i
}

func trim() check {
	return check{run: func(p *payload) {
		if s, ok := p.value.(string); ok {
			p.value = jsjson.Trim(s)
		}
	}}
}

// pattern is a regular expression check; source is the JavaScript expression's text, which zod's message
// shows.
func pattern(re *regexp.Regexp, source, message string) check {
	return check{run: func(p *payload) {
		s, _ := p.value.(string)
		if re.MatchString(s) {
			return
		}
		p.add(customised(issue{code: "invalid_format", message: "Invalid string: must match pattern " + source,
			cont: continues, byDefault: true}, message))
	}}
}

func refine(ok func(any) bool, message string) check {
	return check{run: func(p *payload) {
		if !ok(p.value) {
			p.add(issue{code: "custom", message: message, cont: continues})
		}
	}}
}

const maxSafeInteger = 9007199254740991

// integer is zod's .int(): a safe integer.
func integer() check {
	return check{run: func(p *payload) {
		f, _ := p.value.(float64)
		if f != math.Trunc(f) || math.IsInf(f, 0) {
			p.add(issue{code: "invalid_type", message: "Invalid input: expected int, received " + parsedType(p.value), cont: aborts})
			return
		}
		switch {
		case f > maxSafeInteger:
			p.add(issue{code: "too_big", message: "Too big: expected int to be <=9007199254740991", cont: continues, byDefault: true})
		case f < -maxSafeInteger:
			p.add(issue{code: "too_small", message: "Too small: expected int to be >=-9007199254740991", cont: continues, byDefault: true})
		}
	}}
}

func atLeast(bound float64, message string) check {
	return check{run: func(p *payload) {
		if f, _ := p.value.(float64); f >= bound {
			return
		}
		p.add(customised(issue{code: "too_small", message: "Too small: expected number to be >=" + numberString(bound),
			cont: continues, byDefault: true}, message))
	}}
}

func atMost(bound float64, message string) check {
	return check{run: func(p *payload) {
		if f, _ := p.value.(float64); f <= bound {
			return
		}
		p.add(customised(issue{code: "too_big", message: "Too big: expected number to be <=" + numberString(bound),
			cont: continues, byDefault: true}, message))
	}}
}

// toNumber is JavaScript's ToNumber of a JSON value, for a length check on an object with a length key.
func toNumber(v any) float64 {
	switch v := v.(type) {
	case nil:
		return 0
	case bool:
		if v {
			return 1
		}
		return 0
	case float64:
		return v
	case string:
		return stringToNumber(v)
	case []any:
		parts := make([]string, len(v))
		for i, item := range v {
			switch item := item.(type) {
			case nil:
			case string:
				parts[i] = item
			case float64:
				parts[i] = numberString(item)
			case bool:
				parts[i] = strconv.FormatBool(item)
			default:
				return math.NaN()
			}
		}
		return stringToNumber(strings.Join(parts, ","))
	}
	return math.NaN()
}

var (
	decimalNumber = regexp.MustCompile(`^[+-]?(?:Infinity|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)$`)
	radixNumber   = regexp.MustCompile(`^0([xXoObB])([0-9a-fA-F]+)$`)
)

// stringToNumber is Number(s).
func stringToNumber(s string) float64 {
	s = jsjson.Trim(s)
	if s == "" {
		return 0
	}
	if m := radixNumber.FindStringSubmatch(s); m != nil {
		radix := map[byte]int{'x': 16, 'X': 16, 'o': 8, 'O': 8, 'b': 2, 'B': 2}[m[1][0]]
		n, ok := new(big.Int).SetString(m[2], radix)
		if !ok {
			return math.NaN()
		}
		f, _ := new(big.Float).SetInt(n).Float64()
		return f
	}
	if !decimalNumber.MatchString(s) {
		return math.NaN()
	}
	switch strings.TrimLeft(s, "+-") {
	case "Infinity":
		if s[0] == '-' {
			return math.Inf(-1)
		}
		return math.Inf(1)
	}
	f, _ := strconv.ParseFloat(s, 64)
	return f
}
