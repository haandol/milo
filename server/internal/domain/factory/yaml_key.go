package factory

import (
	"math"
	"math/big"
	"regexp"
	"strconv"
	"strings"

	"gopkg.in/yaml.v3"

	"github.com/haandol/milo/server/internal/jsjson"
)

// A collection used as a mapping key becomes the object key the `yaml` package writes for it: the collection in
// flow style, as its stringifier writes YAML.

var (
	plainRisky = regexp.MustCompile("^[\n\t ,\\[\\]{}#&*!|>'\"%@`]|^[?-]$|^[?-][ \t]|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$")
	flowChars  = regexp.MustCompile(`[\[\]{},]`)
)

// flow writes a node as the `yaml` package's stringifier writes it in flow style; implicitKey is set for a
// key of a mapping inside it.
func (c *composer) flow(n *yaml.Node) string {
	if n.Kind == yaml.MappingNode || n.Kind == yaml.SequenceNode {
		// The collection's own anchor and tag are not written, those of the nodes inside it are.
		bare := *n
		bare.Anchor, bare.Tag, bare.Style = "", "", n.Style&^yaml.TaggedStyle
		return c.flowNode(&bare, false)
	}
	return c.flowNode(n, false)
}

func (c *composer) flowNode(n *yaml.Node, implicitKey bool) string {
	if n.Kind == yaml.AliasNode {
		return c.marks.reveal("*" + n.Value)
	}
	var props []string
	if n.Anchor != "" {
		props = append(props, c.marks.reveal("&"+n.Anchor))
	}
	if tag := c.tagName(n); tag != "" && tag != "!" {
		if strings.HasPrefix(tag, yamlTag) {
			tag = "!!" + strings.TrimPrefix(tag, yamlTag)
		}
		props = append(props, tag)
	}
	var body string
	switch n.Kind {
	case yaml.SequenceNode:
		parts := make([]string, len(n.Content))
		for i, child := range n.Content {
			parts[i] = c.flowNode(child, false)
		}
		body = "[]"
		if len(parts) > 0 {
			body = "[ " + strings.Join(parts, ", ") + " ]"
		}
	case yaml.MappingNode:
		var parts []string
		for i := 0; i+1 < len(n.Content); i += 2 {
			key, value := n.Content[i], n.Content[i+1]
			text := c.flowNode(key, true)
			switch {
			case value.Kind == yaml.ScalarNode && value.Value == "" && value.Style == 0 && c.tagName(value) == "":
				// A pair with no value is its key alone; a value left empty, the key and its colon.
				if c.colonBetween(key, value) {
					text += ":"
				}
			default:
				text += ": " + c.flowNode(value, false)
			}
			parts = append(parts, text)
		}
		body = "{}"
		if len(parts) > 0 {
			body = "{ " + strings.Join(parts, ", ") + " }"
		}
	default:
		body = c.flowScalar(n, implicitKey)
	}
	return strings.Join(append(props, body), " ")
}

func (c *composer) flowScalar(n *yaml.Node, implicitKey bool) string {
	value, err := c.scalar(n)
	if err != nil {
		return c.marks.reveal(n.Value)
	}
	switch v := value.(type) {
	case nil:
		// A null keeps the spelling it was written in.
		if source := c.marks.reveal(n.Value); nullTest.MatchString(source) {
			return source
		}
		return "null"
	case bool:
		return strconv.FormatBool(v)
	case float64:
		return flowNumber(v, c.marks.reveal(n.Value))
	case string:
		switch {
		case n.Style&yaml.DoubleQuotedStyle != 0:
			return doubleQuoted(v)
		case n.Style&yaml.SingleQuotedStyle != 0:
			if implicitKey && strings.Contains(v, "\n") {
				return doubleQuoted(v)
			}
			return "'" + strings.ReplaceAll(v, "'", "''") + "'"
		case n.Style&(yaml.LiteralStyle|yaml.FoldedStyle) != 0:
			return quoted(v)
		}
		if implicitKey && strings.Contains(v, "\n") || flowChars.MatchString(v) || plainRisky.MatchString(v) {
			return quoted(v)
		}
		if _, isString := resolvePlain(v).(string); !isString {
			return quoted(v)
		}
		return v
	}
	return c.marks.reveal(n.Value)
}

