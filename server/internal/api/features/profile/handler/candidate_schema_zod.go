package profilehandler

import (
	"math"
	"regexp"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// A small validator that judges a JSON value exactly as zod 4 does for the schema constructs the profile
// candidate schema uses: the issues, their order, their paths and their English messages, including when a
// later check still runs after an earlier one failed, and the parsed output. The definition parser has its own
// emulator for the definition schema (server/internal/domain/factory), private to that package; this one
// follows it for the constructs both use.

type zContinuation int8

const (
	zStops     zContinuation = iota // zod's continue: undefined (an aborting issue)
	zContinues                      // continue: true
	zAborts                         // continue: false (an explicit abort)
)

type zIssue struct {
	path    []string
	message string
	cont    zContinuation
	// byDefault marks an issue whose message is zod's default, which the owning schema's own error message
	// replaces.
	byDefault bool
}

type zPayload struct {
	value  any
	issues []zIssue
}

// abortedFrom is zod's util.aborted: an issue from start on that does not continue.
func (p *zPayload) abortedFrom(start int) bool {
	for _, i := range p.issues[start:] {
		if i.cont != zContinues {
			return true
		}
	}
	return false
}

func (p *zPayload) explicitlyAborted() bool {
	for _, i := range p.issues {
		if i.cont == zAborts {
			return true
		}
	}
	return false
}

func (p *zPayload) add(i zIssue) { p.issues = append(p.issues, i) }

type zCheck struct {
	// when, if set, decides whether the check runs, also after an aborting issue (zod's `when`).
	when func(any) bool
	run  func(p *zPayload)
	// length is "min" or "max" for a length check, whose bound is bound.
	length string
	bound  int
}

type zKind int

const (
	zKindOther zKind = iota
	zKindOptional
)

type zField struct {
	key    string
	schema *zSchema
}

type zSchema struct {
	kind   zKind
	parse  func(p *zPayload)
	checks []zCheck
	// errorMessage replaces zod's default message of the issues this schema and its checks raise.
	errorMessage string
}

func (s *zSchema) run(p *zPayload) {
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
func (s *zSchema) own(p *zPayload, start int) {
	if s.errorMessage == "" {
		return
	}
	for i := start; i < len(p.issues); i++ {
		if p.issues[i].byDefault {
			p.issues[i].message, p.issues[i].byDefault = s.errorMessage, false
		}
	}
}

func (s *zSchema) with(checks ...zCheck) *zSchema {
	s.checks = append(s.checks, checks...)
	return s
}

func zPrefixed(issues []zIssue, key string) []zIssue {
	for i := range issues {
		issues[i].path = append([]string{key}, issues[i].path...)
	}
	return issues
}

func zUndefined(v any) bool { _, ok := v.(jsjson.Undefined); return ok }

// zParsedType is the type name zod's invalid_type message gives a received value.
func zParsedType(v any) string {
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
	}
	return "object"
}

func zInvalidType(expected string, input any) zIssue {
	return zIssue{message: "Invalid input: expected " + expected + ", received " + zParsedType(input), byDefault: true}
}

func zString() *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		if _, ok := p.value.(string); !ok {
			p.add(zInvalidType("string", p.value))
		}
	}
	return s
}

func zNumber() *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		f, ok := p.value.(float64)
		if !ok || math.IsNaN(f) || math.IsInf(f, 0) {
			p.add(zInvalidType("number", p.value))
		}
	}
	return s
}

func zBoolean() *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		if _, ok := p.value.(bool); !ok {
			p.add(zInvalidType("boolean", p.value))
		}
	}
	return s
}

// zArray is an array. A list longer than a bound of the array's leading length checks is refused by the
// first such check alone, without reading its items, as zod does.
func zArray(element *zSchema) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		items, ok := p.value.([]any)
		if !ok {
			p.add(zInvalidType("array", p.value))
			return
		}
		for _, c := range s.checks {
			if c.length == "" {
				break
			}
			if c.length == "max" && len(items) > c.bound {
				c.run(p)
				p.issues[len(p.issues)-1].cont = zAborts
				return
			}
		}
		out := make([]any, len(items))
		for i, item := range items {
			r := &zPayload{value: item}
			element.run(r)
			p.issues = append(p.issues, zPrefixed(r.issues, strconv.Itoa(i))...)
			out[i] = r.value
		}
		p.value = out
	}
	return s
}

