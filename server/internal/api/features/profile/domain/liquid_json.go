package profiledomain

import (
	"math"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// jsonStringify is JSON.stringify(v, null, gap) over engine values: ok is false when the value has no JSON
// (undefined), which JSON.stringify answers with undefined.
func jsonStringify(v any, gap string) (string, bool) {
	var b strings.Builder
	if !appendJSON(&b, v, gap, "") {
		return "", false
	}
	return b.String(), true
}

func appendJSON(b *strings.Builder, v any, gap, indent string) bool {
	switch x := v.(type) {
	case nil:
		return false
	case *nullValue:
		b.WriteString("null")
	case bool:
		if x {
			b.WriteString("true")
		} else {
			b.WriteString("false")
		}
	case float64:
		if math.IsNaN(x) || math.IsInf(x, 0) {
			b.WriteString("null")
		} else {
			b.WriteString(jsjson.FormatNumber(x))
		}
	case string:
		b.Write(jsjson.AppendQuote(nil, x))
	case *jsArray:
		if len(x.items) == 0 {
			b.WriteString("[]")
			return true
		}
		inner := indent + gap
		b.WriteByte('[')
		for i, item := range x.items {
			if i > 0 {
				b.WriteByte(',')
			}
			if gap != "" {
				b.WriteString("\n" + inner)
			}
			if !appendJSON(b, item, gap, inner) {
				b.WriteString("null")
			}
		}
		if gap != "" {
			b.WriteString("\n" + indent)
		}
		b.WriteByte(']')
	default:
		inner := indent + gap
		wrote := false
		b.WriteByte('{')
		for _, key := range objectKeys(v) {
			var part strings.Builder
			if !appendJSON(&part, getOwn(v, key), gap, inner) {
				continue
			}
			if wrote {
				b.WriteByte(',')
			}
			wrote = true
			if gap != "" {
				b.WriteString("\n" + inner)
			}
			b.Write(jsjson.AppendQuote(nil, key))
			b.WriteByte(':')
			if gap != "" {
				b.WriteByte(' ')
			}
			b.WriteString(part.String())
		}
		if wrote && gap != "" {
			b.WriteString("\n" + indent)
		}
		b.WriteByte('}')
	}
	return true
}

// jsonGap is the indentation JSON.stringify takes from its space argument: up to ten spaces for a number, the
// first ten code units of a string, none otherwise.
func jsonGap(space any) string {
	switch x := space.(type) {
	case float64:
		n := toIntegerOrInfinity(x)
		if n > 10 {
			n = 10
		}
		if n < 1 {
			return ""
		}
		return strings.Repeat(" ", int(n))
	case string:
		u := u16(x)
		if len(u) > 10 {
			u = u[:10]
		}
		return fromU16(u)
	}
	return ""
}

// jsonCharge is what the json filter's replacer charges the memory limit for v and everything JSON.stringify
// visits under it.
func jsonCharge(v any) float64 {
	switch x := v.(type) {
	case nil:
		return 0
	case string:
		return float64(length16(x))
	case *nullValue, bool, float64:
		text, _ := jsonStringify(x, "")
		return float64(len(text))
	case *jsArray:
		total := float64(len(x.items) + 1)
		for _, item := range x.items {
			total += jsonCharge(item)
		}
		return total
	}
	total := 2.0
	for _, key := range objectKeys(v) {
		total += jsonCharge(getOwn(v, key))
	}
	return total
}