// flowNumber writes a number as the core schema's tags write it: hexadecimal and octal as written, a float's
// trailing zeros kept.
func flowNumber(f float64, source string) string {
	switch {
	case math.IsNaN(f):
		return ".nan"
	case math.IsInf(f, 1):
		return ".inf"
	case math.IsInf(f, -1):
		return "-.inf"
	case intHexTest.MatchString(source) && f >= 0:
		return "0x" + radixText(f, 16)
	case intOctTest.MatchString(source) && f >= 0:
		return "0o" + radixText(f, 8)
	case f == 0 && math.Signbit(f):
		return "-0"
	case floatExpTest.MatchString(source):
		// Number#toExponential: the shortest digits, the exponent signed and without leading zeros.
		mantissa, exponent, _ := strings.Cut(strconv.FormatFloat(f, 'e', -1, 64), "e")
		sign, digits := exponent[:1], strings.TrimLeft(exponent[1:], "0")
		if digits == "" {
			digits = "0"
		}
		return mantissa + "e" + sign + digits
	}
	text := jsjson.FormatNumber(f)
	if dot := strings.IndexByte(source, '.'); dot >= 0 && floatTest.MatchString(source) && strings.HasSuffix(source, "0") {
		digits := len(source) - dot - 1
		if !strings.Contains(text, ".") {
			text += "."
		}
		for len(text)-strings.IndexByte(text, '.')-1 < digits {
			text += "0"
		}
	}
	return text
}

// radixText is Number#toString(radix) of a non-negative integer.
func radixText(f float64, radix int) string {
	n, _ := new(big.Float).SetFloat64(f).Int(nil)
	return n.Text(radix)
}

// quoted picks the quotes the stringifier picks: single quotes for text holding only double quotes.
func quoted(s string) string {
	if strings.Contains(s, `"`) && !strings.Contains(s, "'") {
		return "'" + strings.ReplaceAll(s, "'", "''") + "'"
	}
	return doubleQuoted(s)
}

// doubleQuoted is JSON's quoting with YAML's short escapes.
func doubleQuoted(s string) string {
	json := string(jsjson.AppendQuote(nil, s))
	short := map[string]string{"0000": `\0`, "0007": `\a`, "000b": `\v`, "001b": `\e`, "0085": `\N`, "00a0": `\_`,
		"2028": `\L`, "2029": `\P`}
	var b strings.Builder
	for i := 0; i < len(json); i++ {
		if json[i] == '\\' && i+5 < len(json) && json[i+1] == 'u' {
			code := json[i+2 : i+6]
			if escape, ok := short[code]; ok {
				b.WriteString(escape)
				i += 5
				continue
			}
			if strings.HasPrefix(code, "00") {
				b.WriteString(`\x` + code[2:])
				i += 5
				continue
			}
		}
		if json[i] == '\\' && i+1 < len(json) {
			b.WriteString(json[i : i+2])
			i++
			continue
		}
		b.WriteByte(json[i])
	}
	return b.String()
}

// colonBetween reports whether the text between a key and its empty value holds the value indicator.
func (c *composer) colonBetween(key, value *yaml.Node) bool {
	if key.Line != value.Line {
		return true
	}
	line := key.Line - 1
	if line < 0 || line >= len(c.lines) {
		return true
	}
	runes := c.lines[line]
	from := key.Column - 1 + len([]rune(key.Value))
	to := value.Column - 1
	if from < 0 || to > len(runes) || from > to {
		return true
	}
	return strings.ContainsRune(string(runes[from:to]), ':')
}
