package routes

import (
	"math"
	"regexp"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The rules below read a route's input as the TypeScript route's zod 4 schema parses it: a value the schema
// refuses is invalid_input (the application's error handler answers every zod failure so), and a value it takes
// is answered as zod's output — an object's keys in the schema's order, an absent optional key left out, a
// default filled in and a trimmed string trimmed. String lengths count code points, as zod's min and max do.

// Rule reads one value: present is false for an absent key (or undefined). It answers the parsed value, whether
// the output keeps the key, and whether the value is accepted.
type Rule func(value any, present bool) (out any, keep bool, ok bool)

// FieldRule is a key of an object schema and its rule.
type FieldRule struct {
	Name string
	Rule Rule
}

// Field is a key of an object schema.
func Field(name string, rule Rule) FieldRule { return FieldRule{name, rule} }

// Invalid is the failure of an input a schema refuses.
func Invalid() error { return domain.NewError(domain.InvalidInput) }

// Parse reads value with a strict object schema (zod's .strict()): an object with no key the schema does not
// name, each key read by its rule; the output holds the schema's keys in its order.
func Parse(value any, fields ...FieldRule) (*jsjson.Object, error) {
	out, _, ok := Object(fields...)(value, true)
	if !ok {
		return nil, Invalid()
	}
	return out.(*jsjson.Object), nil
}

// Loose reads value with a non-strict object schema (zod's default): keys the schema does not name are
// dropped from the output.
func Loose(value any, fields ...FieldRule) (*jsjson.Object, error) {
	out, _, ok := object(false, fields)(value, true)
	if !ok {
		return nil, Invalid()
	}
	return out.(*jsjson.Object), nil
}

// Object is a strict object schema.
func Object(fields ...FieldRule) Rule { return object(true, fields) }

func object(strict bool, fields []FieldRule) Rule {
	return func(value any, present bool) (any, bool, bool) {
		input, isObject := value.(*jsjson.Object)
		if !present || !isObject || input == nil {
			return nil, false, false
		}
		if strict {
			for _, key := range input.Keys() {
				known := false
				for _, field := range fields {
					known = known || field.Name == key
				}
				if !known {
					return nil, false, false
				}
			}
		}
		out := jsjson.NewObject()
		for _, field := range fields {
			item, has := input.Get(field.Name)
			if _, undefined := item.(jsjson.Undefined); undefined {
				has = false
			}
			parsed, keep, ok := field.Rule(item, has)
			if !ok {
				return nil, false, false
			}
			if keep {
				out.Set(field.Name, parsed)
			}
		}
		return out, true, true
	}
}

// String is z.string() with min and max code points (a negative bound is none).
func String(minimum, maximum int) Rule {
	return func(value any, present bool) (any, bool, bool) {
		text, ok := value.(string)
		if !present || !ok {
			return nil, false, false
		}
		n := jsjson.CodePoints(text)
		if (minimum >= 0 && n < minimum) || (maximum >= 0 && n > maximum) {
			return nil, false, false
		}
		return text, true, true
	}
}

// AnyString is z.string().
func AnyString() Rule { return String(-1, -1) }

// Trimmed is z.string().trim() with min and max code points of the trimmed text, which is the output.
func Trimmed(minimum, maximum int) Rule {
	inner := String(minimum, maximum)
	return func(value any, present bool) (any, bool, bool) {
		text, ok := value.(string)
		if !present || !ok {
			return nil, false, false
		}
		return inner(jsjson.Trim(text), true)
	}
}

// maxSafeInteger is JavaScript's Number.MAX_SAFE_INTEGER.
const maxSafeInteger = 1<<53 - 1

func safeInteger(number float64) bool {
	return !math.IsInf(number, 0) && !math.IsNaN(number) && number == math.Trunc(number) && math.Abs(number) <= maxSafeInteger
}

// PositiveInt is z.number().int().positive(): a safe integer above zero.
func PositiveInt() Rule {
	return func(value any, present bool) (any, bool, bool) {
		number, ok := value.(float64)
		if !present || !ok || !safeInteger(number) || number <= 0 {
			return nil, false, false
		}
		return number, true, true
	}
}

// Number is z.number(): a finite number.
func Number() Rule {
	return func(value any, present bool) (any, bool, bool) {
		number, ok := value.(float64)
		if !present || !ok || math.IsInf(number, 0) || math.IsNaN(number) {
			return nil, false, false
		}
		return number, true, true
	}
}

// Boolean is z.boolean().
func Boolean() Rule {
	return func(value any, present bool) (any, bool, bool) {
		flag, ok := value.(bool)
		if !present || !ok {
			return nil, false, false
		}
		return flag, true, true
	}
}

// Enum is z.enum(values).
func Enum(values ...string) Rule {
	return func(value any, present bool) (any, bool, bool) {
		text, ok := value.(string)
		if !present || !ok {
			return nil, false, false
		}
		for _, allowed := range values {
			if text == allowed {
				return text, true, true
			}
		}
		return nil, false, false
	}
}

// Literal is z.literal(value) of a string.
func Literal(literal string) Rule { return Enum(literal) }

// Nullable is rule.nullable(): null is taken as null.
func Nullable(rule Rule) Rule {
	return func(value any, present bool) (any, bool, bool) {
		if present && value == nil {
			return nil, true, true
		}
		return rule(value, present)
	}
}

// Optional is rule.optional(): an absent key stays absent.
func Optional(rule Rule) Rule {
	return func(value any, present bool) (any, bool, bool) {
		if !present {
			return nil, false, true
		}
		return rule(value, present)
	}
}

// Default is rule.default(fallback): an absent key is the fallback, which is not parsed.
func Default(rule Rule, fallback func() any) Rule {
	return func(value any, present bool) (any, bool, bool) {
		if !present {
			return fallback(), true, true
		}
		return rule(value, present)
	}
}

// Array is z.array(rule) with min and max items (a negative bound is none).
func Array(rule Rule, minimum, maximum int) Rule {
	return func(value any, present bool) (any, bool, bool) {
		items, ok := value.([]any)
		if !present || !ok {
			return nil, false, false
		}
		out := make([]any, 0, len(items))
		for _, item := range items {
			// An array element is never absent: a hole reads as undefined, which no rule here takes.
			parsed, _, ok := rule(item, true)
			if !ok {
				return nil, false, false
			}
			out = append(out, parsed)
		}
		if (minimum >= 0 && len(out) < minimum) || (maximum >= 0 && len(out) > maximum) {
			return nil, false, false
		}
		return out, true, true
	}
}

// Unknown is z.unknown(): any value, an absent one included (and kept absent).
func Unknown() Rule {
	return func(value any, present bool) (any, bool, bool) { return value, present, true }
}

// zod 4's default email pattern (z.email()).
var emailPattern = regexp.MustCompile(`^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$`)

// Email is z.email().max(maximum).
func Email(maximum int) Rule {
	inner := String(-1, maximum)
	return func(value any, present bool) (any, bool, bool) {
		text, ok := value.(string)
		if !present || !ok || !emailPattern.MatchString(text) {
			return nil, false, false
		}
		return inner(text, true)
	}
}

// CoercedCount is z.coerce.number().int().min(0).default(0) of a query parameter: absent is 0, and a value is
// read as JavaScript's Number() reads it (a list of one value as that value).
func CoercedCount() Rule {
	return func(value any, present bool) (any, bool, bool) {
		if !present {
			return float64(0), true, true
		}
		number := jsNumber(value)
		if !safeInteger(number) || number < 0 {
			return nil, false, false
		}
		return number, true, true
	}
}

// jsNumber is JavaScript's Number() of a query value: a string, or a list of strings (a list of one is its
// value, an empty list 0, a longer one NaN).
func jsNumber(value any) float64 {
	switch v := value.(type) {
	case string:
		return stringNumber(v)
	case []any:
		switch len(v) {
		case 0:
			return 0
		case 1:
			return jsNumber(v[0])
		}
	}
	return math.NaN()
}

// stringNumber is JavaScript's StringToNumber: whitespace around is ignored, empty is 0, and a decimal literal
// (with Infinity), or a 0x, 0o or 0b integer, is read; anything else is NaN.
func stringNumber(text string) float64 {
	text = jsjson.Trim(text)
	if text == "" {
		return 0
	}
	if len(text) > 2 && text[0] == '0' {
		base := 0
		switch text[1] {
		case 'x', 'X':
			base = 16
		case 'o', 'O':
			base = 8
		case 'b', 'B':
			base = 2
		}
		if base != 0 {
			digits := text[2:]
			value := 0.0
			for _, c := range digits {
				// Lower-casing a letter keeps a digit as it is.
				d := strings.IndexRune("0123456789abcdef", c|0x20)
				if d < 0 || d >= base {
					return math.NaN()
				}
				value = value*float64(base) + float64(d)
			}
			return value
		}
	}
	unsigned := strings.TrimLeft(text, "+-")
	if len(text)-len(unsigned) > 1 {
		return math.NaN()
	}
	if unsigned == "Infinity" {
		if text[0] == '-' {
			return math.Inf(-1)
		}
		return math.Inf(1)
	}
	if !decimalLiteral.MatchString(unsigned) {
		return math.NaN()
	}
	number, err := strconv.ParseFloat(text, 64)
	if err != nil && !strings.Contains(err.Error(), "range") {
		return math.NaN()
	}
	return number
}

var decimalLiteral = regexp.MustCompile(`^(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$`)