// zObject is a strict object: a key outside the shape is an unrecognized key, reported after the shape's
// issues. The output holds the shape's keys the input has, in the shape's order.
func zObject(shape ...zField) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		input, ok := p.value.(*jsjson.Object)
		if !ok {
			p.add(zInvalidType("object", p.value))
			return
		}
		out := jsjson.NewObject()
		declared := map[string]bool{}
		for _, f := range shape {
			declared[f.key] = true
			item, present := input.Get(f.key)
			if !present && f.schema.kind == zKindOptional {
				continue
			}
			if !present {
				item = jsjson.Undefined{}
			}
			r := &zPayload{value: item}
			f.schema.run(r)
			p.issues = append(p.issues, zPrefixed(r.issues, f.key)...)
			if present && f.key != "__proto__" {
				out.Set(f.key, r.value)
			}
		}
		var unrecognized []string
		for _, key := range input.Keys() {
			if !declared[key] {
				unrecognized = append(unrecognized, `"`+key+`"`)
			}
		}
		if len(unrecognized) > 0 {
			suffix := ""
			if len(unrecognized) > 1 {
				suffix = "s"
			}
			p.add(zIssue{cont: zContinues, message: "Unrecognized key" + suffix + ": " + strings.Join(unrecognized, ", ")})
		}
		p.value = out
	}
	return s
}

// zRecord is a record of string keys (which never fail) and values the value schema checks, in the input's key
// order; a __proto__ key is left out.
func zRecord(value *zSchema) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		input, ok := p.value.(*jsjson.Object)
		if !ok {
			p.add(zInvalidType("record", p.value))
			return
		}
		out := jsjson.NewObject()
		for _, k := range input.Keys() {
			if k == "__proto__" {
				continue
			}
			item, _ := input.Get(k)
			r := &zPayload{value: item}
			value.run(r)
			p.issues = append(p.issues, zPrefixed(r.issues, k)...)
			out.Set(k, r.value)
		}
		p.value = out
	}
	return s
}

func zEnum(values ...string) *zSchema {
	quoted := make([]string, len(values))
	for i, v := range values {
		quoted[i] = `"` + v + `"`
	}
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		if v, ok := p.value.(string); ok {
			for _, allowed := range values {
				if v == allowed {
					return
				}
			}
		}
		p.add(zIssue{message: "Invalid option: expected one of " + strings.Join(quoted, "|")})
	}
	return s
}

// zLiteral is z.literal of a string.
func zLiteral(value string) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		if v, ok := p.value.(string); !ok || v != value {
			p.add(zIssue{message: "Invalid input: expected " + string(jsjson.MustStringify(value))})
		}
	}
	return s
}

func zUnion(options ...*zSchema) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		var results []*zPayload
		for _, option := range options {
			r := &zPayload{value: p.value}
			option.run(r)
			if len(r.issues) == 0 {
				p.value = r.value
				return
			}
			results = append(results, r)
		}
		var nonaborted []*zPayload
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
		p.add(zIssue{message: "Invalid input"})
	}
	return s
}

// zDiscriminated is z.discriminatedUnion(key, ...): the option whose literal the value's key names judges the
// value alone, and a value naming none is refused at the key. options maps each literal to its option.
func zDiscriminated(key string, options map[string]*zSchema) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		input, ok := p.value.(*jsjson.Object)
		if !ok {
			p.add(zInvalidType("object", p.value))
			return
		}
		if item, ok := input.Get(key); ok {
			if name, ok := item.(string); ok {
				if option, ok := options[name]; ok {
					option.run(p)
					return
				}
			}
		}
		p.add(zIssue{path: []string{key}, message: "Invalid input"})
	}
	return s
}

func zOptional(inner *zSchema) *zSchema {
	s := &zSchema{kind: zKindOptional}
	s.parse = func(p *zPayload) {
		if !zUndefined(p.value) {
			inner.run(p)
		}
	}
	return s
}

func zNullable(inner *zSchema) *zSchema {
	s := &zSchema{}
	s.parse = func(p *zPayload) {
		if p.value != nil {
			inner.run(p)
		}
	}
	return s
}

// Checks.

// zHasLength is zod's default `when` of a length check: a value that is not nullish and has a length.
func zHasLength(v any) bool {
	switch v := v.(type) {
	case string, []any:
		return true
	case *jsjson.Object:
		length, ok := v.Get("length")
		return ok && !zUndefined(length)
	}
	return false
}

// zLengthOf is the length a length check compares, with the origin its message names. Strings are measured
// in code points where the UTF-16 length leaves the outcome in doubt, as zod measures them.
func zLengthOf(v any, bound int, minimum bool) (float64, string) {
	switch v := v.(type) {
	case string:
		units := jsjson.Length(v)
		if (!minimum && units > bound) || (minimum && units >= bound && units < bound*2) {
			return float64(jsjson.CodePoints(v)), "string"
		}
		return float64(units), "string"
	case []any:
		return float64(len(v)), "array"
	}
	// An object with a length key: no candidate value reaches here as a valid length.
	return math.NaN(), "unknown"
}

var zSizing = map[string]string{"string": "characters", "array": "items"}

func zMax(bound int) zCheck {
	return zCheck{length: "max", bound: bound, when: zHasLength, run: func(p *zPayload) {
		length, origin := zLengthOf(p.value, bound, false)
		if length <= float64(bound) {
			return
		}
		text := "Too big: expected " + origin + " to be <=" + strconv.Itoa(bound)
		if unit, ok := zSizing[origin]; ok {
			text = "Too big: expected " + origin + " to have <=" + strconv.Itoa(bound) + " " + unit
		}
		p.add(zIssue{message: text, cont: zContinues, byDefault: true})
	}}
}

func zMin(bound int) zCheck {
	return zCheck{length: "min", bound: bound, when: zHasLength, run: func(p *zPayload) {
		length, origin := zLengthOf(p.value, bound, true)
		if length >= float64(bound) {
			return
		}
		text := "Too small: expected " + origin + " to be >=" + strconv.Itoa(bound)
		if unit, ok := zSizing[origin]; ok {
			text = "Too small: expected " + origin + " to have >=" + strconv.Itoa(bound) + " " + unit
		}
		p.add(zIssue{message: text, cont: zContinues, byDefault: true})
	}}
}

// zTrim is zod's .trim(): the value trimmed of JavaScript white space.
func zTrim() zCheck {
	return zCheck{run: func(p *zPayload) {
		if s, ok := p.value.(string); ok {
			p.value = jsjson.Trim(s)
		}
	}}
}

// zPattern is a regular expression check; source is the JavaScript expression's text, which zod's default
// message shows, and message replaces that default when set.
func zPattern(re *regexp.Regexp, source, message string) zCheck {
	return zCheck{run: func(p *zPayload) {
		s, _ := p.value.(string)
		if re.MatchString(s) {
			return
		}
		issue := zIssue{message: "Invalid string: must match pattern " + source, cont: zContinues, byDefault: true}
		if message != "" {
			issue.message, issue.byDefault = message, false
		}
		p.add(issue)
	}}
}

// zRefine is .refine(ok, message); zod's message without one is "Invalid input".
func zRefine(ok func(any) bool, message string) zCheck {
	if message == "" {
		message = "Invalid input"
	}
	return zCheck{run: func(p *zPayload) {
		if !ok(p.value) {
			p.add(zIssue{message: message, cont: zContinues})
		}
	}}
}

// zSuperRefine is .superRefine: problems answers each issue's path (relative to the value) and message.
func zSuperRefine(problems func(any) []zIssue) zCheck {
	return zCheck{run: func(p *zPayload) {
		for _, issue := range problems(p.value) {
			issue.cont = zContinues
			p.add(issue)
		}
	}}
}

const zMaxSafeInteger = 9007199254740991

// zInt is zod's .int(): a safe integer.
func zInt() zCheck {
	return zCheck{run: func(p *zPayload) {
		f, _ := p.value.(float64)
		if f != math.Trunc(f) || math.IsInf(f, 0) {
			p.add(zIssue{message: "Invalid input: expected int, received " + zParsedType(p.value), cont: zAborts})
			return
		}
		switch {
		case f > zMaxSafeInteger:
			p.add(zIssue{message: "Too big: expected int to be <=9007199254740991", cont: zContinues, byDefault: true})
		case f < -zMaxSafeInteger:
			p.add(zIssue{message: "Too small: expected int to be >=-9007199254740991", cont: zContinues, byDefault: true})
		}
	}}
}

func zGte(bound float64) zCheck {
	return zCheck{run: func(p *zPayload) {
		if f, _ := p.value.(float64); f >= bound {
			return
		}
		p.add(zIssue{message: "Too small: expected number to be >=" + jsjson.FormatNumber(bound), cont: zContinues, byDefault: true})
	}}
}

func zLte(bound float64) zCheck {
	return zCheck{run: func(p *zPayload) {
		if f, _ := p.value.(float64); f <= bound {
			return
		}
		p.add(zIssue{message: "Too big: expected number to be <=" + jsjson.FormatNumber(bound), cont: zContinues, byDefault: true})
	}}
}

// zPositive is .positive(): greater than 0.
func zPositive() zCheck {
	return zCheck{run: func(p *zPayload) {
		if f, _ := p.value.(float64); f > 0 {
			return
		}
		p.add(zIssue{message: "Too small: expected number to be >0", cont: zContinues, byDefault: true})
	}}
}
